//! Sofort bezahlen: Kanäle speichern und mit der Gegenseite abgleichen. Vorerst nur im
//! lokalen Testnetz (regtest).
//!
//! Läuft auf der Seite der Wallet, denn jede Zahlung braucht den Schlüssel. Die Node
//! liefert nur Auskünfte und verschickt fertige Zahlungen. Mit der Gegenseite reden wir
//! direkt und verschlüsselt (siehe `link`), Fremde kommen über die Anmeldung nicht hinaus.
//!
//! Eiserne Regel: Erst liegt der neue Stand sicher auf der Platte, dann erfährt jemand davon, ob
//! Gegenseite, Node oder Nutzer. Deshalb sammeln alle Funktionen hier nur, was zu sichern und zu sagen
//! ist, und `commit` erledigt beides in dieser Reihenfolge, für viele Nachrichten auf einmal. Klappt das
//! Speichern nicht, hört das Programm auf.

mod atlas;
mod cards;
mod desk;
mod direct;
mod host;
mod link;
mod load;
pub(crate) mod moves;
mod noise;
mod paid;
pub mod payout;
mod pocket;
mod post;
mod roster;
mod route;
mod safe;
mod service;
mod team;
mod vault;
mod watch;
mod wire;

use crate::channel::{Bid, Card, Change, Channel, Deal, FINAL, MAX_CHANGES, MAX_LOCKED, MAX_ROOM, Message, Opening, PATIENT, Purse, Rival, funding};
use crate::codec::{DecodeError, Reader};
use crate::coins::{Utxo, point_bytes, read_point};
use crate::conditions::{KeyId, Part, is_split, secrets_in, update_in};
use crate::book::Book;
use crate::crypto::{Address, Hash, KeyPair, sha256, tagged_hash};
use crate::dial::{Links, Target};
use crate::ledger::{format_amount, now};
use crate::mailbox::{Parcel, SEALED_CARD};
use crate::params::{FREE_REORG, Params};
use crate::signer::{Found, Purse as Coins, Signer, Spot, read_found, read_tx};
use crate::types::{OutPoint, Transaction, TxOutput};
use crate::wallet::{Funds, Key, Slot, Wallet, is_mature};
use crate::words::typed_amount;
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use link::{Doors, HostKey, Link, Listener, Pass};
pub use desk::{Desk, split_hosts};
pub use service::{Service, Setup, USE_CHAIN};
use atlas::{Atlas, Badge, Page, Pace};
use cards::Deposit;
use post::{Receiver, Sender, post};
use roster::{Reader as Asks, Roster, Round};
use route::{Invoice, MAX_HOSTS, MAX_REACH, Order, Payment, Task};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};
use team::{Joined, Offer, Seat, Step, Team, Ticket};
use vault::Vault;
use watch::{MAX_BLOB, Place, Watchlist};

type Bytes32 = [u8; 32];
/// Nummern von Vermittlern, und wie viele Gastgeber es bis zu ihnen sind.
type Known = BTreeMap<Bytes32, u8>;

const HEADER: &[u8] = b"marbles-instant-v3\n";
/// Pause zwischen zwei Versuchen, die Gegenseite zu erreichen.
const RETRY: Duration = Duration::from_secs(3);
const LOOK_AT_CHAIN: Duration = Duration::from_secs(1);
/// Mit sehr vielen Kanälen dauert das. Dann seltener, damit neun Zehntel der Zeit für Zahlungen bleiben. Alle Fristen
/// zählen in Blöcken, da machen ein paar Sekunden nichts aus.
const SELDOM_ENOUGH: Duration = Duration::from_secs(10);
/// Ab so vielen Kanälen lohnt es sich, seltener alle durchzusehen.
const MANY: usize = 1_000;
/// Nach so vielen Einzahlungen fragen wir die Node auf einmal.
const MAX_LOOK: usize = 100;
const PING: Duration = Duration::from_secs(15);
/// So weit vor der letzten Sichtung suchen wir in der Kette, falls Blöcke ersetzt wurden.
const LOOK_BACK: u64 = 100;
/// Nachgelegt wird aus einem Guthaben, das mindestens so groß ist.
const MIN_PURSE: u64 = 100_000;
/// So viele Ereignisse verarbeiten wir, bevor wir wieder alle Kanäle durchsehen.
const MAX_AT_ONCE: usize = 64;
/// So viele Aufträge passen in ein Paket.
const MAX_ORDERS: usize = 100;
/// So viele Blöcke merken wir uns eine Zahlung, die nicht bestätigt wird. Auch bei langsamer Uhr länger als
/// jede Wartezeit, sonst fingen wir mit dem Gebot wieder von vorn an.
const MAX_PUSH: u64 = 100_000;

/// Eine Zahlung, die auf der Kette ankommen muss.
struct Push {
    /// Höhe beim ersten Versuch.
    since: u64,
    money: Option<FeeCoin>,
    /// Kennungen unserer eigenen Fassungen.
    sent: Vec<Hash>,
    /// Seit welcher Höhe uns im Wartebereich etwas im Weg ist.
    rival: Option<u64>,
}

#[derive(Clone)]
struct FeeCoin {
    at: OutPoint,
    output: TxOutput,
    slot: Rc<Slot>,
    change: Address,
}

impl FeeCoin {
    fn purse(&self, waited: u64) -> Purse<'_> {
        Purse { at: self.at, output: self.output, conditions: &self.slot.conditions, key: &self.slot.everyday, change: self.change, bid: Bid { waited, stake: 0 } }
    }
}

const NO_DEPOSIT: &str = "Die zugesagte Einzahlung gibt es nicht";
const NO_CHANNEL: &str = "Dafür gibt es keinen offenen Kanal mit genug Guthaben";

/// Was zwischen den beiden Wallets hin- und hergeht.
#[derive(Debug, Clone)]
enum Packet {
    Ping,
    /// Der Eröffnende fragt nach der Karte des Einladenden.
    AskCard,
    Card(Card),
    /// Karte des Eröffnenden, Betrag, was gelten soll, geplante Einzahlung, erste Unterschrift.
    Fund(Box<Card>, u64, Deal, OutPoint, Part),
    /// Die Gegenunterschrift. Erst danach geht die Einzahlung hinaus.
    Start(Part),
    Channel(Message),
    /// Geht jedem `Lock` voraus: wohin die Zahlungen sollen.
    Orders(Vec<Order>),
    /// An Kunden: Wen erreichen wir mit wie vielen Gastgebern dazwischen? Nur was neu ist, 0 heißt nicht mehr.
    Reach(Vec<(Bytes32, u8)>),
    /// Geht `Role` voraus: Der Absender kennt Ersatzschlüssel für Kanäle. Bis 0.7.0 liest sich das wie
    /// `Role(false)`, und gleich danach kommt die richtige Antwort.
    Backs,
    /// Steht am Anfang jeder Leitung: Ist der Absender selbst Vermittler?
    Role(bool),
    /// Unsere Nummer als Vermittler, bewiesen für diesen Kanal, siehe `atlas`.
    Badge(Badge),
    /// Unter Vermittlern: Wer hat mit wem Kanäle?
    Page(Arc<Page>),
    /// Verschlüsselter Stand zum Bewachen.
    Watch(Place, Vec<u8>),
    /// Vom Wächter an den Besitzer: was er schon hat.
    Held(Place, Vec<u8>),
    /// Der Wächter hat alles gezeigt und nimmt Neues an.
    Guards,
    Unwatch(Place),
    /// Fragt den Vermittler nach unserem Päckchen, siehe `safe`.
    AskSafe(Bytes32),
    /// Seine Antwort. Leer: Er hat keines.
    Safe(Vec<u8>),
    /// Hebt dieses Päckchen für uns auf.
    Keep(Bytes32, Vec<u8>),
    /// Der Empfänger dieser Zahlung ist gerade nicht da, der Vermittler hebt sie so lange auf.
    Waits(Hash),
    /// Angebot für einen Platz in einer Gruppe, siehe `team`. Nur an Wallets ab 0.6.0.
    AskMember(Offer),
    /// Zusage: Karte, Hash des Räumungscodes, erste Unterschrift.
    Member(Card, Hash, Part),
    /// Der fertige Platz mit allem, was man zum Nachprüfen braucht.
    Place(Box<Ticket>),
    /// Ein Räumungscode. Der Platz gehört damit dem Vermittler.
    Code(Bytes32),
    /// Der Kunde braucht einen größeren Platz.
    Room,
    /// Der Kunde hat eine Rechnung geschrieben. Darin steht diese Zahl, siehe `Hint`.
    Expects(Bytes32),
    /// Geht wie `Backs` vor `Role` hinaus: Der Absender kennt die Pakete darunter. Ohne das bekommt er keines davon, denn ein
    /// unbekanntes Paket beendet die Leitung.
    Boxes,
    /// Der Kunde legt Karten ab, siehe `cards`.
    Stock(Vec<Deposit>),
    /// Zu jeder Nummer: Liegt sie jetzt da?
    Stocked(Vec<(Bytes32, bool)>),
    /// Fragt nach der Karte mit dieser Nummer.
    AskBox(Bytes32),
    Box(Bytes32, Option<Box<[u8; SEALED_CARD]>>),
    /// Geht jedem `Orders` voraus, in dem es gebraucht wird. Leer: Wir haben keines.
    Parcel(Hash, Option<Box<Parcel>>),
    AskParcel(Hash),
}

/// Eines von fester Länge oder keines.
fn put_maybe(b: &mut Vec<u8>, data: Option<&[u8]>) {
    b.push(data.is_some().into());
    b.extend(data.unwrap_or_default());
}

fn read_maybe<const N: usize>(r: &mut Reader) -> Result<Option<Box<[u8; N]>>, DecodeError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(Box::new(r.array()?))),
        _ => Err(DecodeError),
    }
}

fn put_part(b: &mut Vec<u8>, part: &Part) {
    b.push(part.0);
    b.extend((part.1.len() as u32).to_le_bytes());
    b.extend(&part.1);
}

fn read_part(r: &mut Reader) -> Result<Part, DecodeError> {
    let place = r.u8()?;
    let len = r.count(1)?;
    Ok((place, r.bytes(len)?.to_vec()))
}

/// Der Räumungscode ist nie dabei, den legt der Kunde fest.
fn put_deal(b: &mut Vec<u8>, deal: &Deal) {
    b.extend(deal.delay.to_le_bytes());
    b.extend(deal.room.to_le_bytes());
}

fn read_deal(r: &mut Reader) -> Result<Deal, DecodeError> {
    Ok(Deal { delay: r.u32()?, room: u16::from_le_bytes(r.array()?), code: None })
}

fn read_safe(r: &mut Reader) -> Result<Vec<u8>, DecodeError> {
    let len = Some(r.count(1)?).filter(|n| *n <= safe::MAX_SAFE).ok_or(DecodeError)?;
    Ok(r.bytes(len)?.to_vec())
}

impl Packet {
    fn encode(&self) -> Vec<u8> {
        let mut b = vec![];
        match self {
            Packet::Ping => b.push(0),
            Packet::AskCard => b.push(1),
            Packet::Card(card) => {
                b.push(2);
                b.extend(card.encode());
            }
            Packet::Fund(card, amount, deal, at, part) => {
                b.push(3);
                b.extend(card.encode());
                b.extend(amount.to_le_bytes());
                put_deal(&mut b, deal);
                b.extend(point_bytes(at));
                put_part(&mut b, part);
            }
            Packet::Start(part) => {
                b.push(4);
                put_part(&mut b, part);
            }
            Packet::Channel(message) => {
                b.push(5);
                message.put(&mut b);
            }
            Packet::Orders(orders) => {
                b.push(6);
                b.extend((orders.len() as u32).to_le_bytes());
                orders.iter().for_each(|o| o.put(&mut b));
            }
            Packet::Reach(list) => {
                b.push(7);
                b.extend((list.len() as u32).to_le_bytes());
                for (host, count) in list {
                    b.extend(host);
                    b.push(*count);
                }
            }
            Packet::Watch(place, blob) | Packet::Held(place, blob) => {
                b.push(if matches!(self, Packet::Watch(..)) { 8 } else { 11 });
                b.extend(place);
                b.extend((blob.len() as u32).to_le_bytes());
                b.extend(blob);
            }
            Packet::Guards => b.push(9),
            Packet::Unwatch(place) => {
                b.push(10);
                b.extend(place);
            }
            Packet::AskSafe(number) => {
                b.push(12);
                b.extend(number);
            }
            Packet::Safe(blob) => {
                b.push(13);
                b.extend((blob.len() as u32).to_le_bytes());
                b.extend(blob);
            }
            Packet::Keep(number, blob) => {
                b.push(14);
                b.extend(number);
                b.extend((blob.len() as u32).to_le_bytes());
                b.extend(blob);
            }
            Packet::Waits(hash) => {
                b.push(15);
                b.extend(hash.0);
            }
            Packet::AskMember(offer) => {
                b.push(16);
                offer.put(&mut b);
            }
            Packet::Member(card, code, part) => {
                b.push(17);
                b.extend(card.encode());
                b.extend(code.0);
                put_part(&mut b, part);
            }
            Packet::Place(ticket) => {
                b.push(18);
                ticket.put(&mut b);
            }
            Packet::Code(code) => {
                b.push(19);
                b.extend(code);
            }
            Packet::Room => b.push(20),
            Packet::Role(hosts) => b.extend([21, u8::from(*hosts)]),
            Packet::Backs => b.extend([21, 2]),
            Packet::Badge(badge) => {
                b.push(22);
                badge.put(&mut b);
            }
            Packet::Page(page) => {
                b.push(23);
                page.put(&mut b);
            }
            Packet::Expects(alias) => {
                b.push(24);
                b.extend(alias);
            }
            Packet::Boxes => b.extend([21, 3]),
            Packet::Stock(cards) => {
                b.push(25);
                b.extend((cards.len() as u32).to_le_bytes());
                cards.iter().for_each(|c| c.put(&mut b));
            }
            Packet::Stocked(list) => {
                b.push(26);
                b.extend((list.len() as u32).to_le_bytes());
                for (number, is_held) in list {
                    b.extend(number);
                    b.push((*is_held).into());
                }
            }
            Packet::AskBox(number) => {
                b.push(27);
                b.extend(number);
            }
            Packet::Box(number, card) => {
                b.push(28);
                b.extend(number);
                put_maybe(&mut b, card.as_ref().map(|c| &c[..]));
            }
            Packet::Parcel(hash, parcel) => {
                b.push(29);
                b.extend(hash.0);
                put_maybe(&mut b, parcel.as_ref().map(|p| &p[..]));
            }
            Packet::AskParcel(hash) => {
                b.push(30);
                b.extend(hash.0);
            }
        }
        b
    }

    fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let packet = match r.u8()? {
            0 => Packet::Ping,
            1 => Packet::AskCard,
            2 => Packet::Card(Card::read(&mut r)?),
            3 => Packet::Fund(Box::new(Card::read(&mut r)?), r.u64()?, read_deal(&mut r)?, read_point(&mut r)?, read_part(&mut r)?),
            4 => Packet::Start(read_part(&mut r)?),
            5 => Packet::Channel(Message::read(&mut r)?),
            6 => {
                let count = Some(r.count(Order::LEN)?).filter(|n| *n <= MAX_ORDERS).ok_or(DecodeError)?;
                Packet::Orders((0..count).map(|_| Order::read(&mut r)).collect::<Result<_, _>>()?)
            }
            7 => {
                let count = Some(r.count(33)?).filter(|n| *n <= 2 * MAX_REACH).ok_or(DecodeError)?;
                let one = |r: &mut Reader| Ok((r.array()?, Some(r.u8()?).filter(|n| *n < MAX_HOSTS).ok_or(DecodeError)?));
                Packet::Reach((0..count).map(|_| one(&mut r)).collect::<Result<_, _>>()?)
            }
            kind @ (8 | 11) => {
                let place = r.array()?;
                let len = Some(r.count(1)?).filter(|n| *n <= MAX_BLOB).ok_or(DecodeError)?;
                let blob = r.bytes(len)?.to_vec();
                if kind == 8 { Packet::Watch(place, blob) } else { Packet::Held(place, blob) }
            }
            9 => Packet::Guards,
            10 => Packet::Unwatch(r.array()?),
            12 => Packet::AskSafe(r.array()?),
            13 => Packet::Safe(read_safe(&mut r)?),
            14 => Packet::Keep(r.array()?, read_safe(&mut r)?),
            15 => Packet::Waits(Hash(r.array()?)),
            16 => Packet::AskMember(Offer::read(&mut r)?),
            17 => Packet::Member(Card::read(&mut r)?, Hash(r.array()?), read_part(&mut r)?),
            18 => Packet::Place(Box::new(Ticket::read(&mut r)?)),
            19 => Packet::Code(r.array()?),
            20 => Packet::Room,
            21 => match r.u8()? {
                2 => Packet::Backs,
                3 => Packet::Boxes,
                role => Packet::Role(role == 1),
            },
            22 => Packet::Badge(Badge::read(&mut r)?),
            23 => Packet::Page(Arc::new(Page::read(&mut r)?)),
            24 => Packet::Expects(r.array()?),
            25 => {
                let count = Some(r.count(Deposit::LEN)?).filter(|n| *n <= cards::MAX_BUNDLE).ok_or(DecodeError)?;
                Packet::Stock((0..count).map(|_| Deposit::read(&mut r)).collect::<Result<_, _>>()?)
            }
            26 => {
                let count = Some(r.count(33)?).filter(|n| *n <= cards::MAX_BUNDLE).ok_or(DecodeError)?;
                Packet::Stocked((0..count).map(|_| Ok((r.array()?, r.u8()? == 1))).collect::<Result<_, _>>()?)
            }
            27 => Packet::AskBox(r.array()?),
            28 => Packet::Box(r.array()?, read_maybe(&mut r)?),
            29 => Packet::Parcel(Hash(r.array()?), read_maybe(&mut r)?),
            30 => Packet::AskParcel(Hash(r.array()?)),
            _ => return Err(DecodeError),
        };
        r.finish()?;
        Ok(packet)
    }
}

/// Einladung: Adresse und Geheimnis der Leitung. Sie geht auf einem sicheren Weg an genau
/// einen Menschen, etwa als QR-Code von Bildschirm zu Bildschirm.
fn invite(params: &Params, at: &str, secret: &Bytes32) -> String {
    let check = tagged_hash("marbles/invite", &[&params.network_id.to_le_bytes(), at.as_bytes(), secret]);
    format!("{at}#{}{}", hex::encode(secret), hex::encode(&check.0[..4]))
}

fn read_invite(params: &Params, text: &str) -> Option<(Target, Bytes32)> {
    let (at, code) = text.split_once('#')?;
    let secret = hex::decode(code.get(..64)?).ok()?.try_into().ok()?;
    (invite(params, at, &secret) == text).then_some(())?;
    Some((Target::parse(at, 0).ok()?, secret))
}

fn random() -> Result<Bytes32, String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

enum Wish {
    Pay(u64),
    Close,
    /// Schließen mit dem Ersatzschlüssel, falls ML-DSA fällt.
    Rescue,
    /// Gesperrte Zahlung mit ihrem Auftrag, Einlösen oder Zurückgeben.
    Change(Change, Option<Task>),
}

impl Wish {
    /// Die Änderung im Kanal, beim Sperren mit ihrem Auftrag.
    fn change(self) -> Option<(Change, Option<Task>)> {
        match self {
            Wish::Pay(amount) => Some((Change::Pay(amount), None)),
            Wish::Change(change, task) => Some((change, task)),
            Wish::Close | Wish::Rescue => None,
        }
    }

    fn closes(&self) -> bool {
        matches!(self, Wish::Close | Wish::Rescue)
    }

    fn hash(&self) -> Option<Hash> {
        match self {
            Wish::Change(Change::Lock { hash, .. } | Change::Reject(hash), _) => Some(*hash),
            Wish::Change(Change::Redeem(code), _) => Some(sha256(code)),
            _ => None,
        }
    }
}

/// Ein Kanal mit allem, was dazugehört. Die obere Hälfte liegt auf der Platte.
struct Entry {
    /// Geheimnis der Leitung.
    secret: Bytes32,
    /// Geheimnis des Kanals, der zu diesem gehört, siehe `host::counter`. Ausgerechnet nur einmal: Ein
    /// großer Vermittler sucht danach ständig in allen Kanälen.
    next: Bytes32,
    /// Hier meldet sich die Gegenseite, siehe `link::door`.
    door: Bytes32,
    nonce: Bytes32,
    payout: Address,
    /// Wo wir die Gegenseite erreichen. Leer: Sie meldet sich bei uns.
    peer: Option<Target>,
    /// Auf dieser Höhe lag die Einzahlung zuletzt noch unberührt.
    alive: u64,
    deposit: Option<Transaction>,
    /// Wir schließen ohne den anderen.
    leaving: bool,
    /// Alles ausgezahlt und gut bestätigt.
    closed: bool,
    /// So stand die ruhige Uhr, als hier alles ausgezahlt war.
    ended: u64,
    /// Aus dem ersten Anruf eines Fremden bei einem Vermittler, siehe `host`.
    met: bool,
    /// Von diesem Anschluss kam ein Fremder. Nach einem Neustart wissen wir es nicht mehr.
    from: Option<IpAddr>,
    /// Seit wann es den Eintrag in diesem Programm gibt.
    made: Instant,
    /// Fingerabdruck des Vermittlers, den wir angerufen haben.
    print: Option<Bytes32>,
    /// Seit dieser Höhe meldet er sich nicht mehr, oder bei einem Vermittler der Kunde.
    away: Option<u64>,
    /// Als Vermittler: Seit dieser Höhe ist der Kunde in diesem Programm nicht da.
    idle: Option<u64>,
    /// Alleingang: So steht die ruhige Uhr, wenn die Wartezeit um ist.
    due: Option<u64>,
    /// Liegt der Kanal in einer Gruppe, dann hier.
    seat: Option<Seat>,
    /// Angebot, auf das wir geantwortet haben, oder das wir als Vermittler machten.
    offer: Option<Offer>,
    channel: Option<Channel>,
    /// Aufträge zu laufenden Zahlungen.
    tasks: Vec<Task>,

    /// Aufträge, deren Sperre noch kommt.
    announced: VecDeque<Order>,
    /// Zahlen aus seinen letzten Rechnungen, die älteste zuerst.
    expects: VecDeque<Bytes32>,
    /// Zusage auf unser Angebot.
    joined: Option<Box<Joined>>,
    /// So oft wollten wir hier schon ausziehen, und vorher versuchen wir es nicht noch einmal.
    moves: (u32, Option<Instant>),
    /// Ist die Gegenseite selbst Vermittler? `None`: Sie hat sich noch nicht gemeldet.
    hosts: Option<bool>,
    /// Kennt sie Ersatzschlüssel?
    backs: bool,
    /// Kennt sie Postfächer, siehe `Packet::Boxes`?
    boxes: bool,
    /// Päckchen, deren Sperre noch kommt.
    wrapped: VecDeque<(Hash, Box<Parcel>)>,
    /// Nach diesen Päckchen haben wir gefragt. `true`: Die Antwort ist da.
    asked_parcels: HashMap<Hash, bool>,
    paces: direct::Paces,
    /// Bewiesene Nummer der Gegenseite, falls sie Gastgeber ist, und wen man über sie erreicht.
    host: Option<Bytes32>,
    reach: BTreeMap<Bytes32, u8>,
    /// Haben wir sie selbst gewählt?
    friend: bool,
    /// Haben wir uns in dieser Verbindung schon ausgewiesen?
    badged: bool,
    /// Als Kunde: Was hörte sie zuletzt von uns darüber, wen wir erreichen?
    told: Option<Rc<Known>>,
    /// Als Vermittler: Welche Seiten des Atlas hat sie schon, von wann? Und bei welchem Stand war sie fertig?
    pages: HashMap<Bytes32, u64>,
    paged: u64,
    /// Bewacht sie unsere anderen Kanäle? Und welchen Stand hat sie schon?
    guards: bool,
    /// Hört sie in dieser Verbindung schon, dass wir ihre bewachen?
    guarded: bool,
    /// Zeigte uns der Vermittler in dieser Verbindung schon unser Päckchen, und welches hat er?
    shown: bool,
    stowed: safe::Stowed,
    /// Päckchen eines Fremden, der noch keinen Kanal hat.
    parcel: Option<(Bytes32, Vec<u8>)>,
    pushed: HashMap<Vec<u8>, (u64, Instant)>,
    /// Seit dieser Höhe ist auf der Kette alles verteilt.
    over: Option<u64>,
    /// Betrag für einen Kanal, dem noch die Karte des anderen fehlt.
    plan: Option<u64>,
    funded: bool,
    /// Höhe des Blocks mit der Einzahlung.
    born: u64,
    /// Die Einzahlung ist auf der Kette ausgegeben.
    spent: bool,
    /// Zu dieser Höhe haben wir die Kette schon angesehen.
    looked: u64,
    link: Option<Link>,
    /// Geht nach dem nächsten Sichern hinaus.
    out: Vec<Packet>,
    /// Geht hinaus, sobald das Sichern fertig ist, das gerade läuft.
    held: Vec<Packet>,
    /// Muss vorher noch auf die Platte.
    dirty: bool,
    /// Stände in dieser Verbindung abgeglichen?
    synced: bool,
    asked: bool,
    /// Unsere letzte Änderung gilt, jetzt ist meist der andere dran, siehe `pass_turn`.
    passing: bool,
    wishes: VecDeque<Wish>,
    /// Die Einzahlung kam nie. Der Eintrag verschwindet.
    gone: bool,
    /// Seit wann wir als Vermittler für diesen Kanal Geld einplanen.
    offered: Option<Instant>,
    /// Wann die Zahlung begann, auf deren Antwort wir warten.
    since: Option<Instant>,
    retry: Instant,
    /// Warum wir zuletzt nicht nachsehen konnten.
    trouble: String,
}

impl Entry {
    fn new(secret: Bytes32, nonce: Bytes32, payout: Address, peer: Option<Target>, alive: u64) -> Self {
        Entry {
            secret,
            next: host::counter(&secret),
            door: link::door(&secret),
            nonce,
            payout,
            peer,
            alive,
            deposit: None,
            leaving: false,
            closed: false,
            ended: 0,
            met: false,
            from: None,
            made: Instant::now(),
            print: None,
            away: None,
            idle: None,
            due: None,
            seat: None,
            offer: None,
            joined: None,
            moves: (0, None),
            hosts: None,
            backs: false,
            boxes: false,
            wrapped: VecDeque::new(),
            asked_parcels: HashMap::new(),
            paces: direct::Paces::default(),
            shown: false,
            stowed: None,
            parcel: None,
            gone: false,
            offered: None,
            channel: None,
            tasks: vec![],
            announced: VecDeque::new(),
            expects: VecDeque::new(),
            host: None,
            reach: BTreeMap::new(),
            friend: false,
            badged: false,
            told: None,
            pages: HashMap::new(),
            paged: 0,
            guards: false,
            guarded: false,
            pushed: HashMap::new(),
            over: None,
            plan: None,
            funded: false,
            born: 0,
            spent: false,
            looked: 0,
            link: None,
            out: vec![],
            held: vec![],
            dirty: false,
            synced: false,
            asked: false,
            passing: false,
            wishes: VecDeque::new(),
            since: None,
            retry: Instant::now(),
            trouble: String::new(),
        }
    }

    /// Kurzer Name für Menschen und die Ablage.
    /// So heißt der Kanal in Meldungen. Kurz, also bei sehr vielen nicht immer eindeutig.
    fn name(&self) -> String {
        hex::encode(&self.door[..4])
    }

    /// Unter diesem Namen liegt alles, was zu ihm gehört, in der Ablage. Er muss so lang sein, dass sich auch
    /// mit Absicht keine zwei gleichen finden lassen: Sonst überschriebe ein Kanal den anderen.
    fn id(&self) -> String {
        hex::encode(self.door)
    }

    fn record(&self) -> String {
        format!("{}.channel", self.id())
    }

    fn encode(&self) -> Vec<u8> {
        let mut b = vec![];
        b.extend(self.secret);
        b.extend(self.nonce);
        b.extend(self.payout.to_bytes());
        b.extend(self.alive.to_le_bytes());
        b.extend(self.ended.to_le_bytes());
        b.extend([self.leaving, self.closed, self.met].map(u8::from));
        let block = |b: &mut Vec<u8>, data: Vec<u8>| {
            b.extend((data.len() as u32).to_le_bytes());
            b.extend(data);
        };
        block(&mut b, self.peer.as_ref().map(|p| p.to_string().into_bytes()).unwrap_or_default());
        block(&mut b, self.deposit.as_ref().map(Transaction::encode).unwrap_or_default());
        block(&mut b, self.channel.as_ref().map(Channel::encode).unwrap_or_default());
        let mut tasks = vec![];
        self.tasks.iter().for_each(|t| t.put(&mut tasks));
        block(&mut b, tasks);
        block(&mut b, self.print.map(Vec::from).unwrap_or_default());
        // Seit 0.6.0. Fehlt dieser Teil, war es eine ältere Version.
        let mut new = self.away.unwrap_or(0).to_le_bytes().to_vec();
        new.push(self.seat.is_some().into());
        self.seat.iter().for_each(|s| s.put(&mut new));
        new.push(self.offer.is_some().into());
        self.offer.iter().for_each(|o| o.put(&mut new));
        block(&mut b, new);
        b
    }

