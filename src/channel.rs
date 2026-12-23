//! Prototyp der zweiten Ebene: Zwei Leute hinterlegen einmal Geld und bezahlen sich
//! danach beliebig oft, sofort und ohne Block.
//!
//! Das Geld liegt auf einer Adresse, die beide Unterschriften verlangt. Jede Zahlung ist
//! ein neuer Stand mit der nächsten Nummer, den beide unterschreiben. Die Unterschriften
//! gelten für jeden älteren Stand desselben Kanals: Neu ersetzt alt, nie umgekehrt.
//!
//! Zum Schließen reicht einer den neuesten Stand ein. Nach einer Wartezeit darf jeder die
//! Aufteilung auszahlen, ganz ohne Unterschrift. Reicht jemand einen alten Stand ein, etwa
//! aus einer alten Sicherung, ersetzt ihn der andere in dieser Zeit. Eine Strafe gibt es
//! nicht, und deshalb auch nichts, was ein Versehen teuer macht.
//!
//! Zahlungen über gemeinsame Bekannte hängen an einem Geheimcode, den nur der Empfänger
//! kennt. Wer ihn zeigt, bekommt das Geld, und der Bekannte in der Mitte erfährt ihn dabei
//! und holt sich damit seines. Behalten kann er nichts, was ihm nicht zusteht.
//!
//! Fällt ML-DSA, kommen beide zusammen trotzdem an ihr Geld: Neben dem gewöhnlichen Weg liegt ein
//! zweiter für die gemeinsame Auszahlung, unterschrieben mit SLH-DSA (`rescue_together`). Allein
//! geht es ohne ML-DSA nicht.
//!
//! Nach jedem Schritt erst speichern (`encode`), dann die Nachricht abschicken. Nach jeder
//! Unterbrechung gleichen beide mit `hello` ihren Stand ab. Wer dabei aus einer alten
//! Sicherung kommt, erhält den neuesten Stand vom anderen zurück, belegt mit der eigenen
//! Unterschrift. Verschweigt der andere ihn, könnte er damit später alles Neuere
//! ersetzen: Dateien eines Kanals deshalb nie aus einer Sicherung zurückspielen.

use crate::conditions::{
    ADDRESS_VERSION, ChannelState, Condition, Fixed, KeyId, Part, Update, address_beside, address_of, address_through, assemble, assemble_at,
    check_update_part, fingerprint, part, part_at, path_to, secrets_in, submitted, unlock_size, update_in, update_part,
};
use crate::codec::{DecodeError, Reader};
use crate::coins::{point_bytes, read_point};
use crate::crypto::{Address, Hash, KeyPair, SCHEME_SLH_DSA_128S, key_sizes, sha256, tagged_hash};
use crate::mempool::min_fee;
use crate::params::{MAX_MONEY, Params};
use crate::types::{INPUT_SIZE, OUTPUT_SIZE, OutPoint, TX_OVERHEAD, TX_VERSION, Transaction, TxOutput};
use crate::wallet::Funds;
use std::cmp::Ordering;
use std::collections::BTreeMap;

type Secret = [u8; 32];
type Result<T> = std::result::Result<T, &'static str>;

/// Nummer der gemeinsamen Auszahlung. Sie ersetzt jeden Stand, und nichts ersetzt sie.
pub(crate) const FINAL: u64 = u64::MAX;
/// So viele Zahlungen mit Geheimcode laufen in einem gewöhnlichen Kanal höchstens zugleich.
pub const MAX_LOCKED: usize = 10;
/// Zwischen zwei Vermittlern mehr: Dort kommen die Zahlungen aller Kunden durch. Mit doppelt so vielen
/// passte der Stand nicht mehr in eine Nachricht.
pub const MAX_ROOM: usize = 200;
/// So viele Änderungen fasst eine Unterschrift höchstens zusammen.
pub const MAX_CHANGES: usize = MAX_ROOM;
/// Kleinere Beträge lohnen auf der Kette nicht, weil das Abholen mehr kostet.
pub const DUST: u64 = 10_000;
/// Reserve in Blöcken, damit eine Zahlung sicher rechtzeitig in die Kette kommt.
pub const MARGIN: u64 = 10;

/// So lange dauert es höchstens vom Schließen bis zum abgeholten Geld: einreichen, einen
/// alten Stand ersetzen, warten, auszahlen, abholen.
fn way_out(delay: u32) -> u64 {
    u64::from(delay) + 4 * MARGIN
}

/// In einer Gruppe kommt vorher jeder Ast einzeln an die Reihe, siehe `group`.
fn way_out_of_group(delay: u32) -> u64 {
    way_out(delay) + crate::group::MAX_DEPTH as u64 * MARGIN
}

/// So viele Blöcke früher muss eine weitergereichte Zahlung ablaufen. Der Bekannte in der
/// Mitte erfährt den Geheimcode notfalls erst am Ende des einen Weges aus der Kette und
/// hat dann den zweiten noch ganz vor sich.
///
/// Dazu die Reserve: So lange wartet er bei einer abgelaufenen Zahlung, bis er den Kanal schließt.
pub fn hop(delay: u32) -> u64 {
    2 * way_out_of_group(delay) + MARGIN
}

/// So viele Blöcke gibt der Zahlende dem Empfänger mindestens, mit Luft für Nodes, die
/// etwas hinterherhinken.
pub fn last_call(delay: u32) -> u64 {
    way_out_of_group(delay) + 5 * MARGIN
}

/// So lange dauert es höchstens, bis eine sofortige Zahlung über einen Vermittler zurück ist, wenn sich niemand mehr rührt:
/// Erst läuft sie ab, dann schließt die Wallet den Kanal von selbst (`must_close_early`), und dann kommt der Weg hinaus.
pub fn back_by(delay: u32) -> u64 {
    last_call(delay) + hop(delay) + MARGIN + way_out_of_group(delay)
}

/// So lange hebt ein Vermittler eine Zahlung zusätzlich auf, wenn der Empfänger seine App gerade
/// nicht offen hat. Bei drei Tagen Wartezeit ist das ein Tag.
pub fn patience(delay: u32) -> u64 {
    u64::from(delay / 3).max(2 * MARGIN)
}

// -- Aufteilung ----------------------------------------------------------

/// Zahlung, die nur mit dem Geheimcode ankommt und sonst zurückgeht.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Locked {
    pub from: usize,
    pub amount: u64,
    /// SHA-256 des Geheimcodes.
    pub hash: Hash,
    /// Ab dieser Höhe bekommt der Absender sein Geld zurück.
    pub expiry: u64,
}

/// Wem gehört wie viel? Teilnehmer 0 hat den Kanal eröffnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// Ab 1.
    pub number: u64,
    pub balance: [u64; 2],
    pub locked: Vec<Locked>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Pay(u64),
    Lock { amount: u64, hash: Hash, expiry: u64 },
    /// Der Empfänger zeigt den Geheimcode.
    Redeem(Secret),
    /// Der Empfänger verzichtet, etwa weil es nicht weitergeht.
    Reject(Hash),
}

impl State {
    /// Neue Aufteilung nach Änderungen durch Teilnehmer `by`. `room`: So viele Zahlungen passen hinein.
    fn apply(&self, changes: &[Change], by: usize, room: usize) -> Result<Self> {
        if !(1..=MAX_CHANGES).contains(&changes.len()) {
            return Err("falsche Angaben");
        }
        let next = State { number: self.number + 1, ..self.clone() };
        if next.number == FINAL {
            return Err("Kanal ist aufgebraucht, bitte schließen");
        }
        changes.iter().try_fold(next, |next, change| next.with(change, by, room))
    }

    /// Eine einzelne Änderung, ohne die Nummer.
    fn with(&self, change: &Change, by: usize, room: usize) -> Result<Self> {
        let mut next = self.clone();
        let take = |next: &mut State, amount: u64| -> Result<()> {
            next.balance[by] = next.balance[by].checked_sub(amount).ok_or("nicht genug Guthaben im Kanal")?;
            Ok(())
        };
        let find = |next: &mut State, hash: &Hash| {
            let i = next.locked.iter().position(|l| l.hash == *hash && l.from != by);
            i.map(|i| next.locked.remove(i)).ok_or("so eine Zahlung wartet nicht")
        };
        match change {
            Change::Pay(0) => return Err("ungültiger Betrag"),
            Change::Pay(amount) => {
                take(&mut next, *amount)?;
                next.balance[1 - by] += amount;
            }
            Change::Lock { amount, hash, expiry } => {
                // So viele Blöcke gibt es in tausenden Jahren nicht.
                if *expiry > u32::MAX.into() {
                    return Err("falsche Angaben");
                }
                if *amount < DUST || next.locked.len() >= room || next.locked.iter().any(|l| l.hash == *hash) {
                    return Err("Zahlung zu klein, doppelt, oder es laufen schon zu viele");
                }
                take(&mut next, *amount)?;
                next.locked.push(Locked { from: by, amount: *amount, hash: *hash, expiry: *expiry });
            }
            Change::Redeem(secret) => next.balance[by] += find(&mut next, &sha256(secret))?.amount,
            Change::Reject(hash) => next.balance[1 - by] += find(&mut next, hash)?.amount,
        }
        Ok(next)
    }
}

// -- Eröffnen ------------------------------------------------------------

/// Was der andere zum Eröffnen braucht. Kein Geheimnis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Card {
    key: KeyId,
    /// Ersatzschlüssel, falls ML-DSA fällt. Wallets bis 0.7.0 nennen keinen.
    backup: Option<KeyId>,
    /// Hierhin geht am Ende das Geld.
    payout: Address,
}

/// Einer der beiden Teilnehmer vor dem Eröffnen.
pub struct Opening {
    key: KeyPair,
    card: Card,
    code: Secret,
    /// Aus einem davon entsteht unser Ersatzschlüssel.
    spares: Vec<Secret>,
}

impl Opening {
    /// `seed` darf nur für diesen einen Kanal dienen, sonst gälten Unterschriften des
    /// einen auch im anderen.
    pub fn new(seed: &Secret, payout: Address) -> Self {
        let key = KeyPair::ml_dsa(&tagged_hash("marbles/channel-key", &[seed]).0);
        Opening {
            card: Card { key: key.id(), backup: None, payout },
            key,
            code: tagged_hash("marbles/channel-code", &[seed]).0,
            spares: vec![tagged_hash("marbles/channel-backup-key", &[seed]).0],
        }
    }

