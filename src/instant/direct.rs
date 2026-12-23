//! Sofort zahlen an eine Adresse mit Postfach, ohne Rechnung. Bisher nur über einen gemeinsamen Vermittler.
//!
//! Der Zahlende holt die Karte des Empfängers (siehe `cards`), verschließt damit einen frischen Geheimcode, vergisst ihn und
//! sperrt das Geld. Das Päckchen dazu öffnet nur der Empfänger. Ab dort ist alles wie bei einer Rechnung.
//!
//! Klappt es nicht, geht das Geld über die Kette. Damit nie beides ankommt, ist jede Zahlung ein Auftrag, der in derselben
//! Transaktion auf die Platte kommt wie die Sperre. „Zurück“ ist er nur durch einen Beleg, nie, weil etwas fehlt. Und schon
//! beim Sperren legt er ein eigenes Guthaben fest, das jede Zahlung über die Kette für ihn ausgeben muss: Zwei davon
//! schließen sich dort aus, auch wenn die Wallet eine alte Kopie ist.
//!
//! Das Geheimnis eines Postfachs und der Geheimcode kommen in keine Meldung.

use super::atlas::Pace;
use super::cards::{Cards, Deposit, MAX_BUNDLE, MAX_CARDS};
use super::route::{Bill, Hint, Order, WAITS, cost};
use super::service::Reply;
use super::vault::Vault;
use super::{Bytes32, Entry, Fatal, LOOK_BACK, Packet, Run, moves, paid, random, seal};
use crate::book::{Book, Own};
use crate::channel::{Locked, back_by, last_call};
use crate::codec::Reader;
use crate::contacts::{Contacts, Known};
use crate::coins::{point_bytes, read_point};
use crate::crypto::Hash;
use crate::ledger::format_amount;
use crate::mailbox::{self, Card, Parcel, Recipient, SEALED_CARD};
use crate::params::{COIN, FREE_REORG, Params};
use crate::signer::{Purse, Signer, read_found, read_tx};
use crate::types::{OutPoint, Transaction, TxOutput};
use crate::wallet::{Wallet, fee_for, is_mature};
use crate::words::typed_amount;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

/// Darunter nimmt niemand etwas ohne Rechnung an: Sonst füllte jemand den Verlauf fast umsonst.
pub const LEAST: u64 = COIN / 100;
/// So lange nach dem Klick darf die Wallet von selbst auf die Kette ausweichen.
pub(super) const PATIENCE: Duration = Duration::from_secs(45);
/// Eben gestartet, steht die Leitung noch nicht. So lange wartet eine Zahlung auf sie, statt gleich aus dem Tresor zu gehen,
/// und so lange nach dem Start gilt das.
const SETTLE: Duration = Duration::from_secs(10);
const FRESH: Duration = Duration::from_secs(30);
/// So viele Adressen im Voraus liegen als Karte beim Vermittler, dazu die letzten gezeigten.
const AHEAD: u32 = 16;
const SHOWN: usize = 32;
/// Nachgelegt wird irgendwann in dieser Zeit. Käme die Karte immer gleich nach einem Block, lernte der Vermittler daraus,
/// welche Adressen seinem Kunden gehören.
const RESTOCK: u64 = 1_800;
/// So viele abgelehnte Zahlungen reicht ein Vermittler je Zahlendem und Postfach weiter, danach lehnt er selbst ab. Sonst sähe
/// jemand kostenlos, ob der Empfänger gerade da ist.
const MAX_REFUSED: u32 = 5;
const REFUSED_FOR: Duration = Duration::from_secs(600);
/// So viele erledigte Aufträge bleiben zum Nachsehen.
const MAX_OLD: usize = 50;
/// So lange nach dem letzten Kanal eines Kunden bleiben seine Nummern reserviert, in Schlägen der ruhigen Uhr.
const YEAR: u64 = 525_600;

/// In so vielen Tagen ist eine Zahlung, die um `at` gesperrt wurde, spätestens zurück, auch wenn niemand etwas tut. Ein Schlag
/// der ruhigen Uhr dauert etwa eine Minute, bei vollen Blöcken länger.
fn days_left(delay: u32, at: u64, now: u64) -> u64 {
    (at + 60 * back_by(delay)).saturating_sub(now).div_ceil(86_400).max(1)
}

/// Kennung eines Fensters in der App. Der Kern bezahlt jede nur einmal, auch nach einem Neustart.
pub type Tag = [u8; 16];

const KIND: &[u8] = b"marbles-sending-v1";
const STOCK: &[u8] = b"marbles-boxes-v1";
const SWITCH: &str = "receive-off";
const AGED: &str = "aged";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Unterwegs. Mehr wissen wir nicht.
    Locked,
    Arrived,
    /// Sicher zurück, nichts gesendet.
    Back,
    /// Über die Kette, noch nicht tief genug.
    Paying,
    Done,
    /// Vielleicht angekommen, vielleicht nicht. Von selbst geht dafür nie wieder etwas hinaus.
    Unclear,
    /// War zurück, und der Nutzer will sie nicht mehr senden.
    Dropped,
}

impl State {
    const ALL: [Self; 7] = [State::Locked, State::Arrived, State::Back, State::Paying, State::Done, State::Unclear, State::Dropped];

    fn is_open(self) -> bool {
        matches!(self, State::Locked | State::Back | State::Paying)
    }

    fn text(self) -> &'static str {
        match self {
            State::Locked => "unterwegs",
            State::Arrived => "angekommen",
            State::Back => "zurück, nicht gesendet",
            State::Paying => "über die Kette unterwegs",
            State::Done => "über die Kette angekommen",
            State::Unclear => "ungeklärt, frag den Empfänger",
            State::Dropped => "verworfen, nicht gesendet",
        }
    }
}

/// Ein Auftrag. Es gibt ihn erst, seit Geld dafür gebunden ist.
#[derive(Clone, PartialEq, Eq)]
struct Sending {
    /// Bei einer Zahlung, die gleich über die Kette ging, eine Zufallszahl.
    hash: Hash,
    to: Recipient,
    amount: u64,
    fee: u64,
    /// Geht nach einem Absturz noch einmal hinaus. Neu erzeugen ließe es sich nicht.
    parcel: Option<Box<Parcel>>,
    /// In diesem Kanal, seit diesem Stand.
    door: Bytes32,
    number: u64,
    /// Höhe beim Sperren, und wann das war.
    since: u64,
    at: u64,
    /// Als wievielter er zuletzt gesichert wurde. Danach vergessen wir die erledigten.
    turn: u64,
    /// Der Nutzer weiß, dass sie ungeklärt ist.
    noted: bool,
    /// Muss in jeder Zahlung über die Kette stecken und wird nie ersetzt. `None`: Es reichte nicht, also gibt es keine.
    coin: Option<OutPoint>,
    state: State,
    /// Aus welchem Fenster er kam. `None`: aus dem Terminal unter `instant`.
    tag: Option<Tag>,
    sent: Option<Transaction>,
}

impl Sending {
    fn record(hash: &Hash) -> String {
        format!("{}.sending", hex::encode(hash.0))
    }

    fn id(&self) -> String {
        hex::encode(&self.hash.0[..4])
    }

    fn encode(&self, params: &Params) -> Vec<u8> {
        let mut b = self.hash.0.to_vec();
        b.extend(self.amount.to_le_bytes());
        b.extend(self.fee.to_le_bytes());
        b.extend(self.door);
        b.extend(self.number.to_le_bytes());
        b.extend(self.since.to_le_bytes());
        b.extend(self.at.to_le_bytes());
        b.extend(self.turn.to_le_bytes());
        b.push(self.noted.into());
        b.push(State::ALL.iter().position(|s| *s == self.state).expect("alle genannt") as u8);
        b.extend(self.tag.unwrap_or_default());
        let to = self.to.encode(params.address_prefix).into_bytes();
        let parcel = self.parcel.as_ref().map(|p| p.to_vec()).unwrap_or_default();
        let coin = self.coin.map(|at| point_bytes(&at).to_vec()).unwrap_or_default();
        let sent = self.sent.as_ref().map(Transaction::encode).unwrap_or_default();
        for block in [to, parcel, coin, sent] {
            b.extend((block.len() as u32).to_le_bytes());
            b.extend(block);
        }
        b
    }

    fn decode(raw: &[u8], params: &Params) -> Option<Self> {
        let mut r = Reader::new(raw);
        let (hash, amount, fee) = (Hash(r.array().ok()?), r.u64().ok()?, r.u64().ok()?);
        let (door, number, since) = (r.array().ok()?, r.u64().ok()?, r.u64().ok()?);
        let (at, turn, noted) = (r.u64().ok()?, r.u64().ok()?, r.u8().ok()? == 1);
        let state = *State::ALL.get(usize::from(r.u8().ok()?))?;
        let tag = Some(r.array().ok()?).filter(|tag| *tag != Tag::default());
        let mut block = || {
            let len = r.count(1).ok()?;
            r.bytes(len).ok()
        };
        let (to, parcel, coin, sent) = (block()?, block()?, block()?, block()?);
        r.finish().ok()?;
        let to = Recipient::decode(std::str::from_utf8(to).ok()?, params.address_prefix)?;
        let parcel = if parcel.is_empty() { None } else { Some(Box::new(parcel.try_into().ok()?)) };
        let coin = if coin.is_empty() { None } else { Some(read_point(&mut Reader::new(coin)).ok()?) };
        let sent = if sent.is_empty() { None } else { Some(read_tx(&hex::encode(sent)).ok()?) };
        Some(Sending { hash, to, amount, fee, parcel, door, number, since, at, turn, noted, coin, state, tag, sent })
    }

    /// Hat sich das erledigt? Ungeklärt ist es offen, bis der Nutzer die Karte weglegt.
    fn is_over(&self) -> bool {
        !self.state.is_open() && (self.state != State::Unclear || self.noted)
    }

    /// Ist das eine Zahlung für diesen Auftrag, auch eine beschleunigte?
    fn is_paid_by(&self, tx: &Transaction) -> bool {
        self.coin.is_some_and(|at| tx.inputs.contains(&at)) && tx.outputs.contains(&TxOutput { amount: self.amount, to: self.to.address })
    }
}