    fn decode(data: &[u8], params: &Params, wallet: &Wallet) -> Option<Self> {
        let mut r = Reader::new(data);
        let (secret, nonce, payout) = (r.array().ok()?, r.array().ok()?, Address::from_bytes(r.array().ok()?));
        let (alive, ended) = (r.u64().ok()?, r.u64().ok()?);
        let [leaving, closed, met] = r.array().ok()?.map(|b: u8| b == 1);
        let mut block = || {
            let len = r.count(1).ok()?;
            r.bytes(len).ok()
        };
        let (peer, deposit, channel, tasks, print) = (block()?, block()?, block()?, block()?, block()?);
        let len = if r.is_empty() { 0 } else { r.count(1).ok()? };
        let more = r.bytes(len).ok()?;
        let mut more = Reader::new(if more.is_empty() { &[0; 10] } else { more });
        r.finish().ok()?;
        let away = Some(more.u64().ok()?).filter(|since| *since > 0);
        let seat = if more.u8().ok()? == 1 { Some(Seat::read(&mut more).ok()?) } else { None };
        let offer = if more.u8().ok()? == 1 { Some(Offer::read(&mut more).ok()?) } else { None };
        more.finish().ok()?;
        let peer = match peer {
            [] => None,
            text => Some(Target::parse(std::str::from_utf8(text).ok()?, 0).ok()?),
        };
        let print = if print.is_empty() { None } else { Some(print.try_into().ok()?) };
        let mut entry = Entry { leaving, closed, ended, met, print, away, seat, offer, ..Entry::new(secret, nonce, payout, peer, alive) };
        if !deposit.is_empty() {
            entry.deposit = Some(read_tx(&hex::encode(deposit)).ok()?);
        }
        if !channel.is_empty() {
            let mut r = Reader::new(channel);
            entry.channel = Some(Channel::read(params, entry.opening(wallet), &mut r).ok()?);
            r.finish().ok()?;
        }
        let read = |raw: &[u8]| Task::read(&mut Reader::new(raw)).ok();
        entry.tasks = tasks.chunks(Order::LEN + 2).map(read).collect::<Option<_>>()?;
        Some(entry)
    }

    /// Wo auf der Kette die Einzahlung liegt. Nur für Einträge mit Kanal.
    fn deposit_at(&self) -> Spot {
        let channel = self.channel.as_ref().expect("vom Aufrufer geprüft");
        let from = self.alive.saturating_sub(LOOK_BACK);
        match self.seat.as_ref().filter(|s| !s.is_down()) {
            Some(seat) => (seat.at, seat.output().to, from),
            None => (channel.funding(), channel.address(), from),
        }
    }

    fn opening(&self, wallet: &Wallet) -> Opening {
        Opening::new(&wallet.channel_seed(&self.nonce), self.payout).or_shared(wallet.channel_spare())
    }

    /// Für eine neue Karte, mit Ersatzschlüssel, wenn die Gegenseite auch einen nennt. `spare`: siehe `Run::spare`.
    fn new_opening(&self, wallet: &Wallet, backed: bool, spare: Option<KeyId>) -> Opening {
        let opening = self.opening(wallet);
        if backed { opening.backed(spare) } else { opening }
    }

    /// Geht hinaus, sobald alles davor gesichert ist.
    fn send(&mut self, packet: Packet) {
        if self.link.is_some() {
            self.out.push(packet);
        }
    }

    fn deliver(&mut self) {
        for packet in std::mem::take(&mut self.held) {
            if self.link.as_mut().is_some_and(|l| l.send(&packet).is_err()) {
                self.unlink();
            }
        }
    }

    fn unlink(&mut self) {
        (self.link, self.synced, self.asked, self.passing) = (None, false, false, false);
        self.out.clear();
        self.held.clear();
        (self.hosts, self.backs, self.boxes) = (None, false, false);
        self.wrapped.clear();
        self.asked_parcels.clear();
        (self.shown, self.stowed) = (false, None);
        self.forget_guard();
        self.announced.clear();
        // Noch nichts davon ist unterschrieben, `duties` entscheidet neu.
        self.wishes.retain(|w| !matches!(w, Wish::Change(..)));
        self.retry = Instant::now() + RETRY;
    }

    /// Was offene Wünsche noch ausgeben werden.
    fn planned(&self) -> u64 {
        let amount = |w: &Wish| match w {
            Wish::Pay(amount) | Wish::Change(Change::Lock { amount, .. }, _) => *amount,
            Wish::Close | Wish::Rescue => u64::MAX,
            Wish::Change(..) => 0,
        };
        self.wishes.iter().map(amount).fold(0, u64::saturating_add)
    }

    /// Lässt sich hier gerade oder nach dem Verbinden bezahlen?
    fn is_open(&self) -> bool {
        self.is_alive() && !self.channel.as_ref().is_some_and(Channel::is_moving)
    }

    /// Zieht das Guthaben gerade in einen anderen Kanal um?
    fn is_moving(&self) -> bool {
        self.is_alive() && self.channel.as_ref().is_some_and(Channel::is_moving)
    }

    fn is_alive(&self) -> bool {
        let usable = |c: &Channel| c.is_started() && !c.is_closing() && !c.is_cleared();
        self.funded && !self.closed && !self.leaving && !self.spent && self.channel.as_ref().is_some_and(usable)
    }
}

enum Event {
    Line(String),
    /// Ein Sichern ist fertig.
    Stored,
    /// Keine Befehle mehr.
    End,
    /// Frage einer App, siehe `service`.
    Ask(service::Ask, SyncSender<service::Reply>),
    /// Zwei Fremde haben ein Geheimnis vereinbart, gleich folgt `Linked`.
    Met { secret: Bytes32, called: Option<Bytes32>, from: Option<IpAddr> },
    Linked(Link),
    Packet(u64, Packet),
    Lost(u64),
    /// Der Anruf zu dieser Einladung kam nicht durch.
    Unreached(Bytes32),
}

/// Alle Kanäle einer Wallet.
pub struct Wallets<'a> {
    pub dir: &'a Path,
    pub params: &'a Params,
    /// Schickt der Node einen Befehl.
    pub node: &'a mut dyn FnMut(&str) -> Result<String, String>,
    /// Meldet dem Benutzer etwas.
    pub tell: &'a mut dyn FnMut(String),
    pub links: Links,
    /// Zahlungen anderer weiterreichen und ihre Kanäle bewachen?
    pub hosting: bool,
    /// Nur für Tests: nimmt Zahlungen an, löst sie aber nicht ein.
    #[doc(hidden)]
    pub holding: bool,
}

struct Run<'a> {
    dir: PathBuf,
    params: &'a Params,
    node: &'a mut dyn FnMut(&str) -> Result<String, String>,
    tell: &'a mut dyn FnMut(String),
    links: Links,
    /// Ging es beim letzten Blick verborgen hinaus?
    covered: Option<bool>,
    wallet: Wallet,
    wallet_dir: &'a Path,
    entries: Roster,
    doors: Doors,
    events: Sender,
    listener: Option<Listener>,
    height: u64,
    /// Stand der ruhigen Uhr auf dieser Höhe, siehe `params::CLOCK_WINDOW`.
    clock: u64,
    /// Zeitstempel des Blocks dort.
    tip_time: u64,
    hosting: bool,
    holding: bool,
    /// Diese Kanäle sollen noch mit dem Ersatzschlüssel schließen.
    rescues: VecDeque<Bytes32>,
    /// Als Vermittler nehmen wir überall denselben Ersatzschlüssel: Ihn zu erzeugen dauert so lange wie hundert
    /// Zahlungen, und wer wir sind, weiß ohnehin jeder.
    spare: Option<KeyId>,
    atlas: Atlas,
    /// Wen erreichen Kunden über uns? Berechnet beim genannten Stand des Atlas mit diesen Nachbarn.
    known: Rc<Known>,
    surveyed: (u64, Vec<usize>),
    known_pace: Pace,
    /// Was gerade los ist.
    round: Round,
    /// Wann wir zuletzt alle Päckchen verglichen haben.
    safes_pushed: Option<Instant>,
    /// Wessen Nachrichten auf das Sichern warten. Gilt nur, solange `Roster::moved` so steht. `None`: Es wartet nichts.
    held_by: Option<(u64, Vec<usize>)>,
    /// Wer die Zahlungen bekommen soll, die gerade hier sind: zur Zahl aus der Rechnung der Hash und das
    /// Geheimnis der Leitung, falls es sie bei uns gibt.
    recipients: HashMap<Bytes32, (Hash, Option<Bytes32>)>,
    /// Zu angekündigten Zahlen das Geheimnis der Leitung, siehe `Packet::Expects`.
    expected: HashMap<Bytes32, Bytes32>,
    payments: Vec<Payment>,
    /// Zahlungen, deren Empfänger gerade nicht da ist. `None`: seit dem Start noch nicht gesucht.
    parked: Option<HashMap<Hash, route::Parked>>,
    /// Vermittler, bei denen wir gerade einen Kanal eröffnen oder nach alten fragen.
    seeking: Vec<host::Seeking>,
    /// Suchen wir nach dem Wiederherstellen alte Kanäle?
    searching: bool,
    shelf: safe::Shelf,
    history: service::History,
    pocket: pocket::Pocket,
    /// Zahlungen an eine Adresse statt auf eine Rechnung.
    direct: direct::Direct,
    /// Eigene Zahlungen, die auf ihre Bestätigung warten, je ausgegebenem Guthaben.
    pushes: HashMap<OutPoint, Push>,
    watched: Watchlist,
    /// Gruppen, die wir als Vermittler bezahlt haben, und wann wir zuletzt nach ihnen sahen.
    teams: Vec<Team>,
    teams_at: u64,
    /// Auf dieser Höhe zuletzt Altes weggeworfen.
    cleaned_at: u64,
    /// Auf dieser Höhe zuletzt nachgesehen, ob das Geld für Gebühren reicht.
    counted_at: u64,
    /// Auf dieser Höhe zuletzt an den Betreiber gedacht, siehe `payout`.
    paid_at: u64,
    /// Zuletzt für den Betreiber aufgeschrieben, siehe `host::REPORT`.
    reported: String,
    /// Wann wir zuletzt sagten, wen man über uns erreicht.
    advertised: Option<Instant>,
    /// Bis zu dieser Höhe haben wir für andere nachgesehen.
    guarded_at: u64,
    /// Zuletzt gemeldete Störung, damit sie nicht jede Sekunde erscheint.
    trouble: String,
    vault: Vault,
    /// Was der Benutzer und die Apps nach dem nächsten Sichern erfahren.
    said: Vec<String>,
    answers: Vec<(SyncSender<service::Reply>, service::Reply)>,
    /// Dasselbe für das Sichern, das gerade läuft.
    held: (Vec<String>, Vec<(SyncSender<service::Reply>, service::Reply)>),
    /// Das Sichern schlug fehl. Danach geht nichts mehr hinaus.
    broken: Option<String>,
}

/// Läuft, bis `quit` kommt. Befehle siehe `Run::command`.
pub fn run(wallets: Wallets, password: &str, listen: Option<SocketAddr>, mut lines: impl FnMut() -> Option<String> + Send + 'static) -> Result<(), String> {
    let (events, inbox) = post(64);
    let typed = events.clone();
    std::thread::spawn(move || {
        while let Some(line) = lines() {
            if !typed.send(Event::Line(line)) {
                return;
            }
        }
        let _ = typed.send(Event::End);
    });
    serve(wallets, password, listen, events, &inbox, || {})
}

/// `ready` läuft, sobald alles entsperrt und geladen ist.
fn serve(wallets: Wallets, password: &str, listen: Option<SocketAddr>, events: Sender, inbox: &Receiver, ready: impl FnOnce()) -> Result<(), String> {
    let Wallets { dir: wallet_dir, params, node, tell, links, hosting, holding } = wallets;
    if params.channel_delay == 0 {
        return Err("In diesem Netz gibt es noch keine Sofortzahlungen".into());
    }
    let (wallet, _) = Signer { dir: wallet_dir, params, node: &mut *node }.unlock(password)?;
    let dir = wallet_dir.join("instant");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Zwei Programme mit demselben Kanal unterschrieben dieselbe Nummer womöglich verschieden.
    let lock = std::fs::File::create(dir.join("lock")).map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|_| "Diese Kanäle sind schon in einem anderen Programm offen")?;
    let vault = Vault::open(&dir)?;
    let mut entries = load(&vault, params, &wallet)?;
    let teams = team::load(&vault, &wallet, &mut entries)?;
    // Wer von einer älteren Fassung kommt, hat vielleicht noch eine Einzahlung offen, die nicht in der Liste steht.
    let deposits: Vec<_> = entries.iter().filter_map(|e| Some(e.deposit.as_ref()?.txid().to_string())).collect();
    moves::note(&dir, &deposits)?;
    let (atlas, watched) = (Atlas::new(wallet.host_key()), watch::load(&vault)?);
    let history = service::History::open(&vault, &wallet)?;
    let shelf = safe::Shelf::open(&vault)?;
    let direct = direct::Direct::open(&vault, &wallet, params)?;
    let doors = Doors::new(hosting.then(|| HostKey::new(&wallet)));
    let listener = listen.map(|addr| link::listen(addr, doors.clone(), events.clone())).transpose().map_err(|e| e.to_string())?;
    let spare = hosting.then(|| KeyPair::slh_dsa(&wallet.channel_spare()).id());
    let mut run = Run {
        dir,
        params,
        node,
        tell,
        links,
        covered: None,
        wallet,
        wallet_dir,
        entries: entries.into(),
        doors,
        events,
        listener,
        height: 0,
        clock: 0,
        tip_time: 0,
        hosting,
        holding,
        rescues: VecDeque::new(),
        spare,
        atlas,
        known: Rc::default(),
        surveyed: (0, vec![]),
        known_pace: Pace::default(),
        round: Round::default(),
        held_by: None,
        safes_pushed: None,
        recipients: HashMap::new(),
        expected: HashMap::new(),
        payments: vec![],
        parked: None,
        seeking: vec![],
        searching: false,
        shelf,
        history,
        pocket: pocket::Pocket::default(),
        direct,
        pushes: HashMap::new(),
        watched,
        teams,
        teams_at: 0,
        cleaned_at: 0,
        counted_at: 0,
        paid_at: 0,
        reported: String::new(),
        advertised: None,
        guarded_at: 0,
        trouble: String::new(),
        vault,
        said: vec![],
        answers: vec![],
        held: (vec![], vec![]),
        broken: None,
    };
    run.entries.iter().filter(|e| e.peer.is_none() && !e.closed).for_each(|e| run.doors.open(e.secret));
    run.pledge();
    ready();
    let result = run.main(inbox);
    // Was schon unterschrieben ist, soll den anderen noch erreichen.
    Link::finish(run.entries.iter_mut().filter_map(|e| e.link.take()).collect());
    result
}

/// Verschlüsselte Dateien. `kind` verhindert, dass jemand zwei vertauscht.
mod seal {
    use super::*;

