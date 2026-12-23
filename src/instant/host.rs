//! Vermittler für jeden: Wer mit `--host` läuft, nimmt auch Fremde an.
//!
//! Der Fremde kennt nur Adresse und Fingerabdruck. Er eröffnet einen Kanal mit eigenem
//! Geld, damit kann er bezahlen. Liegt seine Einzahlung fest in der Kette, eröffnet der
//! Vermittler einen zweiten Kanal zurück, damit er auch empfangen kann. Beide stehen
//! danach für ein einziges Guthaben.
//!
//! Fremde kosten den Vermittler nichts, was sie nicht auch selbst einsetzen: Er bindet nie
//! mehr als sie, höchstens `MATCH` je Kanal und nie mehr als ein Zwanzigstel seines freien
//! Geldes. So bleibt auch nach vielen Kunden noch etwas für den nächsten.

use super::link::{self, HostKey, Pass};
use super::{Bytes32, Entry, Fatal, LOOK_BACK, Packet, RETRY, Run, random};
use crate::channel::Channel;
use crate::contacts::replace;
use crate::crypto::tagged_hash;
use crate::dial::{Links, Target};
use crate::mempool::CALM;
use crate::params::{COIN, FREE_REORG, Params};
use crate::wallet::is_mature;
use std::collections::HashSet;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// So viel zahlt der Vermittler höchstens in einen Kanal zurück ein.
pub const MATCH: u64 = super::pocket::FILL;
const MATCH_SHARE: u64 = 20;
/// Darunter lohnt sich kein zweiter Kanal.
const MIN_MATCH: u64 = COIN / 100;
/// Angemeldete Fremde ohne Kanal. Sind es mehr, muss der gehen, der am längsten zögert.
const MAX_STRANGERS: usize = 50;
/// Wer in dieser Zeit keinen Kanal anlegt, muss gehen. Auch über Tor dauert es nur Sekunden.
const HESITATION: Duration = Duration::from_secs(120);
/// So lange hat jeder Zeit, auch wenn es voll ist.
const GRACE: Duration = Duration::from_secs(10);
/// So viele Fremde ohne bestätigte Einzahlung dürfen von einem Anschluss kommen. Im Mobilfunk
/// teilen sich viele Leute einen.
const MAX_FROM_ONE: usize = 16;
/// So lange halten wir Münzen für einen Kunden frei, der noch nicht unterschrieben hat.
pub(super) const HOLD: Duration = Duration::from_secs(30);
/// Zugesagte, aber noch nicht bestätigte Einzahlungen.
const MAX_UNPAID: usize = 500;

/// So viele einzelne Guthaben hält ein Vermittler bereit. Jeder alte Stand, den jemand
/// einreicht, bindet eines bis zum nächsten Block. Mit einem einzigen könnte er sich gegen
/// viele Betrüger zugleich nicht rechtzeitig wehren.
const SPARE_COINS: usize = 32;
/// Zustand, begonnene und benutzbare Kanäle, eigenes Geld darin. Liest `tools/server/marbles-host`.
pub const REPORT: &str = "host.txt";
/// Kleinere teilen wir nicht weiter.
const MIN_SPLIT: u64 = COIN / 10;

/// Öffentliche Adresse eines Vermittlers. Anders als eine Einladung kein Geheimnis.
fn write(params: &Params, at: &str, print: &Bytes32) -> String {
    let check = tagged_hash("marbles/host", &[&params.network_id.to_le_bytes(), at.as_bytes(), print]);
    format!("{at}+{}{}", hex::encode(print), hex::encode(&check.0[..4]))
}

pub fn read(params: &Params, text: &str) -> Option<(Target, Bytes32)> {
    let (at, code) = text.split_once('+')?;
    let print = hex::decode(code.get(..64)?).ok()?.try_into().ok()?;
    (write(params, at, &print) == text).then_some(())?;
    Some((Target::parse(at, 0).ok()?, print))
}

pub fn is_code(text: &str) -> bool {
    text.contains('+')
}

