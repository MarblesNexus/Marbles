//! Konsens: Welche Blöcke gelten, und welche Kette ist die gültige?

use crate::codec::{DecodeError, Reader};
use crate::coins::{COIN_SIZE, Coins, CoinsProof, point_bytes, read_point};
pub use crate::coins::Utxo;
use crate::conditions::{self, Scene};
use crate::crypto::{Address, Hash};
use crate::difficulty;
use crate::history::{History, HistoryProof};
use crate::params::*;
use crate::pow::{Pow, count_good};
use crate::state::{Changes, Saved, State};
use crate::store::{Place, Store, Stored, Vouched};
use crate::types::*;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Block ist schon bekannt.
    Duplicate,
    /// Vorgänger ist unbekannt.
    Orphan,
    Invalid(&'static str),
    /// Eine einzelne Zahlung, die wir gerade nicht nehmen. Andere Nodes dürfen das ehrlich
    /// anders sehen. Über Blöcke sagt das nie etwas.
    Refused(&'static str),
    /// Eine andere wartende Zahlung gibt dieselben Coins aus.
    Conflict,
    /// Es warten schon zu viele Zahlungen, die mehr bezahlen.
    Full,
    /// Nutzt etwas, das erst eine neuere Version kennt. In Blöcken erlaubt.
    Unknown,
    /// Zeitstempel zu weit voraus. Kann später gültig werden.
    TooEarly,
    /// Fehler der eigenen Node, sagt nichts über den Block aus.
    Internal(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Duplicate => f.write_str("Block bereits bekannt"),
            Error::Orphan => f.write_str("Vorgängerblock unbekannt"),
            Error::Invalid(why) | Error::Refused(why) => write!(f, "ungültig: {why}"),
            Error::Conflict => f.write_str("Guthaben steckt schon in einer wartenden Zahlung mit genug Gebühr"),
            Error::Full => f.write_str("Gerade warten sehr viele Zahlungen, bitte mehr Gebühr bieten"),
            Error::Unknown => f.write_str("braucht eine neuere Version"),
            Error::TooEarly => f.write_str("Zeitstempel in der Zukunft"),
            Error::Internal(why) => write!(f, "interner Fehler: {why}"),
        }
    }
}
impl std::error::Error for Error {}

fn ensure(ok: bool, why: &'static str) -> Result<(), Error> {
    if ok { Ok(()) } else { Err(Error::Invalid(why)) }
}

fn internal(e: std::io::Error) -> Error {
    Error::Internal(e.to_string())
}

/// Im Speicher bleibt nur der Kopf (rund 300 Bytes), der Inhalt liegt in `Store`.
struct Entry {
    header: Header,
    /// Ort des Inhalts, sobald er da ist.
    body: Option<Place>,
    /// Zeitstempel von Block 1 dieses Zweigs, Bezugspunkt der Schwierigkeit.
    start: u64,
    /// Summe aller Schwierigkeiten bis hierher.
    work: u128,
    /// Größe des ganzen Blocks. 0: unbekannt.
    size: u32,
    invalid: bool,
    /// Von uns ganz geprüft, seine Signaturen dürfen fehlen. Steht nicht in `state.db`, sondern ergibt sich beim
    /// Start, siehe `trust`.
    checked: bool,
}

/// Was nötig ist, um einen Block wieder zurückzunehmen.
#[derive(Default, Clone)]
struct Undo {
    spent: Vec<(OutPoint, Utxo)>,
    created: Vec<OutPoint>,
}

impl Entry {
    fn encode(&self) -> Vec<u8> {
        let mut b = self.header.encode();
        b.extend(self.body.expect("nur Blöcke mit Inhalt werden gesichert").to_le_bytes());
        b.extend(self.start.to_le_bytes());
        b.extend(self.work.to_le_bytes());
        b.extend(self.size.to_le_bytes());
        b.push(u8::from(self.invalid));
        b
    }

    fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let entry = Entry {
            header: Header::read(&mut r)?,
            body: Some(r.u64()?),
            start: r.u64()?,
            work: u128::from_le_bytes(r.array()?),
            size: r.u32()?,
            invalid: r.u8()? == 1,
            checked: false,
        };
        r.finish()?;
        Ok(entry)
    }
}

impl Undo {
    fn encode(&self) -> Vec<u8> {
        let mut b = (self.spent.len() as u32).to_le_bytes().to_vec();
        for (at, utxo) in &self.spent {
            b.extend(point_bytes(at));
            b.extend(utxo.encode());
        }
        b.extend((self.created.len() as u32).to_le_bytes());
        self.created.iter().for_each(|at| b.extend(point_bytes(at)));
        b
    }

    fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let mut undo = Undo::default();
        for _ in 0..r.count(INPUT_SIZE)? {
            undo.spent.push((read_point(&mut r)?, Utxo::read(&mut r)?));
        }
        for _ in 0..r.count(INPUT_SIZE)? {
            undo.created.push(read_point(&mut r)?);
        }
        r.finish()?;
        Ok(undo)
    }
}

/// So viele Köpfe ohne Inhalt merken wir uns, bevor wir wertlose vergessen.
const MAX_LOOSE_HEADERS: usize = 20_000;
/// Spätestens nach so vielen Änderungen wird gesichert, das begrenzt den Speicher.
const MAX_CHANGES: usize = 150_000;
/// Und spätestens nach dieser Zeit. Bis dahin genügt die Blockdatei.
const SAVE_EVERY: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accepted {
    /// Verlängert die beste Kette oder löst sie ab.
    NewTip,
    /// Gültiger Header auf einem schwächeren Zweig.
    SideBranch,
    /// Stärkerer Zweig, der aber viele Blöcke ersetzen würde und deshalb wartet.
    Waiting,
}

/// Ein stärkerer Zweig in Wartezeit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rival {
    pub tip: Hash,
    /// So viele eigene Blöcke würde er ersetzen.
    pub depth: u64,
    /// Ab dieser Unix-Zeit wird er übernommen, wenn er dann noch vorne liegt.
    pub ready: u64,
}

/// Was die Bremse gegen Umschreibungen über einen Neustart hinweg wissen muss.
#[derive(Default)]
struct Waits {
    /// Erster Block hinter der Gabelung und ab wann der Zweig gelten darf.
    waiting: HashMap<Hash, u64>,
    /// Zweige, die nach ihrer Wartezeit gewonnen haben, die jüngsten zuletzt. Entsteht der
    /// Stand aus der Blockdatei neu, müssen sie nicht noch einmal warten.
    approved: Vec<Hash>,
    /// Letzte auffällige Umschreibung: ersetzte Blöcke und Unix-Zeit.
    unrest: Option<(u64, u64)>,
    /// Die jüngsten Blöcke, die wir haben entstehen sehen, siehe `watch`.
    watched: Vec<Hash>,
}

impl Waits {
    const MAX_APPROVED: usize = 1000;
    /// Eine tiefe Umschreibung ersetzt immer auch die jüngsten Blöcke, mehr braucht es nicht.
    const MAX_WATCHED: usize = 100;

    fn encode(&self) -> Vec<u8> {
        let mut b = (self.waiting.len() as u32).to_le_bytes().to_vec();
        for (first, ready) in &self.waiting {
            b.extend(first.0);
            b.extend(ready.to_le_bytes());
        }
        b.extend((self.approved.len() as u32).to_le_bytes());
        self.approved.iter().for_each(|id| b.extend(id.0));
        let (depth, time) = self.unrest.unwrap_or_default();
        b.extend(depth.to_le_bytes());
        b.extend(time.to_le_bytes());
        b.extend((self.watched.len() as u32).to_le_bytes());
        self.watched.iter().for_each(|id| b.extend(id.0));
        b
    }

    fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let mut waits = Waits::default();
        for _ in 0..r.count(40)? {
            waits.waiting.insert(Hash(r.array()?), r.u64()?);
        }
        for _ in 0..r.count(32)? {
            waits.approved.push(Hash(r.array()?));
        }
        waits.unrest = Some((r.u64()?, r.u64()?)).filter(|(depth, _)| *depth > 0);
        for _ in 0..r.count(32)? {
            waits.watched.push(Hash(r.array()?));
        }
        r.finish()?;
        Ok(waits)
    }
}