    /// Kennt auch den Ersatzschlüssel, den ein Vermittler für alle seine Kanäle nimmt.
    pub fn or_shared(mut self, seed: Secret) -> Self {
        self.spares.push(seed);
        self
    }

    /// Nennt der Gegenseite einen Ersatzschlüssel, nämlich `shared` oder einen eigenen nur für diesen
    /// Kanal. Ihn zu erzeugen dauert rund 25 ms, deshalb geschieht es nur hier und beim Schließen.
    pub fn backed(mut self, shared: Option<KeyId>) -> Self {
        self.card.backup = shared.or_else(|| Some(KeyPair::slh_dsa(&self.spares[0]).id()));
        self
    }

    /// Ist das unsere Karte? Den Ersatzschlüssel nachzurechnen wäre bei tausenden Kanälen zu teuer.
    fn owns(&self, card: &Card) -> bool {
        (card.key, card.payout) == (self.card.key, self.card.payout)
    }

    pub fn card(&self) -> Card {
        self.card
    }

    /// Räumungscode für einen Kanal in einer Gruppe. Kommt aus demselben Geheimnis wie der
    /// Schlüssel, damit er auch nach einem Umzug auf ein neues Gerät da ist.
    pub fn code(&self) -> Secret {
        self.code
    }
}

/// Was beide über den Kanal wissen, ohne die eigenen Schlüssel.
#[derive(Debug, Clone)]
struct Terms {
    network_id: u32,
    /// Wartezeit in Blöcken zwischen Einreichen und Auszahlen.
    delay: u32,
    cards: [Card; 2],
    /// Betrag im Kanal, ohne die Gebühren.
    amount: u64,
    /// So viele Zahlungen mit Geheimcode dürfen zugleich laufen. Danach richtet sich der Gebührentopf.
    room: u16,
    /// Nur in einer Gruppe: SHA-256 des Räumungscodes von Teilnehmer 1. Kennt ihn Teilnehmer 0,
    /// gehört ihm allein, was noch im Kanal liegt. Verraten wird er also erst, wenn man sein Geld
    /// an anderer Stelle hat.
    code: Option<Hash>,
}

impl Terms {
    fn deal(&self) -> Deal {
        Deal { delay: self.delay, room: self.room, code: self.code }
    }

    /// Beide Schlüssel sind frisch, also ist es auch die Kennung.
    fn channel(&self) -> Hash {
        tagged_hash("marbles/channel-id", &self.cards.each_ref().map(|c| &c.key.hash.0[..]))
    }

    /// Beide zusammen dürfen jeden Stand über `above` einreichen.
    fn newer(&self, above: u64) -> Condition {
        let mut c = Condition::keys(2, self.cards.map(|c| c.key).to_vec());
        c.state = Some(ChannelState { channel: self.channel(), above });
        c
    }

    fn cleared(&self) -> Option<Condition> {
        let mut c = Condition::keys(1, vec![self.cards[0].key]);
        c.secrets = vec![self.code?];
        Some(c)
    }

    /// Falls ML-DSA fällt: Die gemeinsame Auszahlung, unterschrieben mit den Ersatzschlüsseln. Sie nennt
    /// wie jeder Stand nur ihre Ziele, also kann jeder allein die Gebühr nachlegen.
    fn rescue(&self) -> Option<Condition> {
        let mut c = Condition::keys(2, vec![self.cards[0].backup?, self.cards[1].backup?]);
        c.state = Some(ChannelState { channel: self.channel(), above: FINAL - 1 });
        Some(c)
    }

    /// Zuerst `newer`, zuletzt `rescue`.
    fn deposit(&self) -> Vec<Condition> {
        [self.newer(0)].into_iter().chain(self.cleared()).chain(self.rescue()).collect()
    }

    /// Nachbarn von `newer` im Baum der Bedingungen: in der Einzahlung, oder nach dem Einreichen neben
    /// der Auszahlung mit Fingerabdruck `note`, in einer Gruppe dazu das Räumen.
    fn path(&self, note: Option<&Hash>) -> Vec<Hash> {
        let Some(note) = note else { return path_to(&self.deposit(), 0) };
        [*note].into_iter().chain(self.cleared().map(|c| fingerprint(&c))).collect()
    }

    /// Gebühr der Auszahlung. Reichlich, denn beim Eröffnen ist die spätere unbekannt.
    /// Wird es teurer, legt jeder mit eigenem Geld nach.
    fn pay_out_fee(&self) -> u64 {
        let outputs = 2 + usize::from(self.room);
        2 * min_fee(TX_OVERHEAD + INPUT_SIZE + 200 + outputs * OUTPUT_SIZE, 1, outputs)
    }

    /// Betrag, der unter jedem Stand liegt.
    fn held(&self) -> u64 {
        self.amount + self.pay_out_fee()
    }

    fn deposit_output(&self) -> Option<TxOutput> {
        let fee = 2 * min_fee(TX_OVERHEAD + INPUT_SIZE + OUTPUT_SIZE + unlock_size(&self.deposit(), 0), 1, 1);
        Some(TxOutput { amount: self.held() + fee, to: address_of(&self.deposit())? })
    }

    /// Adresse einer laufenden Zahlung.
    fn locked(&self, l: &Locked) -> Vec<Condition> {
        let mut redeem = Condition::keys(1, vec![self.cards[1 - l.from].key]);
        redeem.secrets = vec![l.hash];
        let mut back = Condition::keys(1, vec![self.cards[l.from].key]);
        back.after_clock = l.expiry;
        vec![redeem, back]
    }

    /// Auszahlung eines Standes. Krümel verfallen an den, der sie einreicht.
    fn split(&self, state: &State) -> Vec<TxOutput> {
        let mut outputs = [0, 1].map(|i| TxOutput { amount: state.balance[i], to: self.cards[i].payout }).to_vec();
        outputs.retain(|o| o.amount >= DUST);
        let locked = |l: &Locked| TxOutput { amount: l.amount, to: address_of(&self.locked(l)).expect("gültige Bedingungen") };
        outputs.extend(state.locked.iter().map(locked));
        outputs
    }

    /// Bedingungen, unter denen das Geld nach dem Einreichen von `state` liegt.
    fn holding(&self, state: &State) -> Vec<Condition> {
        let mut settle = Condition::fixed(&self.split(state)).expect("mindestens ein Ziel");
        settle.after_ticks = self.delay;
        [self.newer(state.number), settle].into_iter().chain(self.cleared()).collect()
    }

    fn held_output(&self, state: &State) -> TxOutput {
        TxOutput { amount: self.held(), to: address_of(&self.holding(state)).expect("gültige Bedingungen") }
    }

    fn update(&self, number: u64, outputs: &[TxOutput], note: Hash) -> Update {
        Update { network_id: self.network_id, number, outputs: Fixed::new(outputs).expect("mindestens ein Ziel"), note }
    }

    /// Liegt in `coin` wirklich Stand `number` dieses Kanals, mit dem ganzen Geld? Seine Kennung allein könnte
    /// sich jeder in ein eigenes Guthaben schreiben, auch in ein fast leeres.
    fn is_shown(&self, coin: &TxOutput, number: u64, note: &Hash) -> bool {
        coin.amount == self.held() && coin.to == address_through(&self.newer(number), &self.path(Some(note)))
    }

    /// Reicht `tx` einen Stand ein, den beide unterschrieben haben? Die Unterschriften rechnen wir selbst nach: Eine
    /// Freigabe zu einer Adresse unbekannter Art prüft die Kette nicht, darin könnte alles stehen.
    fn is_submitted(&self, tx: &Transaction) -> bool {
        let Some(s) = tx.unlocks.first().and_then(|u| submitted(u)) else { return false };
        let Some(coin) = tx.outputs.first().filter(|_| s.outputs == 1) else { return false };
        let ours = s.condition.state.is_some_and(|state| s.condition == self.newer(state.above) && s.number > state.above);
        if !ours || !self.is_shown(coin, s.number, &s.note) {
            return false;
        }
        let update = self.update(s.number, &[*coin], s.note);
        [0, 1].iter().all(|who| s.parts.iter().any(|part| self.is_signed(*who, &update, part)))
    }

    /// Was beide für `state` unterschreiben.
    fn update_to(&self, state: &State) -> Update {
        self.update(state.number, &[self.held_output(state)], fingerprint(&self.holding(state)[1]))
    }

    fn is_signed(&self, who: usize, update: &Update, part: &Part) -> bool {
        is_part_of(&self.newer(0), &self.cards[who].key, update, part)
    }

    /// Dasselbe für die gemeinsame Auszahlung mit den Ersatzschlüsseln.
    fn is_rescued(&self, who: usize, update: &Update, part: &Part) -> bool {
        let way = self.rescue().zip(self.cards[who].backup);
        way.is_some_and(|(condition, key)| is_part_of(&condition, &key, update, part))
    }

    /// Verteilt `state` genau das Geld des Kanals?
    fn is_sound(&self, state: &State) -> bool {
        let sum = state.balance.iter().chain(state.locked.iter().map(|l| &l.amount)).map(|a| u128::from(*a)).sum::<u128>();
        sum == u128::from(self.amount) && state.locked.len() <= self.room.into() && state.number < FINAL
    }

    /// Gemeinsame Auszahlung ohne Wartezeit. Der Gebührentopf geht an den Eröffnenden.
    fn friendly(&self, state: &State) -> Vec<TxOutput> {
        let amounts = [state.balance[0] + self.pay_out_fee(), state.balance[1]];
        let mut outputs = [0, 1].map(|i| TxOutput { amount: amounts[i], to: self.cards[i].payout }).to_vec();
        outputs.retain(|o| o.amount >= DUST);
        outputs
    }
}

/// Hat genau dieser Schlüssel unterschrieben?
fn is_part_of(condition: &Condition, key: &KeyId, update: &Update, part: &Part) -> bool {
    condition.keys.binary_search(key) == Ok(part.0.into()) && check_update_part(condition, part, update)
}

