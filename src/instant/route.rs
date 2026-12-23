//! Bezahlen über andere. Wer mit `--host` läuft, reicht Zahlungen zwischen seinen Kanälen
//! weiter und bekommt dafür eine kleine Gebühr.
//!
//! Jede Station sperrt den Betrag mit demselben Hash. Erst wenn der Empfänger den
//! Geheimcode zeigt, fließt das Geld, und zwar auf allen Stationen oder auf keiner.
//! Niemand muss einem Gastgeber sein Geld anvertrauen.
//!
//! Nichts hier merkt sich „ich muss noch …“. `duties` liest nach jedem Ereignis aus den
//! gespeicherten Kanälen ab, was zu tun ist. So macht es nach einem Absturz einfach weiter.
//!
//! Was Gastgeber sehen: Betrag, Ziel-Gastgeber und eine Zufallszahl statt des Empfängers.

use super::direct::Taken;
use super::service::{Reply, USE_CHAIN};
use super::vault::Vault;
use super::atlas::{Badge, Page};
use super::{Bytes32, Entry, Fatal, Known, Packet, Run, Wish, on_all_cores, paid, random, seal};
use crate::channel::{Change, Channel, Locked, MARGIN, hop, last_call, patience};
use crate::codec::{DecodeError, Reader};
use crate::crypto::{Address, Hash, sha256, tagged_hash};
use crate::ledger::{format_amount, now};
use crate::params::{COIN, MAX_MONEY, Params};
use crate::wallet::Wallet;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

/// Gebühr je Gastgeber: 0,05 %, höchstens 0,005 Marbles. Für alle gleich, dann kann der
/// Zahlende sie ausrechnen, ohne jeden zu fragen.
const FEE_SHARE: u64 = 2_000;
const MAX_FEE: u64 = COIN / 200;
/// Höchstens so viele Gastgeber hintereinander. Jeder verlängert die Sperre im Störfall.
pub const MAX_HOSTS: u8 = 4;
/// So viele angekündigte Rechnungen merkt sich ein Vermittler je Leitung. Sind es bei allen zusammen sehr viele,
/// dann nur noch die wenigen letzten.
const MAX_EXPECTED: usize = 200;
const FEW_EXPECTED: usize = 8;
const MANY_EXPECTED: usize = 200_000;
/// So viele Gastgeber merken wir uns je Verbindung.
pub const MAX_REACH: usize = 300;
/// So viele Wege nennt eine Rechnung.
const MAX_HINTS: usize = 4;
/// So viele fremde Zahlungen dürfen bei uns zugleich unterwegs sein. Im Ernstfall muss jede auf
/// die Kette, mit zwei Schließungen und zwei Abholungen, und zwar in den zehn Schlägen der ruhigen
/// Uhr, die `hop` als Reserve lässt. Sind die Blöcke voll, sind das mindestens 30 Blöcke: Nach
/// spätestens sechs vollen schlägt die Uhr nur noch bei jedem achten. Mehr passten nicht hinein, und
/// den Rest holte sich der Betrüger. Eine Zahlung dauert meist unter einer Sekunde.
const MAX_PASSING: usize = 1_200;
/// Von dem, was noch frei ist, bekommt jeder Kanal höchstens diesen Teil. So kann niemand alle
/// Plätze belegen.
const PASSING_SHARE: usize = 32;
/// Ein Vermittler, den wir selbst gewählt haben, bringt die Zahlungen vieler Kunden und bekommt mehr.
const FRIEND_SHARE: usize = 4;
/// Bis zu diesem Betrag darf eine Zahlung beim Vermittler auf den Empfänger warten. Darüber ist der
/// Weg über die Kette besser: Dort kommt sie an, auch wenn er wochenlang nicht da ist.
const MAX_PARKED: u64 = COIN;
/// So viele Wartezeiten bleibt bei einer solchen Zahlung für das Abrechnen mit dem Zahlenden: Er
/// darf seine App schließen. Käme er nicht rechtzeitig wieder, müsste der Vermittler den Kanal
/// schließen. In Tagen gut zwei Wochen.
const LINGER: u64 = 5;

/// Ein einzelner Kunde bekommt höchstens diesen Teil der freien Plätze in einem Kanal zu einem anderen
/// Vermittler. Dort passen nur begrenzt viele Zahlungen zugleich hinein, und ließe er sie alle absichtlich
/// hängen, wäre der Weg für alle anderen tagelang zu.
const LANE_SHARE: usize = 4;
/// So viele Fremde dürfen uns höchstens sagen, wohin es über sie geht.
const MAX_GUIDES: usize = 64;
/// So oft sagen wir höchstens, wen man über uns erreicht. Sonst rechneten wir es nach jeder Nachricht
/// für jeden Kunden neu aus.
const ADVERTISE: Duration = Duration::from_millis(100);
/// Ändert sich, wen man über uns erreicht, hören es alle Kunden. Auf Dauer höchstens so oft, kurzzeitig
/// öfter.
const NEWS: Duration = Duration::from_secs(10);
const MAX_NEWS: u32 = 10;
/// So viele Seiten des Atlas bekommt ein anderer Vermittler auf einmal, siehe `Link::send`.
const MAX_PAGES: usize = 8;

/// Darf ein Kanal, aus dem schon `mine` Zahlungen unterwegs sind, noch eine weiterreichen, wenn
/// es insgesamt `all` sind? Er bekommt höchstens ein `share`-tel von dem, was frei ist.
fn has_room(mine: usize, all: usize, share: usize) -> bool {
    let free = MAX_PASSING.saturating_sub(all);
    free > 0 && mine < free.div_ceil(share)
}

/// Betrag, den der erste von `hosts` Gastgebern braucht, damit `amount` ankommt.
pub(super) fn cost(amount: u64, hosts: u8) -> u64 {
    (0..hosts).fold(amount, |sum, _| sum + sum.div_ceil(FEE_SHARE).min(MAX_FEE))
}

/// Führt zusammen, wen die Nachbarn erreichen, jeder den nächsten zuerst. Reihum nimmt jeder einen dran, bis
/// die Liste voll ist: Wer viele Vermittler betreibt, füllt nur seinen eigenen Teil.
fn merge(found: &mut Known, lists: &[Vec<(Bytes32, u8)>]) {
    for round in 0..lists.iter().map(Vec::len).max().unwrap_or(0) {
        for (host, n) in lists.iter().filter_map(|l| l.get(round)) {
            if found.len() < MAX_REACH || found.contains_key(host) {
                found.entry(*host).and_modify(|old| *old = (*old).min(*n)).or_insert(*n);
            }
        }
    }
}

/// Wohin eine gesperrte Zahlung soll. Geht jedem `Lock` voraus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub hash: Hash,
    pub to: Hint,
    /// Was beim Empfänger ankommen soll, und bis wann.
    pub amount: u64,
    pub expiry: u64,
}

/// Ein Weg zum Empfänger: Gastgeber und eine Zahl, an der nur dieser den Kanal erkennt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hint {
    pub(super) host: Bytes32,
    pub(super) alias: Bytes32,
}

impl Hint {
    /// Die Zahl für eine Zahlung in dieser Leitung. Ohne ihr Geheimnis verrät sie nichts.
    pub(super) fn alias(link: &Bytes32, hash: &Hash) -> Bytes32 {
        Self::follow(&Self::trail(link), hash)
    }

