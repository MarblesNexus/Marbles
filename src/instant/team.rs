//! Gruppen im Betrieb: Der Vermittler zahlt für viele Kunden auf einmal ein, siehe `group`.
//!
//! **Eröffnen.** Der Vermittler schickt jedem Kunden ein Angebot. Der antwortet mit seiner Karte,
//! dem Hash seines Räumungscodes und schon der ersten Unterschrift: Im ersten Stand gehört noch
//! alles dem Vermittler, damit verspricht er nichts. Nach kurzem Sammeln baut der Vermittler den
//! Baum, zahlt einmal ein und schickt jedem seinen Weg. Den prüft der Kunde selbst.
//!
//! **Umziehen statt schließen.** Braucht jemand seinen Platz nicht mehr, bezahlt er sich selbst:
//! Er sperrt sein ganzes Guthaben im alten Platz, und der Vermittler sperrt dasselbe in einem
//! anderen Kanal, beides mit dem Räumungscode als Geheimcode. Das ist eine gewöhnliche Zahlung im
//! Kreis, mit allen Fristen aus `route`. Beim Einlösen verrät der Kunde den Code genau dann, wenn er
//! sein Geld hat. Kennt der Vermittler alle Codes eines Astes, holt er ihn mit einer Unterschrift
//! zurück.
//!
//! Ohne die Sperre im alten Platz ginge es nicht: Der Kunde holte sich sein Geld dort über die Kette
//! und löste danach drüben noch einmal ein.
//!
//! Eiserne Regel für den Kunden: Der Code geht nur hinaus, wenn im Platz nichts anderes mehr liegt
//! und woanders mindestens so viel wartet. Dass wir ihn dort einlösen dürfen, steht auf der Platte,
//! bevor der Platz als geschlossen gilt, und beides, bevor der Code die Wallet verlässt.

use super::host::{self, counter};
use super::route::{Hint, Order, Task};
use super::vault::Vault;
use super::{Bytes32, Entry, Fatal, HEADER, LOOK_BACK, Packet, Run, Wish, random, seal};
use crate::channel::{Card, Change, Channel, DUST, Deal, MAX_LOCKED, MAX_ROOM, hop, last_call};
use crate::codec::{DecodeError, Reader};
use crate::coins::{point_bytes, read_point};
use crate::conditions::{Condition, Part};
use crate::crypto::{Address, Hash, KeyPair, sha256, tagged_hash};
use crate::group::{MAX_MEMBERS, Member, Spot, Tree, Way};
use crate::params::FREE_REORG;
use crate::signer::Purse as Coins;
use crate::types::{OutPoint, Transaction, TxOutput};
use crate::wallet::{Funds, Wallet, is_mature};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// So viele Blöcke sammelt der Vermittler nach dem ersten Kunden weitere ein.
const GATHER: u64 = 2;
/// So lange warten wir auf die Antwort zu einem Angebot.
const PATIENCE: Duration = Duration::from_secs(30);
/// Lehnt der Vermittler einen Umzug ab, fragen wir bald noch einmal. Oft sieht er den neuen Kanal nur
/// einen Augenblick später als wir. Nach so vielen Versuchen geht es eben über die Kette.
const REST: Duration = Duration::from_secs(1);
const TRIES: u32 = 10;
/// Jeder Versuch wartet etwas länger auf den nächsten, höchstens das Sechzigfache.
const LONGEST: u32 = 60;
/// Ab diesem Vielfachen der Wartezeit löst der Vermittler einen halb leeren Ast auf.
const OLD: u64 = 2;
/// So oft kann ein Platz durch einen größeren ersetzt werden, bevor alles neu beginnt.
pub(super) const GENERATIONS: usize = 8;

// -- Platz in einer Gruppe -----------------------------------------------

/// Wo ein Kanal in seiner Gruppe liegt.
#[derive(Debug, Clone, PartialEq)]
pub struct Seat {
    pub(super) root: OutPoint,
    coin: TxOutput,
    way: Way,
    /// War die Einzahlung schon sicher? Danach ändert Aufklappen nichts mehr daran, denn wohin das
    /// Geld geht, steht fest.
    sure: bool,
    /// Von hier aus suchen wir: zuletzt unberührt gesehen auf dieser Höhe, Ort und Tiefe. Rückt
    /// erst nach, wenn kein ersetzter Block mehr etwas daran ändert.
    base: (u64, OutPoint, usize),
    /// Hier liegt das Geld gerade.
    pub(super) at: OutPoint,
    depth: usize,
}

impl Seat {
    fn new(root: OutPoint, coin: TxOutput, way: Way, height: u64) -> Self {
        Seat { root, coin, way, sure: false, base: (height, root, 0), at: root, depth: 0 }
    }

    /// Wo der Kanal läge, wenn jemand den Weg ohne eigenes Geld aufklappte.
    fn leaf(&self) -> OutPoint {
        self.way.0.iter().fold(self.root, |at, (branch, arm)| OutPoint { txid: branch.unfolded(at).txid(), index: (*arm).into() })
    }

    /// Was gerade an unserer Stelle liegen muss.
    pub(super) fn output(&self) -> TxOutput {
        self.depth.checked_sub(1).map_or(self.coin, |n| self.way.0[n].0.outputs[usize::from(self.way.0[n].1)])
    }

    /// Ist der Weg bis zum Kanal aufgeklappt?
    pub(super) fn is_down(&self) -> bool {
        self.depth == self.way.0.len()
    }

    /// Nummern der Äste bis zu unserer Stelle.
    fn path(&self) -> Vec<u8> {
        self.way.0[..self.depth].iter().map(|(_, arm)| *arm).collect()
    }

    /// Die Kette zeigt, was an unserer Stelle liegt. Liefert, ob der Kanal benutzbar ist.
    pub(super) fn saw(&mut self, coins: &Coins) -> bool {
        let Some(coin) = coins.utxo(&self.at).filter(|c| c.output == self.output()) else { return false };
        self.sure |= coins.height + 1 >= coin.height + FREE_REORG;
        if coins.height >= coin.height + LOOK_BACK {
            self.base = (coins.height, self.at, self.depth);
        }
        self.sure
    }

    pub(super) fn put(&self, b: &mut Vec<u8>) {
        b.extend(point_bytes(&self.root));
        self.coin.put(b);
        self.way.put(b);
        b.push(self.sure.into());
        b.extend(self.base.0.to_le_bytes());
        b.extend(point_bytes(&self.base.1));
        b.push(self.base.2 as u8);
    }