    fn cipher(wallet: &Wallet) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new_from_slice(&wallet.channel_file_key()[..]).expect("32 Bytes")
    }

    pub fn open(wallet: &Wallet, kind: &[u8], data: &[u8]) -> Option<Vec<u8>> {
        let (nonce, sealed) = data.split_first_chunk::<24>()?;
        cipher(wallet).decrypt(nonce.into(), Payload { msg: sealed, aad: kind }).ok()
    }

    pub fn close(wallet: &Wallet, kind: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
        let mut nonce = [0; 24];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let sealed = cipher(wallet).encrypt(&nonce.into(), Payload { msg: data, aad: kind });
        Ok([&nonce[..], &sealed.map_err(|_| "Verschlüsselung fehlgeschlagen")?].concat())
    }
}

fn load(vault: &Vault, params: &Params, wallet: &Wallet) -> Result<Vec<Entry>, String> {
    let read = |name: &str, data: &[u8]| {
        let raw = seal::open(wallet, HEADER, data.strip_prefix(HEADER)?)?;
        Entry::decode(&raw, params, wallet).filter(|e| e.id() == name)
    };
    let all = vault.all("channel")?.into_iter();
    let mut entries = all.map(|(name, data)| read(&name, &data).ok_or(format!("Kanal-Datei beschädigt: {name}"))).collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.door);
    Ok(entries)
}

/// Legt den Stand zum Sichern bereit.
fn save(vault: &mut Vault, wallet: &Wallet, entry: &Entry) -> Fatal {
    let sealed = seal::close(wallet, HEADER, &entry.encode())?;
    vault.put(&entry.record(), [HEADER, &sealed].concat());
    Ok(())
}

/// Änderungen für eine Unterschrift und die Aufträge dazu.
type Chosen = (Vec<Change>, Vec<Order>);

/// Was eine Nachricht im Kanal bewirkt hat.
struct Heard {
    /// Nummer und offene Änderungen davor.
    number: u64,
    paying: Vec<Change>,
    reply: Result<Option<Message>, &'static str>,
}

impl Heard {
    fn new(channel: &mut Channel, message: Message) -> Self {
        Heard { number: channel.state().number, paying: channel.pending().to_vec(), reply: channel.handle(message) }
    }
}