/// Was der Nutzer erlaubt hat, und wer auf die Antwort wartet.
#[derive(Clone)]
pub struct Click {
    since: Instant,
    tag: Option<Tag>,
    /// Darf es auch aus dem Tresor gehen? Dann bis zu dieser Netzgebühr. Ohne Passwort darf es das nie.
    vault: Option<u64>,
    reply: Option<SyncSender<Reply>>,
}

impl Click {
    pub fn new(tag: Option<Tag>, vault: Option<u64>, reply: Option<SyncSender<Reply>>) -> Self {
        Click { since: Instant::now(), tag, vault, reply }
    }

    fn is_late(&self) -> bool {
        self.since.elapsed() >= PATIENCE
    }
}

/// Antworten an die App, neben `PAID` für angekommen.
pub const PAID: &str = "paid";
/// Nichts ist gesendet. Aus dem Tresor geht es nur mit Passwort.
const PASSWORD: &str = "password";
/// Aus dem Tresor unterwegs, dahinter die Netzgebühr.
pub const VAULT: &str = "vault";
/// Nichts ist gesendet. Aus dem Tresor kostet es mehr als erlaubt, dahinter wie viel.
const FEE: &str = "fee";
/// Kam erst nach langer Zeit zurück. Der Nutzer entscheidet.
const BACK: &str = "back";
/// Vielleicht angekommen, vielleicht nicht.
const UNCLEAR: &str = "unclear";

const GONE: &str = "Diese Zahlung gibt es nicht";
const OTHER: &str = "Dieses Fenster gehört zu einer anderen Zahlung. Fang zum Senden neu an";

/// Zwischen Klick und Sperre. Nur im Speicher: Bricht hier etwas ab, ist nichts gesendet.
struct Attempt {
    to: Recipient,
    amount: u64,
    click: Click,
    step: Step,
}