/// Noch ohne Uhr: Die Wartezeit beginnt mit dem nächsten `settle`.
const NOT_STARTED: u64 = u64::MAX;

fn reorg_wait(params: &Params, depth: u64) -> u64 {
    (depth * params.target_secs * REORG_WAIT_FACTOR).min(MAX_REORG_WAIT)
}

/// Als `now` beim Einlesen gespeicherter Blöcke: keine Uhr, keine Wartezeit.
pub const REPLAY: u64 = u64::MAX;

pub struct Chain {
    pub params: Params,
    pow: Box<dyn Pow>,
    store: Store,
    entries: HashMap<Hash, Entry>,
    /// Beste Kette, Index = Höhe.
    main: Vec<Hash>,
    coins: Coins,
    /// Fingerabdruck von `coins`.
    coins_root: Hash,
    /// Fingerabdruck von `main`.
    history: History,
    /// Nach Höhe, soweit noch nicht gesichert.
    undo: HashMap<u64, Undo>,
    /// Nach erstem Block hinter der Gabelung.
    rivals: HashMap<Hash, Rival>,
    waits: Waits,
    /// Unix-Zeit, zu der zuletzt ein Block als miterlebt zählte.
    watched_at: u64,
    /// Seit dem letzten Sichern haben sich Wartezeiten geändert.
    waits_changed: bool,
    /// Daten einer älteren Version, die Wartezeiten nicht aufgehoben hat: Beim Einlesen
    /// gilt einmalig der stärkste Zweig.
    waits_unknown: bool,
    /// Der Stand entsteht gerade ganz neu aus der Blockdatei.
    rebuilding: bool,
    /// Gerade gestartet, die Wartezeiten stammen noch vom letzten Lauf.
    restarted: bool,
    /// `None`: alles nur im Speicher.
    state: Option<State>,
    /// So viele Blöcke am Anfang von `main` sind unverändert gesichert.
    saved: usize,
    /// Geänderte Einträge seit dem letzten Sichern.
    touched: HashSet<Hash>,
    /// Beginn des letzten übernommenen Satzes der Blockdatei.
    scanned: Place,
    /// Die gesicherten Guthaben sind hinfällig.
    clear_coins: bool,
    last_save: Instant,
    /// Neue Köpfe seit dem letzten Aufräumen.
    added_headers: usize,
}

/// Regeln, die ohne Kenntnis der Kette prüfbar sind (nicht für Coinbase).
fn check_tx_structure(tx: &Transaction) -> Result<u64, Error> {
    ensure(tx.version == TX_VERSION, "Transaktionsversion")?;
    ensure(!tx.is_coinbase(), "Transaktion ohne Input")?;
    ensure(tx.height == 0, "Höhenfeld nur in Coinbase erlaubt")?;
    ensure(!tx.outputs.is_empty(), "Transaktion ohne Output")?;
    let mut seen = HashSet::new();
    ensure(tx.inputs.iter().all(|i| seen.insert(i)), "doppelter Input")?;
    sum_outputs(tx)
}

fn sum_outputs(tx: &Transaction) -> Result<u64, Error> {
    let mut total = 0u64;
    for o in &tx.outputs {
        ensure(o.amount > 0 && o.amount <= MAX_MONEY, "Betrag außerhalb der Grenzen")?;
        total += o.amount; // beide Summanden <= MAX_MONEY, kein Überlauf möglich
        ensure(total <= MAX_MONEY, "Summe außerhalb der Grenzen")?;
    }
    Ok(total)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checked {
    pub fee: u64,
    /// `false`: Diese Version versteht nicht alles an der Transaktion.
    pub known: bool,
}

const MISSING: &str = "Input fehlt oder ist ausgegeben";
const IMMATURE: &str = "Mining-Belohnung noch nicht reif";

/// Liegt es nur am jetzigen Stand der Kette, dass eine Zahlung nicht gilt? Auf einer anderen
/// Spitze kann sie gelten, auch bei ehrlichen Nodes.
pub(crate) fn depends_on_tip(why: &str) -> bool {
    [MISSING, IMMATURE, conditions::LOCKED, conditions::WAITING].contains(&why)
}

/// In welchem Block eine Zahlung stehen soll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct When {
    pub height: u64,
    /// Was die ruhige Uhr dort höchstens zeigt.
    pub clock: u64,
}

impl When {
    /// Im nächsten Block nach einem mit dieser Höhe und Uhr.
    pub fn after(height: u64, clock: u64) -> Self {
        When { height: height + 1, clock: clock + 1 }
    }
}

/// Prüft eine normale Transaktion vollständig.
pub fn check_tx(
    params: &Params,
    tx: &Transaction,
    when: When,
    lookup: impl Fn(&OutPoint) -> Option<Utxo>,
) -> Result<Checked, Error> {
    check_tx_with(params, tx, when, true, lookup)
}

/// `unlocks`: Freigaben prüfen? Nur für eigene, früher geprüfte Blöcke darf das entfallen.
fn check_tx_with(
    params: &Params,
    tx: &Transaction,
    when: When,
    unlocks: bool,
    lookup: impl Fn(&OutPoint) -> Option<Utxo>,
) -> Result<Checked, Error> {
    let total_out = check_tx_structure(tx)?;
    let mut total_in = 0u64;
    let mut spent = Vec::with_capacity(tx.inputs.len());
    // Beteiligte Adressen in Reihenfolge, mit der Uhr ihres jüngsten Guthabens.
    let mut owners: Vec<(Address, u64)> = vec![];
    let mut position = HashMap::new();
    for at in &tx.inputs {
        let utxo = lookup(at).ok_or(Error::Invalid(MISSING))?;
        ensure(
            !utxo.coinbase || when.height >= utxo.height + params.coinbase_maturity,
            IMMATURE,
        )?;
        let i = *position.entry(utxo.output.to).or_insert_with(|| {
            owners.push((utxo.output.to, 0));
            owners.len() - 1
        });
        owners[i].1 = owners[i].1.max(utxo.clock);
        total_in += utxo.output.amount;
        ensure(total_in <= MAX_MONEY, "Summe außerhalb der Grenzen")?;
        spent.push(utxo.output);
    }
    let fee = total_in.checked_sub(total_out).ok_or(Error::Invalid("gibt mehr aus als vorhanden"))?;
    if !unlocks {
        return Ok(Checked { fee, known: true });
    }
    ensure(tx.unlocks.len() == owners.len(), "Freigabe fehlt oder ist überzählig")?;
    // Freigaben zuletzt: Das ist der teuerste Schritt.
    let spend = tx.spend(params, &spent);
    let mut known = tx.outputs.iter().all(|o| o.to.version == conditions::ADDRESS_VERSION);
    let single = spent.iter().filter(|o| o.to == spent[0].to).count() == 1;
    for (i, ((address, newest), unlock)) in owners.iter().zip(&tx.unlocks).enumerate() {
        let scene = Scene { outputs: &tx.outputs, clock: when.clock, newest: *newest, leads: i == 0 && single };
        known &= conditions::check(address, unlock, &spend, &scene).map_err(Error::Invalid)?;
    }
    Ok(Checked { fee, known })
}

/// So viele Blöcke zählen für das jetzige Tempo. Wenige, damit man bald sieht, wenn Miner
/// gehen oder kommen.
pub(crate) const PACE_BLOCKS: u64 = 8;

/// Auch die Zeit seit dem letzten Block zählt. Dauert sie schon länger als alle davor
/// zusammen, wäre jede Angabe geraten.
pub(crate) fn pace(first: u64, last: u64, now: u64, target: u64) -> Option<u64> {
    let (taken, waiting) = (last.saturating_sub(first), now.saturating_sub(last));
    (waiting <= taken.max(10 * target)).then(|| ((taken + waiting) / PACE_BLOCKS).max(1))
}