/// Verteilt Arbeit auf alle Kerne. Das Teuerste an einer Zahlung sind ihre Unterschriften.
fn on_all_cores<T: Send, R: Send>(jobs: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<R> {
    static CORES: LazyLock<usize> = LazyLock::new(|| std::thread::available_parallelism().map_or(1, usize::from));
    let cores = jobs.len().min(*CORES);
    if cores < 2 {
        return jobs.into_iter().map(work).collect();
    }
    let (left, done) = (Mutex::new(jobs.into_iter().enumerate()), Mutex::new(vec![]));
    let run = || {
        loop {
            let next = left.lock().expect("kein Absturz").next();
            let Some((n, job)) = next else { return };
            let result = work(job);
            done.lock().expect("kein Absturz").push((n, result));
        }
    };
    std::thread::scope(|s| {
        (1..cores).for_each(|_| drop(s.spawn(run)));
        run();
    });
    let mut done = done.into_inner().expect("kein Absturz");
    done.sort_by_key(|(n, _)| *n);
    done.into_iter().map(|(_, r)| r).collect()
}

/// Nur ein Fehler beim Speichern beendet das Programm.
type Fatal = Result<(), String>;

impl Run<'_> {
    fn main(&mut self, inbox: &Receiver) -> Fatal {
        self.said.push("Bereit. Befehle: invite, open CODE BETRAG, find VERMITTLER, friend CODE, request BETRAG, pay BETRAG, pay RECHNUNG, address, address new, receive on, receive off, send ADRESSE BETRAG, sends, send-chain NUMMER, send-drop NUMMER, status, close, close-alone, close-all, close-rescue, quit".into());
        self.look_at_chain()?;
        let (mut looked, mut pinged, mut rest) = (Instant::now(), Instant::now(), LOOK_AT_CHAIN);
        loop {
            // Die Antworten zuerst, auf sie wartet jemand.
            self.answer()?;
            if looked.elapsed() >= rest {
                let start = Instant::now();
                self.look_at_chain()?;
                looked = Instant::now();
                let most = if self.entries.len() > MANY { SELDOM_ENOUGH } else { LOOK_AT_CHAIN };
                rest = (9 * (looked - start)).clamp(LOOK_AT_CHAIN, most);
                self.answer()?;
            }
            if pinged.elapsed() >= PING {
                self.entries.iter_mut().for_each(|e| e.send(Packet::Ping));
                pinged = Instant::now();
            }
            self.dial();
            self.seek();
            let first = match inbox.recv_timeout(Duration::from_millis(200)) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return self.commit(),
            };
            // Was inzwischen schon wartet, gleich mit: Danach sehen wir alle Kanäle durch und sichern
            // einmal. Bei tausenden Kunden kostet beides mehr als die Nachricht selbst.
            let mut events: VecDeque<_> = std::iter::once(first).chain(inbox.try_iter()).take(MAX_AT_ONCE).collect();
            while !events.is_empty() {
                let mut heard = self.hear(&events);
                for event in events.drain(..heard.len().max(1)).collect::<Vec<_>>() {
                    if !self.event(event, heard.pop_front().flatten())? {
                        return self.commit();
                    }
                }
            }
        }
    }

    /// Prüft und beantwortet vorab, was am Anfang der Schlange an Kanalnachrichten steht, auf allen Kernen
    /// zugleich. Je Kanal nur die erste, denn die nächste hängt von ihr ab. Liefert für jedes Ereignis
    /// bis zum ersten, das mehr als seinen Kanal betrifft, was dabei herauskam.
    fn hear(&mut self, events: &VecDeque<Event>) -> VecDeque<Option<Heard>> {
        let alone = |e: &&Event| matches!(e, Event::Stored | Event::Packet(_, Packet::Channel(_) | Packet::Orders(_) | Packet::Ping));
        let mut heard: VecDeque<_> = events.iter().take_while(alone).map(|_| None).collect();
        let mut first = HashMap::new();
        for (n, event) in events.iter().take(heard.len()).enumerate() {
            if let Event::Packet(number, Packet::Channel(message)) = event {
                first.entry(*number).or_insert((n, message));
            }
        }
        let mut mine: BTreeMap<_, _> = first.into_iter().filter_map(|(number, first)| Some((self.entries.by_link(number)?, first))).collect();
        let which: Vec<_> = mine.keys().copied().collect();
        let jobs = self.entries.pick(&which).into_iter().filter_map(|(i, e)| {
            let (n, message) = mine.remove(&i)?;
            // Ohne bestätigte Einzahlung nimmt `message` keinen Vorschlag an.
            let is_early = matches!(message, Message::Propose(..)) && !e.is_alive();
            Some((n, e.channel.as_mut().filter(|_| !is_early)?, message.clone()))
        });
        let jobs = jobs.collect();
        for (n, h) in on_all_cores(jobs, |(n, channel, message)| (n, Heard::new(channel, message))) {
            heard[n] = Some(h);
        }
        heard
    }

    /// Erledigt, was nach den letzten Ereignissen zu tun ist, und verschickt es.
    fn answer(&mut self) -> Fatal {
        self.rescue_next()?;
        self.duties()?;
        self.push_guards()?;
        self.offer_guard();
        self.tend_safes()?;
        self.store(false)
    }

    /// Sichert alles, was sich geändert hat, und sagt es erst danach weiter.
    fn commit(&mut self) -> Fatal {
        self.store(true)
    }

    /// Mit `wait` wie `commit`. Sonst läuft das Sichern nebenher, und bis es fertig ist, sammelt sich hier
    /// das Nächste. Nichts geht hinaus, bevor sicher ist, worauf es beruht.
    fn store(&mut self, wait: bool) -> Fatal {
        if self.broken.is_none() {
            self.broken = self.try_store(wait).err();
        }
        self.broken.clone().map_or(Ok(()), Err)
    }

    fn try_store(&mut self, wait: bool) -> Fatal {
        if !self.vault.landed(wait)? {
            return Ok(());
        }
        self.deliver();
        let touched = self.entries.touched(Asks::Store);
        let mut held_by = vec![];
        for (i, e) in self.entries.pick_quietly(&touched) {
            if std::mem::take(&mut e.dirty) {
                save(&mut self.vault, &self.wallet, e)?;
            }
            e.held.append(&mut e.out);
            if !e.held.is_empty() {
                held_by.push(i);
            }
        }
        self.held_by = Some((self.entries.moved, held_by));
        self.held = (std::mem::take(&mut self.said), std::mem::take(&mut self.answers));
        let events = self.events.clone();
        // Ist die Schlange voll, kommen wir ohnehin gleich wieder vorbei.
        let runs = self.vault.launch(move || events.drop_in(Event::Stored))?;
        if runs && !wait {
            return Ok(());
        }
        self.vault.landed(true)?;
        self.deliver();
        Ok(())
    }

    /// Verschickt, was auf das letzte Sichern gewartet hat.
    fn deliver(&mut self) {
        match self.held_by.take() {
            Some((moved, held_by)) if moved == self.entries.moved => self.entries.pick(&held_by).into_iter().for_each(|(_, e)| e.deliver()),
            Some(_) => self.entries.iter_mut().for_each(Entry::deliver),
            None => {}
        }
        let (said, answers) = std::mem::take(&mut self.held);
        said.into_iter().for_each(|text| (self.tell)(text));
        for (reply, answer) in answers {
            let _ = reply.try_send(answer);
        }
    }

    /// Schickt der Node eine Zahlung. Vorher liegt sicher auf der Platte, was dazugehört.
    fn submit(&mut self, tx: &Transaction) -> Result<String, String> {
        self.commit()?;
        self.signer().submit(tx)
    }

    /// Wie `submit`, für einen Schritt auf dem Weg aus einem Kanal, siehe `Mempool::insist`.
    fn insist(&mut self, tx: &Transaction) -> Result<String, String> {
        self.commit()?;
        self.signer().insist(tx)
    }

    /// Schickt eine Einzahlung hinaus. Vorher steht sie in der Liste, sonst könnte sie jemand beschleunigen.
    fn pay_in(&mut self, deposit: &Transaction) -> Result<String, String> {
        moves::note(&self.dir, &[deposit.txid().to_string()])?;
        self.submit(deposit)
    }

    /// Verarbeitet ein Ereignis. `false`: Es ist Schluss.
    fn event(&mut self, event: Event, heard: Option<Heard>) -> Result<bool, String> {
        match event {
            Event::Line(line) => {
                let words: Vec<_> = line.split_whitespace().collect();
                if words == ["quit"] {
                    return Ok(false);
                }
                match self.command(&words) {
                    Ok(Ok(text)) if text.is_empty() => {}
                    Ok(Ok(text)) => self.said.push(text),
                    Ok(Err(e)) => self.said.push(format!("Fehler: {e}")),
                    Err(fatal) => return Err(fatal),
                }
            }
            // `answer` holt das Ergebnis ab.
            Event::Stored => {}
            Event::End => return Ok(false),
            Event::Ask(ask, reply) => self.asked(ask, reply)?,
            Event::Met { secret, called, from } => self.met(secret, called, from)?,
            Event::Linked(link) => self.linked(link)?,
            Event::Lost(number) => {
                if let Some(i) = self.entries.by_link(number) {
                    self.entries[i].unlink();
                    self.said.push(format!("Kanal {}: Verbindung getrennt", self.entries[i].name()));
                }
            }
            Event::Unreached(door) => {
                let at = self.entries.by_door(&door);
                at.into_iter().for_each(|i| self.entries[i].retry = Instant::now() + RETRY);
                let print = at.and_then(|i| self.entries[i].print);
                print.into_iter().for_each(|p| self.missed(p));
                self.not_found(&door);
            }
            Event::Packet(number, packet) => {
                if let Some(i) = self.entries.by_link(number)
                    && let Err(why) = self.packet(i, packet, heard)?
                {
                    self.entries[i].unlink();
                    self.said.push(format!("Kanal {}: Verbindung beendet: {why}", self.entries[i].name()));
                }
            }
        }
        Ok(true)
    }

    /// Merkt sich, wie weit die Node ist.
    fn saw(&mut self, coins: &Coins) {
        (self.height, self.clock, self.tip_time) = (coins.height, coins.clock, coins.time);
    }

    /// So viele Blöcke fehlen unserer Node der Uhr nach, etwa weil der Rechner geschlafen hat.
    fn missing(&self) -> u64 {
        now().saturating_sub(self.tip_time) / self.params.target_secs
    }

    /// So weit müsste die ruhige Uhr inzwischen sein. Fristen zählen ab hier: Sonst könnte uns
    /// jemand eine längst abgelaufene Zahlung als frisch verkaufen.
    fn clock_now(&self) -> u64 {
        self.clock + self.missing()
    }

    /// Fehlt so viel, könnte ein Kanal längst ausgezahlt sein, und was darin noch ankommt, wäre
    /// nichts wert. Bis die Node aufgeholt hat, reden wir mit niemandem.
    fn is_stale(&self) -> bool {
        let shortest = self.entries.iter().filter(|e| !e.closed).filter_map(|e| e.channel.as_ref()).map(Channel::delay).min();
        2 * self.missing() > shortest.unwrap_or(self.params.channel_delay).into()
    }


    /// Kommt mit dem nächsten Sichern auf die Platte, siehe `commit`.
    fn save(&mut self, i: usize) -> Fatal {
        self.entries[i].dirty = true;
        Ok(())
    }

    fn signer(&mut self) -> Signer<'_> {
        Signer { dir: self.wallet_dir, params: self.params, node: &mut *self.node }
    }

    /// Außen steht der Fehler, der alles beendet, innen der für den Benutzer.
    fn command(&mut self, words: &[&str]) -> Result<Result<String, String>, String> {
        Ok(match words {
            [] => Ok(String::new()),
            ["invite"] => match self.invite() {
                Ok(i) => {
                    self.save(i)?;
                    let entry = &self.entries[i];
                    self.doors.open(entry.secret);
                    let at = self.listener.as_ref().expect("eben geprüft").addr.to_string();
                    Ok(format!("Einladung, nur für einen Menschen und nur auf sicherem Weg:\n{}", invite(self.params, &at, &entry.secret)))
                }
                Err(e) => Err(e),
            },
            ["host", name @ ..] if name.len() < 2 => self.host_code(name.first().copied()).map(|code| format!("So finden dich Fremde als Vermittler. Das darf jeder wissen:\n{code}")),
            ["open", code, amount] if host::is_code(code) => typed_amount(amount).and_then(|a| self.look_for(code, a)).map(|()| String::new()),
            ["find", codes @ ..] if !codes.is_empty() => {
                let codes: Vec<_> = codes.iter().map(|c| c.to_string()).collect();
                self.find(&codes).map(|_| "Suche nach Kanälen von früher".into())
            }
            ["open", code, amount] => self.open(code, amount).map(|()| String::new()),
            ["friend", code] => match self.befriend(code) {
                Ok(i) => self.save(i).map(|()| Ok(String::new()))?,
                Err(e) => Err(e),
            },
            ["request", amount] => typed_amount(amount).and_then(|a| self.request(a)).map(|text| format!("Rechnung, zum Bezahlen weitergeben:\n{text}")),
            ["pay", invoice] if Invoice::is(invoice) => self.pay_invoice(invoice, None).map(|()| String::new()),
            ["pay", amount] => self.wish_to_pay(amount, None)?,
            ["pay", amount, name] => self.wish_to_pay(amount, Some(name))?,
            // An eine Adresse, sofort oder sonst über die Kette, siehe `direct`.
            ["send", to, amount] => self.send_typed(to, amount, false)?,
            ["send", to, amount, "again"] => self.send_typed(to, amount, true)?,
            // Was daraus wurde, steht schon in den Meldungen.
            ["send-chain", id] => match self.send_by_chain(id, u64::MAX)? {
                Err(why) if self.said.last() != Some(&why) => Err(why),
                _ => Ok(String::new()),
            },
            ["send-drop", id] => self.drop_sending(id)?,
            ["sends"] => Ok(self.sends()),
            ["address"] => self.show_address(false)?,
            ["address", "new"] => self.show_address(true)?,
            ["receive", how @ ("on" | "off")] => Ok(self.switch_receiving(*how == "on")),
            ["status"] => Ok(self.status()),
            ["close"] => match self.entries.iter().position(Entry::is_open) {
                Some(i) => {
                    self.entries[i].wishes.push_back(Wish::Close);
                    self.fulfil(i)?;
                    Ok(String::new())
                }
                None => Err("Kein offener Kanal".into()),
            },
            ["close-alone"] => {
                let usable = |e: &Entry| !e.closed && !e.spent && e.channel.as_ref().is_some_and(Channel::is_started);
                match self.entries.iter().position(usable) {
                    Some(i) => {
                        self.entries[i].leaving = true;
                        self.save(i)?;
                        self.leave(i).map(|()| "Eingereicht. Ausgezahlt wird nach der Wartezeit, lass dieses Programm so lange laufen".into())
                    }
                    None => Err("Kein offener Kanal".into()),
                }
            }
            // Für einen Vermittler, der aufhört. Nach einem Neustart noch einmal sagen.
            ["close-all"] => self.turn_off()?.map(|_| "Alle Kanäle schließen. Lass dieses Programm laufen, bis alles ausgezahlt ist".into()),
            // Nur falls ML-DSA fällt.
            ["close-rescue"] => self.rescue_all(),
            _ => Err("unbekannter Befehl".into()),
        })
    }

    /// Schließt alles gemeinsam mit den Ersatzschlüsseln, auch was schon gewöhnlich oder im Alleingang schließt:
    /// Dessen Unterschriften gelten nach dem Abschalten nicht mehr. Hier kommt es nur auf die Liste, siehe `rescue_next`.
    fn rescue_all(&mut self) -> Result<String, String> {
        let open = |e: &Entry| !e.closed && !e.spent && e.channel.as_ref().is_some_and(Channel::is_started);
        let open: Vec<_> = (0..self.entries.len()).filter(|i| open(&self.entries[*i])).collect();
        if open.is_empty() {
            return Err("Kein offener Kanal".into());
        }
        let (ready, without): (Vec<_>, Vec<_>) = open.into_iter().partition(|i| self.entries[*i].channel.as_ref().is_some_and(Channel::has_rescue));
        self.rescues = ready.iter().map(|i| self.entries[*i].secret).collect();
        let mut text = format!("Mit dem Ersatzschlüssel schließen, sobald die Gegenseite da ist: {}", ready.len());
        if !without.is_empty() {
            text += &format!("\nOhne Ersatzweg, nur mit close-all: {}", without.len());
        }
        Ok(text)
    }

    /// Einen nach dem anderen: Eine Unterschrift mit SLH-DSA dauert rund 0,2 Sekunden, und ein Vermittler mit tausenden
    /// Kanälen soll dabei weiter antworten.
    fn rescue_next(&mut self) -> Fatal {
        let Some(i) = self.rescues.pop_front().and_then(|s| self.entries.find(&s)) else { return Ok(()) };
        let wishes = &mut self.entries[i].wishes;
        wishes.retain(|w| !w.closes());
        wishes.push_back(Wish::Rescue);
        self.fulfil(i)
    }

    fn fresh_address(&mut self) -> Result<Address, String> {
        self.own_address("address new")
    }

    /// Die Node nennt die Adresse, wir prüfen, ob sie uns gehört.
    fn own_address(&mut self, question: &str) -> Result<Address, String> {
        let text = (self.node)(question)?;
        let address = Address::decode(&text, self.params.address_prefix).ok_or("ungültige Adresse")?;
        // Hierhin geht am Ende das ganze Geld: Es muss wirklich unsere sein.
        let book = self.checked_book()?;
        let own = book.find(&address).is_some_and(|own| self.wallet.address_at(own) == address);
        own.then_some(address).ok_or("Die Node nennt eine fremde Adresse".into())
    }

    fn checked_book(&mut self) -> Result<Book, String> {
        Signer { dir: self.wallet_dir, params: self.params, node: &mut *self.node }.checked_book(&self.wallet)
    }

    fn invite(&mut self) -> Result<usize, String> {
        if self.listener.as_ref().is_none_or(|l| l.addr.ip().is_unspecified()) {
            return Err("Zum Einladen fehlt die Adresse, unter der dich der andere erreicht: --listen IP:PORT".into());
        }
        let entry = Entry::new(random()?, random()?, self.fresh_address()?, None, self.height);
        self.entries.push(entry);
        Ok(self.entries.len() - 1)
    }

    fn open(&mut self, code: &str, amount: &str) -> Result<(), String> {
        let (peer, secret) = read_invite(self.params, code).ok_or("Diese Einladung ist nicht vollständig oder für ein anderes Netz")?;
        let amount = typed_amount(amount)?;
        if self.entries.iter().any(|e| e.secret == secret) {
            return Err("Diese Einladung ist schon benutzt".into());
        }
        let mut entry = Entry::new(secret, random()?, self.fresh_address()?, Some(peer), self.height);
        entry.plan = Some(amount);
        self.entries.push(entry);
        Ok(())
    }

    /// Leitung ohne Kanal, zu einem Bekannten oder eigenen Rechner, der auf uns aufpasst.
    fn befriend(&mut self, code: &str) -> Result<usize, String> {
        let (peer, secret) = read_invite(self.params, code).ok_or("Diese Einladung ist nicht vollständig oder für ein anderes Netz")?;
        if self.entries.iter().any(|e| e.secret == secret) {
            return Err("Diese Einladung ist schon benutzt".into());
        }
        let entry = Entry::new(secret, random()?, self.fresh_address()?, Some(peer), self.height);
        self.entries.push(entry);
        Ok(self.entries.len() - 1)
    }

    fn wish_to_pay(&mut self, amount: &str, name: Option<&str>) -> Result<Result<String, String>, String> {
        let amount = match typed_amount(amount) {
            Ok(amount) => amount,
            Err(e) => return Ok(Err(e)),
        };
        let fits = |e: &Entry| {
            e.is_open() && name.is_none_or(|n| e.name() == n) && e.channel.as_ref().is_some_and(|c| c.balance() >= e.planned().saturating_add(amount))
        };
        let Some(i) = self.entries.iter().position(fits) else { return Ok(Err(NO_CHANNEL.into())) };
        self.entries[i].wishes.push_back(Wish::Pay(amount));
        if self.entries[i].link.is_none() {
            self.said.push("Die Gegenseite ist gerade nicht verbunden. Bezahlt wird, sobald sie da ist".into());
        }
        self.fulfil(i)?;
        Ok(Ok(String::new()))
    }

    fn status(&self) -> String {
        let mut lines = vec![];
        for e in self.entries.iter() {
            let state = match &e.channel {
                _ if e.closed => "geschlossen",
                None if e.link.is_some() && e.plan.is_none() => "Bekannter ohne Kanal",
                None if e.peer.is_none() => "Einladung offen",
                None if e.plan.is_none() => "Bekannter ohne Kanal",
                None => "wird eröffnet",
                _ if e.spent => "wird ausgezahlt",
                Some(c) if c.is_lost() => "wird zurückgeholt",
                Some(c) if e.leaving || c.is_closing() => "schließt",
                Some(_) if !e.funded => "wartet auf die Einzahlung",
                Some(_) => "offen",
            };
            let link = if e.link.is_some() { "verbunden" } else { "nicht verbunden" };
            lines.push(format!("Kanal {}: {state}, {link}", e.name()));
            if let Some(c) = &e.channel {
                let [mine, theirs] = [c.me(), 1 - c.me()].map(|i| format_amount(c.state().balance[i]));
                lines.push(format!("  du {mine}, Gegenseite {theirs}, Zahlungen {}", c.state().number.saturating_sub(1)));
            }
        }
        if lines.is_empty() { "Noch kein Kanal".into() } else { lines.join("\n") }
    }

    // -- Leitung ---------------------------------------------------------

    fn dial(&mut self) {
        if self.is_stale() {
            return;
        }
        let is_due = |e: &Entry| e.link.is_none() && !e.closed && !e.spent && (!e.met || e.channel.is_some()) && e.retry <= Instant::now();
        let due: Vec<_> = self.round.callers.iter().copied().filter(|i| self.entries.get(*i).is_some_and(is_due)).collect();
        for i in due {
            let e = &mut self.entries[i];
            let Some(peer) = e.peer.clone() else { continue };
            // Bis `Unreached` kommt, nicht noch einmal.
            e.retry = Instant::now() + Duration::from_secs(600);
            let peer = e.print.map_or(peer.clone(), |print| host::reachable(&peer, &print, &self.links, self.params));
            link::dial(self.links.clone(), peer, Pass::Known(e.secret), self.events.clone());
        }
    }

    /// Hat der Nutzer das Verbergen umgeschaltet, gilt das auch für bestehende Verbindungen.
    fn follow_switch(&mut self) {
        let covered = self.links.is_covered();
        if self.covered.replace(covered).is_some_and(|before| before != covered) {
            for e in self.entries.iter_mut().filter(|e| e.peer.is_some()) {
                e.unlink();
                e.retry = Instant::now();
            }
            self.seeking.iter_mut().for_each(host::Seeking::now);
        }
    }

    fn linked(&mut self, link: Link) -> Fatal {
        let Some(i) = self.entries.by_door(&link.door) else { return Ok(()) };
        let is_stale = self.is_stale();
        self.entries[i].unlink();
        if is_stale {
            return Ok(());
        }
        let (ticket, codes) = (self.entries[i].ticket(&self.teams), self.told_before(i));
        let e = &mut self.entries[i];
        e.link = Some(link);
        e.send(Packet::Backs);
        e.send(Packet::Boxes);
        e.send(Packet::Role(self.hosting));
        ticket.into_iter().chain(codes).for_each(|p| e.send(p));
        let first = match &e.channel {
            Some(c) if c.is_started() || c.is_lost() => Some(Packet::Channel(c.hello())),
            // Erst wenn der Vermittler unser Päckchen gezeigt hat, siehe `kept`.
            _ if e.print.is_some() => None,
            None if e.plan.is_some() => Some(Packet::AskCard),
            None => None,
            Some(_) => fund_packet(e),
        };
        // Vielleicht ging mit der alten Verbindung ein Auftrag verloren.
        let me = e.channel.as_ref().map(Channel::me);
        let locks: Vec<_> = e.channel.iter().flat_map(|c| c.locks()).filter(|l| Some(l.from) == me).map(|l| l.hash).collect();
        let orders: Vec<_> = e.tasks.iter().filter(|t| locks.contains(&t.order.hash)).map(|t| t.order).collect();
        orders.chunks(MAX_ORDERS).map(|o| Packet::Orders(o.to_vec())).chain(first).for_each(|p| e.send(p));
        self.answered(i)?;
        self.ask_safe(i);
        self.show_watched(i);
        self.said.push(format!("Kanal {}: verbunden", self.entries[i].name()));
        Ok(())
    }

    /// Außen der Fehler beim Speichern, innen Unfug der Gegenseite.
    fn packet(&mut self, i: usize, packet: Packet, heard: Option<Heard>) -> Result<Result<(), String>, String> {
        let e = &mut self.entries[i];
        match packet {
            Packet::Ping => {}
            Packet::AskCard => {
                // Wer eröffnet, zahlt ein. Beide zugleich geht nicht.
                if e.plan.is_some() || e.channel.is_some() {
                    return Ok(Err("Diese Einladung ist schon benutzt".into()));
                }
                let card = e.new_opening(&self.wallet, e.backs, self.spare).card();
                e.send(Packet::Card(card));
            }
            Packet::Card(card) => {
                if self.hosting && let Some(lie) = lie(self.wallet_dir, || e.new_opening(&self.wallet, card.is_backed(), self.spare), card) {
                    e.send(lie);
                    return Ok(Ok(()));
                }
                let (None, Some(amount)) = (&e.channel, e.plan) else { return Ok(Err("Karte ohne Frage".into())) };
                match self.prepare(i, card, amount) {
                    Ok(()) => {
                        // Ab jetzt überlebt der Kanal einen Neustart.
                        self.save(i)?;
                        let print = self.entries[i].print;
                        self.seeking.retain(|s| Some(s.print) != print);
                        self.ask_fund(i)?;
                    }
                    // Als Vermittler versuchen wir es mit dem nächsten Block wieder.
                    Err(_) if self.root_of(i).is_some() => (self.entries[i].plan, self.entries[i].offered) = (None, None),
                    Err(why) => {
                        let e = self.entries.remove(i);
                        self.seeking.retain(|s| Some(s.print) != e.print);
                        self.said.push(format!("Kanal {} nicht eröffnet: {why}", e.name()));
                    }
                }
            }
            Packet::Fund(card, amount, deal, at, part) => {
                let ours = |c: &Channel| c.me() == 0 || c.funding() != at;
                let fits = self.fits(i, &deal);
                let e = &mut self.entries[i];
                if e.plan.is_some() || !fits || e.channel.as_ref().is_some_and(ours) {
                    return Ok(Err("Diese Einladung ist schon benutzt".into()));
                }
                if e.channel.is_none() && e.met && !self.may_promise(i) {
                    return Ok(Err("Zu viele Fremde haben noch nicht eingezahlt".into()));
                }
                let e = &mut self.entries[i];
                if e.channel.is_none() {
                    let opening = e.new_opening(&self.wallet, card.is_backed(), self.spare);
                    let cards = [*card, opening.card()];
                    let new = Channel::new(self.params, deal, opening, 1, cards, amount, at).and_then(|(mut c, _)| {
                        c.start(part)?;
                        Ok(c)
                    });
                    match new {
                        Ok(channel) => e.channel = Some(channel),
                        Err(why) => return Ok(Err(why.into())),
                    }
                    self.save(i)?;
                }
                self.stow(i);
                self.push_safes()?;
                let e = &mut self.entries[i];
                let ours = e.channel.as_ref().expect("eben angelegt").own_part();
                e.send(Packet::Start(ours));
                e.synced = true;
                self.said.push(format!("Kanal {}: Gegenseite zahlt {} ein", self.entries[i].name(), format_amount(amount)));
            }
            Packet::Start(part) => {
                let Some(channel) = e.channel.as_mut().filter(|c| c.me() == 0) else { return Ok(Err("Unterschrift ohne Kanal".into())) };
                if !channel.is_started() {
                    // Aus einem Päckchen kommt nur der Umriss zurück. Dafür gibt es keine erste Unterschrift mehr.
                    let Some(deposit) = e.deposit.clone() else { return Ok(Err("Unterschrift ohne Kanal".into())) };
                    if let Err(why) = channel.start(part) {
                        return Ok(Err(why.into()));
                    }
                    self.save(i)?;
                    let sent = self.pay_in(&deposit);
                    let name = self.entries[i].name();
                    self.said.push(match sent {
                        Ok(_) => format!("Kanal {name}: Einzahlung verschickt, benutzbar nach {FREE_REORG} Blöcken"),
                        Err(why) => format!("Kanal {name}: Einzahlung noch nicht verschickt: {why}"),
                    });
                }
                self.entries[i].synced = true;
            }
            Packet::Channel(message) => return self.message(i, message, heard),
            Packet::Orders(orders) => {
                e.announced.retain(|o| orders.iter().all(|new| new.hash != o.hash));
                e.announced.extend(orders);
                let most = e.channel.as_ref().map_or(0, Channel::room);
                e.announced.drain(..e.announced.len().saturating_sub(most));
            }
            Packet::Backs => e.backs = true,
            Packet::Role(hosts) => e.hosts = Some(hosts),
            Packet::Expects(alias) => self.expects(i, alias),
            Packet::Boxes => self.knows_boxes(i),
            Packet::Stock(cards) => self.stock(i, cards)?,
            Packet::Stocked(list) => self.stocked(i, list)?,
            Packet::AskBox(number) => self.show_box(i, number),
            Packet::Box(number, card) => self.got_box(i, number, card),
            Packet::Parcel(hash, parcel) => self.got_parcel(i, hash, parcel),
            Packet::AskParcel(hash) => self.show_parcel(i, hash),
            Packet::Badge(badge) => return Ok(self.meets(i, &badge)),
            // Vermittler rechnen es sich aus dem Atlas selbst aus.
            Packet::Reach(list) if e.host.is_some() && !self.hosting => {
                e.reach.extend(list);
                e.reach.retain(|_, hosts| *hosts > 0);
                if e.reach.len() > MAX_REACH {
                    return Ok(Err("Zu viele Vermittler".into()));
                }
            }
            Packet::Reach(_) => {}
            Packet::Page(page) => return Ok(self.reads(i, &page)),
            Packet::AskMember(offer) => return self.offered(i, offer),
            Packet::Member(card, code, part) => return Ok(self.joins(i, card, code, part)),
            Packet::Place(ticket) => return self.placed(i, *ticket),
            Packet::Code(code) => self.told_code(i, &code)?,
            Packet::Room => self.give_room(i)?,
            Packet::Held(place, blob) => self.held(&place, &blob)?,
            Packet::Guards => e.guards = true,
            Packet::Waits(hash) => self.waits(&hash),
            Packet::Watch(place, blob) if self.hosting => return self.accept_watch(i, place, blob),
            Packet::Unwatch(place) => self.drop_watched(i, &place),
            Packet::Watch(..) => return Ok(Err("Wir bewachen niemanden".into())),
            Packet::AskSafe(number) if self.hosting => self.show_safe(i, &number),
            Packet::Keep(number, blob) if self.hosting => self.accept_safe(i, number, blob)?,
            Packet::Safe(blob) => return self.kept(i, &blob),
            Packet::AskSafe(_) | Packet::Keep(..) => return Ok(Err("Wir heben nichts für andere auf".into())),
        }
        Ok(Ok(()))
    }

    /// Bezahlt aus dem Guthaben auf der Kette, verschickt aber noch nichts.
    fn own_payment(&mut self, to: Address, amount: u64) -> Result<Transaction, String> {
        let book = self.checked_book()?;
        let mut signer = Signer { dir: self.wallet_dir, params: self.params, node: &mut *self.node };
        signer.prepare(&self.wallet, &book, Key::Everyday, to, amount, u64::MAX)
    }

    /// Legt den Kanal an und unterschreibt die Einzahlung, verschickt sie aber noch nicht.
    fn prepare(&mut self, i: usize, card: Card, amount: u64) -> Result<(), String> {
        let opening = self.entries[i].new_opening(&self.wallet, card.is_backed(), self.spare);
        let cards = [opening.card(), card];
        // Der zweite Kanal gleicht dem ersten. Zwischen Vermittlern passen mehr Zahlungen hinein.
        let room = if self.hosting { MAX_ROOM } else { MAX_LOCKED } as u16;
        let deal = self.first_deal(i).unwrap_or(Deal { delay: self.params.channel_delay, room, code: None });
        let output = funding(&cards, amount, deal)?;
        let deposit = self.own_payment(output.to, output.amount)?;
        let index = deposit.outputs.iter().position(|o| *o == output).ok_or("Einzahlung fehlt")? as u32;
        let at = OutPoint { txid: deposit.txid(), index };
        let (channel, _) = Channel::new(self.params, deal, opening, 0, cards, amount, at)?;
        let e = &mut self.entries[i];
        (e.channel, e.deposit, e.plan) = (Some(channel), Some(deposit), None);
        Ok(())
    }

    /// Was im eigenen Kanal gilt, zu dem dieser gehört.
    fn first_deal(&self, i: usize) -> Option<Deal> {
        let first = self.entries[self.root_of(i)?].channel.as_ref()?;
        Some(Deal { delay: first.delay(), room: first.room() as u16, code: None })
    }

    /// Lassen wir uns auf diese Wartezeit ein? Im Gegenkanal gilt auch, was wir im ersten hatten.
    fn fits(&self, i: usize, deal: &Deal) -> bool {
        deal.delay == self.params.channel_delay || self.first_deal(i).is_some_and(|own| own.delay == deal.delay)
    }

    fn message(&mut self, i: usize, message: Message, heard: Option<Heard>) -> Result<Result<(), String>, String> {
        // Das kann jeder Fremde schicken, noch bevor er eingezahlt hat.
        if self.entries[i].channel.is_none() {
            return Ok(Err("Nachricht ohne Kanal".into()));
        }
        // Vor der bestätigten Einzahlung ist eine Zahlung nichts wert. Vielleicht kennt nur
        // unsere Node den Block noch nicht: Nach dem Neuverbinden kommt der Vorschlag wieder.
        if let (Message::Propose(..), None) = (&message, &heard) {
            if !self.entries[i].is_alive() {
                let place = self.entries[i].deposit_at();
                let coins = self.signer().outputs(&[place]);
                self.look_at(i, coins)?;
            }
            if !self.entries[i].is_alive() {
                return Ok(Err("Die Einzahlung ist noch nicht bestätigt".into()));
            }
        }
        let e = &mut self.entries[i];
        let Some(channel) = &mut e.channel else { return Ok(Err("Nachricht ohne Kanal".into())) };
        let told = if let Message::Hello { number, .. } = &message { Some(*number) } else { None };
        let is_newest = matches!(message, Message::Newest(..));
        // Wer am Zug ist, klären beide nach jeder Unterbrechung neu.
        let is_lasting = !matches!(message, Message::Hello { .. } | Message::AskTurn | Message::Turn);
        let changes = if let Message::Propose(changes, _) = &message { changes.clone() } else { vec![] };
        if matches!(message, Message::Turn | Message::Propose(..)) {
            e.asked = false;
        }
        let Heard { number, paying, reply } = heard.unwrap_or_else(|| Heard::new(channel, message));
        let reply = match reply {
            Ok(reply) => reply,
            Err(why) => return Ok(Err(why.into())),
        };
        let (now, done) = (channel.state().number, channel.finished());
        let paid = if channel.pending().is_empty() { paying } else { vec![] };
        if let Some(told) = told {
            e.synced = told == now;
        }
        e.synced |= is_newest;
        let mut wrapped = vec![];
        for change in &changes {
            let Change::Lock { hash, .. } = change else { continue };
            if let Some(at) = e.wrapped.iter().position(|(h, _)| h == hash) {
                wrapped.extend(e.wrapped.remove(at));
            }
            let Some(at) = e.announced.iter().position(|o| o.hash == *hash) else { continue };
            let order = e.announced.remove(at).expect("eben gefunden");
            if !e.tasks.iter().any(|t| t.order.hash == order.hash) {
                e.tasks.push(Task { order, own: false, passed: false });
            }
        }
        let took = e.since.filter(|_| !paid.is_empty()).map(|t| t.elapsed().as_millis());
        if !paid.is_empty() {
            e.since = None;
            // Nach einer schlichten Zahlung folgt eher noch eine von uns.
            e.passing = paid.iter().any(|c| !matches!(c, Change::Pay(_)));
        }
        for (hash, parcel) in wrapped {
            self.keep_parcel(hash, parcel);
        }
        for change in &changes {
            match change {
                // War ein Räumungscode dabei, gehört uns ab jetzt der andere Platz.
                Change::Redeem(code) => self.cleared(code)?,
                Change::Reject(hash) => self.returned(i, hash)?,
                _ => {}
            }
        }
        if now > number && is_newest {
            self.lose_track(i)?;
            if now > number + 1 {
                self.is_aged(true);
            }
        }
        if is_lasting {
            self.save(i)?;
        }
        let e = &mut self.entries[i];
        reply.into_iter().for_each(|m| e.send(Packet::Channel(m)));
        let name = e.name();
        for change in &paid {
            match change {
                Change::Pay(amount) => {
                    let amount = format_amount(*amount);
                    self.said.push(took.map_or(format!("Bezahlt: {amount}"), |ms| format!("Bezahlt: {amount} ({ms} ms)")));
                }
                Change::Redeem(code) => self.redeemed(code)?,
                _ => {}
            }
        }
        if now > number && is_newest && paid.is_empty() {
            self.said.push(format!("Kanal {name}: Stand von der Gegenseite wiederhergestellt"));
        } else if now > number {
            let got = changes.iter().filter_map(|c| if let Change::Pay(amount) = c { Some(*amount) } else { None });
            self.said.extend(got.map(|amount| format!("Erhalten: {}", format_amount(amount))));
        }
        if let Some(done) = done {
            match self.insist(&done) {
                Ok(_) => self.said.push(format!("Kanal {name}: gemeinsam geschlossen, Auszahlung verschickt")),
                // Der andere war schneller, oder `look_at` holt es nach.
                Err(_) => self.said.push(format!("Kanal {name}: gemeinsam geschlossen")),
            }
        }
        self.fulfil(i)?;
        Ok(Ok(()))
    }

    /// Erledigt den nächsten Wunsch, wenn wir am Zug sind, und bittet sonst darum.
    fn fulfil(&mut self, i: usize) -> Fatal {
        self.fulfil_all(&[i])
    }

    /// Dasselbe für mehrere Kanäle. Unterschrieben wird auf allen Kernen zugleich.
    fn fulfil_all(&mut self, which: &[usize]) -> Fatal {
        let mut chosen = BTreeMap::new();
        for i in which {
            chosen.extend(self.choose(*i)?.map(|c| (*i, c)));
        }
        let which: Vec<_> = chosen.keys().copied().collect();
        let jobs = self.entries.pick(&which).into_iter().filter_map(|(i, e)| {
            let (changes, orders) = chosen.remove(&i)?;
            Some((i, e.channel.as_mut()?, changes, orders))
        });
        let jobs = jobs.collect();
        for (i, orders, signed) in on_all_cores(jobs, |(i, channel, changes, orders)| (i, orders, channel.propose_all(changes))) {
            match signed {
                Ok(message) => {
                    self.entries[i].since.get_or_insert_with(Instant::now);
                    self.save(i)?;
                    self.locks_direct(i, &orders)?;
                    orders.chunks(MAX_ORDERS).for_each(|o| self.entries[i].send(Packet::Orders(o.to_vec())));
                    self.entries[i].send(Packet::Channel(message));
                }
                Err(why) => self.said.push(format!("Fehler: {why}")),
            }
        }
        Ok(())
    }

    /// Welche Wünsche gehen in Kanal `i` jetzt zusammen, mit welchen Aufträgen? Bittet um den Zug, wenn
    /// wir ihn nicht haben.
    fn choose(&mut self, i: usize) -> Result<Option<Chosen>, String> {
        let e = &mut self.entries[i];
        // Was schon gewöhnlich schließt, darf noch auf den Ersatzweg wechseln. Dafür ist der Zug egal.
        let late = |c: &Channel| c.is_closing() && !c.is_rescuing() && e.wishes.iter().any(|w| matches!(w, Wish::Rescue));
        let Some(channel) = e.channel.as_mut().filter(|c| e.synced && c.is_settled() && (!c.is_closing() || late(c))) else { return Ok(None) };
        if channel.is_closing() {
            e.wishes.retain(|w| matches!(w, Wish::Rescue));
        }
        let Some(wish) = e.wishes.front() else { return Ok(None) };
        if !channel.is_my_turn() && !channel.is_closing() {
            if !e.asked {
                e.asked = true;
                e.since.get_or_insert_with(Instant::now);
                e.send(Packet::Channel(Message::AskTurn));
            }
            return Ok(None);
        }
        if wish.closes() {
            let rescues = matches!(wish, Wish::Rescue);
            e.wishes.pop_front();
            match if rescues { channel.rescue_together() } else { channel.close_together() } {
                Ok(part) => {
                    e.since.get_or_insert_with(Instant::now);
                    self.save(i)?;
                    self.entries[i].send(Packet::Channel(Message::Close(part)));
                }
                Err(why) => self.said.push(format!("Fehler: {why}")),
            }
            return Ok(None);
        }
        // Alles, was ansteht, mit einer Unterschrift. Nur wer sein Guthaben packt, tut das allein.
        let packs = |w: &Wish| matches!(w, Wish::Change(Change::Lock { hash, .. }, _) if channel.code() == Some(*hash));
        let end = e.wishes.iter().position(|w| w.closes() || packs(w)).unwrap_or(e.wishes.len());
        let wishes: Vec<_> = e.wishes.drain(..end.clamp(1, MAX_CHANGES)).filter_map(Wish::change).collect();
        let fits = channel.sort_out(wishes.iter().map(|(change, _)| change));
        // Solange das Guthaben hier umzieht, kommt nichts dazu. Sonst verriete der Kunde seinen Code
        // nicht, oder er verlöre das Neue damit. `duties` sucht einen anderen Weg.
        let is_moving = channel.is_moving();
        let (mut changes, mut orders) = (vec![], vec![]);
        for ((change, task), fits) in wishes.into_iter().zip(fits) {
            match fits {
                _ if is_moving && matches!(change, Change::Pay(_) | Change::Lock { .. }) => {}
                Ok(()) => {
                    changes.push(change);
                    orders.extend(task.map(|t| t.order));
                    e.tasks.extend(task);
                }
                Err(why) if task.is_none() => self.said.push(format!("Fehler: {why}")),
                // `duties` sucht einen anderen Weg oder gibt sie zurück.
                Err(_) => {}
            }
        }
        Ok((!changes.is_empty()).then_some((changes, orders)))
    }

    // -- Kette -----------------------------------------------------------

    fn look_at_chain(&mut self) -> Fatal {
        self.follow_switch();
        // Viele Kanäle mit einer Frage. Einzeln käme ein großer Vermittler nicht mehr nach.
        let open: Vec<_> = (0..self.entries.len()).filter(|i| !self.entries[*i].closed && self.entries[*i].channel.is_some()).collect();
        for part in open.chunks(MAX_LOOK) {
            let places: Vec<_> = part.iter().map(|i| self.entries[*i].deposit_at()).collect();
            let found = self.signer().places(&places);
            // Mitglieder einer Gruppe liegen am selben Ort, jedes muss ihn sehen.
            let coins: HashMap<_, _> = found.iter().flat_map(|p| p.coins.iter().copied()).collect();
            for (i, (at, ..)) in part.iter().zip(&places) {
                let mine = found.as_ref().map_err(String::clone).and_then(|p| p.only(at, coins.get(at).copied()));
                self.look_at(*i, mine)?;
            }
        }
        if self.entries.iter().all(|e| e.channel.is_none() || e.closed)
            && let Ok(coins) = self.signer().utxos(&[])
        {
            self.saw(&coins);
        }
        if self.is_stale() && self.entries.iter().any(|e| e.link.is_some()) {
            self.entries.iter_mut().for_each(Entry::unlink);
            self.said.push("Sofort bezahlen macht Pause, bis die Blockchain wieder aktuell ist".into());
        }
        self.forget_strangers();
        self.forget_closed();
        self.tidy_shelf();
        self.expected.retain(|_, secret| self.entries.find(secret).is_some());
        self.forget_room();
        if self.pocket.leaving.is_none() {
            self.pair_up()?;
            self.gather()?;
        }
        self.tidy_teams()?;
        self.tend_pocket()?;
        self.tend_boxes()?;
        self.tidy_cards()?;
        self.tend_sends()?;
        // Vor dem Teilen: Was gerade geteilt wird, ist erst mit dem nächsten Block wieder da.
        self.tend_payout();
        self.keep_change();
        self.report();
        if let Err(why) = self.guard_others()
            && why != self.trouble
        {
            self.said.push(format!("Wächter: {why}"));
            self.trouble = why;
        }
        Ok(())
    }

    /// Schaut nach der Einzahlung und tut, was auf der Kette nötig ist.
    fn look_at(&mut self, i: usize, coins: Result<Coins, String>) -> Fatal {
        match coins.and_then(|c| self.watch(i, c)) {
            Ok(changed) => {
                self.trouble.clear();
                self.entries[i].trouble.clear();
                if changed {
                    self.save(i)?;
                }
            }
            Err(why) => {
                // Haben alle dasselbe Problem, reicht eine Meldung, und bei einem einzelnen Kanal auch.
                if why != self.trouble && why != self.entries[i].trouble {
                    self.said.push(format!("Kanal {}: {why}", self.entries[i].name()));
                }
                self.entries[i].trouble.clone_from(&why);
                self.trouble = why;
            }
        }
        Ok(())
    }

    fn leave(&mut self, i: usize) -> Result<(), String> {
        if self.entries[i].seat.as_ref().is_some_and(|s| !s.is_down()) {
            return self.unfold(i);
        }
        let at = self.entries[i].channel.as_ref().expect("offener Kanal").funding();
        let waited = self.push(at);
        let newest = self.entries[i].channel.as_ref().expect("offener Kanal").state().number;
        let rival = self.rival(at, newest, false);
        let money = if waited > 1 || rival.is_some() { self.fee_coin(at).ok() } else { None };
        let channel = self.entries[i].channel.as_ref().expect("offener Kanal");
        let plain = channel.close_alone(None)?;
        let better = money.and_then(|m| channel.close_against(Some(&m.purse(waited)), rival).ok());
        better.iter().chain([&plain]).for_each(|tx| self.sent(tx));
        if let Some(tx) = better && self.insist(&tx).is_ok() {
            return Ok(());
        }
        self.insist(&plain).map(drop)
    }

    /// Schickt die gemeinsame Auszahlung noch einmal hinaus. Wartet sie schon länger, legen wir eine höhere Gebühr
    /// dazu: Wollen alle zugleich aussteigen, sind die Blöcke voll, und einen Alleingang gibt es ohne ML-DSA nicht.
    fn pay_out(&mut self, i: usize, done: &Transaction) {
        let at = done.inputs[0];
        let waited = self.push(at);
        let rival = self.rival(at, FINAL, false);
        let money = if waited > 1 || rival.is_some() { self.fee_coin(at).ok() } else { None };
        let better = money.and_then(|m| self.entries[i].channel.as_ref()?.finish_against(&m.purse(waited), rival));
        better.iter().chain([done]).for_each(|tx| self.sent(tx));
        if better.is_none_or(|tx| self.insist(&tx).is_err()) {
            let _ = self.insist(done);
        }
    }

    /// Merkt sich, seit wann wir das Guthaben `at` auf der Kette ausgeben wollen, und sagt,
    /// wie viele Blöcke das her ist.
    fn push(&mut self, at: OutPoint) -> u64 {
        let height = self.height;
        self.pushes.retain(|_, p| height < p.since + MAX_PUSH);
        height.saturating_sub(self.pushes.entry(at).or_insert(Push { since: height, money: None, sent: vec![], rival: None }).since)
    }

    /// Merkt sich eine eigene Fassung. Uns selbst überbieten wir nicht.
    fn sent(&mut self, tx: &Transaction) {
        let id = tx.txid();
        if let Some(p) = self.pushes.get_mut(&tx.inputs[0]).filter(|p| !p.sent.contains(&id)) {
            p.sent.push(id);
        }
    }

    /// Will im Wartebereich unserer Node schon etwas Fremdes das Guthaben `at` ausgeben, das uns schadet? Erst wenn wir
    /// `PATIENT` Blöcke lang nicht daran vorbeikamen: Sonst triebe uns jemand mit einem hohen Gebot hoch, das er nie bezahlen
    /// muss. Es zählt der Platz, nicht die Zahlung, sonst wechselte er sie einfach mit jedem Block. Ein Stand ab `newest`
    /// schadet nicht, und die Auszahlung nur, solange `is_newest` nicht gilt.
    fn rival(&mut self, at: OutPoint, newest: u64, is_newest: bool) -> Option<Rival> {
        let text = (self.node)(&format!("rival {}", hex::encode(point_bytes(&at)))).ok()?;
        let [fee, least, raw] = text.split(' ').collect::<Vec<_>>()[..] else { return None };
        let (fee, least, tx) = (fee.parse().ok()?, least.parse().ok()?, read_tx(raw).ok()?);
        let first = tx.unlocks.first()?;
        let is_good = update_in(first).is_some_and(|(number, _)| number >= newest) || is_newest && is_split(first);
        let (id, height) = (tx.txid(), self.height);
        let push = self.pushes.get_mut(&at)?;
        if is_good || push.sent.contains(&id) {
            push.rival = None;
            return None;
        }
        let since = *push.rival.get_or_insert(height);
        (since + PATIENT <= height).then_some(Rival { fee, least })
    }

    /// Eigenes Geld für die Gebühr der Zahlung, die `at` ausgibt. Jede neue Fassung nimmt
    /// dasselbe, denn die vorige hält es im Wartebereich noch fest.
    fn fee_coin(&mut self, at: OutPoint) -> Result<FeeCoin, String> {
        if let Some(money) = self.pushes.get(&at).and_then(|p| p.money.clone())
            && !self.signer().utxos(&[money.at])?.coins.is_empty()
        {
            return Ok(money);
        }
        let money = self.purse()?;
        if let Some(p) = self.pushes.get_mut(&at) {
            p.money = Some(money.clone());
        }
        Ok(money)
    }

    /// Liefert, ob sich etwas zu Speicherndes geändert hat.
    fn watch(&mut self, i: usize, coins: Coins) -> Result<bool, String> {
        let channel = self.entries[i].channel.as_ref().expect("vom Aufrufer geprüft");
        let (at, started) = (channel.funding(), channel.is_started());
        self.saw(&coins);
        let e = &mut self.entries[i];
        let new_block = std::mem::replace(&mut e.looked, coins.height) != coins.height;
        let channel = e.channel.as_ref().expect("eben da");
        if let Some((_, coin)) = coins.coins.first() {
            // Etwas anderes als vereinbart: Aus diesem Guthaben wird nie die Einzahlung.
            let due = e.seat.as_ref().map_or_else(|| channel.deposit(), Seat::output);
            if coin.output != due {
                self.never_real(i);
                return Ok(false);
            }
            (e.alive, e.spent, e.over) = (coins.height, false, None);
            let funded = e.seat.as_mut().map_or_else(|| channel.is_funded(&coins), |s| s.saw(&coins));
            let is_down = e.seat.as_ref().is_none_or(Seat::is_down);
            let (news, must) = (funded && !e.funded, channel.must_close_early(coins.clock, |hash| e.tasks.iter().any(|t| t.passed && t.order.hash == *hash)));
            e.funded = funded;
            e.born = coins.coins.iter().map(|(_, u)| u.height).max().unwrap_or(0);
            // Wurde unsere Zahlung aus dem Wartebereich verdrängt, geht sie hier nochmal hinaus.
            let (done, cleared) = (channel.finished(), channel.is_cleared());
            if new_block && is_down && cleared {
                let waited = self.push(at);
                if let Ok(tx) = self.entries[i].channel.as_ref().expect("eben da").sweep(waited) {
                    let _ = self.insist(&tx);
                }
            } else if new_block && is_down && let Some(done) = done {
                self.pay_out(i, &done);
            } else if new_block && !cleared && (e.leaving || must || done.is_some()) {
                let _ = self.leave(i);
            }
            if news && started {
                self.said.push(format!("Kanal {}: offen, jetzt geht sofort bezahlen", self.entries[i].name()));
                self.fulfil(i)?;
            }
            return Ok(news);
        }
        if !new_block || !(started || self.entries[i].is_lost()) {
            return Ok(false);
        }
        if self.entries[i].seat.is_some() {
            match self.descend(i)? {
                Step::Nothing => {}
                Step::Down => {
                    // Gleich noch einmal hinsehen, statt einen Block zu verlieren.
                    self.entries[i].looked = 0;
                    return Ok(true);
                }
                Step::Swept => {
                    self.entries[i].spent = true;
                    let since = *self.entries[i].over.get_or_insert(coins.height);
                    return Ok(coins.height >= since + FREE_REORG && self.is_over(i, None)?);
                }
            }
        }
        let is_down = self.entries[i].seat.as_ref().is_none_or(Seat::is_down);
        let found = if is_down { self.trail(at, self.entries[i].alive.saturating_sub(LOOK_BACK))? } else { vec![] };
        let coins = Coins { coins: unspent(at, &found), ..coins };
        let (seen, heights): (Vec<_>, Vec<_>) = found.into_iter().map(|f| (f.tx, f.height)).unzip();
        if seen.is_empty() {
            // Noch nicht bestätigt. Beim Eröffnenden geht die Einzahlung mit jedem Block nochmal hinaus.
            if let Some(tx) = self.entries[i].deposit.clone() {
                let _ = self.pay_in(&tx);
            }
            self.entries[i].gone = self.never_paid(i)?;
            return Ok(false);
        }
        if self.entries[i].channel.as_ref().is_some_and(|c| c.is_bait(&seen)) {
            self.never_real(i);
            return Ok(false);
        }
        let first = !self.entries[i].spent;
        self.entries[i].spent = true;
        if first {
            self.said.push(format!("Kanal {}: wird auf der Kette ausgezahlt", self.entries[i].name()));
        }
        self.act(i, &seen, &heights, &coins)
    }

    /// Die zugesagte Einzahlung ist etwas anderes. Uns gehört in so einem Kanal nichts, also weg damit. War sie
    /// schon einmal bestätigt, kann das nicht sein, und dann werfen wir nichts weg.
    fn never_real(&mut self, i: usize) {
        let e = &mut self.entries[i];
        if !e.funded && !e.gone && e.channel.as_ref().is_some_and(|c| c.me() == 1) {
            e.gone = true;
            e.unlink();
            self.said.push(format!("Kanal {}: {NO_DEPOSIT}", self.entries[i].name()));
        }
    }

    /// Alle bestätigten Zahlungen, die an der Einzahlung hängen.
    fn trail(&mut self, at: OutPoint, mut from: u64) -> Result<Vec<Found>, String> {
        let mut points = vec![at];
        let mut seen: Vec<Found> = vec![];
        while from <= self.height {
            let list: String = points.iter().map(|at| format!(" {}", hex::encode(point_bytes(at)))).collect();
            let text = (self.node)(&format!("spends {from}{list}"))?;
            let mut lines = text.lines();
            let next = lines.next().and_then(|n| n.parse().ok()).filter(|n| *n > from).ok_or("Die Node antwortet unverständlich")?;
            seen.extend(lines.map(read_found).collect::<Result<Vec<_>, _>>()?);
            // Für den nächsten Abschnitt: letzter Stand, dahinter die Ausgänge der Auszahlung.
            while let Some(tx) = seen.iter().map(|f| &f.tx).find(|tx| tx.inputs.first() == Some(&points[0])) {
                let txid = tx.txid();
                points[0] = OutPoint { txid, index: 0 };
                if !is_state(tx) {
                    points.extend((0..tx.outputs.len() as u32).map(|index| OutPoint { txid, index }));
                }
            }
            from = next;
        }
        Ok(seen)
    }

    /// `heights`: in welchem Block jede von `seen` steht. `coins`: was davon noch da ist, siehe `unspent`.
    fn act(&mut self, i: usize, seen: &[Transaction], heights: &[u64], coins: &Coins) -> Result<bool, String> {
        let height = coins.height;
        // Der letzte eingereichte Stand, falls ihn noch niemand ersetzt oder ausgezahlt hat.
        let state = seen.last().filter(|tx| is_state(tx)).map(|tx| OutPoint { txid: tx.txid(), index: 0 });
        let state = state.and_then(|at| coins.coins.iter().find(|(p, _)| *p == at));
        self.entries[i].due = state.map(|(_, u)| u.clock + u64::from(self.params.channel_delay));
        let state = state.map(|(at, _)| *at);
        // Ab dem ersten eingereichten Stand läuft auch unsere Zeit, wer immer ihn einreichte.
        self.push(self.entries[i].channel.as_ref().expect("offener Kanal").funding());
        let since: HashMap<_, _> = self.pushes.iter().map(|(at, p)| (*at, p.since)).collect();
        let waited = |at: &OutPoint| since.get(at).map_or(0, |s| height.saturating_sub(*s));
        let act = |run: &Self, purse: Option<&Purse>, rivals: &HashMap<OutPoint, Rival>| {
            let channel = run.entries[i].channel.as_ref().expect("offener Kanal");
            channel.act_against(coins, seen, purse, waited, |at| rivals.get(at).copied()).map_err(String::from)
        };
        // Erst ohne eigenes Geld: Das braucht nur, wer einen alten Stand ersetzt oder schon
        // länger auf seine Bestätigung wartet.
        let mut todo = act(self, None, &HashMap::new());
        // Liegt uns dabei etwas im Weg?
        let newest = self.entries[i].channel.as_ref().expect("offener Kanal").state().number;
        let highest = seen.iter().filter_map(|tx| update_in(tx.unlocks.first()?)).map(|(number, _)| number).max();
        let is_newest = highest.is_some_and(|number| number >= newest);
        let places: Vec<_> = todo.as_ref().map_or_else(|_| state.into_iter().collect(), |t| t.iter().map(|tx| tx.inputs[0]).collect());
        let mut rivals = HashMap::new();
        for at in places {
            self.push(at);
            rivals.extend(self.rival(at, newest, is_newest).map(|r| (at, r)));
        }
        if !rivals.is_empty() && todo.is_ok() {
            todo = act(self, None, &rivals);
        }
        let late = todo.as_ref().is_ok_and(|t| t.iter().any(|tx| waited(&tx.inputs[0]) > 1));
        // Hier hängt höchstens eine Zahlung am eigenen Geld: das Ersetzen oder das Auszahlen.
        if let Some(at) = state.filter(|_| todo.is_err() || late) {
            self.push(at);
            match self.fee_coin(at) {
                Ok(money) => todo = act(self, Some(&money.purse(0)), &rivals),
                Err(why) if todo.is_err() => return Err(why),
                Err(_) => {}
            }
        }
        let todo = todo?;
        for tx in &todo {
            self.push(tx.inputs[0]);
            self.sent(tx);
            // Meist wartet dieselbe Zahlung schon auf den nächsten Block.
            if self.insist(tx).is_ok() {
                self.said.push(format!("Kanal {}: nächster Schritt der Auszahlung verschickt", self.entries[i].name()));
            }
        }
        let e = &mut self.entries[i];
        let channel = e.channel.as_mut().expect("offener Kanal");
        // Löste der andere auf der Kette ein, steht dort sein Geheimcode. Damit holen wir uns
        // das Geld von dem, für den wir weitergereicht haben.
        let codes: Vec<_> = seen.iter().flat_map(|tx| tx.unlocks.iter().flat_map(|u| secrets_in(u))).collect();
        let wanted: Vec<_> = codes.into_iter().filter(|c| channel.locks().any(|l| l.hash == sha256(c)) && channel.secret(&sha256(c)).is_none()).collect();
        let learned = wanted.clone();
        wanted.into_iter().for_each(|c| channel.remember(c));
        // Fertig ist es, wenn nichts mehr offen ist und das auch so bleibt.
        // Wurde geräumt, sagt die Nummer des letzten Standes nichts: Was in ihm unterwegs war, kam vielleicht längst an.
        let ended_with = highest.filter(|_| !channel.was_swept(seen));
        let last = channel.last_steps(seen);
        let known = seen.iter().zip(heights).filter(|(tx, _)| last.iter().any(|l| std::ptr::eq(*l, *tx))).map(|(_, h)| *h).max();
        e.over = channel.is_over(coins, seen).then(|| known.unwrap_or(coins.height));
        let over = e.over.is_some_and(|since| coins.height >= since + FREE_REORG);
        learned.iter().try_for_each(|code| self.cleared(code))?;
        Ok(over && self.is_over(i, ended_with)? || !learned.is_empty())
    }

    /// Hier ist nichts mehr zu tun. `last`: der Stand, der auf der Kette am Ende galt, falls einer. Nur wenn es genau der ist, den wir
    /// kennen, sahen wir, was aus jeder Zahlung darin wurde.
    fn is_over(&mut self, i: usize, last: Option<u64>) -> Result<bool, String> {
        self.ends(i, last)?;
        let is_ours = last.is_some() && last == self.entries[i].channel.as_ref().map(|c| c.state().number);
        (self.entries[i].closed, self.entries[i].ended) = (true, self.clock);
        if !is_ours {
            self.lose_track(i)?;
        }
        self.unwatch(i);
        self.doors.close(&self.entries[i].secret);
        self.entries[i].unlink();
        self.said.push(format!("Kanal {}: ausgezahlt und geschlossen", self.entries[i].name()));
        Ok(true)
    }

    /// Eigenes Guthaben, das eine Gebühr bezahlt, die der Kanal nicht hergibt.
    fn purse(&mut self) -> Result<FeeCoin, String> {
        let book = self.checked_book()?;
        let mut signer = self.signer();
        let funds: Coins = signer.coins("funds")?;
        let usable = funds.coins.iter().filter(|(_, u)| is_mature(&funds, u) && u.output.amount >= MIN_PURSE);
        // Was ein Auftrag festhält, nur wenn es sonst nichts gibt.
        let found = usable.max_by_key(|(at, u)| (!funds.avoids(at), u.output.amount)).and_then(|(at, u)| Some((*at, u.output, book.find(&u.output.to)?)));
        let (at, output, own) =
            found.ok_or("Jemand hat einen alten Stand eingereicht. Zum Ersetzen fehlt ein kleines Guthaben außerhalb des Kanals")?;
        let change = signer.change(&book)?;
        Ok(FeeCoin { at, output, slot: Rc::new(self.wallet.slot(own)), change: self.wallet.address_at(change) })
    }
}