    /// Vorarbeit für `alias`: Ein Vermittler probiert alle seine Leitungen durch. Mit genau 64 Bytes vorweg
    /// bleibt je Versuch nur ein Schritt von SHA-256.
    pub(super) fn trail(link: &Bytes32) -> Sha256 {
        let mut h = Sha256::new();
        for part in [&[13][..], b"marbles/alias", link, &[0; 18]] {
            h.update(part);
        }
        h
    }

    pub(super) fn follow(trail: &Sha256, hash: &Hash) -> Bytes32 {
        trail.clone().chain_update(hash.0).finalize().into()
    }

    fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.host);
        b.extend(self.alias);
    }

    fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(Hint { host: r.array()?, alias: r.array()? })
    }
}

impl Order {
    /// Darf ein Gastgeber das weiterreichen, wenn danach noch `hosts` kommen? Nicht mehr
    /// herausgeben, als in `l` hereinkommt, und danach noch genug Zeit haben, sich das eigene
    /// notfalls auf der Kette zu holen. Sonst zahlt er drauf. `here`: so lange dauert das in den
    /// beiden Kanälen, zwischen denen er weiterreicht.
    fn is_safe(&self, l: &Locked, hosts: u8, height: u64, here: u64, delay: u32) -> bool {
        hosts < MAX_HOSTS && (1..=MAX_MONEY).contains(&self.amount) && l.amount >= cost(self.amount, hosts + 1) && self.is_timely(l, hosts, height, here, delay)
    }

    /// Nur die Fristen, siehe `is_safe`.
    fn is_timely(&self, l: &Locked, hosts: u8, height: u64, here: u64, delay: u32) -> bool {
        let need = self.expiry.checked_add(u64::from(hosts) * hop(delay) + here);
        // Auch das Eingehende darf uns nicht beliebig lange binden: Kennen wir den Geheimcode, schließen wir erst kurz vor
        // der Frist.
        let most = self.expiry.saturating_add(u64::from(MAX_HOSTS) * hop(delay) + LINGER * u64::from(delay));
        need.is_some_and(|need| (need..=most).contains(&l.expiry))
            // Ein Ablauf in ferner Zukunft bände unser Geld entsprechend lange.
            && (height + 1..=height + 2 * last_call(delay)).contains(&self.expiry)
    }

    pub const LEN: usize = 112;

    pub fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.hash.0);
        self.to.put(b);
        b.extend(self.amount.to_le_bytes());
        b.extend(self.expiry.to_le_bytes());
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(Order { hash: Hash(r.array()?), to: Hint::read(r)?, amount: r.u64()?, expiry: r.u64()? })
    }
}

/// Auftrag zu einer Zahlung, die in diesem Kanal gesperrt ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Task {
    pub order: Order,
    /// Unsere eigene Zahlung, keine weitergereichte.
    pub own: bool,
    /// Schon weitergereicht. Verschwindet sie dort ohne Geheimcode, geht sie zurück.
    pub passed: bool,
}

impl Task {
    pub fn put(&self, b: &mut Vec<u8>) {
        self.order.put(b);
        b.extend([self.own, self.passed].map(u8::from));
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(Task { order: Order::read(r)?, own: r.u8()? == 1, passed: r.u8()? == 1 })
    }
}

/// Rechnung: Der Empfänger gibt sie dem Zahlenden, etwa als QR-Code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invoice {
    pub(super) hash: Hash,
    pub amount: u64,
    /// Geht es nicht sofort, lässt sie sich hierhin über die Kette bezahlen.
    pub address: Address,
    pub(super) hints: Vec<Hint>,
}

const INVOICE: &str = "marbles-pay-";

impl Invoice {
    fn encode(&self, params: &Params) -> String {
        let mut b = self.hash.0.to_vec();
        b.extend(self.amount.to_le_bytes());
        b.extend(self.address.to_bytes());
        self.hints.iter().for_each(|h| h.put(&mut b));
        let check = tagged_hash("marbles/invoice", &[&params.network_id.to_le_bytes(), &b]);
        format!("{INVOICE}{}{}", hex::encode(&b), hex::encode(&check.0[..4]))
    }

    pub fn is(text: &str) -> bool {
        text.starts_with(INVOICE)
    }

    pub fn decode(params: &Params, text: &str) -> Option<Self> {
        let b = hex::decode(text.strip_prefix(INVOICE)?).ok()?;
        let count = b.len().checked_sub(44 + Address::LEN)? / 64;
        let mut r = Reader::new(&b);
        let (hash, amount, address) = (Hash(r.array().ok()?), r.u64().ok()?, Address::from_bytes(r.array().ok()?));
        let hints = (0..count.min(MAX_HINTS)).map(|_| Hint::read(&mut r)).collect::<Result<_, _>>().ok()?;
        let invoice = Invoice { hash, amount, address, hints };
        (invoice.encode(params) == text && (1..=MAX_MONEY).contains(&amount)).then_some(invoice)
    }
}

/// Eigene Rechnung. Jede liegt einzeln in der Ablage: Ein Laden hat bald Tausende.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bill {
    code: Bytes32,
    amount: u64,
    paid: bool,
}

impl Bill {
    /// Für eine Zahlung ohne Rechnung, die wir eben annehmen, siehe `direct`.
    pub(super) fn taken(code: Bytes32, amount: u64) -> Self {
        Bill { code, amount, paid: true }
    }
}

const BILL: &[u8] = b"marbles-bill-v1";

impl Bill {
    fn record(hash: &Hash) -> String {
        format!("{}.bill", hex::encode(&hash.0[..16]))
    }

    pub(super) fn save(&self, vault: &mut Vault, wallet: &Wallet) -> Fatal {
        let raw = [&self.code[..], &self.amount.to_le_bytes(), &[self.paid.into()]].concat();
        vault.put(&Self::record(&sha256(&self.code)), seal::close(wallet, BILL, &raw)?);
        Ok(())
    }

    fn read(r: &mut Reader) -> Option<Self> {
        Some(Bill { code: r.array().ok()?, amount: r.u64().ok()?, paid: r.u8().ok()? == 1 })
    }
}

/// Eigene Zahlung auf eine Rechnung, solange das Programm läuft.
pub struct Payment {
    invoice: Invoice,
    /// Schon versuchte Wege: Kanal und Ziel. Der Empfänger ist oft über zwei Vermittler zu haben.
    tried: Vec<(Bytes32, Bytes32)>,
    since: Instant,
    /// Was die Gastgeber unterwegs bekommen.
    fee: u64,
    /// Wer auf das Ergebnis wartet.
    reply: Option<SyncSender<Reply>>,
    /// Kam sie nirgends gleich durch? Dann darf sie beim Vermittler warten.
    patient: bool,
}

/// Eine fremde Zahlung, die auf ihren Empfänger wartet. Gesperrt ist sie nur beim Zahlenden. Nehmen
/// kann sie der Vermittler nicht, ihm fehlt der Geheimcode.
pub struct Parked {
    /// Kanal des Zahlenden.
    from: Bytes32,
    /// Kanäle des Empfängers, die groß genug sind.
    to: Vec<Bytes32>,
}

/// Antwort der App, wenn die Zahlung beim Vermittler wartet.
pub const WAITS: &str = "waits";

impl Payment {
    /// Die Antwort an den, der darauf wartet.
    fn done(self, result: Reply) -> Option<(SyncSender<Reply>, Reply)> {
        self.reply.map(|r| (r, result))
    }
}