/// Was beide beim Eröffnen vereinbaren, außer Karten und Betrag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deal {
    /// Wartezeit in Blöcken zwischen Einreichen und Auszahlen.
    pub delay: u32,
    /// So viele Zahlungen mit Geheimcode dürfen zugleich laufen.
    pub room: u16,
    /// In einer Gruppe: SHA-256 des Räumungscodes.
    pub code: Option<Hash>,
}

impl From<u32> for Deal {
    /// Ein gewöhnlicher Kanal mit dieser Wartezeit.
    fn from(delay: u32) -> Self {
        Deal { delay, room: MAX_LOCKED as u16, code: None }
    }
}

/// Adresse zum Einzahlen und nötiger Betrag, wenn der Eröffnende `amount` einbringt.
pub fn funding(cards: &[Card; 2], amount: u64, deal: impl Into<Deal>) -> Result<TxOutput> {
    let deal = deal.into();
    let usable = |c: &Card| {
        key_sizes(c.key.scheme).is_some() && c.backup.is_none_or(|b| b.scheme == SCHEME_SLH_DSA_128S) && c.payout.version == ADDRESS_VERSION
    };
    // Einen Ersatzweg gibt es nur mit beiden Schlüsseln.
    let backed = cards.map(|c| c.backup.is_some());
    if !cards.iter().all(usable) || cards[0].key == cards[1].key || backed[0] != backed[1] {
        return Err("unbrauchbare Karte");
    }
    if !(10 * DUST..=MAX_MONEY / 2).contains(&amount) {
        return Err("Betrag passt nicht für einen Kanal");
    }
    if deal.delay == 0 || !(1..=MAX_ROOM).contains(&deal.room.into()) {
        return Err("falsche Angaben");
    }
    Terms { network_id: 0, delay: deal.delay, cards: *cards, amount, room: deal.room, code: deal.code }.deposit_output().ok_or("unbrauchbare Karte")
}

// -- Kanal ---------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Message {
    /// Neuer Stand mit Unterschrift. Der Empfänger kann ihn ab jetzt durchsetzen. Beliebig viele
    /// Änderungen auf einmal: Unterschreiben und Sichern kosten für eine so viel wie für hundert.
    Propose(Vec<Change>, Part),
    /// Die andere Unterschrift, damit kann es auch der Absender.
    Accept(Part),
    /// Nur wer am Zug ist, darf vorschlagen. Sonst könnten sich zwei Vorschläge mit
    /// derselben Nummer kreuzen, und keiner ersetzte den anderen.
    AskTurn,
    Turn,
    /// Erste Nachricht jeder Verbindung: neuester Stand, und läuft vom Absender noch etwas?
    Hello { number: u64, pending: bool },
    /// Der neueste Stand für jemanden, der ihn verloren hat: Unterschrift des Absenders,
    /// dann die des Empfängers. Zuletzt wie bei `Hello`.
    Newest(State, Part, Part, bool),
    /// Unterschrift unter die gemeinsame Auszahlung.
    Close(Part),
}

/// Eigenes Geld außerhalb des Kanals, das die Gebühr nachlegt. Der Rest geht an `change`.
#[derive(Clone, Copy)]
pub struct Purse<'a> {
    pub at: OutPoint,
    pub output: TxOutput,
    /// Bedingungen der Adresse. Die erste muss `key` allein erfüllen können.
    pub conditions: &'a [Condition],
    pub key: &'a KeyPair,
    pub change: Address,
    pub bid: Bid,
}

/// Wie viel Gebühr eine Zahlung wert ist, die auf der Kette ankommen muss.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bid {
    /// So viele Blöcke versuchen wir es schon.
    pub waited: u64,
    /// So viel ginge verloren, wenn sie zu spät kommt.
    pub stake: u64,
}

/// Auch ohne Verlust bieten wir bis zum Vierundsechzigfachen der Mindestgebühr.
const MAX_CALM: u64 = 64;
/// Und bis zu diesem Teil dessen, was sonst verloren wäre. Wer uns mit immer neuen alten
/// Ständen hinhält, muss uns in jedem Block überbieten: Nach zehn Blöcken hat er mehr
/// ausgegeben, als er stehlen könnte. Eine Obergrenze ohne Bezug zum Wert machte das billig.
const STAKE_SHARE: u64 = 10;
/// Eine Zahlung mit tausend Ausgängen verdrängt man hier nur, wenn man ihre ganze Gebühr überbietet, und sie passt kaum in
/// einen Block. So viel bieten wir auch bei kleinen Beträgen: das Doppelte ihrer Mindestgebühr. Sehen wir sie, dann nach
/// `PATIENT` vergeblichen Blöcken, sonst nach `STUCK` und höchstens die Hälfte dessen, worum es geht.
const PIN: u64 = 2_200_000;
const STUCK: u64 = 8;
/// So viele Blöcke muss etwas Fremdes unserem üblichen Gebot im Weg liegen, bevor wir uns danach richten. Vielleicht kennt es
/// nur unsere Node, dann nehmen die Miner das übliche, und mehr zu bieten hieße, Geld zu verbrennen.
pub const PATIENT: u64 = 3;
/// Danach gehen wir mit jedem Block höher, in Zehnteln dessen, worum es geht. Den letzten Teil zu behalten ist besser als nichts.
const STEPS: [u64; 4] = [3, 5, 7, 9];

/// Eine fremde Zahlung, die unserer im Weg ist und schon länger wartet.
#[derive(Debug, Clone, Copy)]
pub struct Rival {
    pub fee: u64,
    /// Mindestgebühr für ihren Platz.
    pub least: u64,
}

impl Bid {
    /// Bis zur Obergrenze verdoppelt jede Stufe mindestens und verdrängt so in jeder Node die
    /// vorige.
    pub fn fee(&self, least: u64) -> u64 {
        // Der erste Anlauf zahlt aus dem Guthaben des Kanals schon das Doppelte.
        let Some(late) = self.waited.checked_sub(2) else { return least };
        let calm = (4 << (late / 2).min(8)).min(MAX_CALM);
        let fast = least.saturating_mul(4 << (2 * late).min(40));
        let stuck = if self.waited >= STUCK { (self.stake / 2).min(PIN) } else { 0 };
        fast.min((self.stake / STAKE_SHARE).max(stuck)).max(least * calm)
    }

    /// Wie `fee`, aber genug, um `rival` zu verdrängen, siehe `Mempool::add`. Kostet das zu viel, bleibt es beim Üblichen.
    fn against(&self, least: u64, rival: Option<Rival>) -> u64 {
        let usual = self.fee(least);
        let Some((rival, late)) = rival.zip(self.waited.checked_sub(PATIENT)) else { return usual };
        let denser = u128::from(rival.fee) * u128::from(least) / u128::from(rival.least.max(1)) + 1;
        let need = rival.fee.saturating_add(least).max(u64::try_from(denser).unwrap_or(u64::MAX));
        let most = self.stake / 10 * STEPS[(late as usize).min(STEPS.len() - 1)];
        if need <= most.max(PIN) { usual.max(need) } else { usual }
    }

    /// Wie `against`, bezahlt aus `amount` selbst. Ohne Rivalin wäre mehr als die Hälfte zu viel.
    fn out_of(&self, amount: u64, least: u64, rival: Option<Rival>) -> u64 {
        let usual = self.fee(least).min(amount / 2);
        let need = self.against(least, rival);
        if rival.is_some() && need > usual && need <= amount / 10 * 9 { need } else { usual }
    }

    pub fn is_calm(&self) -> bool {
        self.waited < 2
    }
}

pub struct Channel {
    params: Params,
    terms: Terms,
    me: usize,
    key: KeyPair,
    /// Siehe `Opening::spares`.
    spares: Vec<Secret>,
    funding: OutPoint,
    /// Neuester Stand, den wir durchsetzen können, mit der Unterschrift des anderen.
    state: State,
    signature: Part,
    /// Unsere Unterschrift dazu.
    mine: Part,
    /// Womit dieser Stand entstand, falls er vom anderen kam und unsere Antwort verloren ging.
    accepted: Vec<Change>,
    /// Unser Vorschlag. Ab dem Abschicken kann der andere ihn einreichen.
    proposed: Option<(State, Vec<Change>, Part)>,
    turn: usize,
    /// Die gemeinsame Auszahlung ist unterschrieben, es darf keinen neuen Stand mehr geben.
    closing: bool,
    /// Unsere mit dem Ersatzschlüssel, falls wir auf diesem Weg schließen. Sie zu erzeugen dauert lange.
    rescued: Option<Part>,
    /// Unterschrift des anderen dazu.
    signature_final: Option<Part>,
    /// Geheimcodes von Zahlungen, die wir kennen, je Hash.
    known: BTreeMap<Hash, Secret>,
}

impl Channel {
    /// `amount` bringt Teilnehmer 0 ein, `at` ist die noch NICHT verschickte Einzahlung.
    /// Liefert auch die Unterschrift für den anderen. Erst wenn beide die des anderen
    /// mit `start` geprüft haben, darf die Einzahlung raus.
    ///
    /// In einer Gruppe ist Teilnehmer 0, wer sie bezahlt.
    pub fn new(params: &Params, deal: impl Into<Deal>, opening: Opening, me: usize, cards: [Card; 2], amount: u64, at: OutPoint) -> Result<(Self, Part)> {
        let Deal { delay, room, code } = deal.into();
        if cards[me].key != opening.key.id() {
            return Err("falsche Angaben");
        }
        funding(&cards, amount, Deal { delay, room, code })?;
        if me == 1 && code.is_some_and(|c| c != sha256(&opening.code)) {
            return Err("falsche Angaben");
        }
        let mut channel = Channel {
            params: params.clone(),
            terms: Terms { network_id: params.network_id, delay, cards, amount, room, code },
            me,
            key: opening.key,
            spares: opening.spares,
            funding: at,
            state: State { number: 1, balance: [amount, 0], locked: vec![] },
            signature: (0, vec![]),
            mine: (0, vec![]),
            accepted: vec![],
            proposed: None,
            turn: 0,
            closing: false,
            rescued: None,
            signature_final: None,
            known: BTreeMap::new(),
        };
        let part = channel.sign(&channel.terms.update_to(&channel.state))?;
        channel.mine = part.clone();
        Ok((channel, part))
    }