/// Was von der Einzahlung `at` auf der Kette noch da ist: der zuletzt eingereichte Stand oder die Ausgänge der Auszahlung.
/// `found` enthält jede Zahlung, die davon etwas ausgibt. Deshalb fragen wir hier niemanden: Wer einen alten Stand
/// einreicht, darf an die tausend eigene Ausgänge anhängen, und bis die alle abgefragt wären, gälte er.
fn unspent(mut at: OutPoint, found: &[Found]) -> Vec<(OutPoint, Utxo)> {
    let mut coins = vec![];
    while let Some(f) = found.iter().find(|f| f.tx.inputs.first() == Some(&at)) {
        let (txid, height, clock) = (f.tx.txid(), f.height, f.clock);
        let is_state = is_state(&f.tx);
        let count = if is_state { 1 } else { f.tx.outputs.len() };
        let coin = |(index, output): (u32, &TxOutput)| (OutPoint { txid, index }, Utxo { output: *output, height, clock, coinbase: false });
        coins = (0..).zip(&f.tx.outputs).take(count).map(coin).collect();
        if !is_state {
            break;
        }
        at = OutPoint { txid, index: 0 };
    }
    let spent: HashSet<_> = found.iter().flat_map(|f| &f.tx.inputs).collect();
    coins.retain(|(at, _)| !spent.contains(at));
    coins
}