impl Chain {
    /// Leere Kette nur im Speicher.
    pub fn new(params: Params, pow: Box<dyn Pow>) -> Self {
        Self::open(params, pow, Store::in_memory(), None).expect("Speicher hat keine Lesefehler")
    }

    /// Lädt den gesicherten Stand und holt nach, was in der Blockdatei neuer ist. Der
    /// Arbeitsnachweis wurde vor dem Speichern geprüft und wird übersprungen, alles
    /// andere nicht.
    pub fn open(params: Params, pow: Box<dyn Pow>, store: Store, state: Option<State>) -> Result<Self, Error> {
        let mut chain = Self::genesis(params, pow, store);
        if let Some(state) = state {
            match state.waits().and_then(|data| Waits::decode(&data).ok()) {
                Some(waits) => chain.waits = waits,
                None => (chain.waits_unknown, chain.waits_changed) = (true, true),
            }
            let usable = match state.load(&chain.format()).map_err(internal)? {
                Some(saved) => chain.restore(saved, &state).is_some(),
                None => false,
            };
            if usable {
                chain.state = Some(state);
            } else {
                chain.forget();
                chain.rebuilding = true;
                chain.state = Some(state.reset().map_err(internal)?);
            }
        }
        let trusted = chain.trust()?;
        let mut at = chain.scanned;
        while let Some((stored, next)) = chain.store.scan(at).map_err(internal)? {
            if !stored.complete && stored.block.merkle_with(&stored.witness) != stored.block.header.merkle {
                return Err(Error::Internal(format!("gespeicherter Block bei Byte {at} ist verändert")));
            }
            // Ohne Signaturen zählt nur, was nachweislich geprüft ist. Vom Rest bleibt der Kopf, den Inhalt laden wir neu.
            let usable = stored.complete || trusted.contains(&stored.block.header.id());
            let taken = if usable {
                chain.take(stored.block, REPLAY, Some((at, stored.complete))).map(drop)
            } else {
                chain.accept_headers(&[stored.block.header], REPLAY)
            };
            match taken {
                // Ungültig kann ein Zweig sein, der nie übernommen wurde und dessen Inhalt deshalb nie ganz geprüft
                // wurde. Was darauf aufbaut, hängt dann in der Luft.
                Ok(()) | Err(Error::Duplicate | Error::Invalid(_) | Error::Orphan) => {}
                Err(e) => return Err(Error::Internal(format!("gespeicherter Block bei Byte {at}: {e}"))),
            }
            at = next;
        }
        chain.take_strongest()?;
        (chain.waits_unknown, chain.rebuilding) = (false, false);
        chain.restarted = !chain.rivals.is_empty();
        chain.save()?;
        Ok(chain)
    }

    /// Beim Start: Welche Blöcke hat diese Node schon ganz geprüft? Nur bei ihnen dürfen Signaturen fehlen. Das sind die
    /// gesicherte Kette und was sie sich vor dem Löschen gemerkt hat. Andere Blöcke ohne Signaturen hat sie vielleicht nur
    /// nebenbei geladen, davon vergessen wir den Inhalt. Liefert die Kennungen auch für Blöcke, die erst noch eingelesen werden.
    fn trust(&mut self) -> Result<HashSet<Hash>, Error> {
        let gone = self.complete_from()?;
        if gone == 0 {
            return Ok(HashSet::new());
        }
        // Gelöscht von einer Version, die sich das noch nicht merkte.
        if self.store.vouched().is_none() && self.height() > 0 {
            self.vouch(gone.min(self.height() + 1))?;
        }
        let trusted = self.store.vouched().map(|v| self.lineage(v.last)).transpose()?.unwrap_or_default();
        for id in trusted.iter().chain(&self.main) {
            if let Some(entry) = self.entries.get_mut(id) {
                entry.checked = true;
            }
        }
        // Der Rest nach Höhe: Fehlt ein Inhalt, nützen auch die dahinter nichts.
        let mut rest: Vec<_> = self.entries.iter().filter(|(_, e)| !e.checked).map(|(id, e)| (e.header.height, *id)).collect();
        rest.sort_unstable();
        for (_, id) in rest {
            let entry = &self.entries[&id];
            let Some(place) = entry.body else { continue };
            if !self.has_body(&entry.header.prev) || !self.store.get(place).map_err(internal)?.complete {
                self.entries.get_mut(&id).expect("eben gelesen").body = None;
            }
        }
        Ok(trusted)
    }

    /// Dieser Block und alle davor. Leer, wenn wir ihn nicht haben.
    fn lineage(&mut self, last: Hash) -> Result<HashSet<Hash>, Error> {
        let mut parents: HashMap<Hash, Hash> = HashMap::new();
        let mut at = self.scanned;
        while !self.entries.contains_key(&last)
            && let Some((stored, next)) = self.store.scan(at).map_err(internal)?
        {
            parents.insert(stored.block.header.id(), stored.block.header.prev);
            at = next;
        }
        let (mut all, mut id) = (HashSet::new(), last);
        while let Some(prev) = self.entries.get(&id).map(|e| e.header.prev).or_else(|| parents.get(&id).copied()) {
            all.insert(id);
            id = prev;
        }
        Ok(all)
    }

    /// Merkt sich, dass die beste Kette unterhalb dieser Höhe geprüft ist.
    fn vouch(&mut self, below: u64) -> Result<(), Error> {
        let last = self.main[below as usize - 1];
        self.store.vouch(Vouched { below, last }).map_err(internal)?;
        let new: Vec<_> = self.ancestors(last).map(|(id, _)| id).take_while(|id| !self.entries[id].checked).collect();
        new.iter().for_each(|id| self.entries.get_mut(id).expect("eben gefunden").checked = true);
        Ok(())
    }

    /// Für Tests: ein Absturz, nichts wird mehr gesichert. Die Dateien liegen danach bei `to`.
    #[doc(hidden)]
    pub fn crash(mut self, from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
        let copy = || {
            crate::store::copy(from, to)?;
            std::fs::copy(from.with_extension("db"), to.with_extension("db")).map(drop)
        };
        // Offen ist die Datenbank so unordentlich wie bei einem echten Absturz. Windows lässt
        // gesperrte Dateien aber nicht lesen.
        let early = (!cfg!(windows)).then(copy);
        self.state = None;
        drop(self);
        early.unwrap_or_else(copy)
    }

    /// Zurück auf Genesis, die Blockdatei bleibt.
    fn forget(&mut self) {
        self.entries.retain(|_, e| e.header.height == 0);
        self.main.truncate(1);
        self.history.truncate(1);
        self.coins = Coins::default();
        self.coins_root = Hash::default();
        (self.saved, self.scanned) = (0, 0);
    }