    pub(super) fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let (root, coin, way) = (read_point(r)?, TxOutput::read(r)?, Way::read(r)?);
        let sure = r.u8()? == 1;
        let base = (r.u64()?, read_point(r)?, usize::from(r.u8()?));
        if base.2 > way.0.len() {
            return Err(DecodeError);
        }
        Ok(Seat { root, coin, way, sure, base, at: base.1, depth: base.2 })
    }
}

/// Angebot des Vermittlers: seine Karte, Betrag, was gelten soll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer(pub Card, pub u64, pub Deal);

impl Offer {
    pub fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.0.encode());
        b.extend(self.1.to_le_bytes());
        super::put_deal(b, &self.2);
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(Offer(Card::read(r)?, r.u64()?, super::read_deal(r)?))
    }
}

/// Was der Vermittler einem Mitglied nach dem Einzahlen schickt.
#[derive(Debug, Clone)]
pub struct Ticket {
    root: OutPoint,
    coin: TxOutput,
    way: Way,
    sweeps: Vec<Condition>,
    part: Part,
}

impl Ticket {
    pub fn put(&self, b: &mut Vec<u8>) {
        b.extend(point_bytes(&self.root));
        self.coin.put(b);
        self.way.put(b);
        for sweep in &self.sweeps {
            let raw = sweep.encode();
            b.extend((raw.len() as u32).to_le_bytes());
            b.extend(raw);
        }
        super::put_part(b, &self.part);
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let (root, coin, way) = (read_point(r)?, TxOutput::read(r)?, Way::read(r)?);
        let sweep = |r: &mut Reader| {
            let len = r.count(1)?;
            Condition::decode(r.bytes(len)?)
        };
        let sweeps = way.0.iter().map(|_| sweep(r)).collect::<Result<_, _>>()?;
        Ok(Ticket { root, coin, way, sweeps, part: super::read_part(r)? })
    }
}

// -- Gruppen des Vermittlers ---------------------------------------------

/// Eine Gruppe, die wir bezahlt haben. Liegt mit allen Plätzen auf der Platte, bevor die Einzahlung
/// hinausgeht.
pub struct Team {
    root: OutPoint,
    nonce: Bytes32,
    payout: Address,
    /// Auf dieser Höhe entstanden.
    born: u64,
    /// Geheimnis der Leitung je Mitglied, in der Reihenfolge des Baums.
    who: Vec<Bytes32>,
    tree: Tree,
}

const TEAM: &[u8] = b"marbles-team-v1";

fn team_key(wallet: &Wallet, nonce: &Bytes32) -> KeyPair {
    KeyPair::ml_dsa(&tagged_hash("marbles/team-key", &[&wallet.channel_seed(nonce)[..]]).0)
}

impl Team {
    fn record(&self) -> String {
        format!("{}.team", hex::encode(self.root.txid.0))
    }

    fn save(&self, vault: &mut Vault, wallet: &Wallet) -> Fatal {
        let mut b = point_bytes(&self.root).to_vec();
        b.extend(self.nonce);
        b.extend(self.payout.to_bytes());
        b.extend(self.born.to_le_bytes());
        b.extend((self.who.len() as u32).to_le_bytes());
        for (secret, member) in self.who.iter().zip(self.tree.members()) {
            b.extend(secret);
            member.output.put(&mut b);
            b.extend(member.code.0);
        }
        let sealed = seal::close(wallet, TEAM, &b)?;
        vault.put(&self.record(), [HEADER, &sealed].concat());
        Ok(())
    }

    fn open(data: &[u8], wallet: &Wallet) -> Option<Self> {
        let raw = seal::open(wallet, TEAM, data.strip_prefix(HEADER)?)?;
        let mut r = Reader::new(&raw);
        let (root, nonce, payout, born) = (read_point(&mut r).ok()?, r.array().ok()?, Address::from_bytes(r.array().ok()?), r.u64().ok()?);
        let (mut who, mut members) = (vec![], vec![]);
        for _ in 0..r.count(64).ok()? {
            who.push(r.array().ok()?);
            members.push(Member { output: TxOutput::read(&mut r).ok()?, code: Hash(r.array().ok()?) });
        }
        r.finish().ok()?;
        Some(Team { root, nonce, payout, born, who, tree: Tree::new(team_key(wallet, &nonce).id(), &members)? })
    }
}

pub fn load(vault: &Vault, wallet: &Wallet, entries: &mut [Entry]) -> Result<Vec<Team>, String> {
    let read = |(name, data): (String, Vec<u8>)| Team::open(&data, wallet).ok_or(format!("Kanal-Datei beschädigt: {name}"));
    let teams = vault.all("team")?.into_iter().map(read).collect::<Result<Vec<_>, _>>()?;
    // Bis 0.6.2 kam die Gruppe als Letztes auf die Platte und die Einzahlung erst danach hinaus. Fehlt
    // sie, brach das Programm dazwischen ab, und es ist noch nichts geschehen.
    let half = |e: &&mut Entry| !e.closed && e.channel.as_ref().is_some_and(|c| c.me() == 0) && e.seat.as_ref().is_some_and(|s| teams.iter().all(|t: &Team| t.root != s.root));
    for e in entries.iter_mut().filter(half) {
        (e.channel, e.deposit, e.seat) = (None, None, None);
    }
    Ok(teams)
}

/// Eigenes Mitglied, das zugesagt hat, aber noch keinen Platz hat.
pub struct Joined {
    channel: Channel,
    code: Hash,
    height: u64,
}

impl Entry {
    /// Liegt der Kanal in einer Gruppe, die ein Vermittler für uns bezahlt hat?
    pub(super) fn is_guest(&self) -> bool {
        self.channel.as_ref().is_some_and(|c| c.me() == 1 && c.code().is_some())
    }

    /// Ruht hier alles, sodass sich nichts mehr ändern kann, außer wir wollen es?
    fn is_quiet(&self) -> bool {
        self.channel.as_ref().is_some_and(|c| c.is_settled() && !c.is_closing() && c.locks().next().is_none())
    }

    /// Als Kunde: Dürfen wir den Räumungscode verraten, wenn woanders `amount` darauf wartet?
    fn may_tell(&self, amount: u64) -> bool {
        // Ist der Platz schon geschlossen, kennt der Vermittler den Code vielleicht schon. Dann zählt
        // nur noch, das Geld dort zu holen.
        self.closed || !self.spent && self.is_packed().is_some_and(|packed| amount >= packed)
    }