/// Reicht diese Zahlung einen Stand ein? Sonst zahlt sie aus.
fn is_state(tx: &Transaction) -> bool {
    tx.unlocks.first().and_then(|u| update_in(u)).is_some_and(|(number, _)| number != FINAL)
}

/// Bittet um die erste Unterschrift. Auch nach einem Neustart dieselbe Bitte.
fn fund_packet(e: &Entry) -> Option<Packet> {
    let c = e.channel.as_ref()?;
    Some(Packet::Fund(Box::new(c.card()), c.state().balance[0], c.deal(), c.funding(), c.own_part()))
}

/// Nur in Tests schickt ein Vermittler einem Kunden einen Köder, siehe `bait`.
#[cfg(not(test))]
fn lies(_: &Path) -> bool {
    false
}
#[cfg(not(test))]
fn lie(_: &Path, _: impl FnOnce() -> Opening, _: Card) -> Option<Packet> {
    None
}
#[cfg(test)]
use noise::bait::{lie, lies};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitations_notice_typos() {
        let params = Params::regtest();
        let code = invite(&params, "192.168.1.2:4000", &[7; 32]);
        assert_eq!(read_invite(&params, &code), Some((Target::parse("192.168.1.2:4000", 0).unwrap(), [7; 32])));
        assert_eq!(read_invite(&Params::testnet(), &code), None);
        for (from, to) in [("192", "193"), ("0707", "0708"), ("#", ""), (":4000", ":4001")] {
            assert_eq!(read_invite(&params, &code.replacen(from, to, 1)), None, "{from}");
        }
        assert_eq!(read_invite(&params, &code[..code.len() - 1]), None);
        assert_eq!(read_invite(&params, "x#ä"), None);
    }

    #[test]
    fn packets_survive_the_wire() {
        for p in [Packet::Backs, Packet::Expects([6; 32]), Packet::Room, Packet::Code([3; 32]), Packet::Reach(vec![]), Packet::Reach(vec![([4; 32], 1), ([5; 32], 0)]), Packet::Role(true), Packet::Role(false), Packet::Ping, Packet::AskCard, Packet::Start((1, vec![5; 9])), Packet::Channel(Message::AskTurn)] {
            let raw = p.encode();
            assert_eq!(format!("{:?}", Packet::decode(&raw).unwrap()), format!("{p:?}"));
            assert!(Packet::decode(&[&raw[..], &[0]].concat()).is_err());
        }
        assert!(Packet::decode(&[]).is_err() && Packet::decode(&[99]).is_err());
        let card = Deposit { stem: [1; 32], owner: [2; 32], blob: Box::new([3; SEALED_CARD]) };
        let bundle = |n| Packet::Stock(vec![card.clone(); n]);
        let answers = |n| Packet::Stocked(vec![([1; 32], true); n]);
        let (full, parcel) = (cards::MAX_BUNDLE, Some(Box::new([5; std::mem::size_of::<Parcel>()])));
        for p in [
            Packet::Boxes, bundle(0), bundle(full), answers(full), Packet::Stocked(vec![([1; 32], false)]), Packet::AskBox([1; 32]), Packet::Box([1; 32], None),
            Packet::Box([1; 32], Some(card.blob.clone())), Packet::Parcel(Hash([4; 32]), None), Packet::Parcel(Hash([4; 32]), parcel), Packet::AskParcel(Hash([4; 32])),
        ] {
            let raw = p.encode();
            assert!(raw.len() < link::MAX_FRAME - 100, "{}", raw.len());
            assert_eq!(format!("{:?}", Packet::decode(&raw).unwrap()), format!("{p:?}"));
            assert!(Packet::decode(&[&raw[..], &[0]].concat()).is_err() && Packet::decode(&raw[..raw.len() - 1]).is_err());
        }
        assert!(Packet::decode(&bundle(full + 1).encode()).is_err() && Packet::decode(&answers(full + 1).encode()).is_err());
        // So liest es 0.7.3: Alles außer 1 heißt „kein Vermittler“, und gleich danach kommt die richtige Antwort.
        assert_eq!(Packet::Boxes.encode(), [21, 3]);
        // Eine erfundene Entfernung ließe sonst unsere eigene überlaufen.
        for (n, good) in [(1, true), (MAX_HOSTS - 1, true), (MAX_HOSTS, false), (255, false)] {
            assert_eq!(Packet::decode(&Packet::Reach(vec![([1; 32], n)]).encode()).is_ok(), good, "{n}");
        }
    }

    /// Auch der vollste Kanal zwischen zwei Vermittlern lässt sich vorschlagen, abgleichen und bewachen.
    #[test]
    fn the_largest_state_fits_into_one_message() {
        let params = Params::regtest();
        let payout = Address { version: crate::conditions::ADDRESS_VERSION, hash: [7; 32] };
        let deal = Deal { room: MAX_ROOM as u16, ..params.channel_delay.into() };
        let (mut a, mut b) = team::tests::pair(&params, deal, payout);
        let change = |n: usize| Change::Lock { amount: crate::params::COIN / 100, hash: sha256(&n.to_le_bytes()), expiry: 500 };
        let first = a.propose_all((0..MAX_ROOM).map(change).collect()).unwrap();
        let size = |m: &Message| Packet::Channel(m.clone()).encode().len();
        assert!(size(&first) < link::MAX_FRAME - 100, "{}", size(&first));
        let accept = b.handle(first).unwrap().unwrap();
        a.handle(accept).unwrap();
        assert!(a.state().locked.len() == MAX_ROOM);
        let newest = a.handle(Message::Hello { number: 0, pending: false }).unwrap().unwrap();
        assert!(size(&newest) < link::MAX_FRAME - 100, "{}", size(&newest));
        assert!(a.guard().encode().len() < MAX_BLOB - 100, "{}", a.guard().encode().len());
        let order = Order { hash: Hash([1; 32]), to: route::Hint { host: [2; 32], alias: [3; 32] }, amount: 4, expiry: 5 };
        let orders = Packet::Orders(vec![order; MAX_ORDERS]).encode();
        assert!(orders.len() < link::MAX_FRAME - 100 && Packet::decode(&orders).is_ok());
        assert!(Packet::decode(&Packet::Orders(vec![order; MAX_ORDERS + 1]).encode()).is_err());
    }

    /// Die Kennung verrät das Geheimnis nicht, und jede Einladung hat ihre eigene.
    #[test]
    fn names_come_from_the_secret() {
        let entry = |s| Entry::new([s; 32], [0; 32], Address { version: 1, hash: [0; 32] }, None, 0);
        assert_ne!(entry(1).name(), entry(2).name());
        assert_ne!(entry(1).door, [1; 32]);
    }

    /// Bei sehr vielen Kanälen heißen zwei in den Meldungen gleich, und mit Absicht findet man solche schnell. In der
    /// Ablage darf deshalb trotzdem keiner den anderen überschreiben.
    #[test]
    fn channels_with_the_same_short_name_are_stored_apart() {
        let entry = |n: u32| {
            let mut secret = [0; 32];
            secret[..4].copy_from_slice(&n.to_le_bytes());
            Entry::new(secret, [0; 32], Address { version: 1, hash: [0; 32] }, None, 0)
        };
        let mut seen = HashMap::new();
        let (a, b) = (0..).find_map(|n| Some((seen.insert(entry(n).name(), n)?, n))).unwrap();
        assert_eq!(entry(a).name(), entry(b).name());
        assert_ne!(entry(a).record(), entry(b).record());
    }
}