    /// Was sich an einem Kanal nie ändert. Damit und mit `Newest` ist er wieder ganz.
    pub(crate) fn put_outline(&self, b: &mut Vec<u8>) {
        self.terms.put(b);
        b.push(self.me as u8);
        b.extend(point_bytes(&self.funding));
    }

    /// Ein Kanal ohne Stand. Vor `Newest` lässt sich damit weder bezahlen noch schließen.
    pub(crate) fn read_outline(params: &Params, opening: Opening, r: &mut Reader) -> Read<Self> {
        let (terms, me, at) = (Terms::read(r)?, read_side(r)?, read_point(r)?);
        if terms.network_id != params.network_id || !opening.owns(&terms.cards[me]) {
            return Err(DecodeError);
        }
        let (mut channel, _) = Channel::new(params, terms.deal(), opening, me, terms.cards, terms.amount, at).map_err(|_| DecodeError)?;
        channel.state = State { number: 0, balance: [0, 0], locked: vec![] };
        channel.mine = (0, vec![]);
        Ok(channel)
    }

    /// Kennen wir nur den Umriss?
    pub(crate) fn is_lost(&self) -> bool {
        self.state.number == 0
    }

    /// Haben wir die erste Unterschrift des anderen? Vorher ist die Einzahlung tabu.
    pub fn is_started(&self) -> bool {
        !self.signature.1.is_empty()
    }

    /// Unsere Unterschrift unter den jetzigen Stand, für `start` beim anderen.
    pub fn own_part(&self) -> Part {
        self.mine.clone()
    }

    pub fn funding(&self) -> OutPoint {
        self.funding
    }

    pub fn is_closing(&self) -> bool {
        self.closing
    }

    /// Unsere Karte, wie sie im Kanal steht.
    pub(crate) fn card(&self) -> Card {
        self.terms.cards[self.me]
    }

    /// Kommen beide zusammen auch ohne ML-DSA an das Geld?
    pub fn has_rescue(&self) -> bool {
        self.terms.rescue().is_some()
    }

    /// Schließen wir auf diesem Weg?
    pub fn is_rescuing(&self) -> bool {
        self.rescued.is_some()
    }

    /// Welche Änderungen von uns sind noch nicht bestätigt?
    pub fn pending(&self) -> &[Change] {
        self.proposed.as_ref().map_or(&[], |(_, changes, _)| changes)
    }