/// Kanal, über den es weitergeht, und wie viele Gastgeber dann noch kommen.
struct Way {
    entry: usize,
    hosts: u8,
    to: Hint,
}

impl Entry {
    /// Verbunden, abgeglichen, benutzbar.
    pub(super) fn is_ready(&self) -> bool {
        self.synced && self.link.is_some() && self.is_open()
    }

    /// Haben wir den Stand mit der Gegenseite noch nicht abgeglichen?
    fn is_unsure(&self) -> bool {
        !self.closed && !self.synced && self.channel.is_some()
    }

    pub(super) fn has(&self, hash: &Hash) -> bool {
        self.locks().any(|l| l.hash == *hash)
    }

    pub(super) fn locks(&self) -> impl Iterator<Item = &Locked> {
        self.channel.iter().filter(|_| !self.closed).flat_map(|c| c.locks())
    }

    pub(super) fn wants(&self, hash: &Hash) -> bool {
        self.wishes.iter().any(|w| w.hash() == Some(*hash))
    }

    /// So viele fremde Zahlungen von hier haben wir weitergereicht.
    pub(super) fn passed(&self) -> usize {
        self.tasks.iter().filter(|t| t.passed).count()
    }
}

impl Run<'_> {
    /// Rechnung über `amount`, die Verbundene direkt und alle anderen über unsere
    /// Gastgeber bezahlen können.
    pub(super) fn request(&mut self, amount: u64) -> Result<String, String> {
        if !self.entries.iter().any(Entry::is_ready) {
            return Err("Dafür brauchst du einen offenen Kanal, dessen Gegenseite verbunden ist".into());
        }
        self.bill(amount)
    }

    /// Wie `request`, aber notfalls nur über die Kette zu bezahlen.
    pub(super) fn bill(&mut self, amount: u64) -> Result<String, String> {
        let address = self.own_address("address")?;
        let secret = random()?;
        let hash = sha256(&secret);
        // Zwei Kanäle zum selben Vermittler sind ein Weg.
        let own: HashSet<Bytes32> = self.entries.iter().filter(|p| p.met && p.is_ready()).flat_map(|p| Self::kin(&p.secret).split_off(1)).collect();
        let is_second = |e: &Entry| own.contains(&e.secret);
        let mut ready: Vec<_> = self.entries.iter().filter(|e| e.is_ready() && !is_second(e)).collect();
        ready.sort_by_key(|e| e.host.is_none());
        let hint = |e: &&Entry| Hint { host: e.host.unwrap_or_default(), alias: Hint::alias(&e.secret, &hash) };
        let hints: Vec<_> = ready.iter().take(MAX_HINTS).map(hint).collect();
        let lines: Vec<_> = ready.iter().zip(&hints).filter_map(|(e, h)| Some((self.entries.find(&e.secret)?, h.alias))).collect();
        lines.into_iter().for_each(|(i, alias)| self.entries[i].send(Packet::Expects(alias)));
        Bill { code: secret, amount, paid: false }.save(&mut self.vault, &self.wallet)?;
        Ok(Invoice { hash, amount, address, hints }.encode(self.params))
    }

    pub(super) fn read_invoice(&self, text: &str) -> Result<Invoice, String> {
        Invoice::decode(self.params, text).ok_or("Diese Rechnung ist nicht vollständig oder für ein anderes Netz".into())
    }

    /// Gebühr des besten Weges, über den es gerade ginge.
    pub(super) fn best_way(&self, invoice: &Invoice) -> Option<u64> {
        let ways = invoice.hints.iter().flat_map(|h| self.ways(h, &invoice.hash));
        let costs = ways.map(|w| (w.entry, cost(invoice.amount, w.hosts))).filter(|(i, c)| self.can_lock(*i, *c));
        costs.map(|(_, c)| c - invoice.amount).min()
    }

    pub(super) fn pay_invoice(&mut self, text: &str, reply: Option<SyncSender<Reply>>) -> Result<(), String> {
        let invoice = self.read_invoice(text)?;
        let known = |e: &Entry| e.has(&invoice.hash) || e.wants(&invoice.hash);
        if self.own_bill(&invoice.hash)?.is_some() {
            return Err("Das ist deine eigene Rechnung".into());
        }
        if self.payments.iter().any(|p| p.invoice.hash == invoice.hash) || self.entries.iter().any(known) {
            return Err("Diese Zahlung läuft schon".into());
        }
        paid::claim(&self.dir, &invoice.hash)?;
        self.payments.push(Payment { invoice, tried: vec![], since: Instant::now(), fee: 0, reply, patient: false });
        Ok(())
    }

    /// Haben wir die Gegenseite an Leitung `i` selbst angerufen oder eingeladen?
    pub(super) fn is_friend(&self, i: usize) -> bool {
        let root = &self.entries[self.root_of(i).unwrap_or(i)];
        !root.met || root.peer.is_some()
    }

    /// Leitungen zu anderen Vermittlern, die sich ausgewiesen haben: erst die selbst gewählten, dann die von
    /// Fremden, der älteste Kanal zuerst. Vermittler sein darf jeder.
    fn guides(&self) -> [Vec<usize>; 2] {
        let all = self.round.guides(&self.entries).into_iter().filter(|i| self.entries[*i].host.is_some() && !self.entries[*i].closed);
        let (friends, mut strangers): (Vec<_>, Vec<_>) = all.partition(|i| self.entries[*i].friend);
        strangers.sort_by_key(|i| self.entries[*i].born);
        strangers.truncate(MAX_GUIDES);
        [friends, strangers]
    }

    /// Wege zu `to`, der kürzeste zuerst.
    fn ways(&self, to: &Hint, hash: &Hash) -> Vec<Way> {
        // Wer mit einem Vermittler mehrere Kanäle hat, bekommt sein Geld über den, der reicht.
        let target = self.recipient(to, hash).map(|secret| Self::kin(&secret)).unwrap_or_default();
        let is_target = |i: &usize| target.contains(&self.entries[*i].secret);
        let way = |entry: usize, hosts: u8| (self.entries[entry].is_ready() && hosts <= MAX_HOSTS).then_some(Way { entry, hosts, to: *to });
        let hosts = |i: usize| {
            let e = &self.entries[i];
            if e.host == Some(to.host) { Some(1) } else { e.reach.get(&to.host).map(|n| n + 1) }
        };
        let [friends, strangers] = self.guides().map(|g| g.into_iter().filter(|i| !is_target(i)).filter_map(|i| way(i, hosts(i)?)).collect::<Vec<_>>());
        // Einen Fremden fragen wir nur, wenn sonst niemand den Weg kennt.
        let far = if friends.is_empty() { strangers } else { friends };
        let here = target.iter().filter_map(|secret| way(self.entries.find(secret)?, 0));
        let mut ways: Vec<_> = here.chain(far).collect();
        ways.sort_by_key(|w| w.hosts);
        ways
    }

    pub(super) fn can_lock(&self, i: usize, amount: u64) -> bool {
        let e = &self.entries[i];
        let planned = e.wishes.iter().filter(|w| matches!(w, Wish::Change(Change::Lock { .. }, _))).count();
        e.channel.as_ref().is_some_and(|c| c.balance() >= e.planned().saturating_add(amount) && c.state().locked.len() + planned < c.room())
    }

    fn lock(&mut self, way: &Way, order: Order, own: bool, linger: u64) {
        let order = Order { to: way.to, ..order };
        let change = Change::Lock {
            amount: cost(order.amount, way.hosts),
            hash: order.hash,
            expiry: order.expiry + u64::from(way.hosts) * hop(self.params.channel_delay) + linger,
        };
        self.entries[way.entry].wishes.push_back(Wish::Change(change, Some(Task { order, own, passed: false })));
        self.round.enters(order.hash, way.entry);
    }

    /// Eine eigene Zahlung an ein Postfach, über einen Vermittler.
    pub(super) fn lock_direct(&mut self, entry: usize, order: Order) {
        self.lock(&Way { entry, hosts: 1, to: order.to }, order, true, 0);
    }

    /// Eigene Rechnung mit diesem Hash.
    fn own_bill(&self, hash: &Hash) -> Result<Option<Bill>, String> {
        let Some(data) = self.vault.get(&Bill::record(hash))? else { return Ok(None) };
        let bill = seal::open(&self.wallet, BILL, &data).and_then(|raw| Bill::read(&mut Reader::new(&raw)));
        let bill = bill.ok_or_else(|| format!("Kanal-Datei beschädigt: {}", Bill::record(hash)))?;
        Ok(Some(bill).filter(|b| sha256(&b.code) == *hash))
    }

    /// Geheimcode aus irgendeinem unserer Kanäle.
    fn code(&self, hash: &Hash) -> Option<Bytes32> {
        self.round.code(hash)
    }

    /// Welche unserer Leitungen meint diese Zahl?
    fn recipient(&self, to: &Hint, hash: &Hash) -> Option<Bytes32> {
        if !self.may_be_ours(to) {
            return None;
        }
        let noted = self.recipients.get(&to.alias).filter(|(h, _)| h == hash).map(|(_, found)| *found);
        noted.unwrap_or_else(|| self.box_line(&to.alias).or_else(|| Some(self.entries.recipients(&[(*hash, to.alias)]).first()?.1)))
    }

    /// Ein Vermittler sucht nur, was an ihn gerichtet ist. Wer keinen hat, nennt auch keinen.
    fn may_be_ours(&self, to: &Hint) -> bool {
        !self.hosting || to.host == self.atlas.id || to.host == [0; 32]
    }

    /// Sucht als Vermittler für alle neuen Zahlungen auf einmal, wem sie gehören.
    fn look_up(&mut self) {
        if !self.hosting {
            return;
        }
        let tasks = self.round.busy.iter().flat_map(|i| self.entries[*i].tasks.iter().map(|t| (Some(*i), t)));
        let tasks = tasks.filter(|(_, t)| !t.own && !t.passed).map(|(i, t)| (i, t.order.hash, t.order.to));
        let own = self.payments.iter().flat_map(|p| p.invoice.hints.iter().map(|h| (None, p.invoice.hash, *h)));
        let is_new = |(_, hash, to): &(_, Hash, Hint)| self.may_be_ours(to) && self.recipients.get(&to.alias).is_none_or(|(h, _)| h != hash);
        let (mut found, mut wanted) = (vec![], vec![]);
        for (from, hash, to) in tasks.chain(own).filter(is_new) {
            match self.guess(from, &hash, &to.alias) {
                Some(secret) => found.push((to.alias, (hash, Some(secret)))),
                None => wanted.push((hash, to.alias)),
            }
        }
        let rest: HashMap<_, _> = self.entries.recipients(&wanted).into_iter().collect();
        self.recipients.extend(found);
        self.recipients.extend(wanted.into_iter().map(|(hash, alias)| (alias, (hash, rest.get(&alias).copied()))));
    }

    /// Wer hat diese Zahl angekündigt, oder zieht der Absender nur um? Beides ist ohne Suche zu prüfen.
    fn guess(&self, from: Option<usize>, hash: &Hash, alias: &Bytes32) -> Option<Bytes32> {
        let line = self.expected.get(alias).and_then(|secret| self.entries.find(secret));
        let root = |i: usize| self.root_of(i).unwrap_or(i);
        let maybe = [line, line.map(root), from.map(root)].into_iter().flatten().map(|i| self.entries[i].secret);
        // Oder es ist die Nummer eines Postfachs. Beides zugleich kann es nicht sein, siehe `mailbox::stem`.
        maybe.into_iter().find(|secret| Hint::alias(secret, hash) == *alias).or_else(|| self.box_line(alias))
    }

    /// Ein Kunde kündigt an, was in seiner Rechnung steht. Fehlt das, etwa nach einem Neustart, wird gesucht.
    pub(super) fn expects(&mut self, i: usize, alias: Bytes32) {
        if !self.hosting || self.entries[i].channel.is_none() {
            return;
        }
        let secret = self.entries[i].secret;
        // Einige wenige hat jeder frei, auch wenn andere alles vollschreiben.
        let most = if self.expected.len() < MANY_EXPECTED { MAX_EXPECTED } else { FEW_EXPECTED };
        let e = &mut self.entries[i];
        e.expects.push_back(alias);
        let old: Vec<_> = e.expects.drain(..e.expects.len().saturating_sub(most)).collect();
        for a in old {
            if self.expected.get(&a) == Some(&secret) {
                self.expected.remove(&a);
            }
        }
        self.expected.entry(alias).or_insert(secret);
    }

    /// Alles, was nach dem letzten Ereignis zu tun ist.
    pub(super) fn duties(&mut self) -> Fatal {
        self.round = std::mem::take(&mut self.round).next(&mut self.entries);
        self.look_up();
        self.finish_tasks()?;
        self.share_codes()?;
        for i in self.round.busy.clone() {
            let e = &self.entries[i];
            if (e.is_ready() || e.is_moving() && e.synced) && e.channel.as_ref().is_some_and(|c| c.is_settled()) {
                self.incoming(i)?;
            }
        }
        self.wake()?;
        self.start_payments()?;
        self.drive()?;
        self.forget();
        let mut busy = self.round.busy.clone();
        busy.sort_unstable();
        self.fulfil_all(&busy)?;
        for (_, e) in self.entries.pick(&busy) {
            if e.wishes.is_empty()
                && std::mem::take(&mut e.passing)
                && let Some(turn) = e.channel.as_mut().filter(|_| e.synced).and_then(Channel::pass_turn)
            {
                e.send(Packet::Channel(turn));
            }
        }
        self.advertise();
        Ok(())
    }

    /// Räumt Aufträge weg, deren Sperre es nicht mehr gibt.
    fn finish_tasks(&mut self) -> Fatal {
        for i in self.round.busy.clone() {
            if self.entries[i].tasks.is_empty() {
                continue;
            }
            let there: HashSet<Hash> = self.entries[i].locks().map(|l| l.hash).collect();
            let over: Vec<_> = self.entries[i].tasks.extract_if(.., |t| !there.contains(&t.order.hash)).collect();
            self.round.passing -= over.iter().filter(|t| t.passed).count();
            // Fremde räumen wir nach einem Absturz einfach noch einmal weg.
            for task in over.into_iter().filter(|t| t.own) {
                self.save(i)?;
                self.settled(&task)?;
            }
        }
        Ok(())
    }

    /// Eine eigene Zahlung ist angekommen oder zurück.
    fn settled(&mut self, task: &Task) -> Fatal {
        let (hash, amount) = (task.order.hash, format_amount(task.order.amount));
        if self.settles(&hash, self.code(&hash).is_some())? {
            return Ok(());
        }
        let started = self.payments.iter().position(|p| p.invoice.hash == hash);
        if self.code(&hash).is_some() {
            let started = started.map(|p| self.payments.remove(p));
            self.history.add(&mut self.vault, &self.wallet, false, task.order.amount, started.as_ref().map_or(0, |p| p.fee));
            let took = started.as_ref().map(|p| p.since.elapsed().as_millis());
            self.said.push(took.map_or(format!("Bezahlt: {amount}"), |ms| format!("Bezahlt: {amount} ({ms} ms)")));
            self.answers.extend(started.and_then(|p| p.done(Ok("paid".into()))));
        } else if started.is_none() {
            // Erst sichern, dass sie weg ist, dann darf die Rechnung noch einmal bezahlt werden.
            self.commit()?;
            paid::release(&self.dir, &hash);
            self.said.push(format!("Nicht angekommen, das Geld ist zurück: {amount}"));
        }
        Ok(())
    }

    /// Eigene Zahlungen aus Kanal `i`, die verschwunden sind, ohne dass wir sahen, wie: Unsere Datei war eine alte Kopie.
    /// Vielleicht kamen sie an. Ihre Rechnungen bleiben deshalb gesperrt, sonst ginge dasselbe noch einmal hinaus.
    pub(super) fn lose_track(&mut self, i: usize) -> Fatal {
        let there: HashSet<Hash> = self.entries[i].locks().map(|l| l.hash).collect();
        let known = |hash: &Hash| self.code(hash).is_some() || self.entries[i].channel.as_ref().is_some_and(|c| c.secret(hash).is_some());
        let lost: Vec<_> = self.entries[i].tasks.iter().filter(|t| t.own && !there.contains(&t.order.hash) && !known(&t.order.hash)).map(|t| t.order).collect();
        for order in lost {
            self.entries[i].tasks.retain(|t| t.order.hash != order.hash);
            if self.loses(&order.hash)? {
                continue;
            }
            self.said.push(format!("Ob {} ankamen, ist unklar, denn diese Wallet war eine ältere Kopie. Frag den Empfänger, bevor du noch einmal zahlst", format_amount(order.amount)));
        }
        Ok(())
    }

    /// Kennt ein Kanal den Geheimcode, müssen ihn auch die anderen kennen, bei denen noch
    /// Geld darauf wartet. Gerade dann, wenn dort niemand mehr antwortet: Nur so holt
    /// `must_close` es rechtzeitig aus der Kette.
    fn share_codes(&mut self) -> Fatal {
        for i in self.round.busy.clone() {
            let Some(channel) = &self.entries[i].channel else { continue };
            let missing = |l: &&Locked| l.from != channel.me() && channel.secret(&l.hash).is_none();
            let codes: Vec<_> = self.entries[i].locks().filter(missing).filter_map(|l| self.code(&l.hash)).collect();
            for code in codes {
                self.learn(i, code)?;
            }
        }
        Ok(())
    }

    /// Löst ein, was für uns ist, reicht weiter, was für andere ist, und gibt den Rest zurück.
    fn incoming(&mut self, i: usize) -> Fatal {
        let channel = self.entries[i].channel.as_ref().expect("vom Aufrufer geprüft");
        let me = channel.me();
        let locks: Vec<_> = channel.state().locked.iter().filter(|l| l.from != me).copied().collect();
        for l in locks {
            if self.entries[i].wants(&l.hash) || self.holding && self.code(&l.hash).is_some() {
                continue;
            }
            if self.parked.iter().any(|p| p.contains_key(&l.hash)) && self.has_time(i, &l.hash) {
                continue;
            }
            let in_time = self.entries[i].channel.as_ref().is_some_and(|c| c.can_redeem(&l.hash, self.clock_now()));
            if self.moves_in(i, &l.hash, l.amount, in_time)? {
                continue;
            }
            if let Some(code) = self.code(&l.hash) {
                // Ist es zu spät, entscheidet die Kette. Der Code bleibt dann bei uns.
                if in_time {
                    self.entries[i].wishes.push_front(Wish::Change(Change::Redeem(code), None));
                }
                continue;
            }
            // Unterwegs. Auch auf der Kette zählt sie, bis dort alles verteilt ist.
            let passed = self.entries[i].tasks.iter().any(|t| t.order.hash == l.hash && t.passed);
            let elsewhere = self.round.elsewhere(&l.hash, i);
            if passed && elsewhere {
                continue;
            }
            if let Some(Bill { code, amount, paid }) = self.own_bill(&l.hash)? {
                if !paid && l.amount >= amount && in_time {
                    self.learn(i, code)?;
                    Bill { code, amount, paid: true }.save(&mut self.vault, &self.wallet)?;
                    self.history.add(&mut self.vault, &self.wallet, true, amount, 0);
                    if self.holding {
                        continue;
                    }
                    self.entries[i].wishes.push_front(Wish::Change(Change::Redeem(code), None));
                    continue;
                }
            } else if let Some(taken) = self.takes(i, &l, in_time)? {
                match taken {
                    Taken::Waits => continue,
                    Taken::Yes(code) => {
                        self.learn(i, code)?;
                        if !self.holding {
                            self.entries[i].wishes.push_front(Wish::Change(Change::Redeem(code), None));
                        }
                        continue;
                    }
                    Taken::No => {}
                }
            } else {
                let task = self.entries[i].tasks.iter().find(|t| t.order.hash == l.hash);
                // Ohne Auftrag kam der Stand von der Gegenseite, unsere Datei war alt. Vielleicht
                // haben wir die Zahlung schon weitergereicht und wissen es nur noch nicht.
                if task.is_none() && (elsewhere || self.entries.iter().any(Entry::is_unsure)) {
                    continue;
                }
                // Ohne `passed` käme sie im Kreis zurück und wartete auf sich selbst.
                if !passed && !elsewhere && (self.pass_on(i, &l)? || self.park(i, &l.hash)) {
                    continue;
                }
            }
            self.parked.iter_mut().for_each(|p| drop(p.remove(&l.hash)));
            self.note_refusal(i, &l.hash);
            self.entries[i].wishes.push_front(Wish::Change(Change::Reject(l.hash), None));
        }
        Ok(())
    }

    pub(super) fn learn(&mut self, i: usize, code: Bytes32) -> Fatal {
        self.entries[i].channel.as_mut().expect("Kanal mit Zahlung").remember(code);
        self.round.learns(sha256(&code), code);
        self.save(i)
    }

    fn pass_on(&mut self, i: usize, l: &Locked) -> Result<bool, String> {
        let Some(at) = self.entries[i].tasks.iter().position(|t| t.order.hash == l.hash && !t.passed) else { return Ok(false) };
        let order = self.entries[i].tasks[at].order;
        let share = if self.is_friend(i) { FRIEND_SHARE } else { PASSING_SHARE };
        if !self.hosting || !has_room(self.entries[i].passed(), self.round.passing, share) {
            return Ok(false);
        }
        // Ohne Päckchen könnte es der Empfänger nicht annehmen, und es muss dorthin mit.
        let is_direct = self.is_direct(&order);
        if is_direct && (!self.has_parcel(&order.hash) || self.is_tired(i, &order)) {
            return Ok(false);
        }
        let way_out = |i: usize| self.entries[i].channel.as_ref().map_or(0, Channel::way_out);
        let fits = |w: &Way| {
            let (here, now, delay) = (way_out(i) + way_out(w.entry), self.clock_now(), self.params.channel_delay);
            // Ein Umzug kostet nichts: Es bleibt das Geld desselben Kunden.
            let moves = w.hosts == 0 && l.amount >= order.amount && self.is_move(i, w.entry, &l.hash) && order.is_timely(l, 0, now, here, delay);
            w.entry != i && (!is_direct || self.entries[w.entry].boxes) && (moves || order.is_safe(l, w.hosts, now, here, delay)) && self.can_lock(w.entry, cost(order.amount, w.hosts)) && (w.hosts == 0 || self.leaves_room(i, w.entry))
        };
        let Some(way) = self.ways(&order.to, &l.hash).into_iter().find(fits) else { return Ok(false) };
        // Erst merken, dann weiterreichen: Nach einem Absturz dazwischen geht sie zurück.
        self.entries[i].tasks[at].passed = true;
        self.round.passing += 1;
        self.save(i)?;
        self.lock(&way, order, false, 0);
        Ok(true)
    }

    /// Bleibt im Kanal `to` zu einem anderen Vermittler noch genug für alle, wenn auch diese Zahlung aus
    /// Kanal `from` dort hineingeht? Wen wir selbst gewählt haben, der achtet selbst auf seine Kunden.
    fn leaves_room(&self, from: usize, to: usize) -> bool {
        if self.is_friend(from) {
            return true;
        }
        let e = &self.entries[to];
        let waiting = e.wishes.iter().filter_map(|w| if let Wish::Change(Change::Lock { hash, .. }, _) = w { Some(*hash) } else { None });
        let inside: HashSet<Hash> = e.locks().map(|l| l.hash).chain(waiting).collect();
        let kin = Self::kin(&self.entries[self.root_of(from).unwrap_or(from)].secret);
        let tasks = kin.iter().filter_map(|secret| self.entries.find(secret)).flat_map(|i| &self.entries[i].tasks);
        let mine = tasks.filter(|t| t.passed && inside.contains(&t.order.hash)).count();
        let room = e.channel.as_ref().map_or(0, Channel::room);
        mine < room.saturating_sub(inside.len()).div_ceil(LANE_SHARE)
    }

    /// Gab der Zahlende mehr Zeit als nötig, und ist davon noch etwas übrig?
    fn has_time(&self, i: usize, hash: &Hash) -> bool {
        let least = self.clock_now() + last_call(self.params.channel_delay) + MARGIN;
        self.entries[i].tasks.iter().any(|t| t.order.hash == *hash && !t.passed && t.order.expiry > least)
    }

    /// Hebt eine Zahlung auf, deren Empfänger bei uns Kunde ist, aber gerade nicht da.
    fn park(&mut self, i: usize, hash: &Hash) -> bool {
        let Some(order) = self.entries[i].tasks.iter().find(|t| t.order.hash == *hash).map(|t| t.order) else { return false };
        if !self.hosting || !self.has_time(i, hash) || self.is_direct(&order) {
            return false;
        }
        let Some(first) = self.recipient(&order.to, hash) else { return false };
        // Wer da ist und trotzdem nichts bekam, bei dem passt es nicht. Dann hilft auch kein Warten.
        let fits = |e: &&Entry| e.is_open() && !e.is_ready() && e.channel.as_ref().is_some_and(|c| c.balance() >= order.amount);
        let kin = Self::kin(&first).into_iter().filter_map(|secret| Some(&self.entries[self.entries.find(&secret)?]));
        let to: Vec<_> = kin.filter(fits).map(|e| e.secret).collect();
        if to.is_empty() {
            return false;
        }
        self.parked.get_or_insert_default().insert(*hash, Parked { from: self.entries[i].secret, to });
        self.entries[i].send(Packet::Waits(*hash));
        true
    }

    /// Reicht aufgehobene Zahlungen weiter, sobald ihr Empfänger wieder da ist. Der Zahlende muss
    /// dafür nicht mehr verbunden sein.
    fn wake(&mut self) -> Fatal {
        if !self.hosting || self.height == 0 {
            return Ok(());
        }
        if self.parked.is_none() {
            // Nach einem Neustart steht nur auf der Platte, was wartete.
            self.parked = Some(HashMap::new());
            for i in 0..self.entries.len() {
                let hashes: Vec<_> = self.entries[i].tasks.iter().filter(|t| !t.own && !t.passed).map(|t| t.order.hash).collect();
                for hash in hashes {
                    let _ = self.entries[i].has(&hash) && self.park(i, &hash);
                }
            }
        }
        let Some(parked) = self.parked.as_ref().filter(|p| !p.is_empty()) else { return Ok(()) };
        let ready = |secret: &Bytes32| self.entries.find(secret).is_some_and(|i| self.entries[i].is_ready());
        let awake: Vec<_> = parked.iter().filter(|(_, p)| p.to.iter().any(ready)).map(|(hash, p)| (*hash, p.from)).collect();
        for (hash, from) in awake {
            let Some(i) = self.entries.find(&from) else { continue };
            let Some(c) = self.entries[i].channel.as_ref().filter(|c| c.is_settled() && !self.entries[i].spent) else { continue };
            let lock = c.state().locked.iter().find(|l| l.hash == hash && l.from != c.me()).copied();
            // Passt gerade keine weitere hinein, bleibt sie liegen, bis `incoming` sie zurückgibt.
            if lock.is_none() || self.pass_on(i, &lock.expect("eben geprüft"))? {
                self.parked.iter_mut().for_each(|p| drop(p.remove(&hash)));
            }
        }
        Ok(())
    }

    /// Eigene Zahlungen, die noch unterwegs sind, ohne dass jemand auf die Antwort wartet: Betrag
    /// und Gebühr.
    pub(super) fn on_the_way(&self) -> Vec<(u64, u64)> {
        let watched = |hash: &Hash| self.payments.iter().any(|p| p.invoice.hash == *hash && p.reply.is_some());
        // Zahlungen an eine Adresse stehen bei den Aufträgen, siehe `show_sends`.
        let own = |e: &Entry| e.tasks.iter().filter(|t| t.own && !watched(&t.order.hash) && !self.is_sending(&t.order.hash)).map(|t| t.order).collect::<Vec<_>>();
        let sum = |e: &Entry, o: &Order| Some((o.amount, e.locks().find(|l| l.hash == o.hash)?.amount - o.amount));
        self.entries.iter().flat_map(|e| own(e).iter().filter_map(|o| sum(e, o)).collect::<Vec<_>>()).collect()
    }

    /// Unsere Zahlung wartet beim Vermittler auf den Empfänger.
    pub(super) fn waits(&mut self, hash: &Hash) {
        if let Some(p) = self.payments.iter_mut().find(|p| p.invoice.hash == *hash) {
            self.answers.extend(p.reply.take().map(|r| (r, Ok(WAITS.into()))));
            self.said.push("Der Empfänger ist gerade nicht da. Das Geld kommt an, sobald er seine App öffnet, sonst kommt es zurück".into());
        }
    }

    fn start_payments(&mut self) -> Fatal {
        let mut n = 0;
        while n < self.payments.len() {
            let invoice = self.payments[n].invoice.clone();
            let busy = |e: &Entry| e.wants(&invoice.hash) || e.tasks.iter().any(|t| t.order.hash == invoice.hash);
            if self.round.busy.iter().any(|i| busy(&self.entries[*i])) {
                n += 1;
                continue;
            }
            let mut ways: Vec<_> = invoice.hints.iter().flat_map(|h| self.ways(h, &invoice.hash)).collect();
            ways.sort_by_cached_key(|w| (w.hosts, self.is_replaced(w.entry)));
            let fresh = |w: &Way| !self.payments[n].tried.contains(&(self.entries[w.entry].secret, w.to.alias)) && self.can_lock(w.entry, cost(invoice.amount, w.hosts));
            // Kam sie nirgends gleich durch, bitten wir den gemeinsamen Vermittler zu warten.
            let shared = |w: &&Way| w.hosts == 1 && invoice.amount <= MAX_PARKED && !self.payments[n].patient && self.can_lock(w.entry, cost(invoice.amount, 1));
            let mut patient = false;
            let way = ways.iter().position(fresh).or_else(|| (patient = true, ways.iter().position(|w| shared(&w))).1);
            if let Some(way) = way.map(|at| ways.swap_remove(at)) {
                let tried = (self.entries[way.entry].secret, way.to.alias);
                self.payments[n].tried.push(tried);
                self.payments[n].fee = cost(invoice.amount, way.hosts) - invoice.amount;
                self.payments[n].patient |= patient;
                let delay = self.params.channel_delay;
                let expiry = self.clock_now() + last_call(delay) + if patient { patience(delay) } else { 0 };
                let order = Order { hash: invoice.hash, to: way.to, amount: invoice.amount, expiry };
                self.lock(&way, order, true, if patient { LINGER * u64::from(delay) } else { 0 });
                n += 1;
            } else {
                let payment = self.payments.remove(n);
                self.commit()?;
                paid::release(&self.dir, &invoice.hash);
                self.said.push(if payment.tried.is_empty() {
                    "Fehler: Zu diesem Empfänger gibt es gerade keinen Weg mit genug Guthaben".into()
                } else {
                    format!("Nicht angekommen, das Geld ist zurück: {}", format_amount(invoice.amount))
                });
                self.answers.extend(payment.done(Ok(USE_CHAIN.into())));
            }
        }
        Ok(())
    }

    /// Alte Geheimcodes machten jedes Speichern langsamer.
    fn forget(&mut self) {
        let busy = self.round.busy.iter().map(|i| &self.entries[*i]);
        let used: HashSet<Hash> = busy.flat_map(|e| e.locks().map(|l| l.hash).chain(e.tasks.iter().map(|t| t.order.hash))).collect();
        let own: HashSet<Hash> = self.payments.iter().map(|p| p.invoice.hash).collect();
        self.recipients.retain(|_, (hash, _)| used.contains(hash) || own.contains(hash));
        self.forget_parcels(&used);
        for i in self.round.busy.clone() {
            let Some(channel) = self.entries[i].channel.as_mut().filter(|c| c.is_settled()) else { continue };
            // Von der Platte verschwinden sie mit dem nächsten Speichern.
            channel.forget(|hash| used.contains(hash));
        }
    }

    /// Die Gegenseite weist sich als Vermittler aus.
    pub(super) fn meets(&mut self, i: usize, badge: &Badge) -> Result<(), String> {
        let Some(channel) = &self.entries[i].channel else { return Ok(()) };
        let number = badge.number(self.params, &channel.address(), 1 - channel.me()).ok_or("Der Ausweis des Vermittlers ist falsch")?;
        let friend = self.is_friend(i);
        let e = &mut self.entries[i];
        (e.host, e.friend) = (Some(number).filter(|n| *n != self.atlas.id), friend);
        (self.advertised, self.surveyed, self.direct.stocked_at) = (None, (0, vec![]), 0);
        Ok(())
    }

    /// Ein anderer Vermittler reicht eine Seite des Atlas weiter.
    pub(super) fn reads(&mut self, i: usize, page: &Arc<Page>) -> Result<(), String> {
        let e = &mut self.entries[i];
        let Some(by) = e.host.filter(|_| self.hosting) else { return Ok(()) };
        e.pages.insert(page.number(), page.at());
        self.atlas.learn(self.params, page, by, e.friend, now())?;
        Ok(())
    }

    /// Weist uns als Vermittler aus und sagt jedem, wen man über uns erreicht, sobald sich etwas ändert.
    fn advertise(&mut self) {
        // Wer gerade erst kam, braucht unsere Nummer sofort, sonst fehlt sie in seiner nächsten Rechnung.
        let is_new = |i: &usize| !self.entries[*i].badged && self.entries[*i].is_ready();
        if !self.hosting || self.advertised.is_some_and(|t| t.elapsed() < ADVERTISE) && !self.round.fresh.iter().any(is_new) {
            return;
        }
        self.advertised = Some(Instant::now());
        self.show_badges();
        let ready = |all: Vec<usize>| all.into_iter().filter(|i| self.entries[*i].is_ready()).collect::<Vec<_>>();
        let [friends, strangers] = self.guides().map(ready);
        let guides = [&friends[..], &strangers].concat();
        let near: Vec<_> = guides.iter().filter_map(|i| self.entries[*i].host).collect();
        self.atlas.update(self.params, &near, now());
        let survey = (self.atlas.version, guides);
        if self.surveyed != survey && self.known_pace.allows(MAX_NEWS, NEWS) {
            self.survey(&friends, &strangers);
            self.surveyed = survey;
        }
        self.share_pages();
        let is_told = |e: &Entry| e.told.as_ref().is_some_and(|t| Rc::ptr_eq(t, &self.known));
        let waits = |e: &Entry| e.badged && e.host.is_none() && e.link.is_some() && !is_told(e);
        let waiting: Vec<_> = (0..self.entries.len()).filter(|i| waits(&self.entries[*i])).collect();
        for (_, e) in self.entries.pick(&waiting) {
            let none = Known::new();
            let old = e.told.as_deref().unwrap_or(&none);
            let new = self.known.iter().filter(|(h, n)| old.get(*h) != Some(n)).map(|(h, n)| (*h, *n));
            let gone = old.keys().filter(|h| !self.known.contains_key(*h)).map(|h| (*h, 0));
            let news: Vec<_> = new.chain(gone).collect();
            e.told = Some(self.known.clone());
            if !news.is_empty() {
                e.send(Packet::Reach(news));
            }
        }
    }

    fn show_badges(&mut self) {
        let (atlas, params) = (&self.atlas, self.params);
        let new = self.entries.iter().enumerate().filter(|(_, e)| !e.badged && e.is_ready());
        let new = new.filter_map(|(i, e)| e.channel.as_ref().map(|c| (i, c.address(), c.me()))).collect();
        // Nach einem Neustart kommen alle Kunden zugleich zurück.
        for (i, badge) in on_all_cores(new, |(i, channel, me)| (i, atlas.badge(params, &channel, me))) {
            self.entries[i].badged = true;
            badge.into_iter().for_each(|b| self.entries[i].send(Packet::Badge(b)));
        }
    }

    /// Rechnet aus, wen wir über wen erreichen.
    fn survey(&mut self, friends: &[usize], strangers: &[usize]) {
        let mut around = HashMap::new();
        for i in friends.iter().chain(strangers) {
            let e = &mut self.entries[*i];
            let Some(host) = e.host else { continue };
            e.reach = around.entry(host).or_insert_with(|| self.atlas.around(&host)).clone();
        }
        let lists = |all: &[usize]| all.iter().map(|i| {
            let e = &self.entries[*i];
            let mut list: Vec<_> = e.host.map(|h| (h, 1)).into_iter().chain(e.reach.iter().map(|(h, n)| (*h, n + 1))).filter(|(_, n)| *n < MAX_HOSTS).collect();
            list.sort_by_key(|(h, n)| (*n, *h));
            list
        }).collect::<Vec<_>>();
        let mut found = Known::new();
        merge(&mut found, &lists(friends));
        // Wie in `ways`: Fremde zählen nur, wo sonst niemand den Weg kennt.
        let mut by_strangers = lists(strangers);
        by_strangers.iter_mut().for_each(|l| l.retain(|(h, _)| !found.contains_key(h)));
        merge(&mut found, &by_strangers);
        self.known = Rc::new(found);
    }

    /// Gibt anderen Vermittlern die Seiten des Atlas, die sie noch nicht haben, wenige auf einmal. Je Vermittler
    /// über eine Leitung, auch wenn wir mehrere haben.
    fn share_pages(&mut self) {
        let mut served = HashSet::new();
        for i in self.round.guides(&self.entries) {
            if !self.entries[i].badged || !self.entries[i].is_ready() {
                continue;
            }
            let e = &mut self.entries[i];
            let Some(host) = e.host.filter(|h| served.insert(*h)) else { continue };
            if e.paged == self.atlas.version {
                continue;
            }
            let news: Vec<_> = self.atlas.news(&host, &e.pages).take(MAX_PAGES + 1).map(|(number, page)| (number, page.clone())).collect();
            if news.len() <= MAX_PAGES {
                e.paged = self.atlas.version;
            }
            for (number, page) in news.into_iter().take(MAX_PAGES) {
                e.pages.insert(number, page.at());
                e.send(Packet::Page(page));
            }
        }
    }

    /// Meldet, was eine Änderung uns gebracht hat, die der andere eben bestätigt hat.
    pub(super) fn redeemed(&mut self, code: &Bytes32) -> Fatal {
        if let Some(bill) = self.own_bill(&sha256(code))? {
            self.said.push(format!("Erhalten: {}", format_amount(bill.amount)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELAY: u32 = 10;

    #[test]
    fn invoices_notice_typos_and_nonsense() {
        let params = Params::regtest();
        let hint = Hint { host: [1; 32], alias: [2; 32] };
        let address = Address { version: 1, hash: [4; 32] };
        for count in 0..=MAX_HINTS {
            let invoice = Invoice { hash: Hash([3; 32]), amount: 5, address, hints: vec![hint; count] };
            let text = invoice.encode(&params);
            assert_eq!(Invoice::decode(&params, &text), Some(invoice));
            assert_eq!(Invoice::decode(&Params::testnet(), &text), None);
            assert_eq!(Invoice::decode(&params, &text.replacen("0303", "0313", 1)), None);
            assert!((0..text.len()).all(|n| Invoice::decode(&params, &text[..n]).is_none()));
        }
        for amount in [0, MAX_MONEY + 1] {
            let text = Invoice { hash: Hash([3; 32]), amount, address, hints: vec![hint] }.encode(&params);
            assert_eq!(Invoice::decode(&params, &text), None);
        }
    }

    #[test]
    fn every_host_earns_something() {
        assert_eq!(cost(1_000_000, 0), 1_000_000);
        assert_eq!(cost(250_000_000, 1), 250_125_000);
        // Ab 10 Marbles wird es nicht mehr teurer.
        assert_eq!(cost(10 * COIN - 2_000, 1), 10 * COIN - 2_000 + MAX_FEE - 1);
        assert_eq!([10, 11, 2_000_000].map(|n| cost(n * COIN, 1) - n * COIN), [MAX_FEE; 3]);
        for n in 1..=MAX_HOSTS {
            assert!(cost(1, n) > cost(1, n - 1));
        }
        assert!(cost(MAX_MONEY, MAX_HOSTS + 1) > MAX_MONEY);
    }

    /// Jede Grenze einzeln: knapp daneben, und der Gastgeber lehnt ab.
    #[test]
    fn a_host_never_risks_its_own_money() {
        // Zwei Kanäle mit verschiedener Wartezeit, etwa ein alter und ein neuer.
        const HERE: u64 = 130;
        let order = |amount, expiry| Order { hash: Hash([1; 32]), to: Hint { host: [2; 32], alias: [3; 32] }, amount, expiry };
        let lock = |amount, expiry| Locked { from: 0, amount, hash: Hash([1; 32]), expiry };
        for hosts in 0..MAX_HOSTS {
            let (enough, time) = (cost(1_000_000, hosts + 1), 600 + u64::from(hosts) * hop(DELAY) + HERE);
            let good = order(1_000_000, 600);
            assert!(good.is_safe(&lock(enough, time), hosts, 500, HERE, DELAY));
            assert!(!good.is_safe(&lock(enough - 1, time), hosts, 500, HERE, DELAY), "zu wenig");
            assert!(!good.is_safe(&lock(enough, time - 1), hosts, 500, HERE, DELAY), "zu kurz");
            // So viel gibt auch ein ehrlicher Zahler höchstens.
            let most = 600 + u64::from(MAX_HOSTS) * hop(DELAY) + LINGER * u64::from(DELAY);
            assert!(good.is_safe(&lock(enough, most), hosts, 500, HERE, DELAY));
            for late in [most + 1, u64::from(u32::MAX), u64::MAX] {
                assert!(!good.is_safe(&lock(enough, late), hosts, 500, HERE, DELAY), "auch das Eingehende bindet zu lange");
            }
            assert!(!good.is_safe(&lock(enough, time), hosts, 600, HERE, DELAY), "abgelaufen");
            assert!(!good.is_safe(&lock(enough, time), hosts, 100, HERE, DELAY), "bindet zu lange");
        }
        assert!(!order(1_000_000, 600).is_safe(&lock(u64::MAX, u64::MAX), MAX_HOSTS, 500, HERE, DELAY), "zu viele Stationen");
        for amount in [0, MAX_MONEY + 1, u64::MAX] {
            assert!(!order(amount, 600).is_safe(&lock(u64::MAX, u64::MAX), 0, 500, HERE, DELAY));
        }
        assert!(!order(5, u64::MAX).is_safe(&lock(u64::MAX, u64::MAX), 0, 500, HERE, DELAY), "kein Überlauf");
    }

    #[test]
    fn nobody_can_take_all_the_room() {
        let has_room = |mine, all| super::has_room(mine, all, PASSING_SHARE);
        assert!(has_room(9, 100), "ein Kanal darf anfangs alles nutzen, was er kann");
        assert!(!has_room(0, MAX_PASSING));
        assert!(super::has_room(crate::channel::MAX_ROOM - 1, 0, FRIEND_SHARE), "ein ganzer Weg zwischen zwei Vermittlern");
        // Tausend Kanäle nehmen, was sie bekommen. Danach ist für den nächsten noch Platz.
        let (mut mine, mut all) = ([0; 1_000], 0);
        for _ in 0..crate::channel::MAX_LOCKED {
            for n in &mut mine {
                if has_room(*n, all) {
                    (*n, all) = (*n + 1, all + 1);
                }
            }
        }
        assert!(all < MAX_PASSING && has_room(0, all), "{all}");
    }

    #[test]
    fn orders_survive_the_disk() {
        let order = Order { hash: Hash([1; 32]), to: Hint { host: [2; 32], alias: [3; 32] }, amount: 4, expiry: 5 };
        let task = Task { order, own: true, passed: false };
        let mut b = vec![];
        task.put(&mut b);
        assert_eq!(b.len(), Order::LEN + 2);
        assert_eq!(Task::read(&mut Reader::new(&b)), Ok(task));
    }
}