/// Welche Vermittler darf diese Wallet anrufen? Die eigenen und die mitgelieferten. Wer nur
/// mit bestimmten Nodes reden will, bekommt keine mitgelieferten: Sie sähen seine Adresse. Über
/// unser eigenes Tor sehen sie die nicht.
pub fn known(own: Vec<String>, links: &Links, params: &Params) -> Vec<String> {
    let hidden = links.is_covered();
    let onion = |code: &String| read(params, code).is_some_and(|(at, _)| at.is_onion());
    let mut built_in: Vec<_> = params.hosts.iter().map(|h| h.to_string()).filter(|h| if onion(h) { hidden && (links.proxy.is_none() || !links.only_peers) } else { !links.only_peers }).collect();
    // Über Tor lieber ohne Ausgang ins offene Netz.
    if hidden && built_in.iter().any(onion) {
        built_in.retain(onion);
    }
    built_in.retain(|h| !own.contains(h));
    own.into_iter().chain(built_in).collect()
}

/// Mitgelieferte Vermittler haben eine offene und eine Onion-Adresse. Gemerkt ist die, über die
/// der Kanal entstand, aber der Nutzer kann inzwischen umgeschaltet haben.
pub fn reachable(peer: &Target, print: &Bytes32, links: &Links, params: &Params) -> Target {
    let same = params.hosts.iter().filter_map(|h| read(params, h)).filter(|(_, p)| p == print).map(|(at, _)| at);
    let same: Vec<_> = same.collect();
    if !same.contains(peer) {
        return peer.clone();
    }
    let covered = links.is_covered();
    same.into_iter().find(|at| at.is_onion() == covered).unwrap_or(peer.clone())
}

/// Geheimnis des zweiten Kanals. Beide Seiten rechnen es selbst aus.
pub fn counter(secret: &Bytes32) -> Bytes32 {
    tagged_hash("marbles/counter", &[secret]).0
}

/// So viel legt der Vermittler bei, wenn ein Kunde `theirs` einzahlt und er `free` übrig hat.
fn matching(theirs: u64, free: u64) -> Option<u64> {
    Some(theirs.min(MATCH).min(free / MATCH_SHARE)).filter(|amount| *amount >= MIN_MATCH)
}

/// Größe eines Platzes, der einen vollen ersetzt: das Doppelte dessen, was der Kunde dort schon
/// hat. Er bindet damit nie mehr von uns als eigenes Geld. Ein kleinerer brächte ihm nichts.
fn growing(held: u64, free: u64) -> Option<u64> {
    Some(held.saturating_mul(2).min(free / MATCH_SHARE)).filter(|amount| *amount >= MIN_MATCH && *amount >= held.saturating_add(held / 4))
}

/// So viele Blöcke wartet ein Kunde auf einen größeren Platz.
pub const ROOM_FOR: u64 = 30;

/// Ein Vermittler, den wir gerade suchen.
pub struct Seeking {
    peer: Target,
    pub print: Bytes32,
    /// So viel soll in einen neuen Kanal. `None`: nur nach alten Kanälen fragen.
    pub amount: Option<u64>,
    /// Vorher nicht noch einmal anrufen.
    retry: Instant,
    /// Fehlt uns seine Antwort noch, um die Suche nach alten Kanälen zu beenden?
    pub search: bool,
    /// Vergebliche Anrufe.
    pub misses: u32,
    /// Er hat unser altes Päckchen, kann es aber nicht lesen. Einen neuen Kanal eröffnen wir so
    /// lange woanders.
    pub unread: bool,
}

impl Seeking {
    pub fn new(peer: Target, print: Bytes32, amount: Option<u64>, search: bool) -> Self {
        Seeking { peer, print, amount, search, retry: Instant::now(), misses: 0, unread: false }
    }

    pub fn now(&mut self) {
        self.retry = Instant::now();
    }

    /// Einen vergeblichen Anruf später noch einmal.
    pub fn wait(&mut self) {
        self.misses += 1;
        // Nicht zu oft: Vielleicht gibt es ihn gar nicht mehr.
        self.retry = Instant::now() + RETRY * self.misses.min(20);
    }
}