    /// Als Kunde: Ist alles, was hier uns gehört, für den Umzug gesperrt? Dann der Betrag.
    fn is_packed(&self) -> Option<u64> {
        let c = self.channel.as_ref().filter(|c| c.is_settled() && !c.is_closing() && c.balance() == 0)?;
        let [lock] = c.state().locked[..] else { return None };
        (lock.from == c.me() && Some(lock.hash) == c.code()).then_some(lock.amount)
    }

    /// Als Kunde: Fehlt hier nur noch das Ja des Vermittlers zu unserer letzten Änderung? Jeder Kanal hat
    /// eine eigene Leitung. Der Umzug kann drüben ankommen, bevor hier die Bestätigung da ist.
    fn is_packing(&self) -> bool {
        !self.closed && !self.spent && self.channel.as_ref().is_some_and(|c| !c.is_settled() && !c.is_closing())
    }

    /// Schickt einem Mitglied seinen Platz. Nach der ersten Zahlung hat es ihn sicher.
    pub(super) fn ticket(&self, teams: &[Team]) -> Option<Packet> {
        let (c, seat) = (self.channel.as_ref()?, self.seat.as_ref()?);
        let team = teams.iter().find(|t| t.root == seat.root).filter(|_| c.me() == 0 && c.state().number == 1)?;
        let n = team.who.iter().position(|w| *w == self.secret)?;
        let (way, sweeps) = team.tree.way(n);
        Some(Packet::Place(Box::new(Ticket { root: team.root, coin: team.tree.output(), way, sweeps, part: c.own_part() })))
    }
}

/// Wie ging es mit unserer Stelle weiter, wenn dort nichts mehr liegt?
pub(super) enum Step {
    /// Noch nichts zu sehen.
    Nothing,
    /// Jemand hat aufgeklappt, wir liegen jetzt tiefer.
    Down,
    /// Der Vermittler hat geräumt.
    Swept,
}