    /// Welche dieser Änderungen gehen jetzt zusammen? Je Änderung, ob sie passt.
    pub fn sort_out<'a>(&self, changes: impl Iterator<Item = &'a Change>) -> Vec<Result<()>> {
        let mut next = self.state.clone();
        changes.map(|c| next.with(c, self.me, self.room()).map(|n| next = n)).collect()
    }

    /// So viele Zahlungen passen zugleich hinein.
    pub fn room(&self) -> usize {
        self.terms.room.into()
    }

    /// Laufende Zahlungen, auch die eines offenen Vorschlags: Der gilt vielleicht schon.
    pub fn locks(&self) -> impl Iterator<Item = &Locked> {
        let states = self.proposed.iter().map(|(s, ..)| s).chain([&self.state]);
        states.flat_map(|s| &s.locked)
    }

    /// Kennen wir den Geheimcode zu diesem Hash?
    pub fn secret(&self, hash: &Hash) -> Option<Secret> {
        self.known.get(hash).copied()
    }

    /// Alle Geheimcodes, die wir hier noch brauchen.
    pub fn secrets(&self) -> &BTreeMap<Hash, Secret> {
        &self.known
    }

    /// Vergisst Geheimcodes, die niemand mehr braucht.
    pub fn forget(&mut self, needed: impl Fn(&Hash) -> bool) {
        let clears = self.terms.code;
        self.known.retain(|hash, _| Some(*hash) == clears || needed(hash));
    }

    pub(crate) fn delay(&self) -> u32 {
        self.terms.delay
    }

    /// Was für diesen Kanal vereinbart ist.
    pub fn deal(&self) -> Deal {
        self.terms.deal()
    }

    /// So lange dauert es bei diesem Kanal höchstens, bis unser Geld auf der Kette da ist.
    pub fn way_out(&self) -> u64 {
        if self.terms.code.is_some() { way_out_of_group(self.terms.delay) } else { way_out(self.terms.delay) }
    }

    /// SHA-256 des Räumungscodes, falls der Kanal in einer Gruppe liegt.
    pub fn code(&self) -> Option<Hash> {
        self.terms.code
    }

    /// Wartet hier alles Geld von Teilnehmer 1 auf seinen Räumungscode, weil es gerade umzieht?
    /// Solange das so ist, darf nichts Neues mehr hinein.
    pub fn is_moving(&self) -> bool {
        let states = self.proposed.iter().map(|(s, ..)| s).chain([&self.state]);
        let moves = |l: &Locked| l.from == 1 && Some(l.hash) == self.terms.code;
        states.flat_map(|s| &s.locked).any(moves)
    }

    /// Haben wir als Teilnehmer 0 den Räumungscode? Dann gehört hier alles uns.
    pub fn is_cleared(&self) -> bool {
        self.me == 0 && self.terms.code.is_some_and(|c| self.secret(&c).is_some())
    }

    /// Woran ein Wächter merkt, dass jemand hier einen Stand einreicht: an der Einzahlung. In einer
    /// Gruppe steht deren Kennung erst fest, wenn der Weg aufgeklappt ist, dort zählt die des
    /// Kanals. Beides wird erst mit dem ersten eingereichten Stand öffentlich.
    pub(crate) fn mark(&self) -> Vec<u8> {
        if self.terms.code.is_some() { self.terms.channel().0.to_vec() } else { point_bytes(&self.funding).to_vec() }
    }

    /// Alles, was ein Wächter zum Ersetzen alter Stände braucht. Die Ersatzschlüssel gehören nicht dazu, ohne sie
    /// verstehen ihn auch Wächter bis 0.7.0.
    pub fn guard(&self) -> Guard {
        let cards = self.terms.cards.map(|c| Card { backup: None, ..c });
        Guard { terms: Terms { cards, ..self.terms.clone() }, state: self.state.clone(), mine: self.mine.clone(), theirs: self.signature.clone() }
    }

    pub fn is_my_turn(&self) -> bool {
        self.turn == self.me
    }

    /// Gibt den Zug ungefragt weiter, etwa nach dem Sperren an den, der einlösen muss. Das spart
    /// ihm die Frage und allen einen Weg hin und her. Wartet hier noch eine Zahlung auf uns,
    /// behalten wir ihn.
    pub fn pass_turn(&mut self) -> Option<Message> {
        let busy = !self.is_settled() || !self.is_started() || self.closing || self.state.locked.iter().any(|l| l.from != self.me);
        if self.turn != self.me || busy {
            return None;
        }
        self.turn = 1 - self.me;
        Some(Message::Turn)
    }

    pub fn start(&mut self, part: Part) -> Result<()> {
        self.check(&self.terms.update_to(&self.state), &part)?;
        self.signature = part;
        Ok(())
    }

    /// Die Einzahlung hat eine neue Kennung, etwa weil ihre Gebühr erhöht wurde. Die
    /// Unterschriften gelten weiter.
    pub fn moved(&mut self, funding: OutPoint) {
        self.funding = funding;
    }

    /// Liegt die Einzahlung sicher in der Kette? Vorher ist keine Zahlung etwas wert.
    pub fn is_funded(&self, chain: &impl Funds) -> bool {
        chain.utxo(&self.funding).is_some_and(|u| {
            Some(u.output) == self.terms.deposit_output() && chain.height() + 1 >= u.height + crate::params::FREE_REORG
        })
    }

    /// Adresse der Einzahlung auf der Kette.
    pub fn address(&self) -> Address {
        self.deposit_output().to
    }

    /// Genau das muss dort liegen.
    pub fn deposit(&self) -> TxOutput {
        self.deposit_output()
    }

    /// Was in diesem Kanal insgesamt liegt.
    pub fn total(&self) -> u64 {
        self.terms.amount
    }

    pub fn me(&self) -> usize {
        self.me
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// Eigenes Guthaben.
    pub fn balance(&self) -> u64 {
        self.state.balance[self.me]
    }

    /// Ist die letzte Änderung endgültig? Vorher weder Ware herausgeben noch weiterreichen.
    pub fn is_settled(&self) -> bool {
        self.proposed.is_none()
    }

    fn sign(&self, update: &Update) -> Result<Part> {
        update_part(&self.terms.newer(0), &self.key, update)
    }

    fn check(&self, update: &Update, part: &Part) -> Result<()> {
        self.check_from(1 - self.me, update, part)
    }

    fn check_from(&self, who: usize, update: &Update, part: &Part) -> Result<()> {
        if self.terms.is_signed(who, update, part) { Ok(()) } else { Err("Unterschrift falsch") }
    }

    // -- Bezahlen --------------------------------------------------------

    /// Schlägt eine Änderung vor. Nur, wenn wir am Zug sind.
    pub fn propose(&mut self, change: Change) -> Result<Message> {
        self.propose_all(vec![change])
    }

    /// Alle zusammen mit einer Unterschrift. Passt eine nicht, gilt keine.
    pub fn propose_all(&mut self, changes: Vec<Change>) -> Result<Message> {
        if self.turn != self.me || !self.is_settled() || self.closing {
            return Err("gerade nicht am Zug");
        }
        let next = self.state.apply(&changes, self.me, self.room())?;
        self.is_started().then_some(()).ok_or("gerade nicht am Zug")?;
        let part = self.sign(&self.terms.update_to(&next))?;
        self.learn(&changes);
        self.proposed = Some((next, changes.clone(), part.clone()));
        Ok(Message::Propose(changes, part))
    }

    /// Der offene Vorschlag noch einmal, etwa nach einer Störung der Leitung.
    pub fn repeat(&self) -> Option<Message> {
        self.proposed.as_ref().map(|(_, changes, part)| Message::Propose(changes.clone(), part.clone()))
    }

    fn learn(&mut self, changes: &[Change]) {
        let codes = changes.iter().filter_map(|c| if let Change::Redeem(secret) = c { Some(*secret) } else { None });
        self.known.extend(codes.map(|s| (sha256(&s), s)));
    }

    /// Verarbeitet eine Nachricht. Bei einem Fehler ist nichts übernommen, dann hilft nur
    /// noch, den Kanal mit `close_alone` zu schließen.
    pub fn handle(&mut self, message: Message) -> Result<Option<Message>> {
        match message {
            Message::Propose(changes, theirs) => {
                if self.turn == self.me || self.closing || !self.is_started() {
                    return Err("Vorschlag außer der Reihe");
                }
                // Unsere Antwort kam nicht an. Die Unterschrift nennt die Nummer mit, eine
                // zweite gleiche Zahlung ist es also nicht.
                if self.accepted == changes && !changes.is_empty()
                    && self.check(&self.terms.update_to(&self.state), &theirs).is_ok()
                {
                    return Ok(Some(Message::Accept(self.mine.clone())));
                }
                let next = self.state.apply(&changes, 1 - self.me, self.room())?;
                let update = self.terms.update_to(&next);
                self.check(&update, &theirs)?;
                let ours = self.sign(&update)?;
                self.learn(&changes);
                (self.state, self.signature, self.mine, self.accepted) = (next, theirs, ours.clone(), changes);
                Ok(Some(Message::Accept(ours)))
            }
            Message::Accept(theirs) => {
                let (next, ..) = self.proposed.as_ref().ok_or("Antwort ohne Vorschlag")?;
                self.check(&self.terms.update_to(next), &theirs)?;
                let (next, _, ours) = self.proposed.take().expect("eben geprüft");
                (self.state, self.signature, self.mine, self.accepted) = (next, theirs, ours, vec![]);
                Ok(None)
            }
            // Wir sind mittendrin, der andere fragt eben noch einmal. Oder unser Zug ist schon zu
            // ihm unterwegs: Ein zweites `Turn` könnte ihn erreichen, wenn wir wieder dran sind,
            // und dann hielten sich beide für dran.
            Message::AskTurn if !self.is_settled() || self.turn != self.me => Ok(None),
            Message::AskTurn => {
                self.turn = 1 - self.me;
                Ok(Some(Message::Turn))
            }
            Message::Turn => {
                self.turn = self.me;
                Ok(None)
            }
            Message::Hello { number, pending } => {
                // Wessen Zug war es zuletzt? Das kann mit einer Nachricht verloren gegangen
                // sein. Ein offener Vorschlag entscheidet, sonst ist der Eröffnende dran.
                self.turn = match (self.wants_turn(), pending) {
                    (true, _) => self.me,
                    (false, true) => 1 - self.me,
                    (false, false) => 0,
                };
                Ok(match number.cmp(&self.state.number) {
                    Ordering::Less if self.is_started() => {
                        Some(Message::Newest(self.state.clone(), self.mine.clone(), self.signature.clone(), self.wants_turn()))
                    }
                    Ordering::Equal if self.closing => Some(Message::Close(self.own_final()?)),
                    Ordering::Equal => self.repeat(),
                    _ => None,
                })
            }
            Message::Newest(state, theirs, ours, pending) => {
                if state.number > self.state.number {
                    let update = self.terms.is_sound(&state).then(|| self.terms.update_to(&state)).ok_or("falsche Angaben")?;
                    self.check(&update, &theirs)?;
                    self.check_from(self.me, &update, &ours)?;
                    (self.state, self.signature, self.mine) = (state, theirs, ours);
                    (self.accepted, self.proposed) = (vec![], None);
                    // Unser Vorschlag ist erledigt, also gilt dieselbe Regel wie bei `Hello`.
                    self.turn = if pending { 1 - self.me } else { 0 };
                }
                Ok(Some(self.hello()))
            }
            Message::Close(theirs) => {
                // Nur wer am Zug ist, darf auch das. Sonst wäre unklar, ob ein Vorschlag noch zählt.
                if !self.closing && self.turn == self.me {
                    return Err("Vorschlag außer der Reihe");
                }
                let update = self.final_update();
                let rescues = self.terms.is_rescued(1 - self.me, &update, &theirs);
                if !rescues {
                    self.check(&update, &theirs)?;
                }
                // Der Ersatzweg geht vor: Wer ihn wählt, traut dem anderen nicht mehr.
                let ours = match (rescues, self.closing) {
                    (false, true) if self.is_rescuing() => return Ok(Some(Message::Close(self.own_final()?))),
                    (true, _) if !self.is_rescuing() => Some(self.rescue_together()?),
                    (false, false) => Some(self.close_together()?),
                    _ => None,
                };
                self.signature_final = Some(theirs);
                Ok(ours.map(Message::Close))
            }
        }
    }

    pub fn hello(&self) -> Message {
        Message::Hello { number: if self.is_started() { self.state.number } else { 0 }, pending: self.wants_turn() }
    }

    /// Ein Vorschlag oder das Schließen läuft noch und gehört zu unserem Zug.
    fn wants_turn(&self) -> bool {
        self.proposed.is_some() || self.closing
    }

    // -- Schließen -------------------------------------------------------

    /// Gemeinsame Auszahlung ohne Wartezeit. Beide rufen das auf und tauschen die
    /// Unterschriften, `finish` macht daraus die fertige Zahlung. Bezahlen geht danach
    /// nicht mehr, sonst hätte der andere eine alte Auszahlung in der Hand, die alles ersetzt.
    pub fn close_together(&mut self) -> Result<Part> {
        if !self.is_settled() || !self.state.locked.is_empty() || !self.is_started() {
            return Err("Es läuft noch eine Zahlung");
        }
        self.closing = true;
        self.own_final()
    }

    /// Dasselbe mit den Ersatzschlüsseln, falls ML-DSA fällt. Auch wenn wir schon gewöhnlich schließen.
    pub fn rescue_together(&mut self) -> Result<Part> {
        if self.rescued.is_none() {
            let (way, key) = self.terms.rescue().zip(self.terms.cards[self.me].backup).ok_or("Dieser Kanal hat keinen Ersatzweg")?;
            let key = self.spares.iter().map(KeyPair::slh_dsa).find(|k| k.id() == key).ok_or("Dieser Kanal hat keinen Ersatzweg")?;
            self.close_together()?;
            self.rescued = Some(update_part(&way, &key, &self.final_update())?);
            // Eine gewöhnliche Unterschrift des anderen zählt hier nicht.
            self.signature_final = None;
        }
        self.own_final()
    }

    /// Unsere Unterschrift unter die gemeinsame Auszahlung.
    fn own_final(&self) -> Result<Part> {
        self.rescued.clone().map_or_else(|| self.sign(&self.final_update()), Ok)
    }

    fn final_update(&self) -> Update {
        self.terms.update(FINAL, &self.terms.friendly(&self.state), Hash([0; 32]))
    }

    pub fn finish(&self, theirs: Part) -> Result<Transaction> {
        self.finish_with(theirs, None, None)
    }

    fn finish_with(&self, theirs: Part, purse: Option<&Purse>, rival: Option<Rival>) -> Result<Transaction> {
        if !self.closing {
            return Err("Es läuft noch eine Zahlung");
        }
        let (update, deposit) = (self.final_update(), self.terms.deposit());
        let way = if self.is_rescuing() {
            self.terms.is_rescued(1 - self.me, &update, &theirs).then_some(deposit.len() - 1).ok_or("Unterschrift falsch")?
        } else {
            self.check(&update, &theirs).map(|()| 0)?
        };
        let unlock = assemble(&deposit, way, &[], Some(&update), vec![self.own_final()?, theirs]);
        build(&self.params, self.funding, self.deposit_output(), unlock, self.terms.friendly(&self.state), purse, rival)
    }

    /// Die gemeinsame Auszahlung, sobald beide unterschrieben haben.
    pub fn finished(&self) -> Option<Transaction> {
        self.finish(self.signature_final.clone()?).ok()
    }

    /// Dieselbe mit eigenem Geld für die Gebühr, falls sie zu lange wartet.
    pub fn finished_faster(&self, purse: &Purse) -> Option<Transaction> {
        self.finish_against(purse, None)
    }

    pub(crate) fn finish_against(&self, purse: &Purse, rival: Option<Rival>) -> Option<Transaction> {
        self.finish_with(self.signature_final.clone()?, Some(purse), rival).ok()
    }

    fn deposit_output(&self) -> TxOutput {
        self.terms.deposit_output().expect("beim Eröffnen geprüft")
    }

    /// Reicht unseren neuesten Stand ein, falls der andere nicht mehr antwortet. Danach
    /// nach jedem Block `act`.
    pub fn close_alone(&self, purse: Option<&Purse>) -> Result<Transaction> {
        self.close_against(purse, None)
    }

    /// Dasselbe, wenn im Wartebereich schon `rival` liegt, etwa ein alter Stand.
    pub fn close_against(&self, purse: Option<&Purse>, rival: Option<Rival>) -> Result<Transaction> {
        let purse = purse.map(|p| Purse { bid: Bid { stake: self.in_flight(), ..p.bid }, ..*p });
        self.submit(self.funding, self.deposit_output(), &self.terms.newer(0), &self.terms.path(None), purse.as_ref(), rival)
    }

    /// So viel steckt in laufenden Zahlungen. Ihre Frist läuft auch auf der Kette weiter.
    fn in_flight(&self) -> u64 {
        let states = self.proposed.iter().map(|(s, ..)| s).chain([&self.state]);
        states.map(|s| s.locked.iter().map(|l| l.amount).sum()).max().unwrap_or(0)
    }

    /// Ersetzt das Guthaben `at` durch unseren neuesten Stand.
    fn submit(&self, at: OutPoint, coin: TxOutput, condition: &Condition, path: &[Hash], purse: Option<&Purse>, rival: Option<Rival>) -> Result<Transaction> {
        self.guard().submit(&self.params, (at, coin), condition, path, purse, rival)
    }

    /// Müssen wir auf der Kette abrechnen, weil sonst eine laufende Zahlung verfällt?
    pub fn must_close(&self, height: u64) -> bool {
        self.must_close_early(height, |_| false)
    }

    /// Dasselbe für einen Vermittler. Was er weitergereicht hat, lässt ihm auf dieser Seite Zeit für zwei Wege, siehe `hop`. Die
    /// nutzt er: Sperrt ihn jemand aus, muss der das dann tagelang durchhalten. Zehn Schläge bleiben, um sich ohne Kette zu
    /// einigen, auch wenn der Geheimcode erst mit der letzten Frist des anderen Weges kam.
    pub fn must_close_early(&self, height: u64, passed: impl Fn(&Hash) -> bool) -> bool {
        // Mit dem Räumungscode läuft keine Frist mehr: Jeder Stand gehört uns.
        if self.is_cleared() {
            return false;
        }
        // Auch der offene Vorschlag zählt: Der andere könnte ihn schon einreichen.
        let states = self.proposed.iter().map(|(s, ..)| s).chain([&self.state]);
        states.flat_map(|s| &s.locked).any(|l| {
            if l.from == self.me {
                return height >= l.expiry.saturating_add(MARGIN);
            }
            let ahead = if passed(&l.hash) { 2 * self.way_out() - MARGIN } else { self.way_out() };
            self.known.contains_key(&l.hash) && height + ahead >= l.expiry
        })
    }

    /// Reicht die Zeit noch, um das Geld auch gegen den Willen des anderen zu bekommen?
    /// Sonst darf der Geheimcode nicht heraus.
    pub fn can_redeem(&self, hash: &Hash, height: u64) -> bool {
        let mine = |l: &&Locked| l.hash == *hash && l.from != self.me;
        self.is_settled()
            && self.state.locked.iter().find(mine).is_some_and(|l| l.expiry > height + self.way_out() + MARGIN)
    }

    /// Geheimcode einer Zahlung, etwa den eigenen oder einen aus der Kette.
    pub fn remember(&mut self, secret: Secret) {
        self.known.insert(sha256(&secret), secret);
    }

    /// Ist auf der Kette alles verteilt, auch jede laufende Zahlung? `seen` wie bei `act`.
    pub fn is_over(&self, chain: &impl Funds, seen: &[Transaction]) -> bool {
        let is_state = |tx: &Transaction| tx.unlocks.first().and_then(|u| update_in(u)).is_some_and(|(n, _)| n != FINAL);
        let mut at = self.funding;
        while let Some(tx) = seen.iter().find(|tx| tx.inputs.first() == Some(&at)) {
            at = OutPoint { txid: tx.txid(), index: 0 };
            if !is_state(tx) {
                // Holt der andere seine abgelaufene Zahlung nie zurück, ist das seine Sache. Darauf
                // zu warten ließe uns ewig jeden Block danach absuchen.
                let is_his = |l: &&Locked| l.from != self.me && self.secret(&l.hash).is_none() && chain.clock() > l.expiry + hop(self.terms.delay);
                let locked: Vec<_> = self.locks().filter(|l| !is_his(l)).filter_map(|l| address_of(&self.terms.locked(l))).collect();
                let open = |(i, o): (usize, &TxOutput)| locked.contains(&o.to) && chain.utxo(&OutPoint { index: i as u32, ..at }).is_some();
                return !tx.outputs.iter().enumerate().any(open);
            }
        }
        false
    }

    /// Die letzten Schritte auf der Kette: wer laufende Zahlungen abholte, sonst die Auszahlung.
    pub(crate) fn last_steps<'a>(&self, seen: &'a [Transaction]) -> Vec<&'a Transaction> {
        let locked: Vec<_> = self.locks().filter_map(|l| address_of(&self.terms.locked(l))).collect();
        let places = |tx: &Transaction| {
            let txid = tx.txid();
            (0..).zip(&tx.outputs).filter(|(_, o)| locked.contains(&o.to)).map(|(index, _)| OutPoint { txid, index }).collect::<Vec<_>>()
        };
        let places: Vec<_> = seen.iter().flat_map(places).collect();
        let took: Vec<_> = seen.iter().filter(|tx| tx.inputs.iter().any(|at| places.contains(at))).collect();
        if took.is_empty() { seen.last().into_iter().collect() } else { took }
    }

    /// Was ist auf der Kette zu tun? `seen` sind bestätigte Zahlungen, unter denen alle dieses
    /// Kanals sein müssen, andere stören nicht. Nach jedem Block aufrufen, mindestens
    /// aber einmal je Wartezeit: Sonst gilt am Ende ein alter Stand.
    pub fn act(&self, chain: &impl Funds, seen: &[Transaction], purse: Option<&Purse>) -> Result<Vec<Transaction>> {
        self.act_urgently(chain, seen, purse, |_| 0)
    }

    /// Wie `act`. `waited` sagt, seit wie vielen Blöcken wir dieses Guthaben ausgeben wollen,
    /// bei der Einzahlung also, seit wann der Kanal schließt. Je länger, desto mehr bieten wir:
    /// In vollen Blöcken käme sonst ein Betrag erst nach seiner Frist an.
    pub fn act_urgently(&self, chain: &impl Funds, seen: &[Transaction], purse: Option<&Purse>, waited: impl Fn(&OutPoint) -> u64) -> Result<Vec<Transaction>> {
        self.act_against(chain, seen, purse, waited, |_| None)
    }

    /// Wie `act_urgently`. `rival` nennt, was im Wartebereich schon länger dasselbe Guthaben ausgeben will und uns schadet.
    pub fn act_against(
        &self,
        chain: &impl Funds,
        seen: &[Transaction],
        purse: Option<&Purse>,
        waited: impl Fn(&OutPoint) -> u64,
        rival: impl Fn(&OutPoint) -> Option<Rival>,
    ) -> Result<Vec<Transaction>> {
        let spender = |at: OutPoint| seen.iter().find(|tx| tx.inputs.first() == Some(&at));
        let first = |tx: &Transaction| OutPoint { txid: tx.txid(), index: 0 };
        let mut last = None;
        let mut at = self.funding;
        let mut states = 0;
        while let Some(tx) = spender(at) {
            let Some(shown) = tx.unlocks.first().and_then(|u| update_in(u)) else {
                return self.claim(chain, tx, waited, rival);
            };
            // Eine erfundene Einzahlung geht uns nichts an, siehe `is_bait`.
            if shown.0 == FINAL || !self.shows(tx, shown) {
                return Ok(vec![]);
            }
            (last, at, states) = (Some(shown), first(tx), states + 1);
        }
        // Wer geräumt hat und trotzdem noch einreicht, bekommt nichts mehr.
        if self.is_cleared() && let Some(coin) = chain.utxo(&at) {
            return Ok(vec![self.clear((at, coin.output), last, waited(&self.funding).max(states), rival(&at))?]);
        }
        // Noch offen, oder die letzte Zahlung ist noch nicht bestätigt.
        let (Some((number, note)), Some(coin)) = (last, chain.utxo(&at)) else { return Ok(vec![]) };
        if number < self.state.number {
            // Jeder weitere alte Stand kostet uns einen Block. Zählten wir dabei jedes Mal von
            // vorn, bliebe unser Gebot für immer klein. Nach einem Neustart zeigt die Kette,
            // wie viele es schon waren.
            let waited = waited(&self.funding).max(states);
            // Gilt der alte Stand bald endgültig, geht es um alles.
            let all = if 2 * waited >= u64::from(self.terms.delay) { self.balance() } else { 0 };
            let purse = purse.map(|p| Purse { bid: Bid { waited, stake: self.in_flight() + all }, ..*p });
            let purse = purse.ok_or("Jemand hat einen alten Stand eingereicht. Zum Ersetzen fehlt ein kleines Guthaben außerhalb des Kanals")?;
            return Ok(vec![self.submit(at, coin.output, &self.terms.newer(number), &self.terms.path(Some(&note)), Some(&purse), rival(&at))?]);
        }
        let proposed = self.proposed.iter().map(|(s, ..)| s);
        // Neuer als alles, was wir kennen: Wir haben eine alte Sicherung. Auszahlen kann der
        // andere, und zwar nur so, wie wir es unterschrieben haben.
        let Some(state) = proposed.chain([&self.state]).find(|s| s.number == number) else { return Ok(vec![]) };
        if chain.clock() + 1 < coin.clock + u64::from(self.terms.delay) {
            return Ok(vec![]);
        }
        let purse = purse.map(|p| Purse { bid: Bid { waited: waited(&at), stake: self.in_flight() }, ..*p });
        let unlock = assemble(&self.terms.holding(state), 1, &[], None, vec![]);
        Ok(vec![build(&self.params, at, coin.output, unlock, self.terms.split(state), purse.as_ref(), None)?])
    }

    fn shows(&self, tx: &Transaction, (number, note): (u64, Hash)) -> bool {
        tx.outputs.first().is_some_and(|coin| self.terms.is_shown(coin, number, &note))
    }

    /// Ist diese Einzahlung erfunden? Dann sieht ein Guthaben des anderen aus wie ein Stand unseres Kanals, aber es
    /// steckt nicht darin, was darin stecken müsste. Ohne diese Prüfung zahlten wir den Rest aus eigener Tasche.
    /// Aus einer echten Einzahlung kommt so etwas nie: Jeder Stand braucht beide Unterschriften.
    pub(crate) fn is_bait(&self, seen: &[Transaction]) -> bool {
        let first = seen.iter().find(|tx| tx.inputs.first() == Some(&self.funding));
        let shown = first.and_then(|tx| Some((tx, tx.unlocks.first().and_then(|u| update_in(u))?)));
        shown.is_some_and(|(tx, shown)| shown.0 != FINAL && !self.shows(tx, shown))
    }

    /// Nimmt mit dem Räumungscode alles, was noch im Kanal liegt. `last`: zuletzt eingereichter
    /// Stand, `None`, wenn die Einzahlung noch unberührt ist.
    fn clear(&self, (at, coin): (OutPoint, TxOutput), last: Option<(u64, Hash)>, waited: u64, rival: Option<Rival>) -> Result<Transaction> {
        let cleared = self.terms.cleared().ok_or("falsche Angaben")?;
        let code = self.terms.code.and_then(|c| self.secret(&c)).ok_or("falsche Angaben")?;
        let path = match last {
            Some((number, note)) => vec![Hash(address_beside(&self.terms.newer(number), &note).hash)],
            None => path_to(&self.terms.deposit(), 1),
        };
        // Verspätet sich das nach dem Einreichen, bekommt der andere, was ihm darin gehörte.
        let stake = if last.is_some() { self.terms.amount } else { 0 };
        let size = TX_OVERHEAD + INPUT_SIZE + OUTPUT_SIZE + unlock_size(std::slice::from_ref(&cleared), 0) + 32 * path.len();
        let fee = Bid { waited, stake }.out_of(coin.amount, min_fee(size, 1, 1), rival);
        let outputs = vec![TxOutput { amount: coin.amount - fee, to: self.terms.cards[0].payout }];
        let mut tx = Transaction { version: TX_VERSION, height: 0, inputs: vec![at], outputs, unlocks: vec![] };
        let spend = tx.spend(&self.params, &[coin]);
        tx.unlocks = vec![assemble_at(&cleared, &path, &[code], None, vec![part_at(&cleared, &path, &self.key, &spend)?])];
        Ok(tx)
    }

    /// Nahm hier jemand mit dem Räumungscode alles? Dann galt am Ende kein Stand, auch wenn vorher einer eingereicht war.
    pub(crate) fn was_swept(&self, seen: &[Transaction]) -> bool {
        let mut codes = seen.iter().flat_map(|tx| &tx.unlocks).flat_map(|u| secrets_in(u));
        self.terms.code.is_some_and(|hash| codes.any(|code| sha256(&code) == hash))
    }

    /// Räumt den ausgeklappten Kanal selbst, solange noch niemand einen Stand eingereicht hat.
    pub fn sweep(&self, waited: u64) -> Result<Transaction> {
        self.clear((self.funding, self.deposit_output()), None, waited, None)
    }

    /// Holt laufende Zahlungen aus der Auszahlung `tx` ab.
    fn claim(&self, chain: &impl Funds, tx: &Transaction, waited: impl Fn(&OutPoint) -> u64, rival: impl Fn(&OutPoint) -> Option<Rival>) -> Result<Vec<Transaction>> {
        let mut found = vec![];
        let states = self.proposed.iter().map(|(s, ..)| s).chain([&self.state]);
        let places: Vec<_> = states.flat_map(|s| &s.locked).map(|l| (l.amount, self.terms.locked(l))).collect();
        let txid = tx.txid();
        for (i, output) in tx.outputs.iter().enumerate() {
            let at = OutPoint { txid, index: i as u32 };
            // Nur mit dem ganzen Betrag. Für weniger verrieten wir sonst einen Geheimcode.
            let Some((_, conditions)) = places.iter().find(|(amount, c)| *amount == output.amount && address_of(c) == Some(output.to)) else { continue };
            if chain.utxo(&at).is_none() {
                continue;
            }
            let way = conditions.iter().enumerate().find_map(|(i, c)| {
                let ready = c.keys == [self.key.id()] && chain.clock() + 1 >= c.after_clock;
                let secrets: Vec<Secret> = c.secrets.iter().map(|hash| self.secret(hash)).collect::<Option<_>>()?;
                ready.then_some((i, secrets))
            });
            let Some((way, secrets)) = way else { continue };
            let size = TX_OVERHEAD + INPUT_SIZE + OUTPUT_SIZE + unlock_size(conditions, way);
            let least = min_fee(size, 1, 1);
            let fee = Bid { waited: waited(&at), stake: output.amount }.out_of(output.amount, least, rival(&at)).max(least);
            let Some(amount) = output.amount.checked_sub(fee).filter(|a| *a > 0) else { continue };
            let outputs = vec![TxOutput { amount, to: self.terms.cards[self.me].payout }];
            let mut tx = Transaction { version: TX_VERSION, height: 0, inputs: vec![at], outputs, unlocks: vec![] };
            let spend = tx.spend(&self.params, &[*output]);
            tx.unlocks = vec![assemble(conditions, way, &secrets, None, vec![part(conditions, way, &self.key, &spend)?])];
            found.push(tx);
        }
        Ok(found)
    }
}