    /// Beim Start: Der stärkste vollständige Zweig gewinnt, sofern er nicht warten muss.
    fn take_strongest(&mut self) -> Result<(), Error> {
        let mut waiting = HashSet::new();
        loop {
            let ready = self.entries.iter().filter(|(_, e)| e.body.is_some() && !e.invalid && e.work > self.work());
            let ready = ready.filter(|(id, _)| !waiting.contains(*id));
            let Some(best) = ready.max_by_key(|(_, e)| e.work).map(|(id, _)| *id) else {
                self.prune_rivals();
                return Ok(());
            };
            if self.must_wait(best, REPLAY) {
                let branch = self.ancestors(best).take_while(|(id, h)| self.id_at(h.height) != Some(*id));
                waiting.extend(branch.map(|(id, _)| id));
                continue;
            }
            waiting.clear();
            match self.activate(best) {
                Ok(()) | Err(Error::Invalid(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Passt der gespeicherte Stand zu dieser Version und diesem Netz?
    fn format(&self) -> Vec<u8> {
        let mut b = vec![2];
        b.extend(self.main[0].0);
        b
    }

    /// `None`, wenn der Stand unvollständig ist oder nicht zur Blockdatei passt.
    fn restore(&mut self, saved: Saved, state: &State) -> Option<()> {
        for data in &saved.entries {
            let entry = Entry::decode(data).ok()?;
            self.entries.insert(entry.header.id(), entry);
        }
        self.scanned = u64::from_le_bytes(saved.chain.try_into().ok()?);
        for id in saved.main.iter().skip(1) {
            let id = Hash(id.as_slice().try_into().ok()?);
            let entry = self.entries.get(&id)?;
            if entry.header.height != self.main.len() as u64 || entry.header.prev != self.tip() {
                return None;
            }
            self.history.push(&id, entry.work);
            self.main.push(id);
        }
        if self.entries.len() > 1 {
            let (last, _) = self.store.scan(self.scanned).ok()??;
            self.entries.get(&last.block.header.id())?;
        }
        self.coins = Coins::load(state.coin_reader().ok()?, &saved.coins).ok()?;
        self.coins_root = self.coins.root();
        self.saved = self.main.len();
        Some(())
    }

    /// Sichert den Stand. Geht das nicht, bleibt der vorige vollständig erhalten.
    pub fn save(&mut self) -> Result<(), Error> {
        self.last_save = Instant::now();
        let format = self.format();
        let Some(state) = &self.state else { return Ok(()) };
        if self.touched.is_empty() && self.saved == self.main.len() && !self.waits_changed {
            return Ok(());
        }
        self.coins.root();
        if let Some(why) = self.coins.failure() {
            return Err(Error::Internal(why));
        }
        self.waits.waiting = self.rivals.iter().map(|(first, r)| (*first, r.ready)).collect();
        let waits = self.waits.encode();
        let keep = (self.main.len()).saturating_sub(KEEP_UNDO) as u64;
        let undo = self.undo.iter().filter(|(h, _)| **h >= keep).map(|(h, u)| (*h, u.encode())).collect();
        state
            .save(Changes {
                format: &format,
                waits: &waits,
                chain: self.scanned.to_le_bytes().to_vec(),
                summary: self.coins.summary(),
                coins: &mut self.coins.changed_coins(),
                nodes: &mut self.coins.changed_nodes(),
                entries: self.touched.iter().map(|id| (id.0, self.entries[id].encode())).collect(),
                main_from: self.saved as u64,
                main: self.main[self.saved..].iter().map(|id| id.0).collect(),
                undo,
                undo_from: keep,
                clear_coins: self.clear_coins,
            })
            .map_err(internal)?;
        self.coins.saved(state.coin_reader().map_err(internal)?);
        self.saved = self.main.len();
        self.clear_coins = false;
        self.waits_changed = false;
        self.touched.clear();
        self.undo.clear();
        Ok(())
    }

    fn genesis(params: Params, pow: Box<dyn Pow>, store: Store) -> Self {
        let header = Block::genesis(&params).header;
        let id = header.id();
        // Genesis steht im Code, `body` wird nie gelesen.
        let entry = Entry { header, body: Some(0), start: 0, work: 1, size: 1, invalid: false, checked: true };
        let mut history = History::default();
        history.push(&id, entry.work);
        Chain {
            params,
            pow,
            store,
            entries: HashMap::from([(id, entry)]),
            main: vec![id],
            coins: Coins::default(),
            coins_root: Hash::default(),
            history,
            undo: HashMap::new(),
            rivals: HashMap::new(),
            waits: Waits::default(),
            waits_changed: false,
            watched_at: 0,
            waits_unknown: false,
            rebuilding: false,
            restarted: false,
            state: None,
            saved: 0,
            touched: HashSet::new(),
            scanned: 0,
            clear_coins: false,
            last_save: Instant::now(),
            added_headers: 0,
        }
    }

    pub fn height(&self) -> u64 {
        self.main.len() as u64 - 1
    }

    pub fn tip(&self) -> Hash {
        *self.main.last().expect("Genesis bleibt immer")
    }

    /// Gesamte Arbeit der besten Kette.
    pub fn work(&self) -> u128 {
        self.entries[&self.tip()].work
    }

    /// Ausgewählte IDs der besten Kette, neueste zuerst, nach hinten immer gröber.
    /// Damit findet ein Peer schnell den letzten gemeinsamen Block.
    pub fn locator(&self) -> Vec<Hash> {
        let (mut ids, mut height, mut step) = (vec![], self.main.len() - 1, 1);
        while height > 0 {
            ids.push(self.main[height]);
            if ids.len() >= 10 {
                step *= 2;
            }
            height = height.saturating_sub(step);
        }
        ids.push(self.main[0]);
        ids
    }

    /// Bis zu `max` Köpfe der besten Kette nach dem ersten bekannten Block aus `locator`.
    pub fn headers_after(&self, locator: &[Hash], max: usize) -> Vec<Header> {
        let common = locator.iter().find_map(|id| {
            let height = self.header(id)?.height;
            (self.id_at(height) == Some(*id)).then_some(height as usize)
        });
        self.main.iter().skip(common.unwrap_or(0) + 1).take(max).map(|id| self.entries[id].header.clone()).collect()
    }

    // -- Beweise für leichte Wallets --------------------------------------

    /// Bis zu `max` Köpfe der besten Kette ab Höhe `from`, höchstens ab der Spitze.
    pub fn headers_from(&self, from: u64, max: usize) -> Vec<Header> {
        let from = from.min(self.height()) as usize;
        self.main.iter().skip(from).take(max).map(|id| self.entries[id].header.clone()).collect()
    }

    /// Beweis gegen den Kopf `tip` der besten Kette: Dieser Block liegt auf Höhe `index`.
    pub fn prove_block(&self, tip: &Hash, index: u64) -> Option<HistoryProof> {
        let count = self.header(tip)?.height;
        let id = self.id_at(index).filter(|_| self.id_at(count) == Some(*tip))?;
        self.history.prove(index, count, id, self.entries[&id].work)
    }

    /// Dasselbe für den Block, mit dem die Gesamtarbeit `work` überschreitet.
    pub fn prove_block_at_work(&self, tip: &Hash, work: u128) -> Option<HistoryProof> {
        self.prove_block(tip, self.main.partition_point(|id| self.entries[id].work <= work) as u64)
    }

    /// Beweise über alle Guthaben der Adressen gegen den Kopf der Spitze. Der nennt den
    /// Stand vor dem Block, also nehmen wir ihn dafür kurz zurück. Das kostet so viel wie
    /// ein neuer Block, darum viele Fragen auf einmal beantworten. Je Frage enden die
    /// Beweise dort, wo die Antwort zu groß würde.
    pub fn prove_coins(&mut self, questions: &[Vec<Address>]) -> Result<Vec<Vec<CoinsProof>>, Error> {
        const MAX_ANSWER: usize = MAX_BLOCK_SIZE * 9 / 10;
        let undo = match self.height() {
            0 => Undo::default(),
            top => self.undo_of(top)?.ok_or(Error::Internal("Rücknahme-Daten fehlen".into()))?,
        };
        undo.spent.iter().for_each(|(p, utxo)| self.coins.insert(*p, *utxo));
        let created: Vec<_> = undo.created.iter().filter_map(|p| Some((*p, self.coins.remove(p)?))).collect();

        let mut answers = vec![];
        for addresses in questions {
            let (mut proofs, mut left) = (vec![], MAX_ANSWER);
            for address in addresses {
                let Some(proof) = self.coins.prove(*address, left / COIN_SIZE) else { break };
                let size = 8 + proof.coins.len() * COIN_SIZE + proof.path.len() * 34;
                let Some(rest) = left.checked_sub(size) else { break };
                left = rest;
                proofs.push(proof);
            }
            answers.push(proofs);
        }

        // Umgekehrte Reihenfolge wie oben, siehe `revert`.
        created.into_iter().for_each(|(p, utxo)| self.coins.insert(p, utxo));
        for (p, _) in &undo.spent {
            self.coins.remove(p);
        }
        let same = self.coins.root() == self.coins_root;
        match self.coins.failure() {
            Some(why) => Err(Error::Internal(why)),
            None if !same => Err(Error::Internal("Guthaben nach einem Beweis verändert".into())),
            None => Ok(answers),
        }
    }

    /// Gesamte Arbeit bis zu diesem Block.
    pub fn work_of(&self, id: &Hash) -> Option<u128> {
        self.entries.get(id).map(|e| e.work)
    }

    pub fn header(&self, id: &Hash) -> Option<&Header> {
        self.entries.get(id).map(|e| &e.header)
    }

    pub fn has_body(&self, id: &Hash) -> bool {
        self.entries.get(id).is_some_and(|e| e.body.is_some())
    }

    /// Liest einen vollständigen Block von der Platte. `Ok(None)`, wenn er oder seine
    /// Signaturen fehlen.
    pub fn block(&self, id: &Hash) -> Result<Option<Block>, Error> {
        Ok(self.stored(id)?.filter(|(_, complete)| *complete).map(|(block, _)| block))
    }

    /// Block ohne Signaturen, für alle, die nur Beträge und Adressen interessieren.
    pub fn content(&self, id: &Hash) -> Result<Option<Block>, Error> {
        self.read_stored(id, Store::content).map(|found| found.map(|(block, _)| block))
    }

    /// Block und ob seine Signaturen noch da sind.
    fn stored(&self, id: &Hash) -> Result<Option<(Block, bool)>, Error> {
        self.read_stored(id, Store::get)
    }

    fn read_stored(
        &self,
        id: &Hash,
        read: impl Fn(&Store, Place) -> std::io::Result<Stored>,
    ) -> Result<Option<(Block, bool)>, Error> {
        match self.entries.get(id) {
            Some(e) if e.header.height == 0 => Ok(Some((Block::genesis(&self.params), true))),
            Some(Entry { body: Some(at), .. }) => {
                read(&self.store, *at).map(|s| Some((s.block, s.complete))).map_err(internal)
            }
            _ => Ok(None),
        }
    }

    /// Löscht die Signaturen aller Blöcke, die mindestens `keep` unter der Spitze liegen.
    /// Die Signaturen eines stärkeren Zweigs, den wir noch nicht prüfen konnten, bleiben.
    pub fn forget_signatures(&mut self, keep: u64) -> Result<(), Error> {
        let mut below = self.height().saturating_sub(keep);
        if self.store.forgettable(below).map_err(internal)? == 0 {
            return Ok(());
        }
        let ours = self.work();
        let forks = self.forks();
        let stronger = forks.iter().filter(|(id, _)| self.entries[id].work > ours && !self.entries[id].invalid);
        below = stronger.map(|(_, fork)| *fork).min().unwrap_or(below).min(below);
        let end = self.store.forgettable(below).map_err(internal)?;
        if end == 0 {
            return Ok(());
        }
        // Früher Gelöschtes bleibt gültig, soweit es zu unserer Kette gehört.
        let before = self.store.vouched().filter(|v| self.entries.contains_key(&v.last));
        let shared = before.map_or(0, |v| self.branch(v.last).1 + 1);
        self.vouch(end.max(shared))?;
        self.forget_unchecked(&forks, end);
        self.store.forget_unlocks_below(end).map_err(internal)
    }

    /// Alle Blöcke außerhalb der besten Kette und die Höhe, bei der ihr Zweig abgeht.
    fn forks(&self) -> HashMap<Hash, u64> {
        let mut forks = HashMap::new();
        for id in self.entries.keys() {
            let mut path = vec![];
            for (id, header) in self.ancestors(*id) {
                let fork = if self.id_at(header.height) == Some(id) { Some(header.height) } else { forks.get(&id).copied() };
                if let Some(fork) = fork {
                    forks.extend(path.drain(..).map(|id| (id, fork)));
                    break;
                }
                path.push(id);
            }
        }
        forks
    }

    /// Vergisst Inhalte von Nebenzweigen, deren Signaturen unterhalb von `end` fehlen. Sie
    /// wurden vielleicht nie geprüft, und `connect` hielte fehlende Signaturen für geprüft.
    /// Wird so ein Zweig doch noch wichtig, laden wir ihn vollständig neu.
    fn forget_unchecked(&mut self, forks: &HashMap<Hash, u64>, end: u64) {
        for (id, _) in forks.iter().filter(|(_, fork)| **fork + 1 < end) {
            self.entries.get_mut(id).expect("eben gefunden").body = None;
            self.touched.remove(id);
        }
    }

    /// Ab dieser Höhe haben wir alle Blöcke mit Signaturen.
    pub fn complete_from(&self) -> Result<u64, Error> {
        self.store.complete_from().map_err(internal)
    }

    /// Welche Inhalte fehlen auf dem Weg zu `tip`? Älteste zuerst. Leer, wenn der
    /// Zweig weder stärker ist als unserer noch knapp daneben liegt: Für billige
    /// Seitenzweige laden wir keine Blöcke und füllen keine Platte.
    pub fn missing_bodies(&self, tip: Hash) -> Vec<Hash> {
        let Some(entry) = self.entries.get(&tip) else { return vec![] };
        let near = entry.header.height + FREE_REORG >= self.height()
            && self.ancestors(tip).take(2 * FREE_REORG as usize).any(|(id, h)| self.id_at(h.height) == Some(id));
        if entry.invalid || (entry.work <= self.work() && !near) {
            return vec![];
        }
        let mut ids: Vec<_> = self.ancestors(tip).map(|(id, _)| id).take_while(|id| !self.has_body(id)).collect();
        ids.reverse();
        ids
    }

    pub fn id_at(&self, height: u64) -> Option<Hash> {
        self.main.get(usize::try_from(height).ok()?).copied()
    }

    pub fn utxo(&self, at: &OutPoint) -> Option<Utxo> {
        self.coins.get(at)
    }

    pub fn utxos_of(&self, address: Address) -> Vec<(OutPoint, Utxo)> {
        let mut found = self.coins.of(address);
        found.sort_by_key(|(p, u)| (u.height, p.txid, p.index));
        found
    }

    /// Summe aller existierenden Coins.
    pub fn supply(&self) -> u64 {
        self.coins.total()
    }

    /// Header von `id` rückwärts bis Genesis.
    fn ancestors(&self, id: Hash) -> impl Iterator<Item = (Hash, &Header)> {
        let mut next = Some(id);
        std::iter::from_fn(move || {
            let id = next?;
            let header = &self.entries.get(&id)?.header;
            next = (header.height > 0).then_some(header.prev);
            Some((id, header))
        })
    }

    pub fn next_difficulty(&self, parent: Hash) -> u64 {
        let e = &self.entries[&parent];
        difficulty::next(&self.params, e.start, e.header.height, e.header.time)
    }

    /// So viele Sekunden braucht ein Block zurzeit wirklich. `None`: lässt sich nicht sagen.
    pub fn pace(&self, now: u64) -> Option<u64> {
        let first = self.id_at(self.height().checked_sub(PACE_BLOCKS)?).and_then(|id| self.header(&id))?;
        let tip = self.header(&self.tip())?;
        (!self.params.fixed_difficulty).then(|| pace(first.time, tip.time, now, self.params.target_secs))?
    }

    /// Stand der ruhigen Uhr an der Spitze.
    pub fn clock(&self) -> u64 {
        self.entries[&self.tip()].header.clock
    }

    /// Wie steht die Uhr nach einem Block dieser Größe auf `parent`? `None`: Von einem der Blöcke davor
    /// haben wir die Signaturen gelöscht und wissen nicht mehr, wie groß er war.
    fn clock_after(&self, parent: Hash, size: usize) -> Option<u64> {
        let before = self.ancestors(parent).take(CLOCK_WINDOW - 1).map(|(id, _)| self.entries[&id].size as usize);
        let mut sizes: Vec<_> = before.chain([size]).collect();
        let header = &self.entries[&parent].header;
        if (header.height + 1).is_multiple_of(SLOWEST_CLOCK) {
            return Some(header.clock + 1);
        }
        sizes.sort_unstable();
        (sizes[0] > 0).then(|| header.clock + u64::from(sizes[sizes.len() / 2] <= CALM_SIZE))
    }

    pub fn median_time(&self, parent: Hash) -> u64 {
        let mut times: Vec<_> =
            self.ancestors(parent).take(MEDIAN_WINDOW).map(|(_, h)| h.time).collect();
        times.sort_unstable();
        times[times.len() / 2]
    }

    /// RandomX-Schlüssel für den Block nach `parent`, passend zu dessen Zweig.
    pub fn seed_for_child(&self, parent: Hash) -> Hash {
        let height = self.entries[&parent].header.height + 1;
        let wanted = seed_height(height);
        for (id, header) in self.ancestors(parent) {
            if header.height == wanted {
                return id;
            }
            // Sobald der Zweig auf der besten Kette liegt, reicht der Index.
            if self.id_at(header.height) == Some(id) {
                return self.main[wanted as usize];
            }
        }
        unreachable!("jeder Zweig endet in Genesis")
    }

    /// Brauchen diese Köpfe einen anderen RandomX-Schlüssel als der nächste Block auf unserer
    /// Spitze?
    pub fn needs_other_seed(&self, headers: &[Header]) -> bool {
        let first = headers.iter().find(|h| !self.entries.contains_key(&h.id()));
        first.is_some_and(|h| self.entries.contains_key(&h.prev) && self.seed_for_child(h.prev) != self.seed_for_child(self.tip()))
    }

    /// Prüft Köpfe samt Arbeitsnachweis und merkt sie sich. Bei einem Fehler bleiben
    /// die gültigen davor erhalten. Bekannte werden übersprungen.
    pub fn accept_headers(&mut self, headers: &[Header], now: u64) -> Result<(), Error> {
        let (mut added, mut inputs, mut result) = (vec![], vec![], Ok(()));
        for header in headers {
            let id = header.id();
            if self.entries.get(&id).is_some_and(|e| !e.invalid) {
                continue;
            }
            match self.check_header(header, id, now) {
                Ok(entry) => {
                    inputs.push((self.seed_for_child(header.prev), header.encode()));
                    self.entries.insert(id, entry);
                    added.push(id);
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        if now == REPLAY {
            return result;
        }
        // Teuerster Schritt zuletzt und für alle zusammen, das nutzt mehrere Kerne.
        let checked = count_good(&*self.pow, &inputs, |i, hash| difficulty::meets(hash, self.entries[&added[i]].header.difficulty));
        let good = *checked.as_ref().unwrap_or(&0);
        let all = added.len();
        for id in added.drain(good..) {
            self.entries.remove(&id);
        }
        checked.map_err(Error::Internal)?;
        self.added_headers += good;
        if self.added_headers > MAX_LOOSE_HEADERS {
            self.added_headers = 0;
            self.forget_loose_headers(&added);
        }
        if good < all {
            return Err(Error::Invalid("Arbeitsnachweis reicht nicht"));
        }
        result
    }

    /// Vergisst Köpfe ohne Inhalt, die zu keinem Zweig mit mehr Arbeit als unserem
    /// führen. Sonst ließe sich der Speicher mit billigen Seitenzweigen füllen.
    /// `fresh` bleibt: Dessen Blöcke werden vielleicht gerade übernommen.
    fn forget_loose_headers(&mut self, fresh: &[Hash]) {
        let loose = |e: &Entry| e.body.is_none();
        if self.entries.values().filter(|e| loose(e)).count() <= MAX_LOOSE_HEADERS {
            return;
        }
        let ours = self.work();
        let mut keep = HashSet::new();
        let strong = self.entries.iter().filter(|(_, e)| loose(e) && !e.invalid && e.work > ours).map(|(id, _)| id);
        for id in strong.chain(fresh) {
            // Auch alle Vorgänger, kein Kopf darf in der Luft hängen.
            for (id, _) in self.ancestors(*id) {
                if self.entries.get(&id).is_none_or(|e| !loose(e)) || !keep.insert(id) {
                    break;
                }
            }
        }
        self.entries.retain(|id, e| !loose(e) || keep.contains(id));
    }

    /// Alle Regeln für den Kopf außer dem Arbeitsnachweis.
    fn check_header(&self, header: &Header, id: Hash, now: u64) -> Result<Entry, Error> {
        ensure(!self.entries.contains_key(&id), "als ungültig bekannt")?;
        let parent = self.entries.get(&header.prev).ok_or(Error::Orphan)?;
        ensure(!parent.invalid, "Vorgänger ist ungültig")?;
        ensure(header.version & BLOCK_VERSION_MASK == BLOCK_VERSION, "Blockversion")?;
        ensure(header.height == parent.header.height + 1, "Blockhöhe")?;
        ensure(header.clock_follows(&parent.header), "ruhige Uhr")?;
        ensure(header.difficulty == self.next_difficulty(header.prev), "Schwierigkeit")?;
        ensure(header.time > self.median_time(header.prev), "Zeitstempel zu alt")?;
        if header.time > now.saturating_add(MAX_FUTURE_SECS) {
            return Err(Error::TooEarly);
        }
        Ok(Entry {
            header: header.clone(),
            body: None,
            start: if header.height == 1 { header.time } else { parent.start },
            work: parent.work + u128::from(header.difficulty),
            size: 0,
            invalid: false,
            checked: false,
        })
    }

    /// Prüft einen Block und übernimmt ihn. `now` ist die aktuelle Unix-Zeit.
    pub fn accept(&mut self, block: Block, now: u64) -> Result<Accepted, Error> {
        self.take(block, now, None)
    }

    /// `stored`: Der Block kommt gerade aus der Blockdatei, von dieser Stelle, mit oder
    /// ohne Signaturen.
    fn take(&mut self, block: Block, now: u64, stored: Option<(Place, bool)>) -> Result<Accepted, Error> {
        let id = block.header.id();
        if self.has_body(&id) {
            return Err(if self.entries[&id].invalid { Error::Invalid("als ungültig bekannt") } else { Error::Duplicate });
        }
        self.accept_headers(std::slice::from_ref(&block.header), now)?;
        // Ein späterer Block kann seinen ganzen Zweig ungültig gemacht haben.
        ensure(!self.entries[&block.header.prev].invalid, "Vorgänger ist ungültig")?;
        if !self.has_body(&block.header.prev) {
            return Err(Error::Orphan);
        }
        let size = block.encode().len();
        ensure(size <= MAX_BLOCK_SIZE, "Block zu groß")?;
        let complete = stored.is_none_or(|(_, complete)| complete);
        ensure(!complete || block.header.merkle == Block::merkle_of(&block.txs), "Merkle-Root")?;

        // Ab hier legt die ID den Inhalt fest, der Block darf gespeichert werden.
        let place = match stored {
            Some((place, _)) => place,
            None => self.store.append(&block).map_err(internal)?,
        };
        let entry = self.entries.get_mut(&id).expect("Kopf eben angenommen");
        entry.body = Some(place);
        entry.size = if complete { size as u32 } else { 0 };
        // Ohne Signaturen liest `open` nur ein, was geprüft ist.
        entry.checked |= !complete;
        self.touched.insert(id);
        self.scanned = place;
        if self.last_save.elapsed() > SAVE_EVERY {
            self.save()?;
        }
        if self.entries[&id].work <= self.work() {
            return Ok(Accepted::SideBranch);
        }
        if self.must_wait(id, now) {
            // Sonst wüsste die Node nach einem Absturz nichts von der Wartezeit.
            if self.waits_changed && now != REPLAY {
                self.save()?;
            }
            return Ok(Accepted::Waiting);
        }
        self.adopt(id, now).map(|()| Accepted::NewTip)
    }

    /// Erster Block von `id`s Zweig nach der Gabelung und Höhe der Gabelung.
    fn branch(&self, id: Hash) -> (Hash, u64) {
        let mut first = id;
        for (id, header) in self.ancestors(id) {
            if self.id_at(header.height) == Some(id) {
                return (first, header.height);
            }
            first = id;
        }
        unreachable!("jeder Zweig endet in Genesis")
    }

    /// Die Spitze ist gerade erst im Netz entstanden, und wir waren dabei. Für Blöcke, die wir
    /// ohne Verbindung zu anderen selbst gemint haben, gilt das nicht.
    pub fn watch(&mut self, now: u64) {
        let tip = self.tip();
        let old = self.entries[&tip].header.time + WATCH_AGE < now;
        // Auch eine zurückgestellte Uhr soll das nicht für immer abschalten.
        let soon = now >= self.watched_at && now - self.watched_at < WATCH_GAP;
        if old || soon || self.waits.watched.last() == Some(&tip) {
            return;
        }
        self.watched_at = now;
        self.waits.watched.push(tip);
        let surplus = self.waits.watched.len().saturating_sub(Waits::MAX_WATCHED);
        self.waits.watched.drain(..surplus);
        self.waits_changed = true;
    }

    /// Hat `id` seit der Gabelung bei `fork` so viel mehr Arbeit, dass er sofort gelten darf?
    fn is_overwhelming(&self, id: Hash, fork: u64) -> bool {
        let base = self.entries[&self.main[fork as usize]].work;
        let ours = |id: &&Hash| {
            self.entries.get(id).is_some_and(|e| e.header.height > fork && self.id_at(e.header.height) == Some(**id))
        };
        let watched = self.waits.watched.iter().filter(ours).count() as u64;
        watched <= FREE_REORG && self.entries[&id].work - base >= OVERWHELMING_WORK * (self.work() - base)
    }

    /// Muss der stärkere Zweig `id` noch warten? Startet dabei seine Uhr.
    fn must_wait(&mut self, id: Hash, now: u64) -> bool {
        let (first, fork) = self.branch(id);
        let depth = self.height() - fork;
        if depth <= FREE_REORG || self.is_overwhelming(id, fork) {
            return false;
        }
        let ready = if now != REPLAY {
            now + reorg_wait(&self.params, depth)
        } else if self.waits_unknown || self.rebuilding && self.waits.approved.contains(&first) {
            return false;
        } else {
            self.waits.waiting.get(&first).copied().unwrap_or(NOT_STARTED)
        };
        self.waits_changed |= !self.rivals.contains_key(&first);
        let rival = self.rivals.entry(first).or_insert(Rival { tip: id, depth, ready });
        rival.depth = depth;
        if self.entries[&id].work > self.entries[&rival.tip].work {
            rival.tip = id;
        }
        now == REPLAY || now < rival.ready
    }

    /// Übernimmt einen Zweig, der nicht (mehr) warten muss, und merkt sich Auffälliges.
    fn adopt(&mut self, id: Hash, now: u64) -> Result<(), Error> {
        let (first, fork) = self.branch(id);
        let depth = self.height() - fork;
        let overwhelming = self.is_overwhelming(id, fork);
        let result = self.activate(id);
        self.prune_rivals();
        result?;
        if now == REPLAY || depth < UNREST_DEPTH {
            return Ok(());
        }
        if !overwhelming {
            self.waits.unrest = Some((depth, now));
            self.waits_changed = true;
        }
        if depth > FREE_REORG {
            self.waits.approved.retain(|a| *a != first);
            self.waits.approved.push(first);
            let surplus = self.waits.approved.len().saturating_sub(Waits::MAX_APPROVED);
            self.waits.approved.drain(..surplus);
            self.waits_changed = true;
            // Nach einem Absturz soll dieser Zweig nicht von vorn warten müssen.
            self.save()?;
        }
        Ok(())
    }

    /// Letzte auffällige Umschreibung vor weniger als `UNREST`: ersetzte Blöcke, Alter.
    pub fn unrest(&self, now: u64) -> Option<(u64, u64)> {
        let (depth, time) = self.waits.unrest?;
        let age = now.saturating_sub(time);
        (age < UNREST).then_some((depth, age))
    }

    /// Der stärkste gültige Block hinter `first`, falls er mehr Arbeit hat als unsere Kette.
    fn strongest_behind(&self, first: Hash) -> Option<Hash> {
        let ours = self.work();
        let mut found: Vec<_> = self.entries.iter().filter(|(_, e)| e.body.is_some() && !e.invalid && e.work > ours).collect();
        found.sort_by_key(|(id, e)| (std::cmp::Reverse(e.work), **id));
        found.into_iter().map(|(id, _)| *id).find(|id| {
            self.branch(*id).0 == first && self.ancestors(*id).take_while(|(at, h)| self.id_at(h.height) != Some(*at)).all(|(at, _)| !self.entries[&at].invalid)
        })
    }

    /// Wer nicht mehr vorne liegt, verliert seine Wartezeit. Erweist sich nur die Spitze als
    /// ungültig, behält der Rest des Zweigs seine: Sonst könnte ein Angreifer ihn mit einem
    /// einzigen solchen Block immer wieder von vorn warten lassen.
    fn prune_rivals(&mut self) {
        let mut rivals = std::mem::take(&mut self.rivals);
        let before = rivals.len();
        for (first, r) in rivals.iter_mut().filter(|(_, r)| self.entries[&r.tip].invalid) {
            r.tip = self.strongest_behind(*first).unwrap_or(r.tip);
        }
        rivals.retain(|first, r| {
            let tip = &self.entries[&r.tip];
            !tip.invalid && tip.work > self.work() && self.branch(r.tip).0 == *first
        });
        self.waits_changed |= rivals.len() != before;
        self.rivals = rivals;
    }

    /// Übernimmt den stärksten Zweig, dessen Wartezeit um ist. `true`, wenn sich
    /// die Spitze geändert hat. Muss regelmäßig aufgerufen werden.
    pub fn settle(&mut self, now: u64) -> Result<bool, Error> {
        let restarted = std::mem::take(&mut self.restarted);
        for rival in self.rivals.values_mut() {
            // Auch falls die Uhr des Rechners beim letzten Lauf falsch ging.
            let latest = now + reorg_wait(&self.params, rival.depth);
            let ready = rival.ready.min(latest).max(if restarted { now + RESTART_WAIT } else { 0 });
            self.waits_changed |= ready != rival.ready;
            rival.ready = ready;
        }
        // Jeder Fehlschlag schließt mindestens einen Block endgültig aus, also endet das.
        loop {
            let ready = self.rivals.values().filter(|r| now >= r.ready);
            let Some(best) = ready.max_by_key(|r| self.entries[&r.tip].work).copied() else {
                return Ok(false);
            };
            match self.adopt(best.tip, now) {
                Ok(()) => return Ok(true),
                Err(Error::Invalid(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Der gefährlichste wartende Zweig, für Warnungen.
    pub fn rival(&self) -> Option<Rival> {
        self.rivals.values().max_by_key(|r| r.depth).copied()
    }

    /// Macht `id` zur Spitze. Scheitert das, bleibt die alte Kette bestehen.
    fn activate(&mut self, id: Hash) -> Result<(), Error> {
        let mut path = Vec::new();
        let mut fork = 0;
        for (id, header) in self.ancestors(id) {
            if self.id_at(header.height) == Some(id) {
                fork = header.height as usize;
                break;
            }
            path.push(id);
        }
        path.reverse();

        let old = self.main[fork + 1..].to_vec();
        self.disconnect_to(fork)?;
        for (i, id) in path.iter().enumerate() {
            match self.connect(*id) {
                Ok(()) => {}
                Err(Error::Invalid(why)) => {
                    for bad in &path[i..] {
                        self.entries.get_mut(bad).expect("Pfad ist bekannt").invalid = true;
                        self.touched.insert(*bad);
                    }
                    self.disconnect_to(fork)?;
                    for id in old {
                        self.connect(id)?;
                    }
                    return Err(Error::Invalid(why));
                }
                // Lesefehler sagen nichts über den Block. Die Node muss anhalten,
                // beim nächsten Start wird der Stand neu aufgebaut.
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn disconnect_to(&mut self, height: usize) -> Result<(), Error> {
        if self.main.len() > height + 1 && self.undo_of(height as u64 + 1)?.is_none() {
            return self.rebuild(height);
        }
        while self.main.len() > height + 1 {
            let top = self.height();
            let undo = self.undo_of(top)?.ok_or(Error::Internal("Rücknahme-Daten fehlen".into()))?;
            self.undo.remove(&top);
            self.main.pop();
            self.saved = self.saved.min(self.main.len());
            Self::revert(&mut self.coins, undo);
        }
        if let Some(why) = self.coins.failure() {
            return Err(Error::Internal(why));
        }
        self.history.truncate(self.main.len() as u64);
        self.coins_root = self.coins.root();
        Ok(())
    }

    fn undo_of(&self, height: u64) -> Result<Option<Undo>, Error> {
        if let Some(undo) = self.undo.get(&height) {
            return Ok(Some(undo.clone()));
        }
        // Darüber gehört Gespeichertes zu einem verlassenen Zweig.
        let Some(state) = self.state.as_ref().filter(|_| height < self.saved as u64) else { return Ok(None) };
        let data = state.undo(height).map_err(internal)?;
        data.map(|d| Undo::decode(&d).map_err(|e| Error::Internal(e.to_string()))).transpose()
    }

    /// Spielt die beste Kette bis `height` neu ab, für sehr tiefe Umschreibungen.
    fn rebuild(&mut self, height: usize) -> Result<(), Error> {
        let ids: Vec<_> = self.main[1..=height].to_vec();
        self.main.truncate(1);
        self.undo.clear();
        self.saved = 1;
        self.clear_coins = self.state.is_some();
        self.coins = Coins::default();
        self.coins_root = Hash::default();
        self.history.truncate(1);
        ids.into_iter().try_for_each(|id| self.connect(id))
    }

    fn revert(coins: &mut Coins, undo: Undo) {
        // Reihenfolge wichtig: Im selben Block erzeugte und ausgegebene Outputs
        // stehen in beiden Listen und müssen am Ende weg sein.
        for (p, utxo) in undo.spent {
            coins.insert(p, utxo);
        }
        for p in undo.created {
            coins.remove(&p);
        }
    }

    fn connect(&mut self, id: Hash) -> Result<(), Error> {
        // Erst hier prüfbar: Beide Werte hängen vom Stand nach dem Vorgänger ab.
        let entry = &self.entries[&id];
        let work = entry.work;
        ensure(entry.header.history == self.history.root(), "Fingerabdruck des Verlaufs")?;
        ensure(entry.header.coins == self.coins_root, "Fingerabdruck der Guthaben")?;
        let clock = self.clock_after(entry.header.prev, entry.size as usize);
        // Die Größe fehlt nur, wo wir Signaturen gelöscht, also früher schon alles geprüft haben.
        ensure(clock.is_none_or(|c| c == entry.header.clock), "ruhige Uhr")?;
        let (mut undo, before) = (Undo::default(), self.clock());
        let (block, signed) = self.stored(&id)?.ok_or(Error::Internal("Blockinhalt fehlt".into()))?;
        // Fehlende Signaturen gelten nur, wo diese Node sie nach der Prüfung selbst gelöscht hat.
        if !signed && !self.entries[&id].checked {
            return Err(Error::Internal(format!("Signaturen von Block {} fehlen", block.header.height)));
        }
        let applied = Self::apply(&self.params, &mut self.coins, &block, before, signed, &mut undo);
        // Ein Lesefehler sieht aus wie ein fehlendes Guthaben, macht den Block aber
        // nicht ungültig.
        if let Some(why) = self.coins.failure() {
            return Err(Error::Internal(why));
        }
        match applied {
            Ok(()) => {
                self.main.push(id);
                self.history.push(&id, work);
                self.coins_root = self.coins.root();
                let height = self.height();
                self.undo.insert(height, undo);
                if let Some(old) = height.checked_sub(KEEP_UNDO as u64) {
                    self.undo.remove(&old);
                }
                if self.coins.changes() > MAX_CHANGES {
                    self.save()?;
                }
                Ok(())
            }
            Err(e) => {
                Self::revert(&mut self.coins, undo);
                Err(e)
            }
        }
    }

    fn apply(
        params: &Params,
        coins: &mut Coins,
        block: &Block,
        before: u64,
        signed: bool,
        undo: &mut Undo,
    ) -> Result<(), Error> {
        let (height, when) = (block.header.height, When::after(block.header.height - 1, before));
        let (coinbase, rest) = block.txs.split_first().ok_or(Error::Invalid("leerer Block"))?;
        ensure(coinbase.version == TX_VERSION, "Transaktionsversion")?;
        ensure(coinbase.is_coinbase() && coinbase.unlocks.is_empty() && coinbase.height == height, "Coinbase fehlt oder ist falsch")?;

        let mut fees = 0u64;
        for tx in rest {
            fees += check_tx_with(params, tx, when, signed, |p| coins.get(p))?.fee;
            ensure(fees <= MAX_MONEY, "Summe außerhalb der Grenzen")?;
            for at in &tx.inputs {
                let utxo = coins.remove(at).expect("eben geprüft");
                undo.spent.push((*at, utxo));
            }
            Self::create(coins, tx, &block.header, undo);
        }
        ensure(sum_outputs(coinbase)? <= block_reward(height) + fees, "Belohnung zu hoch")?;
        Self::create(coins, coinbase, &block.header, undo);
        let limit = undo.spent.len() + MAX_NEW_COINS;
        ensure(undo.created.len() <= limit, "zu viele neue Guthaben")
    }

    fn create(coins: &mut Coins, tx: &Transaction, header: &Header, undo: &mut Undo) {
        let txid = tx.txid();
        for (i, output) in tx.outputs.iter().enumerate() {
            let at = OutPoint { txid, index: i as u32 };
            coins.insert(at, Utxo { output: *output, height: header.height, clock: header.clock, coinbase: tx.is_coinbase() });
            undo.created.push(at);
        }
    }

    /// Baut einen Block auf der Spitze, dem nur noch der Nonce fehlt.
    pub fn template(&self, txs: Vec<Transaction>, fees: u64, to: Address, now: u64) -> Block {
        let (prev, height) = (self.tip(), self.height() + 1);
        let mut all = vec![Transaction::coinbase(height, block_reward(height) + fees, to)];
        all.extend(txs);
        let header = Header {
            version: BLOCK_VERSION,
            height,
            clock: 0,
            prev,
            merkle: Block::merkle_of(&all),
            history: self.history.root(),
            coins: self.coins_root,
            time: now.max(self.median_time(prev) + 1),
            difficulty: self.next_difficulty(prev),
            nonce: 0,
        };
        let mut block = Block { header, txs: all };
        let clock = self.clock_after(prev, block.encode().len());
        // Unbekannt ist die Größe nur bei Blöcken weit unter der Spitze.
        block.header.clock = clock.unwrap_or(self.clock() + 1);
        block
    }
}

impl Drop for Chain {
    /// Klappt das Sichern hier nicht, holt der nächste Start es nach.
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = self.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pace_follows_the_miners() {
        // Wie geplant, gerade kam einer.
        assert_eq!(pace(1_000, 1_480, 1_480, 60), Some(60));
        // Viele Miner, dann keine mehr: erst langsamer, dann keine Angabe.
        assert_eq!(pace(1_000, 1_112, 1_112, 60), Some(14));
        assert_eq!(pace(1_000, 1_112, 1_500, 60), Some(62));
        assert_eq!(pace(1_000, 1_112, 1_713, 60), None);
        // Wenige Miner: Lange Pausen sind dann normal.
        assert_eq!(pace(1_000, 4_840, 5_800, 60), Some(600));
        // Falsche Uhren stören nicht.
        assert_eq!(pace(1_500, 1_400, 1_300, 60), Some(1));
    }
}