impl Run<'_> {
    /// Eigener Kanal, zu dem dieser zweite gehört, auch wenn er schon mehrmals ersetzt wurde.
    pub(super) fn root_of(&self, i: usize) -> Option<usize> {
        self.climb(i, |secret| self.entries.parent(secret))
    }

    fn climb(&self, mut i: usize, parent: impl Fn(&Bytes32) -> Option<usize>) -> Option<usize> {
        for _ in 0..GENERATIONS {
            i = parent(&self.entries[i].secret)?;
            if self.entries[i].met {
                return Some(i);
            }
        }
        None
    }

    /// Wie `root_of`, für alle auf einmal. Einzeln gefragt wüchse der Aufwand mit dem Quadrat der
    /// Kunden: Bei 2.000 stand ein Vermittler damit jede Sekunde zwei Sekunden lang still.
    pub(super) fn roots(&self) -> Vec<Option<usize>> {
        let parents: HashMap<&Bytes32, usize> = self.entries.iter().enumerate().map(|(p, e)| (&e.next, p)).collect();
        (0..self.entries.len()).map(|i| self.climb(i, |secret| parents.get(secret).copied())).collect()
    }

    /// Alle Leitungen, die zum eigenen Kanal mit diesem Geheimnis gehören, er selbst zuerst.
    pub(super) fn kin(secret: &Bytes32) -> Vec<Bytes32> {
        std::iter::successors(Some(*secret), |s| Some(counter(s))).take(GENERATIONS + 1).collect()
    }

    // -- Eröffnen, als Mitglied ------------------------------------------

    /// Ein Angebot. Jedes bekommt einen frischen Schlüssel: Mit demselben unterschrieben wir sonst
    /// zwei verschiedene erste Stände, und der falsche könnte später unser Geld verbrennen.
    pub(super) fn offered(&mut self, i: usize, offer: Offer) -> Result<Result<(), String>, String> {
        let e = &self.entries[i];
        if e.met || e.peer.is_none() || e.channel.is_some() || e.plan.is_some() || self.root_of(i).is_none() || !self.fits(i, &offer.2) {
            return Ok(Err("Diese Einladung ist schon benutzt".into()));
        }
        self.entries[i].nonce = random()?;
        let e = &self.entries[i];
        let opening = e.new_opening(&self.wallet, offer.0.is_backed(), self.spare);
        let (card, code) = (opening.card(), sha256(&opening.code()));
        let nowhere = OutPoint { txid: Hash([0; 32]), index: 0 };
        let part = match Channel::new(self.params, Deal { code: Some(code), ..offer.2 }, opening, 1, [offer.0, card], offer.1, nowhere) {
            Ok((_, part)) => part,
            Err(why) => return Ok(Err(why.into())),
        };
        self.entries[i].offer = Some(offer);
        self.save(i)?;
        self.entries[i].send(Packet::Member(card, code, part));
        Ok(Ok(()))
    }

    /// Unser Platz. Erst wenn alles stimmt, gibt es den Kanal.
    pub(super) fn placed(&mut self, i: usize, t: Ticket) -> Result<Result<(), String>, String> {
        let e = &self.entries[i];
        if e.is_guest() && e.seat.as_ref().is_some_and(|s| s.root == t.root) {
            return Ok(Ok(()));
        }
        let Some(Offer(card, amount, deal)) = e.offer.filter(|_| e.channel.is_none()) else { return Ok(Err("Unterschrift ohne Kanal".into())) };
        let opening = e.new_opening(&self.wallet, card.is_backed(), self.spare);
        let (cards, code) = ([card, opening.card()], sha256(&opening.code()));
        let seat = Seat::new(t.root, t.coin, t.way, self.height);
        let new = Channel::new(self.params, Deal { code: Some(code), ..deal }, opening, 1, cards, amount, seat.leaf()).and_then(|(mut c, _)| {
            c.start(t.part)?;
            seat.way.leads(&t.coin, &t.sweeps, &c.deposit(), &code).then_some(c).ok_or("Der Platz in der Gruppe stimmt nicht")
        });
        let channel = match new {
            Ok(channel) => channel,
            Err(why) => return Ok(Err(why.into())),
        };
        let e = &mut self.entries[i];
        (e.channel, e.seat, e.offer, e.synced, e.alive) = (Some(channel), Some(seat), None, true, self.height);
        self.save(i)?;
        let e = &mut self.entries[i];
        let hello = e.channel.as_ref().expect("eben angelegt").hello();
        e.send(Packet::Channel(hello));
        self.said.push(format!("Kanal {}: Gegenseite zahlt {} ein", self.entries[i].name(), crate::ledger::format_amount(amount)));
        Ok(Ok(()))
    }

    // -- Eröffnen, als Vermittler ----------------------------------------

    /// Geld, das wir gerade anderen angeboten haben.
    fn promised(&self) -> u64 {
        let open = |e: &&Entry| e.joined.is_some() || e.offered.is_some_and(|t| t.elapsed() < PATIENCE);
        self.entries.iter().filter(open).filter_map(|e| e.offer).map(|o| o.1).sum()
    }

    /// Bietet einem Kunden, der Gruppen kennt, einen Platz an. `free`: verfügbar auf der Kette.
    pub(super) fn offer_seat(&mut self, i: usize, amount: impl Fn(u64) -> Option<u64>, free: u64) {
        if super::lies(self.wallet_dir) {
            return self.entries[i].send(Packet::AskCard);
        }
        let Some(amount) = amount(free.saturating_sub(self.promised())) else { return };
        let Ok(nonce) = random() else { return };
        // Ersetzt er einen kleineren Platz, dürfen darin doppelt so viele Zahlungen zugleich laufen.
        let before = self.before(i).and_then(|b| b.channel.as_ref()).map(|c| 2 * c.room());
        let first = self.first_deal(i).map_or(MAX_LOCKED, |d| d.room.into());
        let deal = Deal { delay: self.params.channel_delay, room: before.unwrap_or(first).min(MAX_ROOM) as u16, code: None };
        // Auch hier: neues Angebot, neuer Schlüssel.
        self.entries[i].nonce = nonce;
        let e = &mut self.entries[i];
        let offer = Offer(e.new_opening(&self.wallet, e.backs, self.spare).card(), amount, deal);
        (e.offer, e.offered, e.joined) = (Some(offer), Some(Instant::now()), None);
        e.send(Packet::AskMember(offer));
    }

    /// Ein Kunde sagt zu.
    pub(super) fn joins(&mut self, i: usize, card: Card, code: Hash, part: Part) -> Result<(), String> {
        let e = &mut self.entries[i];
        let Some(Offer(own, amount, deal)) = e.offer.filter(|_| self.hosting && e.channel.is_none() && e.joined.is_none()) else { return Err("Karte ohne Frage".into()) };
        let nowhere = OutPoint { txid: Hash([0; 32]), index: 0 };
        let (mut channel, _) = Channel::new(self.params, Deal { code: Some(code), ..deal }, e.opening(&self.wallet), 0, [own, card], amount, nowhere)?;
        channel.start(part)?;
        e.joined = Some(Box::new(Joined { channel, code, height: self.height }));
        Ok(())
    }

    /// Ist genug gesammelt, zahlt der Vermittler für alle auf einmal ein.
    pub(super) fn gather(&mut self) -> Fatal {
        for e in self.entries.iter_mut() {
            if e.link.is_none() {
                e.joined = None;
            }
            if e.joined.is_none() && e.offer.is_some() && e.peer.is_none() && e.offered.is_none_or(|t| t.elapsed() >= PATIENCE) {
                (e.offer, e.offered) = (None, None);
            }
        }
        let ready: Vec<_> = (0..self.entries.len()).filter(|i| self.entries[*i].joined.is_some()).take(MAX_MEMBERS).collect();
        let Some(first) = ready.iter().filter_map(|i| self.entries[*i].joined.as_ref()).map(|j| j.height).min() else { return Ok(()) };
        if ready.len() < MAX_MEMBERS && self.height < first + GATHER {
            return Ok(());
        }
        let member = |i: &usize| self.entries[*i].joined.as_ref().map(|j| Member { output: j.channel.deposit(), code: j.code });
        let members: Vec<_> = ready.iter().filter_map(member).collect();
        let team = match self.found_team(&ready, &members) {
            Ok(found) => found,
            Err(why) => {
                // Beim nächsten Block mit neuen Angeboten noch einmal.
                for i in ready {
                    let e = &mut self.entries[i];
                    (e.offer, e.offered, e.joined) = (None, None, None);
                }
                self.said.push(format!("Gruppe nicht eröffnet: {}", why));
                return Ok(());
            }
        };
        let (team, deposit) = team;
        for (n, i) in ready.iter().enumerate() {
            let seat = Seat::new(team.root, team.tree.output(), team.tree.way(n).0, self.height);
            let e = &mut self.entries[*i];
            let mut channel = e.joined.take().expect("eben gezählt").channel;
            channel.moved(seat.leaf());
            (e.channel, e.seat, e.deposit, e.offer, e.offered, e.alive) = (Some(channel), Some(seat), Some(deposit.clone()), None, None, self.height);
            self.save(*i)?;
        }
        team.save(&mut self.vault, &self.wallet)?;
        self.teams.push(team);
        let sent = self.pay_in(&deposit);
        for i in ready.iter().copied() {
            let ticket = self.entries[i].ticket(&self.teams);
            let e = &mut self.entries[i];
            ticket.into_iter().for_each(|t| e.send(t));
            e.synced = e.link.is_some();
        }
        self.said.push(match sent {
            Ok(_) => format!("Gruppe mit {} Kanälen: Einzahlung verschickt", ready.len()),
            Err(why) => format!("Gruppe mit {} Kanälen: Einzahlung noch nicht verschickt: {}", ready.len(), why),
        });
        Ok(())
    }

    fn found_team(&mut self, ready: &[usize], members: &[Member]) -> Result<(Team, Transaction), String> {
        let (nonce, payout) = (random()?, self.own_address("address")?);
        let tree = Tree::new(team_key(&self.wallet, &nonce).id(), members).ok_or("falsche Angaben")?;
        let output = tree.output();
        let deposit = self.own_payment(output.to, output.amount)?;
        let index = deposit.outputs.iter().position(|o| *o == output).ok_or("Einzahlung fehlt")? as u32;
        let root = OutPoint { txid: deposit.txid(), index };
        let who = ready.iter().map(|i| self.entries[*i].secret).collect();
        Ok((Team { root, nonce, payout, born: self.height, who, tree }, deposit))
    }

    // -- Auf der Kette ---------------------------------------------------

    /// Klappt den nächsten Ast auf unserem Weg auf.
    pub(super) fn unfold(&mut self, i: usize) -> Result<(), String> {
        let seat = self.entries[i].seat.as_ref().expect("vom Aufrufer geprüft");
        let (at, coin, branch) = (seat.at, seat.output(), seat.way.0[seat.depth].0.clone());
        let waited = self.push(at);
        let money = if waited > 1 { self.fee_coin(at).ok() } else { None };
        let plain = branch.unfold(self.params, (at, coin), None)?;
        let better = money.and_then(|m| branch.unfold(self.params, (at, coin), Some(&m.purse(waited))).ok());
        if let Some(tx) = better && self.insist(&tx).is_ok() {
            return Ok(());
        }
        self.insist(&plain).map(drop)
    }

    /// An unserer Stelle liegt nichts mehr: Sucht vom letzten sicheren Ort aus, wo es weitergeht.
    pub(super) fn descend(&mut self, i: usize) -> Result<Step, String> {
        let seat = self.entries[i].seat.clone().expect("vom Aufrufer geprüft");
        let (since, mut at, mut depth) = seat.base;
        let mut swept = false;
        while let Some((branch, arm)) = seat.way.0.get(depth) {
            let seen = self.trail(at, since.saturating_sub(LOOK_BACK))?;
            let Some(tx) = seen.iter().map(|f| &f.tx).find(|tx| tx.inputs.first() == Some(&at)) else { break };
            if !tx.outputs.starts_with(&branch.outputs) {
                swept = true;
                break;
            }
            (at, depth) = (OutPoint { txid: tx.txid(), index: (*arm).into() }, depth + 1);
        }
        if swept {
            return Ok(Step::Swept);
        }
        let e = &mut self.entries[i];
        let mine = e.seat.as_mut().expect("eben da");
        if (mine.at, mine.depth) == (at, depth) {
            return Ok(Step::Nothing);
        }
        (mine.at, mine.depth) = (at, depth);
        if mine.is_down() {
            e.channel.as_mut().expect("Platz mit Kanal").moved(at);
        }
        Ok(Step::Down)
    }

    /// Räumt, was niemand mehr braucht, und löst halb leere alte Gruppen auf.
    pub(super) fn tidy_teams(&mut self) -> Fatal {
        if self.teams.is_empty() || std::mem::replace(&mut self.teams_at, self.height) == self.height {
            return Ok(());
        }
        let old = OLD * u64::from(self.params.channel_delay);
        let places: HashMap<Bytes32, usize> = self.entries.iter().enumerate().map(|(i, e)| (e.secret, i)).collect();
        for n in 0..self.teams.len() {
            let team = &self.teams[n];
            let who: Vec<_> = team.who.iter().map(|s| places.get(s).copied()).collect();
            let seats = who.iter().flatten().filter(|i| !self.entries[**i].closed).filter_map(|i| self.entries[*i].seat.as_ref().filter(|s| !s.is_down() && s.sure).map(|s| (s.path(), s.at, *i)));
            let mut spots: Vec<_> = seats.collect();
            spots.sort_by(|a, b| a.0.cmp(&b.0));
            spots.dedup_by(|a, b| a.0 == b.0);
            let mut todo = vec![];
            for (path, at, i) in spots {
                let Some((_, range, Spot::Branch(_))) = team.tree.spot(&path) else { continue };
                let code = |i: &Option<usize>| self.entries[(*i)?].channel.as_ref().filter(|c| c.is_cleared()).and_then(|c| c.secret(&c.code()?));
                let codes: Vec<_> = who[range.clone()].iter().map(code).collect();
                let known = codes.iter().flatten().count();
                if known == range.len() {
                    todo.push((path, at, i, codes.into_iter().flatten().collect::<Vec<_>>()));
                } else if 2 * known >= range.len() && self.height > team.born + old {
                    todo.push((path, at, i, vec![]));
                }
            }
            for (path, at, i, codes) in todo {
                if codes.is_empty() {
                    let _ = self.unfold(i);
                    continue;
                }
                let factor = 1 << (self.push(at) / 2).min(6);
                let team = &self.teams[n];
                let tx = team.tree.clear(self.params, &path, at, &team_key(&self.wallet, &team.nonce), &codes, team.payout, factor);
                if let Ok(tx) = tx && self.insist(&tx).is_ok() {
                    self.said.push(format!("Gruppe: {} Kanäle auf einmal geräumt", codes.len()));
                }
            }
        }
        // Sind alle Plätze erledigt, braucht niemand mehr den Baum.
        let alive: HashSet<_> = self.entries.iter().filter(|e| !e.closed && e.seat.is_some()).map(|e| e.secret).collect();
        self.teams.retain(|t| {
            let stays = t.who.iter().any(|w| alive.contains(w));
            if !stays {
                self.vault.remove(&t.record());
            }
            stays
        });
        Ok(())
    }

    // -- Umziehen --------------------------------------------------------

    /// Kann das Guthaben dieses Platzes in einen anderen Kanal beim selben Vermittler?
    pub(super) fn can_move(&self, i: usize) -> bool {
        let e = &self.entries[i];
        let Some(own) = e.channel.as_ref().filter(|_| e.is_guest()).map(Channel::balance) else { return false };
        own < DUST || self.others(i).iter().any(|j| self.entries[*j].channel.as_ref().is_some_and(|c| c.state().balance[1 - c.me()] >= own))
    }

    /// Andere benutzbare Kanäle zwischen denselben beiden, der neueste zuerst.
    fn others(&self, i: usize) -> Vec<usize> {
        let Some(root) = self.root_of(i) else { return vec![] };
        // Beim Tausch gibt es kurz zwei eigene Kanäle zum selben Vermittler. Er kennt uns an der
        // Leitung nicht wieder, also bleibt der Umzug in der Familie, bis der neue Teil steht.
        let kin = Self::kin(&self.entries[root].secret);
        let mut found: Vec<_> = kin.iter().filter_map(|s| self.entries.find(s)).filter(|j| *j != i && self.entries[*j].is_ready()).collect();
        found.retain(|j| !self.entries[*j].wishes.iter().any(Wish::closes));
        found.sort_by_key(|j| std::cmp::Reverse(kin.iter().position(|k| *k == self.entries[*j].secret)));
        found
    }

    /// Als Kunde: Wir brauchen diesen Kanal nicht mehr. Am liebsten ziehen wir um, das kostet
    /// nichts. Sonst schließen beide gemeinsam.
    pub(super) fn retire(&mut self, i: usize) -> Fatal {
        if !self.entries[i].is_moving() && (self.entries[i].moves.0 >= TRIES || !self.can_move(i)) {
            self.entries[i].wish_to_close();
            return Ok(());
        }
        self.move_out(i)
    }

    /// Als Kunde: Bringt das Guthaben dieses Platzes in einen anderen Kanal, sobald es geht.
    pub(super) fn move_out(&mut self, i: usize) -> Fatal {
        let e = &self.entries[i];
        let (count, until) = e.moves;
        if e.is_moving() || until.is_some_and(|t| t > Instant::now()) {
            return Ok(());
        }
        if !e.is_ready() || !e.is_quiet() || !e.wishes.is_empty() {
            return Ok(());
        }
        let (Some(channel), Some(root)) = (&e.channel, self.root_of(i)) else { return Ok(()) };
        let (Some(hash), amount) = (channel.code(), channel.balance()) else { return Ok(()) };
        let to = Hint { host: e.host.unwrap_or_default(), alias: Hint::alias(&self.entries[root].secret, &hash) };
        let delay = self.params.channel_delay;
        let order = Order { hash, to, amount, expiry: self.clock_now() + last_call(delay) };
        let e = &mut self.entries[i];
        e.moves = (count + 1, Some(Instant::now() + REST * (count + 1).min(LONGEST)));
        if amount < DUST {
            // Für das bisschen lohnt kein Umzug, der Platz ist dem Vermittler mehr wert.
            let code = e.opening(&self.wallet).code();
            return self.let_go(i, Some(code));
        }
        let lock = Change::Lock { amount, hash, expiry: order.expiry + hop(delay) };
        e.wishes.push_back(Wish::Change(lock, Some(Task { order, own: false, passed: false })));
        Ok(())
    }

    /// Als Vermittler: Zieht hier nur das Guthaben eines Kunden in einen anderen seiner Kanäle um?
    pub(super) fn is_move(&self, from: usize, to: usize, hash: &Hash) -> bool {
        let is_code = self.entries[from].channel.as_ref().is_some_and(|c| c.me() == 0 && c.code() == Some(*hash));
        is_code && self.root_of(from).is_some_and(|r| self.root_of(to).is_none_or(|t| t == r) && Self::kin(&self.entries[r].secret).contains(&self.entries[to].secret))
    }

    /// Dieser Platz ist nicht mehr unserer. `tell`: Code gleich verraten.
    fn let_go(&mut self, i: usize, tell: Option<Bytes32>) -> Fatal {
        (self.entries[i].closed, self.entries[i].ended) = (true, self.clock);
        self.save(i)?;
        if let Some(code) = tell {
            self.entries[i].send(Packet::Code(code));
        }
        self.unwatch(i);
        // Der Vermittler soll den Code noch bekommen, die Leitung schließt er dann selbst.
        self.entries[i].wishes.clear();
        self.said.push(format!("Kanal {}: umgezogen", self.entries[i].name()));
        Ok(())
    }

    /// Als Kunde: Im Kanal `i` wartet Geld, das mit dem Code eines unserer Plätze zu haben ist.
    /// Liefert, ob es darum geht.
    pub(super) fn moves_in(&mut self, i: usize, hash: &Hash, amount: u64, in_time: bool) -> Result<bool, String> {
        let is_it = |j: &usize| self.entries[*j].channel.as_ref().is_some_and(|c| c.code() == Some(*hash));
        let Some(j) = self.round.guests.iter().copied().find(is_it) else { return Ok(false) };
        let seat = &self.entries[j];
        if in_time && i != j && seat.may_tell(amount) {
            let code = seat.opening(&self.wallet).code();
            // Erst merken wir uns hier, dass uns das Geld zusteht. Bräche danach alles ab, holte es
            // `must_close` aus der Kette.
            self.learn(i, code)?;
            if !self.entries[j].closed {
                self.let_go(j, None)?;
            }
            self.entries[i].wishes.push_front(Wish::Change(Change::Redeem(code), None));
        } else if in_time && i != j && seat.is_packing() {
            // Gleich noch einmal. Wer hier ablehnt, verliert bei jedem Versuch dasselbe Rennen.
        } else if !seat.closed {
            self.entries[i].wishes.push_front(Wish::Change(Change::Reject(*hash), None));
        }
        Ok(true)
    }

    /// Als Vermittler: Ein Kunde hat einen Räumungscode verraten. Der Platz gehört damit uns, und
    /// das liegt auf der Platte, bevor irgendetwas anderes geschieht.
    pub(super) fn cleared(&mut self, code: &Bytes32) -> Fatal {
        let hash = sha256(code);
        let Some(i) = self.round.seat(&self.entries, &hash) else { return Ok(()) };
        let e = &mut self.entries[i];
        e.channel.as_mut().expect("eben geprüft").remember(*code);
        // Hier ist nichts mehr weiterzureichen, und der Platz dafür wird frei.
        e.tasks.clear();
        e.wishes.clear();
        self.save(i)
    }

    /// Der Vermittler kennt unseren Code schon: Diese Wallet kam aus einer alten Sicherung.
    pub(super) fn told_code(&mut self, i: usize, code: &Bytes32) -> Fatal {
        if self.hosting {
            // Er kann auch über eine andere Leitung kommen. Wer ihn kennt, dem gehörte der Platz.
            return self.cleared(code);
        }
        if self.entries[i].is_guest() && !self.entries[i].closed && self.entries[i].opening(&self.wallet).code() == *code {
            self.let_go(i, None)?;
        }
        Ok(())
    }

    /// Als Kunde: Die Codes verlassener Plätze noch einmal, falls einer unterwegs verloren ging.
    pub(super) fn told_before(&self, i: usize) -> Vec<Packet> {
        // Als Vermittler: Der Platz gehört längst uns, die Wallet kam wohl aus einer alten Sicherung.
        if let Some(c) = self.entries[i].channel.as_ref().filter(|c| c.is_cleared()) {
            return c.code().and_then(|h| c.secret(&h)).map(Packet::Code).into_iter().collect();
        }
        if !self.entries[i].met || self.entries[i].peer.is_none() {
            return vec![];
        }
        let kin = Self::kin(&self.entries[i].secret);
        let gone = |e: &&Entry| e.is_guest() && e.closed && !e.spent && kin.contains(&e.secret);
        self.entries.iter().filter(gone).map(|e| Packet::Code(e.opening(&self.wallet).code())).collect()
    }

    // -- Mehr Platz ------------------------------------------------------

    /// Als Kunde: Es kam so viel an, dass kaum noch etwas hineinpasst. Bittet um einen größeren
    /// Platz. Der alte zieht dorthin um, sobald er da ist.
    pub(super) fn ask_room(&mut self, i: usize) -> Fatal {
        let (secret, peer) = (self.entries[i].next, self.entries[i].peer.clone());
        let last = self.root_of(i).map(|r| Self::kin(&self.entries[r].secret)).and_then(|k| k.last().copied());
        if self.entries.iter().any(|e| e.secret == secret) || last == Some(self.entries[i].secret) {
            return Ok(());
        }
        let payout = match self.fresh_address() {
            Ok(address) => address,
            Err(_) => return Ok(()),
        };
        self.entries.push(Entry { print: None, ..Entry::new(secret, random()?, payout, peer, self.height) });
        self.save(self.entries.len() - 1)?;
        self.entries[i].send(Packet::Room);
        Ok(())
    }

    /// Als Vermittler: Öffnet die Tür für einen größeren Platz. Einzahlen werden wir, wie viel
    /// entscheidet `pair_up`.
    pub(super) fn give_room(&mut self, i: usize) -> Fatal {
        let e = &self.entries[i];
        let is_seat = e.channel.as_ref().is_some_and(|c| c.me() == 0 && c.code().is_some());
        let secret = e.next;
        let known = self.entries.iter().any(|e| e.secret == secret);
        let last = self.root_of(i).map(|r| Self::kin(&self.entries[r].secret)).and_then(|k| k.last().copied());
        if !self.hosting || !is_seat || !e.is_open() || known || last.is_none_or(|l| l == e.secret) {
            return Ok(());
        }
        let Ok(payout) = self.own_address("address") else { return Ok(()) };
        self.entries.push(Entry::new(secret, random()?, payout, None, self.height));
        self.doors.open(secret);
        self.save(self.entries.len() - 1)
    }

    /// Der Platz, den dieser ersetzen soll, falls es nicht der erste ist.
    pub(super) fn before(&self, i: usize) -> Option<&Entry> {
        let secret = self.entries[i].secret;
        self.entries.iter().find(|e| !e.met && e.next == secret)
    }

    /// Als Vermittler: Wirft weg, was bei einem Kunden längst ausgezahlt ist. Jeder Tausch hinterlässt
    /// sonst zwei Einträge, die wir für immer mit durchsehen. Wo wir selbst Kunde sind, bleibt alles: Dort
    /// fehlt der Gegenseite vielleicht noch ein Code.
    pub(super) fn forget_closed(&mut self) {
        let height = self.height;
        if !self.hosting || std::mem::replace(&mut self.cleaned_at, height) == height {
            return;
        }
        // Jeder Geheimcode, auf den anderswo noch Geld wartet, steht dann längst auch dort.
        let late = 2 * u64::from(self.params.channel_delay) + LOOK_BACK;
        let (roots, seated): (_, HashSet<_>) = (self.roots(), self.teams.iter().flat_map(|t| &t.who).collect());
        let family = |i: usize| roots[i].unwrap_or(i);
        // Läuft vom selben Kunden noch etwas, braucht `close_orphans` auch die anderen.
        let needed = |i: &usize| {
            let e = &self.entries[*i];
            !e.closed || e.is_guest() || self.clock <= e.ended + late || seated.contains(&e.secret)
        };
        let used: HashSet<usize> = (0..self.entries.len()).filter(needed).map(family).collect();
        let strange = |i: usize| self.entries[i].met && self.entries[i].peer.is_none();
        let gone: Vec<_> = (0..self.entries.len()).filter(|i| strange(family(*i)) && !used.contains(&family(*i))).collect();
        for i in gone.into_iter().rev() {
            let e = self.entries.remove(i);
            self.vault.remove(&e.record());
        }
    }

    /// Verfügbar auf der Kette.
    pub(super) fn free_money(&mut self) -> Option<u64> {
        let funds = self.signer().coins("funds").ok()?;
        Some(funds.coins.iter().filter(|(_, u)| is_mature(&funds, u)).map(|(_, u)| u.output.amount).sum())
    }

    /// Größere Plätze, die niemand bekam oder deren Vorgänger es nicht mehr gibt, räumen wir weg.
    pub(super) fn forget_room(&mut self) {
        let height = self.height;
        let stale = |run: &Self, i: usize| {
            let e = &run.entries[i];
            // Das Billige zuerst: Den Vorgänger zu suchen kostet bei jedem Eintrag einen Blick auf alle.
            !e.met && e.channel.is_none() && run.before(i).is_some_and(|b| !b.is_open() && !b.is_moving() || height > e.alive + host::ROOM_FOR)
        };
        for i in (0..self.entries.len()).rev() {
            if stale(self, i) {
                let e = self.entries.remove(i);
                self.doors.close(&e.secret);
                self.vault.remove(&e.record());
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::channel::{Message, Opening};
    use crate::params::{COIN, Params};

    const PASSWORD: &str = "nur zum Testen";

    /// Eine Gruppe mit einem Mitglied, fertig auf der Platte. Liefert auch die Einzahlung.
    pub fn alone(vault: &mut Vault, wallet: &Wallet, who: Bytes32, channel: &mut Channel, at: OutPoint, height: u64) -> (Seat, TxOutput) {
        let (nonce, payout) = (who, wallet.address_at(0));
        let member = Member { output: channel.deposit(), code: channel.code().unwrap() };
        let tree = Tree::new(team_key(wallet, &nonce).id(), &[member]).unwrap();
        let seat = Seat::new(at, tree.output(), tree.way(0).0, height);
        channel.moved(seat.leaf());
        Team { root: at, nonce, payout, born: height, who: vec![who], tree }.save(vault, wallet).unwrap();
        (seat.clone(), seat.coin)
    }

    /// Beide Seiten eines offenen Kanals.
    fn both(params: &Params, deal: Deal, [ours, theirs]: [Opening; 2], amount: u64) -> (Channel, Channel) {
        let cards = [ours.card(), theirs.card()];
        let nowhere = OutPoint { txid: Hash([0; 32]), index: 0 };
        let (mut a, for_b) = Channel::new(params, deal, ours, 0, cards, amount, nowhere).unwrap();
        let (mut b, for_a) = Channel::new(params, deal, theirs, 1, cards, amount, nowhere).unwrap();
        a.start(for_a).unwrap();
        b.start(for_b).unwrap();
        (a, b)
    }

    pub fn pair(params: &Params, deal: Deal, payout: Address) -> (Channel, Channel) {
        both(params, deal, [1, 2].map(|n| Opening::new(&[n; 32], payout)), 100 * COIN)
    }

    /// Beide Seiten eines Platzes. Dem Kunden gehört darin `paid`.
    pub fn seat_channel(params: &Params, ours: Opening, theirs: Opening, amount: u64, paid: u64) -> (Channel, Channel) {
        let deal = Deal { code: Some(sha256(&theirs.code())), ..params.channel_delay.into() };
        let (mut host, mut customer) = both(params, deal, [ours, theirs], amount);
        change(&mut host, &mut customer, Change::Pay(paid));
        (host, customer)
    }

    /// `from` ändert etwas, `to` stimmt zu.
    pub fn change(from: &mut Channel, to: &mut Channel, change: Change) {
        if !from.is_my_turn() {
            let turn = to.handle(Message::AskTurn).unwrap().or_else(|| to.pass_turn()).unwrap();
            assert!(from.handle(turn).unwrap().is_none());
        }
        let accept = to.handle(from.propose(change).unwrap()).unwrap().unwrap();
        assert!(from.handle(accept).unwrap().is_none());
    }

    /// Der Code ist alles wert, was im Platz liegt. Ein betrügerischer Vermittler bekommt ihn nie
    /// für weniger.
    #[test]
    fn a_customer_never_gives_the_code_away() {
        let params = Params::regtest();
        let payout = KeyPair::ml_dsa(&[9; 32]).id();
        let payout = crate::conditions::address_of(&[Condition::keys(1, vec![payout])]).unwrap();
        let opening = |n: u8| Opening::new(&[n; 32], payout);
        let code = sha256(&opening(2).code());
        let make = |paid: u64, locks: &[(bool, Change)]| {
            let (mut host, mut customer) = seat_channel(&params, opening(1), opening(2), 5 * COIN, paid);
            for (by_host, c) in locks {
                if *by_host { change(&mut host, &mut customer, *c) } else { change(&mut customer, &mut host, *c) }
            }
            Entry { funded: true, channel: Some(customer), ..Entry::new([3; 32], [4; 32], payout, None, 1) }
        };
        let lock = |amount, hash| Change::Lock { amount, hash, expiry: 500 };
        let packed = make(2 * COIN, &[(false, lock(2 * COIN, code))]);
        assert!(packed.is_moving() && !packed.is_open());
        assert!(packed.may_tell(2 * COIN) && packed.may_tell(3 * COIN));
        assert!(!packed.may_tell(2 * COIN - 1), "zu wenig");
        // Nicht gepackt, nur zum Teil, mit etwas anderem darin, oder die Sperre ist nicht unsere.
        for (paid, locks) in [
            (2 * COIN, vec![]),
            (2 * COIN, vec![(false, lock(COIN, code))]),
            (2 * COIN, vec![(false, lock(2 * COIN, code)), (true, Change::Pay(COIN))]),
            (2 * COIN, vec![(false, lock(2 * COIN, code)), (true, lock(COIN, Hash([5; 32])))]),
            (2 * COIN, vec![(false, lock(2 * COIN, Hash([5; 32])))]),
            (2 * COIN, vec![(true, lock(COIN, code))]),
        ] {
            assert!(!make(paid, &locks).may_tell(100 * COIN), "{locks:?}");
        }
        // Das Ja des Vermittlers steht noch aus: nichts verraten, aber auch nicht ablehnen.
        let (mut host, mut customer) = seat_channel(&params, opening(1), opening(2), 5 * COIN, 2 * COIN);
        change(&mut customer, &mut host, Change::Pay(COIN));
        let accept = host.handle(customer.propose(lock(COIN, code)).unwrap()).unwrap().unwrap();
        let mut early = Entry { funded: true, channel: Some(customer), ..Entry::new([3; 32], [4; 32], payout, None, 1) };
        assert!(early.is_packing() && !early.may_tell(100 * COIN));
        early.channel.as_mut().unwrap().handle(accept).unwrap();
        assert!(!early.is_packing() && early.may_tell(COIN));
        // Liegt der Platz schon ausgeklappt in der Kette, entscheidet sie.
        assert!(!Entry { spent: true, ..make(2 * COIN, &[(false, lock(2 * COIN, code))]) }.may_tell(100 * COIN));
        assert!(Entry { closed: true, ..make(2 * COIN, &[]) }.may_tell(1), "schon verraten");
    }

    #[test]
    fn seats_and_teams_survive_the_disk() {
        let (params, dir) = (Params::regtest(), std::env::temp_dir().join(format!("marbles-team-{}", std::process::id())));
        std::fs::create_dir_all(&dir).unwrap();
        crate::wallet::WalletFile::create(&dir.join("wallet.txt"), PASSWORD).unwrap();
        let wallet = crate::wallet::WalletFile::open(&dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap();
        let opening = |n: u8| Opening::new(&[n; 32], wallet.address_at(0));
        let (mut host, _) = seat_channel(&params, opening(1), opening(2), 5 * COIN, COIN);
        let at = OutPoint { txid: Hash([7; 32]), index: 1 };
        let mut vault = Vault::open(&dir).unwrap();
        let (seat, _) = alone(&mut vault, &wallet, [3; 32], &mut host, at, 5);
        let mut raw = vec![];
        seat.put(&mut raw);
        assert_eq!(Seat::read(&mut Reader::new(&raw)), Ok(seat.clone()));
        let entry = || Entry { channel: Some(seat_channel(&params, opening(1), opening(2), 5 * COIN, COIN).0), seat: Some(seat.clone()), ..Entry::new([3; 32], [4; 32], wallet.address_at(0), None, 1) };
        vault.commit().unwrap();
        let mut entries = [entry()];
        let teams = load(&vault, &wallet, &mut entries).unwrap();
        assert!(teams.len() == 1 && teams[0].root == at && teams[0].who == [[3; 32]] && entries[0].channel.is_some());
        // Ein gekipptes Bit darf nie wie eine fehlende Gruppe aussehen: Dann verlören wir Geld.
        let name = teams[0].record();
        let good = vault.get(&name).unwrap().unwrap();
        for n in (0..good.len()).step_by(37) {
            let mut bad = good.clone();
            bad[n] ^= 1;
            vault.put(&name, bad);
            vault.commit().unwrap();
            assert!(load(&vault, &wallet, &mut [entry()]).is_err(), "Byte {n}");
        }
        // Brach das Programm vor der Einzahlung ab, ist noch nichts geschehen.
        vault.remove(&name);
        vault.commit().unwrap();
        let mut entries = [entry()];
        assert!(load(&vault, &wallet, &mut entries).unwrap().is_empty() && entries[0].channel.is_none() && entries[0].seat.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