// -- Wächter -------------------------------------------------------------

/// Neuester Stand mit beiden Unterschriften, ohne Schlüssel. Damit lässt sich ein alter
/// Stand ersetzen, aber kein Geld umlenken: Wohin es geht, haben beide unterschrieben.
#[derive(Debug, Clone)]
pub struct Guard {
    terms: Terms,
    state: State,
    mine: Part,
    theirs: Part,
}

impl Guard {
    pub fn number(&self) -> u64 {
        self.state.number
    }

    /// Für `Channel::handle`, wenn der eigene Stand verloren ging.
    pub fn newest(&self) -> Message {
        Message::Newest(self.state.clone(), self.theirs.clone(), self.mine.clone(), false)
    }

    fn submit(&self, params: &Params, (at, coin): (OutPoint, TxOutput), condition: &Condition, path: &[Hash], purse: Option<&Purse>, rival: Option<Rival>) -> Result<Transaction> {
        let update = self.terms.update_to(&self.state);
        let unlock = assemble_at(condition, path, &[], Some(&update), vec![self.mine.clone(), self.theirs.clone()]);
        build(params, at, coin, unlock, vec![self.terms.held_output(&self.state)], purse, rival)
    }

    /// Ist das wirklich ein neuerer Stand für das Guthaben `coin`, das nach Stand `number` dort
    /// liegt, von beiden unterschrieben? Er kommt von Fremden, also zählt erst einmal nichts.
    pub fn fits(&self, params: &Params, coin: &TxOutput, number: u64, note: &Hash) -> bool {
        let (terms, state) = (&self.terms, &self.state);
        let usable = terms.network_id == params.network_id && funding(&terms.cards, terms.amount, terms.deal()).is_ok();
        if !usable || !terms.is_sound(state) || number >= state.number {
            return false;
        }
        if !terms.is_shown(coin, number, note) {
            return false;
        }
        let update = terms.update_to(state);
        let both = |a, b| terms.is_signed(a, &update, &self.mine) && terms.is_signed(b, &update, &self.theirs);
        both(0, 1) || both(1, 0)
    }