impl Run<'_> {
    /// `name`: So erreicht man uns von außen, falls es nicht die eigene Adresse ist.
    pub(super) fn host_code(&self, name: Option<&str>) -> Result<String, String> {
        const NEEDS: &str = "Vermittler brauchen --host und --listen IP:PORT";
        let addr = self.listener.as_ref().filter(|_| self.hosting).ok_or(NEEDS)?.addr;
        let at = match name {
            Some(name) => Target::parse(name, addr.port())?.to_string(),
            None if addr.ip().is_unspecified() => return Err(NEEDS.into()),
            None => addr.to_string(),
        };
        Ok(write(self.params, &at, &HostKey::new(&self.wallet).print()))
    }

    /// Eröffnet bei diesem Vermittler einen Kanal, sobald er antwortet.
    pub(super) fn look_for(&mut self, code: &str, amount: u64) -> Result<(), String> {
        let (peer, print) = read(self.params, code).ok_or("Diese Adresse ist nicht vollständig oder für ein anderes Netz")?;
        if self.seeking.iter().any(|s| s.amount.is_some()) {
            return Err("Ein Kanal wird schon eröffnet".into());
        }
        // Fragen wir ihn schon nach alten Kanälen? Dann beides mit einem Anruf.
        let search = self.seeking.iter().any(|s| s.print == print && s.search);
        self.seeking.retain(|s| s.print != print);
        self.seeking.push(Seeking::new(peer, print, Some(amount), search));
        Ok(())
    }

    /// Hat er ein Päckchen von uns, das noch niemand lesen konnte?
    pub(super) fn is_unread(&self, code: &str) -> bool {
        read(self.params, code).is_some_and(|(_, print)| self.seeking.iter().any(|s| s.unread && s.print == print))
    }

    pub(super) fn seek(&mut self) {
        if self.is_stale() {
            return;
        }
        for s in self.seeking.iter_mut().filter(|s| s.retry <= Instant::now()) {
            // Bis `Unreached` kommt, nicht noch einmal.
            s.retry = Instant::now() + Duration::from_secs(600);
            let peer = reachable(&s.peer, &s.print, &self.links, self.params);
            link::dial(self.links.clone(), peer, Pass::Newcomer(s.print), self.events.clone());
        }
    }

    pub(super) fn not_found(&mut self, door: &Bytes32) {
        let mut missed = vec![];
        for s in self.seeking.iter_mut().filter(|s| Pass::Newcomer(s.print).door() == *door) {
            s.wait();
            missed.push(s.print);
        }
        missed.into_iter().for_each(|print| self.missed(print));
    }

    /// Ein Schlüsseltausch hat geklappt.
    pub(super) fn met(&mut self, secret: Bytes32, called: Option<Bytes32>, from: Option<IpAddr>) -> Fatal {
        let entry = if called.is_some() {
            let Some((peer, amount)) = self.seeking.iter().find(|s| Some(s.print) == called).map(|s| (s.peer.clone(), s.amount)) else { return Ok(()) };
            let payout = match self.fresh_address() {
                Ok(address) => address,
                Err(why) => {
                    self.said.push(format!("Fehler: {why}"));
                    return Ok(());
                }
            };
            Entry { plan: amount, print: called, ..Entry::new(secret, random()?, payout, Some(peer), self.height) }
        } else {
            // Ohne Blick auf die Kette wüssten wir nicht, seit wann wir auf das Geld warten. Und wer
            // aufhört, fängt mit niemandem mehr an.
            if self.height == 0 || self.pocket.leaving.is_some() || !self.has_room_for(from) {
                return Ok(());
            }
            // Eine neue Adresse für jeden Anruf wäre bald ein leerer Vorrat.
            let Ok(payout) = self.own_address("address") else { return Ok(()) };
            self.doors.open(secret);
            Entry::new(secret, random()?, payout, None, self.height)
        };
        // Gleich kommt `Linked`, so lange bleibt der Eintrag auch ohne Leitung.
        self.entries.push(Entry { met: true, from, retry: Instant::now() + RETRY, ..entry });
        Ok(())
    }

    /// Niemand soll die Tür für alle anderen zuhalten können: weder mit stillen Verbindungen
    /// noch mit Einzahlungen, die nie kommen.
    fn has_room_for(&mut self, from: Option<IpAddr>) -> bool {
        if from.is_some_and(|ip| !ip.is_loopback()) && self.unpaid(from).count() >= MAX_FROM_ONE {
            return false;
        }
        let waiting = || self.entries.iter().enumerate().filter(|(_, e)| e.met && e.channel.is_none());
        if waiting().count() < MAX_STRANGERS {
            return true;
        }
        let Some((oldest, _)) = waiting().max_by_key(|(_, e)| e.made.elapsed()).filter(|(_, e)| e.made.elapsed() >= GRACE) else { return false };
        self.doors.close(&self.entries.remove(oldest).secret);
        true
    }

    /// Fremde von diesem Anschluss, deren Einzahlung noch nicht bestätigt ist.
    fn unpaid(&self, from: Option<IpAddr>) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| e.met && e.from == from && !e.funded && !e.closed && !e.spent)
    }

    /// Darf der Fremde an Leitung `i` eine Einzahlung zusagen?
    pub(super) fn may_promise(&self, i: usize) -> bool {
        let promised = |e: &&Entry| e.channel.is_some();
        let all = self.entries.iter().filter(|e| e.met && !e.funded && !e.closed).filter(promised).count();
        // Über Tor kommen alle scheinbar vom eigenen Rechner. Sie bekommen höchstens die Hälfte.
        let from = self.entries[i].from;
        all < MAX_UNPAID && (from.is_none_or(|ip| !ip.is_loopback()) || self.unpaid(from).filter(promised).count() < MAX_UNPAID / 2)
    }

    /// Räumt auf, was nie zustande kam. Wir haben dann auch noch nichts eingezahlt: Das
    /// geschieht erst mit der Unterschrift des anderen.
    pub(super) fn forget_strangers(&mut self) {
        let (doors, vault, seeking) = (&self.doors, &mut self.vault, &mut self.seeking);
        self.entries.retain(|e| {
            let started = e.channel.as_ref().is_some_and(Channel::is_started);
            let hesitates = e.met && e.print.is_none() && e.channel.is_none() && e.made.elapsed() > HESITATION;
            // Unsere Einzahlung liegt bereit, nur die Zusage fehlt noch. Nach einem Neustart fragen wir erst einmal weiter.
            let prepared = e.is_prepared() && e.made.elapsed() < HESITATION;
            let stays = !e.gone && !hesitates && (!e.met || started || prepared || e.is_lost() || e.link.is_some() || e.retry > Instant::now());
            if !stays {
                doors.close(&e.secret);
                vault.remove(&e.record());
                for s in seeking.iter_mut().filter(|s| Some(s.print) == e.print) {
                    s.retry = Instant::now() + RETRY;
                }
            }
            stays
        });
    }

    /// Teilt mit jedem Block das größte Guthaben, bis es genug einzelne sind.
    pub(super) fn keep_change(&mut self) {
        if !self.hosting || self.pocket.leaving.is_some() || std::mem::replace(&mut self.counted_at, self.height) == self.height {
            return;
        }
        let Ok(funds) = self.signer().coins("funds") else { return };
        let ready = || funds.coins.iter().filter(|(_, u)| is_mature(&funds, u)).map(|(_, u)| u.output.amount);
        let most = ready().max().unwrap_or(0);
        // Eilt nicht, also nur, solange Platz ist.
        if funds.coins.len() >= SPARE_COINS || most < MIN_SPLIT || funds.rate > CALM {
            return;
        }
        // Klappt es jetzt nicht, dann beim nächsten Block.
        let split = |run: &mut Self| {
            let to = run.own_address("address")?;
            let tx = run.own_payment(to, most / 2)?;
            run.submit(&tx)
        };
        let _ = split(self);
    }

    /// Eigenes Geld in allen Kanälen.
    pub(super) fn lent(&self) -> u64 {
        let started = self.entries.iter().filter(|e| !e.closed).filter_map(|e| e.channel.as_ref()).filter(|c| c.is_started());
        started.map(Channel::balance).sum()
    }

    /// Schreibt für den Betreiber auf, wie es steht. Er kann das laufende Programm nichts fragen.
    pub(super) fn report(&mut self) {
        if !self.hosting {
            return;
        }
        let started = |e: &&Entry| !e.closed && e.channel.as_ref().is_some_and(Channel::is_started);
        let open = self.entries.iter().filter(|e| e.is_ready()).count();
        let inside = self.lent();
        let state = match self.pocket.leaving {
            None => "open",
            Some(_) if self.is_settled() => "closed",
            Some(_) => "closing",
        };
        let text = format!("{state} {} {open} {inside}\n", self.entries.iter().filter(started).count());
        if text != self.reported {
            // Nur zur Auskunft, darf also auch einmal nicht klappen.
            let _ = replace(&self.dir.join(REPORT), text.as_bytes());
            self.reported = text;
        }
    }

    /// Kommt die Einzahlung nicht mehr? Der andere hatte sie nur versprochen, oder unsere
    /// eigene ging nie durch, weil dieselben Münzen schon anders ausgegeben sind.
    ///
    /// Vergessen kostet uns nichts: Im ersten Fall gehört uns in dem Kanal noch nichts, und
    /// kommt das Geld doch, holt es sich der andere allein zurück.
    pub(super) fn never_paid(&mut self, i: usize) -> Result<bool, String> {
        let e = &self.entries[i];
        let Some(c) = e.channel.as_ref().filter(|c| c.balance() == 0 || c.me() == 0) else { return Ok(false) };
        // Zurückgeholt, aber die Einzahlung liegt nicht vor: Vielleicht ging sie nie hinaus.
        if c.is_lost() || c.me() == 0 && e.deposit.is_none() {
            // Die Node kennt vielleicht noch nicht alle Blöcke. Zu früh aufgeben kostete Geld.
            return Ok(self.height > e.alive + super::safe::LOST_FOR);
        }
        if c.me() == 1 {
            return Ok((e.met || self.root_of(i).is_some()) && self.height > e.alive + LOOK_BACK);
        }
        let Some(inputs) = e.deposit.as_ref().filter(|_| self.height > e.alive + FREE_REORG).map(|d| d.inputs.clone()) else {
            return Ok(false);
        };
        Ok(self.signer().utxos(&inputs)?.coins.len() < inputs.len())
    }

    /// Legt zu jedem Kanal mit einem Vermittler den zweiten an. Einzahlen muss der Vermittler.
    pub(super) fn pair_up(&mut self) -> Fatal {
        let known: HashSet<Bytes32> = self.entries.iter().map(|e| e.secret).collect();
        for i in 0..self.entries.len() {
            let (e, secret) = (&self.entries[i], self.entries[i].next);
            if !e.met || !e.is_open() || known.contains(&secret) {
                continue;
            }
            let Ok(payout) = self.fresh_address() else { continue };
            let e = &self.entries[i];
            self.entries.push(Entry::new(secret, random()?, payout, e.peer.clone(), self.height));
            if self.entries[i].peer.is_none() {
                self.doors.open(secret);
            }
            self.save(self.entries.len() - 1)?;
        }
        // Nur einmal fragen: Ist gerade nichts frei, warten hier vielleicht Tausende.
        let mut money = None;
        for i in 0..self.entries.len() {
            let e = &self.entries[i];
            if !self.hosting || e.peer.is_some() || e.link.is_none() || e.channel.is_some() || e.plan.is_some() || e.looked == self.height {
                continue;
            }
            let Some(parent) = self.root_of(i).map(|p| &self.entries[p]).filter(|p| p.is_open()) else { continue };
            let theirs = parent.channel.as_ref().map_or(0, Channel::total);
            // Alle Kunden, die gerade warten, bekommen zusammen eine Einzahlung. Ein anderer Vermittler bekommt
            // einen eigenen Kanal, durch den viele Zahlungen zugleich passen.
            let Some(hosts) = e.hosts else { continue };
            if !hosts {
                if e.offer.is_some() {
                    continue;
                }
                let held = self.before(i).map(|b| b.channel.as_ref().map_or(0, |c| c.state().balance[1 - c.me()]));
                self.entries[i].looked = self.height;
                if money.is_none() {
                    money = Some(self.free_money());
                }
                let Some(free) = money.flatten() else { continue };
                self.offer_seat(i, |free| held.map_or_else(|| matching(theirs, free), |held| growing(held, free)), free);
                continue;
            }
            // Einer nach dem anderen, sonst planen wir dieselben Münzen zweimal ein.
            let busy = |e: &Entry| !e.channel.as_ref().is_some_and(Channel::is_started) && e.offered.is_some_and(|t| t.elapsed() < HOLD);
            if self.entries.iter().any(busy) {
                break;
            }
            self.entries[i].looked = self.height;
            let Some(free) = self.free_money() else { continue };
            if let Some(amount) = matching(theirs, free) {
                (self.entries[i].plan, self.entries[i].offered) = (Some(amount), Some(Instant::now()));
                self.entries[i].send(Packet::AskCard);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ein vertippter Code fiele sonst erst auf, wenn niemand den Vermittler findet.
    #[test]
    fn built_in_hosts_are_readable() {
        for net in [Params::mainnet([7; 32]), Params::testnet()] {
            assert!(net.hosts.len() >= 2 && net.hosts.iter().all(|h| read(&net, h).is_some()), "{}", net.name);
        }
    }

    #[test]
    fn built_in_hosts_respect_the_wish_for_privacy() {
        let params = Params::testnet();
        assert!(params.hosts.iter().all(|h| read(&params, h).is_some()));
        let codes = ["a.org:1".to_string(), format!("{}.onion:1", "a".repeat(56))].map(|at| write(&params, &at, &[7; 32]));
        let list: &'static [&'static str] = Box::leak(codes.clone().map(|c| &*c.leak()).into());
        let params = Params { hosts: list, ..params };
        let [open, onion] = codes;
        let mut links = Links::default();
        assert_eq!(known(vec!["x+1".into()], &links, &params), ["x+1".to_string(), open.clone()]);
        assert_eq!(known(vec![open.clone()], &links, &params), std::slice::from_ref(&open));
        links.proxy = Some(crate::dial::TOR);
        assert_eq!(known(vec![], &links, &params), std::slice::from_ref(&onion));
        links.only_peers = true;
        assert_eq!(known(vec!["x+1".into()], &links, &params), ["x+1"]);
        // Unser eigenes Tor verbirgt die Adresse, dann darf es auch der mitgelieferte sein.
        let covered = |way: crate::dial::Way| Links { cover: Some(crate::dial::Cover::new(move || way.clone())), proxy: None, ..links.clone() };
        let (hidden, open_way) = (covered(crate::dial::Way::NotYet), covered(crate::dial::Way::Direct));
        assert_eq!(known(vec![], &hidden, &params), std::slice::from_ref(&onion));
        assert!(known(vec![], &open_way, &params).is_empty());
        // Derselbe Vermittler, je nach Schalter über die eine oder die andere Adresse.
        let ends = [&open, &onion].map(|code| read(&params, code).unwrap());
        for (at, print) in &ends {
            assert_eq!(reachable(at, print, &hidden, &params), ends[1].0);
            assert_eq!(reachable(at, print, &open_way, &params), ends[0].0);
        }
        let other = Target::parse("b.org:1", 1).unwrap();
        assert_eq!(reachable(&other, &ends[0].1, &hidden, &params), other);
    }

    #[test]
    fn a_host_has_something_left_for_the_next_customer() {
        // Nie mehr als der Kunde, nie mehr als die Grenze, nie zu wenig für einen Kanal.
        assert_eq!(matching(3 * COIN, 5_000 * COIN), Some(3 * COIN));
        assert_eq!(matching(500 * COIN, 5_000 * COIN), Some(MATCH));
        assert_eq!(matching(MATCH, 200 * COIN), Some(10 * COIN));
        assert_eq!(matching(100 * COIN, MIN_MATCH), None);
        // Dreißig Kunden, die alle das Höchste einzahlen, binden nicht alles.
        let mut free = 400 * COIN;
        for _ in 0..30 {
            free -= matching(MATCH, free).unwrap();
        }
        assert!(free > 80 * COIN, "{free}");
    }

    /// Ein Laden darf wachsen, aber nie auf Kosten aller anderen.
    #[test]
    fn a_larger_seat_costs_its_owner_as_much_as_us() {
        assert_eq!(growing(100 * COIN, 100_000 * COIN), Some(200 * COIN), "die Hälfte ist sein eigenes Geld");
        assert_eq!(growing(100 * COIN, 2_600 * COIN), Some(130 * COIN), "ein Zwanzigstel vom Freien");
        assert_eq!(growing(100 * COIN, 2_400 * COIN), None, "brächte ihm kaum etwas");
        assert_eq!(growing(COIN / 1_000, 100_000 * COIN), None);
        assert_eq!(growing(u64::MAX, u64::MAX), None, "kein Überlauf");
    }

    #[test]
    fn host_codes_notice_typos() {
        let params = Params::regtest();
        let code = write(&params, "10.0.0.7:4000", &[7; 32]);
        assert_eq!(read(&params, &code), Some((Target::parse("10.0.0.7:4000", 0).unwrap(), [7; 32])));
        assert_eq!(read(&Params::testnet(), &code), None);
        for (from, to) in [("10", "11"), ("0707", "0708"), ("+", "#"), (":4000", ":4001")] {
            assert_eq!(read(&params, &code.replacen(from, to, 1)), None, "{from}");
        }
        assert!((0..code.len()).all(|n| read(&params, &code[..n]).is_none()));
        assert_eq!(read(&params, "x+ä"), None);
    }
}