enum Step {
    New,
    /// Wir fragten in dieser Leitung nach der Karte.
    Asked { secret: Bytes32, host: Bytes32, number: Bytes32 },
    Answered { host: Bytes32, number: Bytes32, card: Option<Box<[u8; SEALED_CARD]>> },
    /// Die Sperre ist gewünscht, aber noch nicht vorgeschlagen.
    Wished { hash: Hash, coin: Option<OutPoint>, fee: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shelved {
    Sent,
    Held,
    /// Die Nummer gehört dort jemand anderem.
    Taken,
}

/// Eine eigene Karte bei einem Vermittler.
#[derive(Clone, Copy)]
struct Shelf {
    state: Shelved,
    /// Haben wir den langen Text gezeigt?
    shown: bool,
    /// Als wievielte wir sie ablegten. Der Vermittler behält die letzten `MAX_CARDS`.
    turn: u64,
}

type Shelves = BTreeMap<u32, Shelf>;

/// Alle eigenen Karten bei einem Vermittler. Sie liegen dort, solange es den Kanal gibt, über den sie kamen.
#[derive(Default)]
struct Rack {
    /// Kennung des ersten dieser Kanäle, siehe `root_of`.
    door: Bytes32,
    shelves: Shelves,
}

/// Was dieser Teil sich merkt.
#[derive(Default)]
pub struct Direct {
    list: BTreeMap<Hash, Sending>,
    attempts: VecDeque<Attempt>,
    /// Aufträge, bei denen die Wallet noch von selbst ausweichen darf.
    windows: HashMap<Hash, Click>,
    /// Hier fehlt ein anderes Guthaben der Zahlung samt seiner Herkunft. Es kann wiederkommen, dann gilt sie doch noch.
    stuck: HashSet<Hash>,
    /// Die angezeigte Adresse in beiden Formen, damit nicht jede Anzeige das Adressbuch prüft.
    front: Option<(String, u32, Recipient)>,
    /// Päckchen zu Sperren, die es gerade gibt.
    parcels: HashMap<Hash, Box<Parcel>>,
    /// Fehlt ein Guthaben eines Auftrags samt seiner Herkunft, dann seit dieser Höhe.
    missing: HashMap<OutPoint, u64>,
    looked: u64,
    tidied: u64,

    /// Eigene Karten, je Vermittler.
    racks: BTreeMap<Bytes32, Rack>,
    /// Zu Nummern bei Vermittlern unsere Adresse. Für so viele Adressen ist das ausgerechnet.
    numbers: HashMap<Bytes32, (Bytes32, u32)>,
    counted: HashMap<Bytes32, usize>,
    /// Dann wird nachgelegt.
    restock: Option<Instant>,
    /// Auf dieser Höhe zuletzt nachgesehen. 0: gleich noch einmal.
    pub stocked_at: u64,
    /// Nimmt nichts ohne Rechnung an.
    pub off: bool,
    /// Diese Wallet war eine ältere Kopie, und der Nutzer weiß es noch nicht.
    pub aged: bool,

    /// Als Vermittler.
    pub cards: Cards,
    refused: HashMap<(Bytes32, Bytes32), (u32, Instant)>,
}

fn parcel_record(hash: &Hash) -> String {
    format!("{}.parcel", hex::encode(hash.0))
}

impl Direct {
    pub fn open(vault: &Vault, wallet: &Wallet, params: &Params) -> Result<Self, String> {
        let broken = |name: &str| format!("Kanal-Datei beschädigt: {name}");
        let mut all = Direct { cards: Cards::open(vault)?, off: vault.get(SWITCH)?.is_some(), aged: vault.get(AGED)?.is_some(), ..Direct::default() };
        for (name, data) in vault.all("sending")? {
            let sending = seal::open(wallet, KIND, &data).and_then(|raw| Sending::decode(&raw, params));
            let sending = sending.filter(|s| hex::encode(s.hash.0) == name).ok_or_else(|| broken(&name))?;
            if let (State::Locked, Some(parcel)) = (sending.state, &sending.parcel) {
                all.parcels.insert(sending.hash, parcel.clone());
            }
            all.list.insert(sending.hash, sending);
        }
        for (name, data) in vault.all("parcel")? {
            let read = || Some((Hash(hex::decode(&name).ok()?.try_into().ok()?), Box::new(data.try_into().ok()?)));
            let (hash, parcel) = read().ok_or_else(|| broken(&name))?;
            all.parcels.insert(hash, parcel);
        }
        for (name, data) in vault.all("boxes")? {
            // Nur ein Merkzettel: Ist er kaputt, legen wir eben alles noch einmal ab.
            let read = || Some((hex::decode(&name).ok()?.try_into().ok()?, read_rack(&seal::open(wallet, STOCK, &data)?)?));
            all.racks.extend(read());
        }
        Ok(all)
    }

    /// Merkt sich den Auftrag als jüngsten. Zurück kommen die, die wir dafür vergessen: was zuerst erledigt war.
    fn note(&mut self, s: Sending) -> Vec<Hash> {
        let turn = 1 + self.list.values().map(|s| s.turn).max().unwrap_or(0);
        self.list.insert(s.hash, Sending { turn, ..s });
        let mut over: Vec<_> = self.list.values().filter(|s| s.is_over()).map(|s| (s.turn, s.hash)).collect();
        over.sort_unstable();
        over.truncate(over.len().saturating_sub(MAX_OLD));
        over.into_iter().map(|(_, hash)| hash).inspect(|hash| drop(self.list.remove(hash))).collect()
    }

    /// Diese Guthaben sind vergeben, auch die für Sperren, die erst gewünscht sind. Jedes gehört nur zu einem Auftrag.
    pub fn pledged(&self) -> HashSet<OutPoint> {
        let wished = self.attempts.iter().filter_map(|a| if let Step::Wished { coin, .. } = a.step { coin } else { None });
        self.list.values().filter(|s| s.state.is_open()).filter_map(|s| s.coin).chain(wished).collect()
    }

    /// Kam das Geld für `s` mit dieser Zahlung an? Nur, wenn der Auftrag selbst gesendet hat, und jede Zahlung zählt nur
    /// für einen.
    fn is_done_by(&self, s: &Sending, tx: &Transaction) -> bool {
        let is_taken = self.list.values().any(|o| o.hash != s.hash && o.coin == s.coin && o.state == State::Done);
        s.state == State::Paying && s.is_paid_by(tx) && !is_taken
    }

    /// Hängt sie, weil ein anderes ihrer Guthaben fehlt?
    fn is_stuck(&self, s: &Sending) -> bool {
        s.state == State::Paying && self.stuck.contains(&s.hash)
    }

    fn wishes(&self, hash: &Hash) -> bool {
        self.attempts.iter().any(|a| matches!(a.step, Step::Wished { hash: h, .. } if h == *hash))
    }
}

/// Was aus einem Guthaben wurde.
enum Fate {
    There,
    /// Die Node weiß es gerade nicht, oder es ist noch nicht tief genug.
    Open,
    /// Tief ausgegeben, und womit.
    Spent(Box<Transaction>),
    /// Seine Herkunft fehlt schon lange.
    Lost,
}

fn put_rack(rack: &Rack) -> Vec<u8> {
    let one = |(index, s): (&u32, &Shelf)| [&index.to_le_bytes()[..], &[s.state as u8, s.shown.into()], &s.turn.to_le_bytes()].concat();
    rack.door.into_iter().chain(rack.shelves.iter().flat_map(one)).collect()
}

fn read_rack(raw: &[u8]) -> Option<Rack> {
    let (door, raw) = raw.split_first_chunk()?;
    let one = |raw: &[u8]| {
        let mut r = Reader::new(raw);
        let (index, state, shown, turn) = (r.u32().ok()?, r.u8().ok()?, r.u8().ok()? == 1, r.u64().ok()?);
        let state = *[Shelved::Sent, Shelved::Held, Shelved::Taken].get(usize::from(state))?;
        r.finish().ok().map(|()| (index, Shelf { state, shown, turn }))
    };
    Some(Rack { door: *door, shelves: raw.chunks(14).map(one).collect::<Option<_>>()? })
}

/// Was aus einer Zahlung an ein Postfach bei uns wird.
pub enum Taken {
    Yes(Bytes32),
    /// Das Päckchen fehlt noch.
    Waits,
    No,
}

/// Fragen nach Karten und Päckchen, je Leitung begrenzt.
#[derive(Default)]
pub struct Paces {
    cards: Pace,
    bundles: Pace,
    parcels: Pace,
}

/// Welches Guthaben ein Auftrag über so viel festlegt, und die Netzgebühr der Zahlung über die Kette damit.
pub fn best_coin(mut funds: Purse, book: &Book, amount: u64) -> Option<(OutPoint, u64)> {
    let is_free = |(at, u): &&(OutPoint, crate::chain::Utxo)| is_mature(&funds, u) && !funds.avoid.contains(at) && book.find(&u.output.to).is_some();
    // Lieber eines, das keine Umschreibung mehr wegnimmt, sonst das älteste.
    let depth = |u: &crate::chain::Utxo| (funds.height + 1).saturating_sub(u.height).min(FREE_REORG);
    let best = funds.coins.iter().filter(is_free).max_by_key(|(_, u)| (depth(u), u.output.amount)).map(|(at, _)| *at)?;
    funds.must = Some(best);
    fee_for(&funds, book.addresses(), amount).ok().map(|fee| (best, fee))
}

// -- Zahlender ---------------------------------------------------------------

impl Run<'_> {
    pub(super) fn send_typed(&mut self, to: &str, amount: &str, again: bool) -> Result<Result<String, String>, String> {
        match typed_amount(amount) {
            Ok(amount) => Ok(self.send_to(to, amount, again, Click::new(None, Some(u64::MAX), None))?.map(|()| String::new())),
            Err(why) => Ok(Err(why)),
        }
    }

    /// Außen steht der Fehler, der alles beendet, innen der für den Nutzer. Dann ist nichts gesendet.
    pub(super) fn send_to(&mut self, to: &str, amount: u64, again: bool, click: Click) -> Result<Result<(), String>, String> {
        let Some(tag) = click.tag else { return Ok(self.try_to_send(to, amount, again, click)) };
        let who = Recipient::decode(to, self.params.address_prefix);
        let is_same = |to: &Recipient, units: u64| who.as_ref() == Some(to) && units == amount;
        // Dasselbe Fenster noch einmal. Es ist schon ein Auftrag, also entsteht nie ein zweiter.
        if let Some(a) = self.direct.attempts.iter_mut().find(|a| a.click.tag == Some(tag)) {
            if !is_same(&a.to, a.amount) {
                return Ok(Err(OTHER.into()));
            }
            a.click = click;
            return Ok(Ok(()));
        }
        match self.direct.list.values().find(|s| s.tag == Some(tag)).cloned() {
            Some(s) if !is_same(&s.to, s.amount) => Ok(Err(OTHER.into())),
            Some(s) => self.press_again(&s, click),
            None => Ok(self.try_to_send(to, amount, again, click)),
        }
    }

    /// Der Knopf zu diesem Auftrag, noch einmal gedrückt: Er bekommt den Stand. Nur was sicher zurück ist, geht hinaus, mit
    /// demselben festgelegten Guthaben.
    fn press_again(&mut self, s: &Sending, click: Click) -> Result<Result<(), String>, String> {
        let answer = match s.state {
            State::Locked => {
                self.direct.windows.insert(s.hash, click);
                return Ok(Ok(()));
            }
            State::Back if click.vault.is_some() => return self.pay_and_tell(&s.hash, click).map(Ok),
            State::Back => PASSWORD.into(),
            State::Arrived => PAID.into(),
            State::Paying if self.direct.is_stuck(s) => WAITS.into(),
            State::Paying | State::Done => format!("{VAULT} {}", s.fee),
            State::Unclear => UNCLEAR.into(),
            State::Dropped => return Ok(Err("Diese Zahlung hast du verworfen. Fang zum Senden neu an".into())),
        };
        self.tell_app(click, Ok(answer));
        Ok(Ok(()))
    }

    /// Unter welchem Namen steht der Empfänger im Adressbuch? Hat der Name inzwischen eine andere Adresse als bei der
    /// letzten Zahlung, geht nichts hinaus.
    fn known_as(&self, to: &Recipient) -> Result<Option<String>, String> {
        let contacts = Contacts::open(self.wallet_dir, self.params.address_prefix)?;
        let Some(name) = contacts.name_of(to)?.map(String::from) else { return Ok(None) };
        let is_first = Known::open(self.wallet_dir)?.check(&self.wallet, &name, to)?;
        Ok(is_first.then_some(name))
    }

    /// Jetzt ging etwas an diesen Kontakt. Nur ein Merkzettel: Ist er nicht zu schreiben, ist trotzdem bezahlt.
    fn note_contact(&self, to: &Recipient) {
        if let (Ok(Some(name)), Ok(mut known)) = (self.known_as(to), Known::open(self.wallet_dir)) {
            let _ = known.add(&self.wallet, &name, to);
        }
    }

    /// Läuft an diese Adresse noch etwas, oder ist ungeklärt, ob es ankam?
    fn runs_to(&self, to: &Recipient) -> bool {
        self.direct.attempts.iter().any(|a| a.to.address == to.address) || self.direct.list.values().any(|s| !s.is_over() && s.to.address == to.address)
    }

    fn try_to_send(&mut self, to: &str, amount: u64, again: bool, click: Click) -> Result<(), String> {
        let to = Recipient::decode(to, self.params.address_prefix).ok_or("ungültige Adresse")?;
        self.known_as(&to)?;
        // Als Empfänger rechneten wir den Geheimcode selbst wieder aus, und eine abgelehnte Zahlung gälte als bezahlt.
        let book = self.checked_book()?;
        let is_own = |r: &mailbox::Reach| book.boxes().any(|(_, secret)| secret == r.secret);
        if book.find(&to.address).is_some() || to.mailbox.as_ref().is_some_and(is_own) {
            return Err("Das ist deine eigene Adresse".into());
        }
        if !again && self.runs_to(&to) {
            if click.reply.is_some() {
                return Err(crate::words::AGAIN.into());
            }
            return Err("An diese Adresse läuft schon eine Zahlung, siehe sends. Noch eine: send ADRESSE BETRAG again".into());
        }
        self.direct.attempts.push_back(Attempt { to, amount, click, step: Step::New });
        Ok(())
    }

    /// Wie käme so viel gerade an? `instant GEBÜHR`, `soon`, wenn die Leitung eben erst entsteht, oder `chain`. Dahinter
    /// `again`, wenn an diese Adresse noch etwas läuft. Niemand erfährt davon.
    pub(super) fn reach(&self, to: &str, amount: u64) -> Result<String, String> {
        let to = Recipient::decode(to, self.params.address_prefix).ok_or("ungültige Adresse")?;
        let way = match self.shared_host(&to, amount) {
            Some(_) => format!("instant {}", cost(amount, 1) - amount),
            None if self.may_connect(&to, amount) => "soon".into(),
            None => super::service::USE_CHAIN.into(),
        };
        Ok(way + if self.runs_to(&to) { " again" } else { "" })
    }

    /// Fehlt für den Sofortweg vielleicht nur die Leitung, weil die Wallet eben erst startete?
    fn may_connect(&self, to: &Recipient, amount: u64) -> bool {
        let Some(reach) = to.mailbox.as_ref().filter(|_| amount >= LEAST && !self.hosting) else { return false };
        let is_there = |e: &Entry| e.is_ready() && (e.hosts == Some(false) || e.host.is_some());
        // Wohin ein Kanal führt, wissen wir ohne Leitung nur von den eigenen Karten.
        let host = |i: usize| self.direct.racks.iter().find(|(_, r)| r.door == self.root_door(i)).map(|(h, _)| h);
        let may = |i: usize| host(i).is_none_or(|h| reach.hosts().contains(h));
        (0..self.entries.len()).any(|i| {
            let e = &self.entries[i];
            e.is_open() && !is_there(e) && e.made.elapsed() < FRESH && e.own() >= cost(amount, 1) && may(i)
        })
    }

    pub(super) fn sends(&self) -> String {
        let line = |s: &Sending| format!("{} {} an {}: {}", s.id(), format_amount(s.amount), s.to.address.encode(self.params.address_prefix), s.state.text());
        let mut all: Vec<_> = self.direct.list.values().collect();
        all.sort_by_key(|s| s.since);
        if all.is_empty() { "Noch nichts gesendet".into() } else { all.into_iter().map(line).collect::<Vec<_>>().join("\n") }
    }

    /// Der Nutzer will eine zurückgekommene Zahlung über die Kette schicken.
    pub(super) fn send_by_chain(&mut self, id: &str, most: u64) -> Result<Result<String, String>, String> {
        let Some(s) = self.direct.list.values().find(|s| s.id() == id) else { return Ok(Err(GONE.into())) };
        if s.state != State::Back && !self.direct.is_stuck(s) {
            return Ok(Err(format!("Das geht nur, wenn das Geld sicher zurück ist. Diese Zahlung ist {}", s.state.text())));
        }
        let hash = s.hash;
        self.direct.windows.remove(&hash);
        self.pay_by_chain(&hash, most)
    }

    /// Welche Netzgebühr das kosten würde.
    pub(super) fn resend_fee(&mut self, id: &str) -> Reply {
        let may = |s: &&Sending| s.id() == id && (s.state == State::Back || self.direct.is_stuck(s));
        let s = self.direct.list.values().find(may).cloned().ok_or(GONE)?;
        self.prepare_sending(&s).map(|(_, fee)| fee.to_string())
    }

    /// Der Nutzer will eine zurückgekommene Zahlung nicht mehr senden, oder er hat gelesen, dass sie ungeklärt ist.
    pub(super) fn drop_sending(&mut self, id: &str) -> Result<Result<String, String>, String> {
        let Some(s) = self.direct.list.values().find(|s| s.id() == id).cloned() else { return Ok(Err(GONE.into())) };
        match s.state {
            State::Back => self.keep(Sending { state: State::Dropped, ..s })?,
            State::Unclear => self.keep(Sending { noted: true, ..s })?,
            _ => return Ok(Err(format!("Verwerfen geht nur, wenn das Geld sicher zurück ist. Diese Zahlung ist {}", s.state.text()))),
        }
        Ok(Ok("Verworfen".into()))
    }

    /// Für die Anzeige je Auftrag, bei dem es etwas zu sagen gibt: `order KENNUNG ZUSTAND BETRAG GEBÜHR ZEIT TAGE TXID ADRESSE`.
    /// TAGE: spätestens dann ist eine gesperrte Zahlung zurück, siehe `days_left`.
    pub(super) fn show_sends(&self) -> String {
        let latest = |s: &Sending| days_left(self.params.channel_delay, s.at, crate::ledger::now());
        let word = |s: &Sending| match s.state {
            // Solange eine App auf Antwort wartet, steht es dort.
            State::Locked if self.direct.windows.get(&s.hash).is_none_or(|c| c.reply.is_none()) => Some("locked"),
            State::Back if !self.direct.windows.contains_key(&s.hash) => Some("back"),
            State::Paying if self.direct.is_stuck(s) => Some("stuck"),
            State::Paying => Some("paying"),
            State::Unclear if s.noted => Some("noted"),
            State::Unclear => Some("unclear"),
            _ => None,
        };
        let line = |s: &Sending| {
            let txid = s.sent.as_ref().map_or("-".into(), |tx| tx.txid().to_string());
            Some(format!("\norder {} {} {} {} {} {} {txid} {}", s.id(), word(s)?, s.amount, s.fee, s.at, latest(s), s.to.encode(self.params.address_prefix)))
        };
        self.direct.list.values().filter_map(line).collect()
    }

    /// Alles, was für eigene Zahlungen gerade zu tun ist.
    pub(super) fn drive(&mut self) -> Fatal {
        // Einzeln, damit jeder sieht, welche Guthaben die anderen schon haben.
        for _ in 0..self.direct.attempts.len() {
            if let Some(a) = self.direct.attempts.pop_front() {
                self.advance(a)?;
            }
        }
        for (hash, click) in self.direct.windows.clone() {
            let state = self.direct.list.get(&hash).map(|s| s.state);
            if state == Some(State::Locked) && !click.is_late() {
                continue;
            }
            self.direct.windows.remove(&hash);
            match state {
                Some(State::Locked) => {
                    self.said.push("Die Zahlung ist noch unterwegs. Sie kommt an oder zurück, bitte nicht noch einmal senden".into());
                    self.tell_app(click, Ok(WAITS.into()));
                }
                Some(State::Back) if click.is_late() => {
                    self.say_back(&hash);
                    self.tell_app(click, Ok(BACK.into()));
                }
                Some(State::Back) if click.vault.is_none() => self.tell_app(click, Ok(PASSWORD.into())),
                Some(State::Back) => {
                    self.said.push("Sofort ging es nicht, das Geld kam zurück. Es geht jetzt aus dem Tresor".into());
                    self.pay_and_tell(&hash, click)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn is_sending(&self, hash: &Hash) -> bool {
        self.direct.list.contains_key(hash) || self.direct.wishes(hash)
    }

    fn tell_app(&mut self, click: Click, answer: Reply) {
        self.answers.extend(click.reply.map(|reply| (reply, answer)));
    }

    fn pay_and_tell(&mut self, hash: &Hash, click: Click) -> Fatal {
        let done = self.pay_by_chain(hash, click.vault.unwrap_or(0))?;
        self.tell_app(click, done);
        Ok(())
    }

    fn say_back(&mut self, hash: &Hash) {
        if let Some(s) = self.direct.list.get(hash) {
            self.said.push(format!("Nicht angekommen, das Geld ist zurück: {}. Über die Kette senden: send-chain {}", format_amount(s.amount), s.id()));
        }
    }

    /// Ein Schritt weiter mit einer Zahlung, für die noch nichts gebunden ist.
    fn advance(&mut self, mut a: Attempt) -> Fatal {
        let is_late = a.click.is_late();
        match a.step {
            Step::New => {
                let Some((i, host, secret)) = self.shared_host(&a.to, a.amount) else {
                    if a.click.since.elapsed() < SETTLE && self.may_connect(&a.to, a.amount) {
                        self.direct.attempts.push_back(a);
                        return Ok(());
                    }
                    return self.fall_back(a);
                };
                let number = mailbox::number(&secret, &host);
                self.entries[i].send(Packet::AskBox(number));
                a.step = Step::Asked { secret: self.entries[i].secret, host, number };
            }
            Step::Asked { secret, .. } => {
                if is_late || !self.entries.find(&secret).is_some_and(|i| self.entries[i].is_ready()) {
                    return self.fall_back(a);
                }
            }
            Step::Answered { host, number, ref card } => {
                let Some(reach) = &a.to.mailbox else { return self.fall_back(a) };
                let key = card.as_ref().and_then(|c| Card::open(c, &reach.secret, &host)?.key_for(&a.to));
                let wrapped = key.and_then(|k| mailbox::wrap(self.params.network_id, &k, &a.to, a.amount));
                let way = self.shared_host(&a.to, a.amount).filter(|(_, h, _)| *h == host);
                let (Some((hash, parcel)), Some((i, ..)), false) = (wrapped, way, is_late) else { return self.fall_back(a) };
                // Steht er schon da, lieferte der Rechner zweimal denselben Zufall. Freigegeben wird er nie.
                if let Err(why) = paid::claim(&self.dir, &hash) {
                    self.said.push(format!("Fehler: {why}"));
                    self.tell_app(a.click, Err(why));
                    return Ok(());
                }
                let coin = self.pick_coin(a.amount);
                let order = Order { hash, to: Hint { host, alias: number }, amount: a.amount, expiry: self.clock_now() + last_call(self.params.channel_delay) };
                self.direct.parcels.insert(hash, parcel);
                self.lock_direct(i, order);
                a.step = Step::Wished { hash, coin, fee: cost(a.amount, 1) - a.amount };
                self.direct.attempts.push_back(a);
                self.pledge();
                return Ok(());
            }
            Step::Wished { hash, .. } => {
                let i = self.entries.iter().position(|e| e.wants(&hash));
                if i.is_none() || is_late {
                    // Vorgeschlagen ist sie nicht, sonst stünde sie in der Liste, siehe `locks_direct`.
                    i.into_iter().for_each(|i| self.entries[i].wishes.retain(|w| w.hash() != Some(hash)));
                    self.direct.parcels.remove(&hash);
                    return self.fall_back(a);
                }
            }
        }
        self.direct.attempts.push_back(a);
        Ok(())
    }

    /// Leitung zu einem Vermittler, bei dem auch der Empfänger ist, mit genug Geld darin.
    fn shared_host(&self, to: &Recipient, amount: u64) -> Option<(usize, Bytes32, mailbox::Secret)> {
        let reach = to.mailbox.as_ref().filter(|_| amount >= LEAST && !self.hosting)?;
        let fits = |i: &usize, host: &Bytes32| {
            let e = &self.entries[*i];
            e.boxes && e.host == Some(*host) && e.is_ready() && self.can_lock(*i, cost(amount, 1))
        };
        let find = |replaced: bool| {
            let here = |host| (0..self.entries.len()).find(|i| fits(i, host) && self.is_replaced(*i) == replaced);
            reach.hosts().iter().find_map(|host| Some((here(host)?, *host, reach.secret)))
        };
        find(false).or_else(|| find(true))
    }

    /// Sofort geht es nicht, und gebunden ist nichts. Also gleich über die Kette, mit Ansage.
    fn fall_back(&mut self, a: Attempt) -> Fatal {
        if a.click.vault.is_none() {
            self.tell_app(a.click, Ok(PASSWORD.into()));
            return Ok(());
        }
        self.said.push("Sofort geht es an diese Adresse gerade nicht. Das Geld geht jetzt aus dem Tresor".into());
        let coin = self.pick_coin(a.amount);
        let hash = Hash(random()?);
        let s = Sending { hash, to: a.to, amount: a.amount, fee: 0, parcel: None, door: [0; 32], number: 0, since: self.height, at: crate::ledger::now(), turn: 0, noted: false, coin, state: State::Back, tag: a.click.tag, sent: None };
        self.direct.list.insert(hash, s);
        self.pay_and_tell(&hash, a.click)?;
        // Ohne Zahlung bliebe ein Auftrag, der nichts mehr sagt.
        if self.direct.list.get(&hash).is_some_and(|s| s.sent.is_none()) {
            self.direct.list.remove(&hash);
            self.vault.remove(&Sending::record(&hash));
            self.pledge();
        }
        Ok(())
    }

    /// Das Guthaben, das jede Zahlung über die Kette für diesen Auftrag ausgeben muss. `None`: Im Tresor ist nicht genug.
    fn pick_coin(&mut self, amount: u64) -> Option<OutPoint> {
        let book = self.checked_book().ok()?;
        let mut funds = self.signer().coins("funds").ok()?;
        funds.avoid.extend(self.direct.pledged());
        best_coin(funds, &book, amount).map(|(at, _)| at)
    }

    /// Die Sperren in diesen Aufträgen sind eben vorgeschlagen und noch nicht verschickt. Jetzt entsteht der Auftrag, in
    /// derselben Transaktion wie der Kanal, und das Päckchen geht vor der Order hinaus.
    pub(super) fn locks_direct(&mut self, i: usize, orders: &[Order]) -> Fatal {
        for order in orders {
            let Some(parcel) = self.direct.parcels.get(&order.hash).cloned() else { continue };
            let is_this = |a: &Attempt| matches!(a.step, Step::Wished { hash, .. } if hash == order.hash);
            if let Some(at) = self.direct.attempts.iter().position(is_this) {
                let Some(Attempt { to, amount, click, step: Step::Wished { hash, coin, fee } }) = self.direct.attempts.remove(at) else { continue };
                let e = &self.entries[i];
                let number = e.channel.as_ref().map_or(0, |c| c.state().number) + 1;
                let s = Sending { hash, to, amount, fee, parcel: Some(parcel.clone()), door: e.door, number, since: self.height, at: crate::ledger::now(), turn: 0, noted: false, coin, state: State::Locked, tag: click.tag, sent: None };
                self.direct.windows.insert(hash, click);
                self.keep(s)?;
            }
            if self.entries[i].boxes {
                self.entries[i].send(Packet::Parcel(order.hash, Some(parcel)));
            }
        }
        Ok(())
    }

    /// Legt den Auftrag zum Sichern bereit.
    fn keep(&mut self, s: Sending) -> Fatal {
        let hash = s.hash;
        for old in self.direct.note(s) {
            self.vault.remove(&Sending::record(&old));
        }
        let raw = self.direct.list[&hash].encode(self.params);
        self.vault.put(&Sending::record(&hash), seal::close(&self.wallet, KIND, &raw)?);
        self.pledge();
        Ok(())
    }

    pub(super) fn pledge(&self) {
        moves::pledge(&self.dir, &self.direct.pledged());
    }

    fn turns(&mut self, hash: &Hash, state: State) -> Fatal {
        match self.direct.list.get(hash).filter(|s| s.state != state) {
            Some(s) => self.keep(Sending { state, ..s.clone() }),
            None => Ok(()),
        }
    }

    /// Ist diese Sperre im Kanal `i` ein Auftrag, der noch offen ist?
    fn is_locked(&self, i: usize, hash: &Hash) -> bool {
        self.direct.list.get(hash).is_some_and(|s| s.state == State::Locked && s.door == self.entries[i].door)
    }

    /// Die Gegenseite gab die Sperre zurück, und der Stand ohne sie ist beidseitig unterschrieben. Das ist ein Beleg.
    pub(super) fn returned(&mut self, i: usize, hash: &Hash) -> Fatal {
        if self.is_locked(i, hash) {
            self.turns(hash, State::Back)?;
            if !self.direct.windows.contains_key(hash) {
                self.say_back(hash);
            }
        }
        Ok(())
    }

    /// Eine eigene Sperre ist weg. `true`: Sie gehört zu einem Auftrag, und mehr ist nicht zu tun.
    pub(super) fn settles(&mut self, hash: &Hash, is_known: bool) -> Result<bool, String> {
        let Some(s) = self.direct.list.get(hash) else { return Ok(self.direct.wishes(hash)) };
        if is_known && s.state != State::Arrived {
            let (amount, fee, to) = (s.amount, s.fee, s.to.clone());
            let click = self.direct.windows.remove(hash);
            let took = click.as_ref().map(|c| c.since.elapsed().as_millis());
            self.turns(hash, State::Arrived)?;
            self.note_contact(&to);
            click.into_iter().for_each(|c| self.tell_app(c, Ok(PAID.into())));
            self.history.add(&mut self.vault, &self.wallet, false, amount, fee);
            let amount = format_amount(amount);
            self.said.push(took.map_or(format!("Bezahlt: {amount}"), |ms| format!("Bezahlt: {amount} ({ms} ms)")));
        } else if !is_known && s.state == State::Locked {
            // Kein Beleg, also nie „zurück“.
            self.unclear(hash)?;
        }
        Ok(true)
    }

    /// Die Wallet war eine alte Kopie, und die Sperre fehlt im neueren Stand. `true`: Sie gehört zu einem Auftrag.
    pub(super) fn loses(&mut self, hash: &Hash) -> Result<bool, String> {
        let state = self.direct.list.get(hash).map(|s| s.state);
        if state == Some(State::Locked) {
            self.unclear(hash)?;
        }
        Ok(state.is_some())
    }

    fn unclear(&mut self, hash: &Hash) -> Fatal {
        if let Some(s) = self.direct.list.get(hash).filter(|s| s.state.is_open()) {
            self.said.push(format!("Ob {} ankamen, ist unklar. Frag den Empfänger, bevor du noch einmal zahlst", format_amount(s.amount)));
            self.direct.stuck.remove(hash);
            if let Some(click) = self.direct.windows.remove(hash) {
                self.tell_app(click, Ok(UNCLEAR.into()));
            }
            self.turns(hash, State::Unclear)?;
        }
        Ok(())
    }

    /// Kanal `i` ist auf der Kette zu Ende, tief genug. `last`: der Stand, der dort galt.
    pub(super) fn ends(&mut self, i: usize, last: Option<u64>) -> Fatal {
        let Some(c) = &self.entries[i].channel else { return Ok(()) };
        let newest = c.state().number;
        let open: Vec<_> = self.direct.list.values().filter(|s| self.is_locked(i, &s.hash) && c.secret(&s.hash).is_none()).map(|s| (s.hash, s.number)).collect();
        for (hash, number) in open {
            // Vor der Sperre: Sie galt nie. Unser Stand mit ihr: Alles ist verteilt, und den Code sahen wir nicht.
            let is_back = last.is_some_and(|last| last < number || last == newest && self.entries[i].has(&hash));
            if is_back {
                self.returned(i, &hash)?;
            } else {
                self.unclear(&hash)?;
            }
        }
        Ok(())
    }

    /// Die unterschriebene Zahlung über die Kette zu diesem Auftrag, und ihre Netzgebühr.
    fn prepare_sending(&mut self, s: &Sending) -> Result<(Transaction, u64), String> {
        let coin = s.coin.ok_or("Im Tresor ist dafür nicht genug")?;
        let book = self.checked_book()?;
        let mut signer = Signer { dir: self.wallet_dir, params: self.params, node: &mut *self.node };
        signer.prepare_with(coin, &self.wallet, &book, s.to.address, s.amount)
    }

    /// Unterschreibt, sichert und verschickt die Zahlung über die Kette, und liefert die Antwort an die App. Nur für Aufträge,
    /// die sicher zurück sind oder hängen. Beides geht mit dem festgelegten Guthaben, also schließen sich alle Fassungen aus.
    /// `most`: Kostet es mehr Netzgebühr, geht nichts hinaus.
    fn pay_by_chain(&mut self, hash: &Hash, most: u64) -> Result<Reply, String> {
        let may = |s: &&Sending| s.state == State::Back || self.direct.is_stuck(s);
        let Some(s) = self.direct.list.get(hash).filter(may).cloned() else { return Ok(Err(GONE.into())) };
        let (tx, fee) = match self.prepare_sending(&s) {
            Ok((_, fee)) if fee > most => return Ok(Ok(format!("{FEE} {fee}"))),
            Ok(done) => done,
            Err(why) => {
                self.said.push(format!("Nicht gesendet: {why}"));
                return Ok(Err(format!("Nicht gesendet: {why}")));
            }
        };
        self.direct.stuck.remove(hash);
        let to = s.to.clone();
        self.keep(Sending { state: State::Paying, sent: Some(tx.clone()), fee, ..s })?;
        // `submit` sichert vorher. Sagt die Node nein, geht dieselbe Zahlung mit jedem Block noch einmal hinaus.
        let sent = self.submit(&tx);
        self.said.push(match sent {
            Ok(_) => format!("Über die Kette gesendet: {}", format_amount(tx.outputs.iter().find(|o| o.to == self.direct.list[hash].to.address).map_or(0, |o| o.amount))),
            Err(why) => format!("Noch nicht angenommen, wird wiederholt: {why}"),
        });
        self.note_contact(&to);
        Ok(Ok(format!("{VAULT} {fee}")))
    }

    /// Mit jedem Block: Was wurde aus den Aufträgen?
    pub(super) fn tend_sends(&mut self) -> Fatal {
        if std::mem::replace(&mut self.direct.looked, self.height) == self.height {
            return Ok(());
        }
        for s in self.direct.list.values().filter(|s| s.state.is_open()).cloned().collect::<Vec<_>>() {
            if s.state == State::Locked {
                let e = self.entries.by_door(&s.door).map(|i| &self.entries[i]);
                let is_gone = |e: &Entry| e.channel.as_ref().is_none_or(|c| e.closed && c.secret(&s.hash).is_none());
                if e.is_none_or(is_gone) {
                    self.unclear(&s.hash)?;
                }
            } else if let Some(coin) = s.coin {
                // Antwortet die Node nicht, dann eben beim nächsten Block.
                if let Ok(next) = self.follow_coin(&s, coin) {
                    match next {
                        Some(State::Unclear) => self.unclear(&s.hash)?,
                        // Alle Fassungen brauchten dieselben Guthaben, also gilt keine mehr. Eine neue muss wieder das
                        // festgelegte ausgeben, deshalb ist ein zweiter Versuch sicher.
                        Some(State::Back) => {
                            self.keep(Sending { state: State::Back, sent: None, ..s.clone() })?;
                            self.said.push(format!("Nicht gesendet: Ein Guthaben dieser Zahlung ging anderswo hinaus. {} sind noch im Tresor. Noch einmal senden: send-chain {}", format_amount(s.amount), s.id()));
                        }
                        Some(state) => {
                            self.turns(&s.hash, state)?;
                            self.said.push(format!("Über die Kette angekommen: {}", format_amount(s.amount)));
                        }
                        None => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// Was wurde aus dem festgelegten Guthaben? `None`: Es steht noch nicht fest.
    fn follow_coin(&mut self, s: &Sending, coin: OutPoint) -> Result<Option<State>, String> {
        match self.fate(coin, s.since)? {
            Fate::Open => return Ok(None),
            Fate::Lost => return Ok(Some(State::Unclear)),
            Fate::Spent(tx) => return Ok(Some(if self.direct.is_done_by(s, &tx) { State::Done } else { State::Unclear })),
            Fate::There => {}
        }
        let Some(tx) = s.sent.as_ref().filter(|_| s.state == State::Paying) else { return Ok(None) };
        // Noch nicht bestätigt: genau diese Bytes noch einmal.
        let _ = self.submit(tx);
        let others: Vec<_> = tx.inputs.iter().filter(|at| **at != coin).copied().collect();
        if others.is_empty() {
            return Ok(None);
        }
        let (seen, mut is_stuck) = (self.signer().utxos(&others)?, false);
        for at in others {
            if seen.coins.iter().any(|(p, _)| *p == at) {
                self.direct.missing.remove(&at);
                continue;
            }
            match self.fate(at, s.since)? {
                Fate::Spent(tx) if tx.inputs.contains(&coin) => return Ok(None),
                Fate::Spent(_) => return Ok(Some(State::Back)),
                // Kommt es wieder, gilt die Zahlung doch noch. Also nie „nicht gesendet“, und neu nur mit dem festgelegten.
                Fate::Lost => is_stuck = true,
                Fate::There | Fate::Open => {}
            }
        }
        if !is_stuck {
            self.direct.stuck.remove(&s.hash);
        } else if self.direct.stuck.insert(s.hash) {
            self.said.push(format!("{} hängen fest: Ein Guthaben dieser Zahlung fehlt in der Blockchain und kann wiederkommen. Sende nicht neu, sondern nur so: send-chain {}", format_amount(s.amount), s.id()));
        }
        Ok(None)
    }

    fn fate(&mut self, at: OutPoint, since: u64) -> Result<Fate, String> {
        let seen = self.signer().utxos(&[at])?;
        if seen.unclear.contains(&at) {
            return Ok(Fate::Open);
        }
        if !seen.coins.is_empty() {
            self.direct.missing.remove(&at);
            return Ok(Fate::There);
        }
        let mut from = since.saturating_sub(LOOK_BACK);
        while from <= self.height {
            let text = (self.node)(&format!("spends {from} {}", hex::encode(point_bytes(&at))))?;
            let mut lines = text.lines();
            from = lines.next().and_then(|n| n.parse().ok()).filter(|n| *n > from).ok_or("Die Node antwortet unverständlich")?;
            for found in lines.map(read_found) {
                let found = found?;
                if found.tx.inputs.contains(&at) {
                    self.direct.missing.remove(&at);
                    let is_deep = self.height >= found.height + FREE_REORG;
                    return Ok(if is_deep { Fate::Spent(Box::new(found.tx)) } else { Fate::Open });
                }
            }
        }
        // Weder da noch ausgegeben: Seine Herkunft ist umgeschrieben. Meist kommt sie zurück.
        let since = *self.direct.missing.entry(at).or_insert(self.height);
        Ok(if self.height >= since + FREE_REORG { Fate::Lost } else { Fate::Open })
    }

    /// Antwort auf unsere Frage nach einer Karte.
    pub(super) fn got_box(&mut self, i: usize, number: Bytes32, card: Option<Box<[u8; SEALED_CARD]>>) {
        let line = self.entries[i].secret;
        let asked = |a: &&mut Attempt| matches!(a.step, Step::Asked { secret, number: n, .. } if secret == line && n == number);
        for a in self.direct.attempts.iter_mut().filter(asked) {
            if let Step::Asked { host, number, .. } = a.step {
                a.step = Step::Answered { host, number, card: card.clone() };
            }
        }
    }

    // -- Päckchen --------------------------------------------------------

    /// Zu einer Sperre, die es gibt. Beim Vermittler auch auf die Platte, in dieselbe Transaktion wie der Auftrag.
    pub(super) fn keep_parcel(&mut self, hash: Hash, parcel: Box<Parcel>) {
        if self.direct.parcels.contains_key(&hash) {
            return;
        }
        if self.hosting {
            self.vault.put(&parcel_record(&hash), parcel.to_vec());
        }
        self.direct.parcels.insert(hash, parcel);
    }

    pub(super) fn has_parcel(&self, hash: &Hash) -> bool {
        self.direct.parcels.contains_key(hash)
    }

    /// Räumt weg, wozu es keine Sperre mehr gibt.
    pub(super) fn forget_parcels(&mut self, used: &HashSet<Hash>) {
        let direct = &self.direct;
        let is_open = |hash: &Hash| direct.list.get(hash).is_some_and(|s| s.state == State::Locked);
        let old: Vec<_> = direct.parcels.keys().filter(|h| !used.contains(*h) && !direct.wishes(h) && !is_open(h)).copied().collect();
        for hash in old {
            self.direct.parcels.remove(&hash);
            if self.hosting {
                self.vault.remove(&parcel_record(&hash));
            }
        }
    }

    pub(super) fn got_parcel(&mut self, i: usize, hash: Hash, parcel: Option<Box<Parcel>>) {
        let e = &mut self.entries[i];
        if let Some(answered) = e.asked_parcels.get_mut(&hash) {
            *answered = true;
        }
        let Some(parcel) = parcel else { return };
        if e.has(&hash) {
            return self.keep_parcel(hash, parcel);
        }
        let most = e.channel.as_ref().map_or(0, |c| c.room());
        e.wrapped.retain(|(h, _)| *h != hash);
        e.wrapped.push_back((hash, parcel));
        e.wrapped.drain(..e.wrapped.len().saturating_sub(most));
    }

    pub(super) fn show_parcel(&mut self, i: usize, hash: Hash) {
        let e = &mut self.entries[i];
        let parcel = self.direct.parcels.get(&hash).filter(|_| e.has(&hash) && e.paces.parcels.allows(100, Duration::from_secs(1))).cloned();
        e.send(Packet::Parcel(hash, parcel));
    }

    /// Die Gegenseite kennt Päckchen. Vielleicht ging mit der alten Verbindung eines verloren.
    pub(super) fn knows_boxes(&mut self, i: usize) {
        let e = &mut self.entries[i];
        e.boxes = true;
        let me = e.channel.as_ref().map(|c| c.me());
        // Was hier hereinkam, kennt sie schon. Auch was nur vorgeschlagen ist, steht als Auftrag da.
        let theirs: HashSet<_> = e.locks().filter(|l| Some(l.from) != me).map(|l| l.hash).collect();
        let hashes: Vec<_> = e.tasks.iter().map(|t| t.order.hash).filter(|h| !theirs.contains(h)).collect();
        for hash in hashes {
            if let Some(parcel) = self.direct.parcels.get(&hash) {
                self.entries[i].send(Packet::Parcel(hash, Some(parcel.clone())));
            }
        }
        self.direct.stocked_at = 0;
    }

    // -- Empfänger -------------------------------------------------------

    /// Geht diese Sperre an eines unserer Postfächer? Sie ist von beiden unterschrieben, jeder Versuch kostet den Absender
    /// also gebundenes Geld. Abgelehnt wird immer gleich und ohne Grund. `None`: Es ist keines von uns.
    pub(super) fn takes(&mut self, i: usize, l: &Locked, in_time: bool) -> Result<Option<Taken>, String> {
        let e = &self.entries[i];
        if self.hosting {
            return Ok(None);
        }
        // Nach dem Verbinden weist sich ein Vermittler erst aus, wenn der Abgleich fertig ist. Vorher wissen wir nicht, ob es
        // eines unserer Postfächer ist, und lehnten nach einer alten Kopie zu Unrecht ab.
        let Some(host) = e.host else { return Ok((e.boxes && e.hosts == Some(true)).then_some(Taken::Waits)) };
        let order = e.tasks.iter().map(|t| &t.order).chain(&e.announced).find(|o| o.hash == l.hash).copied();
        let Some(order) = order.filter(|o| o.to.host == host) else { return Ok(None) };
        let Some(index) = self.own_box(&host, &order.to.alias) else { return Ok(None) };
        let is_mine = self.direct.list.contains_key(&l.hash) || self.entries.iter().any(|e| e.tasks.iter().any(|t| t.own && t.order.hash == l.hash));
        if self.direct.off || !in_time || is_mine || order.amount < LEAST || l.amount < order.amount {
            return Ok(Some(Taken::No));
        }
        // Kam der Stand mit der Sperre aus einem Abgleich, liegt es noch bei der Leitung.
        if let Some(at) = self.entries[i].wrapped.iter().position(|(h, _)| *h == l.hash) {
            let (hash, parcel) = self.entries[i].wrapped.remove(at).expect("eben gefunden");
            self.keep_parcel(hash, parcel);
        }
        let Some(parcel) = self.direct.parcels.get(&l.hash) else {
            // Nach einer alten Kopie fehlt es, und vielleicht haben wir den Code schon gezeigt. Also erst fragen.
            let e = &mut self.entries[i];
            let answered = e.asked_parcels.get(&l.hash).copied();
            if answered.is_none() && e.boxes {
                e.asked_parcels.insert(l.hash, false);
                e.send(Packet::AskParcel(l.hash));
            }
            return Ok(Some(if answered == Some(true) || !e.boxes { Taken::No } else { Taken::Waits }));
        };
        let address = self.wallet.address_at(Own::long(index));
        let code = self.wallet.mailbox(index).unwrap(self.params.network_id, parcel, &address, order.amount, &l.hash);
        let Some(code) = code else { return Ok(Some(Taken::No)) };
        // Ab hier gilt alles, was für Rechnungen gilt.
        Bill::taken(code, order.amount).save(&mut self.vault, &self.wallet)?;
        self.history.add_small(&mut self.vault, &self.wallet, order.amount);
        Ok(Some(Taken::Yes(code)))
    }

    /// Welche unserer Adressen hat bei diesem Vermittler diese Nummer?
    fn own_box(&mut self, host: &Bytes32, number: &Bytes32) -> Option<u32> {
        let found = |d: &Direct| d.numbers.get(number).filter(|(h, _)| h == host).map(|(_, i)| *i);
        if let Some(index) = found(&self.direct) {
            return Some(index);
        }
        let book = Book::open(&self.wallet_dir.join("wallet.txt")).ok()?;
        self.count_boxes(&book, host);
        found(&self.direct)
    }

    fn count_boxes(&mut self, book: &Book, host: &Bytes32) {
        let all = book.boxes().count();
        let done = self.direct.counted.insert(*host, all).unwrap_or(0);
        self.direct.numbers.extend(book.boxes().skip(done).map(|(i, secret)| (mailbox::number(&secret, host), (*host, i))));
    }

    /// Legt Karten auf Vorrat ab.
    pub(super) fn tend_boxes(&mut self) -> Fatal {
        let is_new = std::mem::replace(&mut self.direct.stocked_at, self.height) != self.height;
        if self.hosting || self.direct.off || !is_new && self.direct.restock.is_none_or(|at| at > Instant::now()) {
            return Ok(());
        }
        let mut lines: BTreeMap<Bytes32, usize> = BTreeMap::new();
        for (i, e) in self.entries.iter().enumerate().filter(|(_, e)| e.boxes && e.is_ready()) {
            let Some(host) = e.host else { continue };
            // Alle Karten über denselben Kanal, sonst verschwänden später nur manche.
            if !self.has_channel(&host) || self.direct.racks[&host].door == self.root_door(i) {
                lines.entry(host).or_insert(i);
            }
        }
        if lines.is_empty() {
            self.direct.stocked_at = 0;
            return Ok(());
        }
        let Ok(book) = self.checked_book() else { return Ok(()) };
        let is_due = self.direct.restock.is_some_and(|at| at <= Instant::now());
        let mut is_short = false;
        for (host, i) in lines {
            self.count_boxes(&book, &host);
            let (is_home, door) = (self.has_channel(&host), self.root_door(i));
            let rack = self.direct.racks.entry(host).or_default();
            if !is_home {
                // Mit dem alten Kanal gingen dort auch die Karten.
                rack.door = door;
                rack.shelves.values_mut().filter(|s| s.state == Shelved::Held).for_each(|s| s.state = Shelved::Sent);
            }
            let shelves = &mut rack.shelves;
            let missing = missing(shelves, book.shown(), book.next(), book.boxes().count() as u32);
            if missing.is_empty() {
                continue;
            }
            // Beim ersten Mal in einem Kanal verrät es nichts, und im Testnetz im Haus wartet niemand gern.
            if is_home && !is_due && self.params.name != "regtest" {
                is_short = true;
                continue;
            }
            let mut turn = shelves.values().map(|s| s.turn).max().unwrap_or(0);
            let mut cards = vec![];
            for index in missing {
                let secret = self.wallet.mailbox(index).secret;
                let Some(blob) = self.wallet.card(index).seal(&secret, &host) else { continue };
                turn += 1;
                let shown = shelves.get(&index).is_some_and(|s| s.shown);
                shelves.insert(index, Shelf { state: Shelved::Sent, shown, turn });
                cards.push(Deposit { stem: mailbox::stem(&secret, &host), owner: self.wallet.box_owner(index, &host), blob });
            }
            // Was der Vermittler nicht mehr aufhebt, vergessen wir auch.
            while shelves.len() > MAX_CARDS {
                let oldest = shelves.iter().min_by_key(|(_, s)| s.turn).map(|(i, _)| *i).expect("nicht leer");
                shelves.remove(&oldest);
            }
            cards.chunks(MAX_BUNDLE).for_each(|c| self.entries[i].send(Packet::Stock(c.to_vec())));
            self.save_shelves(&host)?;
        }
        if is_due {
            self.direct.restock = None;
        }
        if is_short && self.direct.restock.is_none() {
            let wait = u64::from_le_bytes(random()?[..8].try_into().expect("acht Bytes")) % RESTOCK;
            self.direct.restock = Some(Instant::now() + Duration::from_secs(wait));
        }
        Ok(())
    }

    fn root_door(&self, i: usize) -> Bytes32 {
        self.entries[self.root_of(i).unwrap_or(i)].door
    }

    /// Gibt es den Kanal noch, über den die Karten zu diesem Vermittler kamen? Auch ohne Leitung.
    fn has_channel(&self, host: &Bytes32) -> bool {
        let root = self.direct.racks.get(host).and_then(|r| self.entries.by_door(&r.door));
        root.is_some_and(|i| Self::kin(&self.entries[i].secret).iter().any(|s| self.entries.find(s).is_some_and(|i| self.entries[i].is_alive())))
    }

    fn save_shelves(&mut self, host: &Bytes32) -> Fatal {
        if let Some(rack) = self.direct.racks.get(host) {
            self.vault.put(&format!("{}.boxes", hex::encode(host)), seal::close(&self.wallet, STOCK, &put_rack(rack))?);
        }
        Ok(())
    }

    /// Der Vermittler hat Karten abgelegt oder nicht.
    pub(super) fn stocked(&mut self, i: usize, list: Vec<(Bytes32, bool)>) -> Fatal {
        let Some(host) = self.entries[i].host.filter(|_| !self.hosting) else { return Ok(()) };
        for (number, is_held) in list {
            let Some((_, index)) = self.direct.numbers.get(&number).filter(|(h, _)| *h == host) else { continue };
            if let Some(s) = self.direct.racks.get_mut(&host).and_then(|r| r.shelves.get_mut(index)) {
                s.state = if is_held { Shelved::Held } else { Shelved::Taken };
            }
        }
        self.save_shelves(&host)
    }

    /// Der Text zum Weitergeben. Den langen gibt es erst, wenn der Vermittler die Karte bestätigt hat, und nur, solange es
    /// dort einen Kanal gibt.
    pub(super) fn show_address(&mut self, is_new: bool) -> Result<Result<String, String>, String> {
        if let Err(why) = self.own_address(if is_new { "address new" } else { "address" }) {
            return Ok(Err(why));
        }
        let book = match self.checked_book() {
            Ok(book) => book,
            Err(why) => return Ok(Err(why)),
        };
        self.direct.stocked_at = 0;
        let index = book.shown();
        let hosts = self.hosts_with(index);
        let Some(to) = book.receive_long(hosts.clone()) else {
            let short = book.receive().encode(self.params.address_prefix);
            return Ok(Ok(format!("Hier kommt Geld nur über die Kette an, sofort geht mit dieser Adresse noch nicht:\n{short}")));
        };
        self.has_shown(index, &hosts)?;
        Ok(Ok(format!("Adresse, hier kommt Geld sofort an, solange dieses Programm läuft:\n{}", to.encode(self.params.address_prefix))))
    }

    /// Die lange Form der angezeigten Adresse, oder nichts, solange dort nichts sofort ankommt. `short`: was die Node zeigt.
    pub(super) fn front(&mut self, short: &str) -> Result<Reply, String> {
        if self.direct.front.as_ref().is_none_or(|(s, ..)| s != short) {
            let Ok(book) = self.checked_book() else { return Ok(Ok(String::new())) };
            self.direct.front = book.receive_long(vec![[0; 32]]).filter(|_| book.receive().encode(self.params.address_prefix) == short).map(|to| (short.into(), book.shown(), to));
            self.direct.stocked_at = 0;
        }
        let Some((_, index, to)) = self.direct.front.clone() else { return Ok(Ok(String::new())) };
        let hosts = self.hosts_with(index);
        let secret = to.mailbox.as_ref().expect("eben so gebaut").secret;
        let Some(mailbox) = mailbox::Reach::new(secret, hosts.clone()) else { return Ok(Ok(String::new())) };
        self.has_shown(index, &hosts)?;
        Ok(Ok(Recipient { mailbox: Some(mailbox), ..to }.encode(self.params.address_prefix)))
    }

    /// Den Text mit diesen Vermittlern hat jetzt vielleicht jemand. Ihre Karten bleiben also liegen.
    fn has_shown(&mut self, index: u32, hosts: &[Bytes32]) -> Fatal {
        for host in hosts {
            let shelf = self.direct.racks.get_mut(host).and_then(|r| r.shelves.get_mut(&index));
            if shelf.is_some_and(|s| !std::mem::replace(&mut s.shown, true)) {
                self.save_shelves(host)?;
            }
        }
        Ok(())
    }

    /// Bei diesen Vermittlern kommt über die Adresse `index` gerade etwas sofort an. Höchstens zwei.
    fn hosts_with(&self, index: u32) -> Vec<Bytes32> {
        let is_held = |r: &Rack| r.shelves.get(&index).is_some_and(|s| s.state == Shelved::Held);
        let mut hosts: Vec<_> = self.direct.racks.iter().filter(|(h, r)| !self.direct.off && is_held(r) && self.has_channel(h)).map(|(h, _)| *h).collect();
        // Zuerst, wer gerade da ist, dann der jüngste. Der Zahlende versucht sie in dieser Reihenfolge.
        let rank = |host: &Bytes32| {
            let is_there = self.entries.iter().any(|e| e.host == Some(*host) && e.is_ready());
            (is_there, self.entries.by_door(&self.direct.racks[host].door).map_or(0, |i| self.entries[i].alive))
        };
        hosts.sort_by_key(|h| std::cmp::Reverse(rank(h)));
        hosts.truncate(2);
        hosts
    }

    /// Die Gegenseite kennt mehr als einen Stand, den wir nie sahen. Nach einem Abbruch ist es höchstens einer, also waren wir
    /// eine Kopie oder kommen aus den 24 Wörtern.
    pub(super) fn is_aged(&mut self, aged: bool) {
        if std::mem::replace(&mut self.direct.aged, aged) != aged {
            if aged { self.vault.put(AGED, vec![1]) } else { self.vault.remove(AGED) }
        }
    }

    pub(super) fn switch_receiving(&mut self, on: bool) -> String {
        self.direct.off = !on;
        self.direct.stocked_at = 0;
        if on {
            self.vault.remove(SWITCH);
            "Zahlungen an deine Adresse kommen jetzt sofort an".into()
        } else {
            self.vault.put(SWITCH, vec![1]);
            "Zahlungen an deine Adresse kommen jetzt nur über die Kette an".into()
        }
    }

    // -- Vermittler ------------------------------------------------------

    /// Unter diesem Namen liegen die Karten dieses Kunden: der Name seines ersten Kanals.
    fn customer(&self, i: usize) -> String {
        self.entries[self.root_of(i).unwrap_or(i)].id()
    }

    pub(super) fn stock(&mut self, i: usize, cards: Vec<Deposit>) -> Fatal {
        if !self.hosting || !self.entries[i].is_open() || !self.entries[i].paces.bundles.allows(20, Duration::from_secs(60)) {
            return Ok(());
        }
        let (customer, mut done) = (self.customer(i), vec![]);
        for card in cards {
            done.push((card.number(), self.direct.cards.put(&mut self.vault, &customer, &card, crate::ledger::now())?));
        }
        self.entries[i].send(Packet::Stocked(done));
        Ok(())
    }

    pub(super) fn show_box(&mut self, i: usize, number: Bytes32) {
        let may_ask = self.hosting && self.entries[i].is_open() && self.entries[i].paces.cards.allows(20, Duration::from_secs(10));
        let card = if may_ask { self.direct.cards.find(&self.vault, &number) } else { None };
        self.entries[i].send(Packet::Box(number, card));
    }

    /// Leitung des Kunden, dem dieses Postfach gehört.
    pub(super) fn box_line(&self, number: &Bytes32) -> Option<Bytes32> {
        let door = hex::decode(self.direct.cards.customer(number)?).ok()?.try_into().ok()?;
        Some(self.entries[self.entries.by_door(&door)?].secret)
    }

    /// Geht die Zahlung an ein Postfach? Solche warten nie auf ihren Empfänger: Der Zahlende will Bescheid wissen und
    /// notfalls über die Kette zahlen.
    pub(super) fn is_direct(&self, order: &Order) -> bool {
        self.has_parcel(&order.hash) || self.direct.cards.customer(&order.to.alias).is_some()
    }

    fn payer(&self, i: usize, order: &Order) -> (Bytes32, Bytes32) {
        (self.entries[self.root_of(i).unwrap_or(i)].secret, order.to.alias)
    }

    /// Wurden aus Kanal `i` schon zu viele Zahlungen an dieses Postfach abgelehnt?
    pub(super) fn is_tired(&self, i: usize, order: &Order) -> bool {
        self.direct.refused.get(&self.payer(i, order)).is_some_and(|(n, since)| *n >= MAX_REFUSED && since.elapsed() < REFUSED_FOR)
    }

    pub(super) fn note_refusal(&mut self, i: usize, hash: &Hash) {
        let order = self.entries[i].tasks.iter().find(|t| t.order.hash == *hash).map(|t| t.order);
        let Some(order) = order.filter(|o| self.hosting && self.is_direct(o)) else { return };
        let who = self.payer(i, &order);
        self.direct.refused.retain(|_, (_, since)| since.elapsed() < REFUSED_FOR);
        self.direct.refused.entry(who).or_insert((0, Instant::now())).0 += 1;
    }

    pub(super) fn tidy_cards(&mut self) -> Fatal {
        if !self.hosting || std::mem::replace(&mut self.direct.tidied, self.height) == self.height {
            return Ok(());
        }
        let entries = &self.entries;
        let is_customer = |name: &str| {
            let root = hex::decode(name).ok().and_then(|d| entries.by_door(&d.try_into().ok()?));
            root.is_some_and(|i| Self::kin(&entries[i].secret).iter().any(|s| entries.find(s).is_some_and(|i| !entries[i].closed)))
        };
        self.direct.cards.tidy(&mut self.vault, is_customer, self.clock, YEAR)
    }
}

/// Welche Karten fehlen beim Vermittler? Die angezeigte Adresse, die nächsten und die letzten, deren Text jemand hat.
fn missing(shelves: &Shelves, shown: u32, next: u32, all: u32) -> Vec<u32> {
    let known = shelves.iter().rev().filter(|(_, s)| s.shown).take(SHOWN).map(|(i, _)| *i);
    let mut wanted: Vec<_> = known.chain([shown]).chain(next..next.saturating_add(AHEAD)).filter(|i| *i < all).collect();
    wanted.sort_unstable();
    wanted.dedup();
    // Gehört sie dort zu den ältesten, verdrängen die neuen sie bald.
    let is_old = |s: &Shelf| shelves.values().filter(|other| other.turn > s.turn).count() >= MAX_CARDS - 2 * AHEAD as usize + 8;
    let lacks = |i: &u32| shelves.get(i).is_none_or(|s| s.state == Shelved::Sent || s.state == Shelved::Held && is_old(s));
    wanted.retain(lacks);
    // Nachgelegt wird erst, wenn die Hälfte weg ist, sonst käme nach jeder Zahlung eine.
    let ahead = wanted.iter().filter(|i| **i >= next).count() as u32;
    if ahead < AHEAD / 2 && !wanted.iter().any(|i| *i < next) { vec![] } else { wanted }
}

/// Was in den gesicherten Aufträgen dieser Wallet unterwegs ist: Betrag, Hash und Päckchen.
#[cfg(test)]
pub fn parcels(vault: &Vault, wallet: &Wallet, params: &Params) -> Vec<(u64, Hash, Box<Parcel>)> {
    let read = |data: Vec<u8>| Sending::decode(&seal::open(wallet, KIND, &data)?, params);
    vault.all("sending").unwrap().into_iter().filter_map(|(_, data)| read(data)).filter_map(|s| Some((s.amount, s.hash, s.parcel?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sending(state: State) -> Sending {
        let wallet = Wallet::from_seed(&[7; 32]);
        let to = Recipient { address: wallet.address_at(Own::long(3)), mailbox: mailbox::Reach::new(wallet.mailbox(3).secret, vec![[1; 32]]) };
        let coin = OutPoint { txid: Hash([4; 32]), index: 2 };
        let tx = |inputs: Vec<OutPoint>, amount| Transaction { version: 1, height: 0, unlocks: inputs.iter().map(|_| vec![]).collect(), inputs, outputs: vec![TxOutput { amount: 9, to: wallet.address_at(Own::short(1)) }, TxOutput { amount, to: to.address }] };
        let sent = Some(tx(vec![coin], 100));
        Sending { hash: Hash([1; 32]), amount: 100, fee: 5, parcel: Some(Box::new([6; 1088])), door: [2; 32], number: 7, since: 8, at: 9, turn: 10, noted: true, coin: Some(coin), state, tag: Some([3; 16]), sent, to }
    }

    #[test]
    fn an_order_survives_the_disk() {
        let params = Params::regtest();
        for state in State::ALL {
            let full = sending(state);
            let bare = Sending { parcel: None, coin: None, tag: None, sent: None, ..full.clone() };
            for s in [full, bare] {
                let raw = s.encode(&params);
                assert!(Sending::decode(&raw, &params) == Some(s));
                assert!(Sending::decode(&raw[..raw.len() - 1], &params).is_none());
                assert!(Sending::decode(&[&raw[..], &[0]].concat(), &params).is_none());
            }
        }
    }

    /// Auch eine beschleunigte Fassung zählt, denn sie gibt dasselbe Guthaben aus. Alles andere war eine andere Zahlung.
    #[test]
    fn only_a_payment_with_the_pledged_coin_counts() {
        let s = sending(State::Paying);
        let tx = s.sent.clone().unwrap();
        assert!(s.is_paid_by(&tx));
        let mut faster = tx.clone();
        faster.outputs[0].amount -= 1;
        assert!(s.is_paid_by(&faster));
        let mut other = tx.clone();
        other.inputs[0].index += 1;
        assert!(!s.is_paid_by(&other), "ohne die Pflichtmünze");
        let mut less = tx;
        less.outputs[1].amount -= 1;
        assert!(!s.is_paid_by(&less), "anderer Betrag");
    }

    /// Zwei Aufträge mit demselben Guthaben darf es nicht geben. Käme es doch dazu, zählt eine Zahlung nur einmal, und nie für
    /// einen, der selbst nichts gesendet hat.
    #[test]
    fn a_payment_counts_for_one_order_only() {
        let s = sending(State::Paying);
        let tx = s.sent.clone().unwrap();
        let mut all = Direct::default();
        all.list.insert(s.hash, s.clone());
        assert!(all.is_done_by(&s, &tx));
        for state in State::ALL {
            assert_eq!(all.is_done_by(&Sending { state, ..s.clone() }, &tx), state == State::Paying);
        }
        let twin = Hash([2; 32]);
        all.list.insert(twin, Sending { hash: twin, ..s.clone() });
        assert!(all.is_done_by(&s, &tx));
        all.list.insert(twin, Sending { hash: twin, state: State::Done, ..s.clone() });
        assert!(!all.is_done_by(&s, &tx));
    }

    /// Alle im selben Block angelegt, und die Hashes laufen gegen die Reihenfolge.
    #[test]
    fn what_was_over_first_is_forgotten_first() {
        let made = |n: usize, state| Sending { hash: Hash([200 - n as u8; 32]), noted: false, ..sending(state) };
        let mut all = Direct::default();
        let (slow, lost) = (made(0, State::Locked), made(1, State::Locked));
        assert!(all.note(slow.clone()).is_empty() && all.note(lost.clone()).is_empty());
        for n in 2..MAX_OLD + 2 {
            assert!(all.note(made(n, State::Arrived)).is_empty());
        }
        // Erst jetzt fertig, also der jüngste. Vergessen wird der, der zuerst fertig war.
        assert_eq!(all.note(Sending { state: State::Done, ..slow.clone() }), [made(2, State::Arrived).hash]);
        // Ungeklärt bleibt stehen und verdrängt niemanden, egal wie viele noch kommen.
        assert!(all.note(Sending { state: State::Unclear, ..lost.clone() }).is_empty());
        for n in MAX_OLD + 2..2 * MAX_OLD + 1 {
            assert_eq!(all.note(made(n, State::Arrived)), [made(n + 1 - MAX_OLD, State::Arrived).hash]);
        }
        assert!(all.list.contains_key(&slow.hash) && all.list.contains_key(&lost.hash));
        // Weggelegt zählt es wie jedes andere, von da an.
        assert_eq!(all.note(Sending { state: State::Unclear, noted: true, ..lost.clone() }), [slow.hash]);
        assert!(all.list.contains_key(&lost.hash));
        assert_eq!(all.list.len(), MAX_OLD);
    }

    #[test]
    fn a_wished_coin_is_taken() {
        let s = sending(State::Locked);
        let mut all = Direct::default();
        let step = Step::Wished { hash: s.hash, coin: s.coin, fee: 0 };
        all.attempts.push_back(Attempt { to: s.to, amount: 1, click: Click::new(None, None, None), step });
        assert_eq!(all.pledged(), HashSet::from([s.coin.unwrap()]));
    }

    #[test]
    fn the_shelf_keeps_what_others_may_still_use() {
        let mut shelves = Shelves::new();
        let mut turn = 0;
        // Wie ein Kunde, der tausend Adressen nacheinander weitergibt.
        for shown in 0..1_000 {
            for index in missing(&shelves, shown, shown + 1, 10_000) {
                turn += 1;
                let old = shelves.get(&index).is_some_and(|s| s.shown);
                shelves.insert(index, Shelf { state: Shelved::Held, shown: old, turn });
            }
            while shelves.len() > MAX_CARDS {
                let oldest = shelves.iter().min_by_key(|(_, s)| s.turn).map(|(i, _)| *i).unwrap();
                shelves.remove(&oldest);
            }
            shelves.get_mut(&shown).expect("die angezeigte liegt da").shown = true;
            for index in shown.saturating_sub(SHOWN as u32 - 1)..=shown {
                assert!(shelves.contains_key(&index), "{index} fehlt bei {shown}");
            }
        }
        // Eine besetzte Nummer versuchen wir nicht noch einmal.
        shelves.insert(1_000, Shelf { state: Shelved::Taken, shown: false, turn });
        assert!(!missing(&shelves, 1_000, 1_001, 10_000).contains(&1_000));
        let rack = Rack { door: [3; 32], shelves };
        assert!(read_rack(&put_rack(&rack)).is_some_and(|r| r.door == rack.door && r.shelves.len() == rack.shelves.len()));
    }

    /// Die Wallet schließt erst nach Ablauf der Sperre von selbst, und dann beginnt die Wartezeit des Kanals.
    #[test]
    fn the_last_day_includes_closing_the_channel() {
        let (delay, day) = (Params::testnet().channel_delay, 86_400);
        let expiry = last_call(delay) + crate::channel::hop(delay);
        assert!(back_by(delay) >= expiry + crate::channel::MARGIN + u64::from(delay));
        assert_eq!(days_left(delay, 1_000, 1_000), 13);
        assert_eq!(days_left(delay, 1_000, 1_000 + 12 * day), 1);
        assert_eq!(days_left(delay, 1_000, 1_000 + 40 * day), 1, "bei vollen Blöcken dauert es länger");
    }
}