    /// Ersetzt den bestätigten Stand `number`, der als `coin` bei `at` liegt.
    pub fn replace(&self, params: &Params, (at, coin): (OutPoint, TxOutput), number: u64, note: Hash, purse: &Purse) -> Result<Transaction> {
        self.replace_against(params, (at, coin), number, note, purse, None)
    }

    pub fn replace_against(&self, params: &Params, (at, coin): (OutPoint, TxOutput), number: u64, note: Hash, purse: &Purse, rival: Option<Rival>) -> Result<Transaction> {
        if !self.fits(params, &coin, number, &note) {
            return Err("Dieser Stand passt nicht");
        }
        self.submit(params, (at, coin), &self.terms.newer(number), &self.terms.path(Some(&note)), Some(purse), rival)
    }

    /// Reicht `tx` wirklich einen Stand dieses Kanals ein, von beiden unterschrieben?
    pub fn is_submitted(&self, tx: &Transaction) -> bool {
        self.terms.is_submitted(tx)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![];
        self.terms.put(&mut b);
        self.state.put(&mut b);
        put_part(&mut b, &self.mine);
        put_part(&mut b, &self.theirs);
        b
    }

    pub fn read(r: &mut Reader) -> Read<Self> {
        Ok(Guard { terms: Terms::read(r)?, state: State::read(r)?, mine: read_part(r)?, theirs: read_part(r)? })
    }
}

/// Zahlung aus einem Guthaben eines Kanals. Was es mehr enthält, als die Outputs
/// verteilen, ist die Gebühr, `purse` legt nach. Eigenes Geld bezahlt immer nur Gebühren, nie ein Ziel.
pub(crate) fn build(params: &Params, at: OutPoint, coin: TxOutput, unlock: Vec<u8>, outputs: Vec<TxOutput>, purse: Option<&Purse>, rival: Option<Rival>) -> Result<Transaction> {
    let mut tx = Transaction { version: TX_VERSION, height: 0, inputs: vec![at], outputs, unlocks: vec![] };
    let used = tx.outputs.iter().try_fold(0u64, |sum, o| sum.checked_add(o.amount)).filter(|used| *used <= coin.amount).ok_or("falsche Angaben")?;
    if let Some(p) = purse {
        tx.inputs.push(p.at);
        let size = TX_OVERHEAD + 2 * INPUT_SIZE + (tx.outputs.len() + 1) * OUTPUT_SIZE + 4 + unlock.len() + unlock_size(p.conditions, 0);
        let least = min_fee(size, 2, tx.outputs.len() + 1);
        let spare = (coin.amount + p.output.amount).checked_sub(used).filter(|s| *s > least).ok_or("nicht genug Guthaben")?;
        // Die Fassung ohne eigenes Geld ist viel kleiner und zahlt je Byte oft schon mehr als
        // das Mindeste. Wer sie verdrängen will, muss sie auch je Byte überbieten.
        let size = TX_OVERHEAD + INPUT_SIZE + tx.outputs.len() * OUTPUT_SIZE + unlock.len();
        let rate = coin.amount.saturating_sub(used).div_ceil(min_fee(size, 1, tx.outputs.len()));
        // Reicht unser Geld dafür nicht, dann das Übliche. Alles zu bieten, was da ist, wäre verbrannt: Auch was die eigene Node
        // ablehnt, bekommen die Miner.
        let rival = rival.filter(|_| p.bid.against(least, rival) < spare);
        let fee = p.bid.against(least, rival);
        let fee = if p.bid.is_calm() { fee } else { fee.max((fee * rate.div_ceil(2)).min(least * MAX_CALM)) };
        let rest = spare - fee.min(spare - 1);
        tx.outputs.push(TxOutput { amount: rest, to: p.change });
        let spend = tx.spend(params, &[coin, p.output]);
        tx.unlocks = vec![unlock, assemble(p.conditions, 0, &[], None, vec![part(p.conditions, 0, p.key, &spend)?])];
    } else {
        tx.unlocks = vec![unlock];
    }
    Ok(tx)
}

// -- Bytes ---------------------------------------------------------------

type Read<T> = std::result::Result<T, DecodeError>;

fn put_part(b: &mut Vec<u8>, part: &Part) {
    b.push(part.0);
    b.extend((part.1.len() as u32).to_le_bytes());
    b.extend(&part.1);
}

fn read_part(r: &mut Reader) -> Read<Part> {
    let place = r.u8()?;
    let len = r.count(1)?;
    Ok((place, r.bytes(len)?.to_vec()))
}

/// 0 oder 1.
fn read_side(r: &mut Reader) -> Read<usize> {
    Some(usize::from(r.u8()?)).filter(|n| *n < 2).ok_or(DecodeError)
}

fn put_changes(b: &mut Vec<u8>, changes: &[Change]) {
    b.extend((changes.len() as u32).to_le_bytes());
    changes.iter().for_each(|c| c.put(b));
}

fn read_changes(r: &mut Reader) -> Read<Vec<Change>> {
    let count = Some(r.count(9)?).filter(|n| *n <= MAX_CHANGES).ok_or(DecodeError)?;
    (0..count).map(|_| Change::read(r)).collect()
}

fn put_option<T>(b: &mut Vec<u8>, value: Option<T>, put: impl FnOnce(&mut Vec<u8>, T)) {
    b.push(value.is_some().into());
    if let Some(value) = value {
        put(b, value);
    }
}

fn read_option<T>(r: &mut Reader, read: impl FnOnce(&mut Reader) -> Read<T>) -> Read<Option<T>> {
    Ok(if read_side(r)? == 1 { Some(read(r)?) } else { None })
}

impl Card {
    pub fn encode(&self) -> Vec<u8> {
        let scheme = self.key.scheme | if self.backup.is_some() { HAS_BACKUP } else { 0 };
        let mut b = [&[scheme][..], &self.key.hash.0].concat();
        self.backup.iter().for_each(|k| b.extend([&[k.scheme][..], &k.hash.0].concat()));
        b.extend(self.payout.to_bytes());
        b
    }

    pub fn read(r: &mut Reader) -> Read<Self> {
        let scheme = r.u8()?;
        let key = KeyId { scheme: scheme & !HAS_BACKUP, hash: Hash(r.array()?) };
        let backup = if scheme & HAS_BACKUP != 0 { Some(KeyId { scheme: r.u8()?, hash: Hash(r.array()?) }) } else { None };
        Ok(Card { key, backup, payout: Address::from_bytes(r.array()?) })
    }

    /// Nennt sie einen Ersatzschlüssel?
    pub fn is_backed(&self) -> bool {
        self.backup.is_some()
    }
}

/// Steht mit im Verfahren: Hinter dem Schlüssel folgt der Ersatzschlüssel. Karten ohne sehen aus wie bis 0.7.0.
const HAS_BACKUP: u8 = 1 << 7;

/// Steht mit in der Wartezeit: Am Ende folgt ein Räumungscode. Kanäle ohne sehen aus wie früher.
const IN_GROUP: u32 = 1 << 31;

impl Terms {
    fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.network_id.to_le_bytes());
        b.extend((self.delay | if self.code.is_some() { IN_GROUP } else { 0 }).to_le_bytes());
        b.extend(self.room.to_le_bytes());
        self.cards.iter().for_each(|c| b.extend(c.encode()));
        b.extend(self.amount.to_le_bytes());
        self.code.iter().for_each(|c| b.extend(c.0));
    }

    fn read(r: &mut Reader) -> Read<Self> {
        let (network_id, delay, room) = (r.u32()?, r.u32()?, u16::from_le_bytes(r.array()?));
        let (cards, amount) = ([Card::read(r)?, Card::read(r)?], r.u64()?);
        let code = if delay & IN_GROUP != 0 { Some(Hash(r.array()?)) } else { None };
        Ok(Terms { network_id, delay: delay & !IN_GROUP, cards, amount, room, code })
    }
}

impl State {
    fn put(&self, b: &mut Vec<u8>) {
        [self.number, self.balance[0], self.balance[1]].iter().for_each(|n| b.extend(n.to_le_bytes()));
        b.extend((self.locked.len() as u32).to_le_bytes());
        for l in &self.locked {
            b.push(l.from as u8);
            b.extend(l.amount.to_le_bytes());
            b.extend(l.hash.0);
            b.extend(l.expiry.to_le_bytes());
        }
    }

    fn read(r: &mut Reader) -> Read<Self> {
        let (number, balance) = (r.u64()?, [r.u64()?, r.u64()?]);
        let locked = |r: &mut Reader| Ok(Locked { from: read_side(r)?, amount: r.u64()?, hash: Hash(r.array()?), expiry: r.u64()? });
        let locked = (0..r.count(49)?).map(|_| locked(r)).collect::<Read<_>>()?;
        Ok(State { number, balance, locked })
    }
}

impl Change {
    fn put(&self, b: &mut Vec<u8>) {
        match self {
            Change::Pay(amount) => {
                b.push(0);
                b.extend(amount.to_le_bytes());
            }
            Change::Lock { amount, hash, expiry } => {
                b.push(1);
                b.extend(amount.to_le_bytes());
                b.extend(hash.0);
                b.extend(expiry.to_le_bytes());
            }
            Change::Redeem(secret) => {
                b.push(2);
                b.extend(secret);
            }
            Change::Reject(hash) => {
                b.push(3);
                b.extend(hash.0);
            }
        }
    }

    fn read(r: &mut Reader) -> Read<Self> {
        Ok(match r.u8()? {
            0 => Change::Pay(r.u64()?),
            1 => Change::Lock { amount: r.u64()?, hash: Hash(r.array()?), expiry: r.u64()? },
            2 => Change::Redeem(r.array()?),
            3 => Change::Reject(Hash(r.array()?)),
            _ => return Err(DecodeError),
        })
    }
}

impl Message {
    pub fn put(&self, b: &mut Vec<u8>) {
        match self {
            Message::Propose(changes, part) => {
                b.push(0);
                put_changes(b, changes);
                put_part(b, part);
            }
            Message::Accept(part) => {
                b.push(1);
                put_part(b, part);
            }
            Message::AskTurn => b.push(2),
            Message::Turn => b.push(3),
            Message::Hello { number, pending } => {
                b.push(4);
                b.extend(number.to_le_bytes());
                b.push((*pending).into());
            }
            Message::Newest(state, ours, theirs, pending) => {
                b.push(5);
                state.put(b);
                put_part(b, ours);
                put_part(b, theirs);
                b.push((*pending).into());
            }
            Message::Close(part) => {
                b.push(6);
                put_part(b, part);
            }
        }
    }

    pub fn read(r: &mut Reader) -> Read<Self> {
        Ok(match r.u8()? {
            0 => Message::Propose(read_changes(r)?, read_part(r)?),
            1 => Message::Accept(read_part(r)?),
            2 => Message::AskTurn,
            3 => Message::Turn,
            4 => Message::Hello { number: r.u64()?, pending: read_side(r)? == 1 },
            5 => Message::Newest(State::read(r)?, read_part(r)?, read_part(r)?, read_side(r)? == 1),
            6 => Message::Close(read_part(r)?),
            _ => return Err(DecodeError),
        })
    }
}

impl Channel {
    /// Alles außer dem Schlüssel. Gehört vor jeder Nachricht auf die Platte.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![];
        self.terms.put(&mut b);
        b.push(self.me as u8);
        b.extend(point_bytes(&self.funding));
        self.state.put(&mut b);
        put_part(&mut b, &self.signature);
        put_part(&mut b, &self.mine);
        put_changes(&mut b, &self.accepted);
        put_option(&mut b, self.proposed.as_ref(), |b, (state, changes, part)| {
            state.put(b);
            put_changes(b, changes);
            put_part(b, part);
        });
        b.push(self.turn as u8);
        b.push(self.closing.into());
        put_option(&mut b, self.signature_final.as_ref(), put_part);
        b.extend((self.known.len() as u32).to_le_bytes());
        self.known.values().for_each(|s| b.extend(s));
        // Seit 0.7.1, und nur, wenn es sie gibt.
        self.rescued.iter().for_each(|part| put_part(&mut b, part));
        b
    }

    /// `opening` aus demselben Geheimnis wie beim Eröffnen.
    pub fn read(params: &Params, opening: Opening, r: &mut Reader) -> Read<Self> {
        let (terms, me) = (Terms::read(r)?, read_side(r)?);
        if terms.network_id != params.network_id || !opening.owns(&terms.cards[me]) {
            return Err(DecodeError);
        }
        Ok(Channel {
            params: params.clone(),
            terms,
            me,
            key: opening.key,
            spares: opening.spares,
            funding: read_point(r)?,
            state: State::read(r)?,
            signature: read_part(r)?,
            mine: read_part(r)?,
            accepted: read_changes(r)?,
            proposed: read_option(r, |r| Ok((State::read(r)?, read_changes(r)?, read_part(r)?)))?,
            turn: read_side(r)?,
            closing: read_side(r)? == 1,
            signature_final: read_option(r, read_part)?,
            known: (0..r.count(32)?).map(|_| r.array().map(|s| (sha256(&s), s))).collect::<Read<_>>()?,
            rescued: if r.is_empty() { None } else { Some(read_part(r)?) },
        })
    }
}

/// Nur in Tests: Gibt die Einzahlung des winzigen Kanals `a`/`b`, dessen beide Seiten derselben Person gehören, als
/// ersten Stand von `victim` aus. Das bisschen Geld darin liegt danach auf der Adresse, auf der dort der volle Betrag läge.
#[cfg(test)]
pub(crate) fn bait(a: &Channel, b: &Channel, victim: &Channel) -> Transaction {
    let to = TxOutput { amount: a.terms.held(), to: victim.terms.held_output(&victim.state).to };
    let update = a.terms.update(1, &[to], Hash([0; 32]));
    let newer = a.terms.newer(0);
    let parts = [a, b].map(|x| crate::conditions::update_part(&newer, &x.key, &update).unwrap()).to_vec();
    let unlock = assemble_at(&newer, &a.terms.path(None), &[], Some(&update), parts);
    build(&a.params, a.funding, a.terms.deposit_output().unwrap(), unlock, vec![to], None, None).unwrap()
}
