//! Transaktionen, die auf einen Block warten.

use crate::chain::{Chain, Checked, Error, When, check_tx, depends_on_tip};
use crate::crypto::Hash;
use crate::channel::MAX_ROOM;
use crate::conditions::prescribed;
use crate::params::{MAX_BLOCK_SIZE, MAX_NEW_COINS, block_reward};
use crate::types::{Block, Header, OUTPUT_SIZE, OutPoint, Transaction};
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Mindestgebühr pro Byte. Regel dieser Node, kein Konsens.
pub const MIN_FEE_PER_BYTE: u64 = 1;
/// Aufpreis für jedes Guthaben, um das eine Zahlung den Bestand vergrößert, in Bytes.
/// Der Deckel und die Blockgröße sind damit gleich schnell ausgeschöpft.
const NEW_COIN_WEIGHT: usize = MAX_BLOCK_SIZE / MAX_NEW_COINS;
/// Platz für Header, Anzahl und Coinbase.
const RESERVED: usize = Header::LEN + 200;
pub const MAX_TX_SIZE: usize = 100_000;
const MAX_POOL_BYTES: usize = 100_000_000;
/// So viel darf jemand einem Stand höchstens beilegen: ein eigenes Guthaben mit Freigabe und das Wechselgeld.
const MAX_OWN_PART: usize = 12_000;
/// So viele neue Guthaben darf eine gewöhnliche wartende Zahlung anlegen. Eine mit tausend passt neben keine andere in den Block:
/// Für ein paar Krümel je Block hielte sie jemand beliebig lange draußen und gäbe inzwischen anderswo dasselbe Geld aus. Unsere
/// Wallets legen nie mehr als zwei an. In einem Block dürfen es weiter mehr sein.
const MAX_FRESH: usize = 100;
/// Mehr Ziele hat kein Stand: zwei Guthaben und die laufenden Zahlungen.
const MAX_TARGETS: usize = MAX_ROOM + 2;
/// So viele Bytes eigener Zahlungen dürfen neben dem Wartebereich liegen, siehe `cover` und `insist`.
const MAX_ASIDE: usize = MAX_POOL_BYTES;

/// Wie viel Platz eine Zahlung verbraucht, in Bytes und neuen Guthaben.
fn weight(size: usize, inputs: usize, outputs: usize) -> usize {
    size + outputs.saturating_sub(inputs) * NEW_COIN_WEIGHT
}

pub fn min_fee(size: usize, inputs: usize, outputs: usize) -> u64 {
    weight(size, inputs, outputs) as u64 * MIN_FEE_PER_BYTE
}

/// Gebote zählen in Hundertsteln der Mindestgebühr. So viel genügt, solange Platz ist.
pub const CALM: u64 = 100;
/// Mehr bietet eine Wallet nie von selbst, egal was ihr eine Node oder ein Block erzählt.
pub const MAX_RATE: u64 = 64 * CALM;
/// Bleibt weniger Platz oder weniger neue Guthaben übrig, ist ein Block voll.
const SPARE_ROOM: usize = 20_000;
const SPARE_COINS: usize = 20;

/// Gebühr zum Gebot `rate`.
pub fn fee_at(rate: u64, size: usize, inputs: usize, outputs: usize) -> u64 {
    let fee = u128::from(min_fee(size, inputs, outputs)) * u128::from(rate.clamp(CALM, MAX_RATE));
    fee.div_ceil(CALM.into()) as u64
}

/// Ein Gebot, das `fee` für `weight` um ein Viertel schlägt. Wer nur gleich viel bietet, wartet.
fn above(fee: u128, weight: u128) -> u64 {
    (fee * 125).div_ceil(weight.max(1) * u128::from(MIN_FEE_PER_BYTE)).clamp(CALM.into(), MAX_RATE.into()) as u64
}

/// Was man nach diesem Block bieten sollte. War er voll, mehr als seine Zahlungen im Schnitt.
/// Dafür genügt der Block selbst, keine Node kann hier etwas erfinden.
pub fn rate_after(block: &Block) -> u64 {
    let Some((coinbase, rest)) = block.txs.split_first() else { return CALM };
    let (mut size, mut coins, mut total) = (0, 1, 0);
    for tx in rest {
        let (long, used, made) = (tx.encode().len(), tx.inputs.len(), tx.outputs.len());
        size += long;
        coins = (coins + made).saturating_sub(used);
        total += weight(long, used, made) as u128;
    }
    if size + SPARE_ROOM < MAX_BLOCK_SIZE - RESERVED && coins + SPARE_COINS < MAX_NEW_COINS {
        return CALM;
    }
    let paid: u128 = coinbase.outputs.iter().map(|o| u128::from(o.amount)).sum();
    above(paid.saturating_sub(block_reward(block.header.height).into()), total)
}

/// Wer einen Stand einreicht oder auszahlt, darf eigenes Geld für die Gebühr beilegen, mehr nicht. Mit tausend eigenen
/// Ausgängen kostete es sonst ein Vielfaches, ihn hier zu verdrängen, und weil so etwas kaum in einen Block passt, bliebe
/// er liegen, bis eine laufende Zahlung verfällt.
fn is_lean(tx: &Transaction, size: usize) -> bool {
    let Some((first, count)) = tx.unlocks.first().and_then(|u| Some((u, prescribed(u)?))) else { return true };
    count <= MAX_TARGETS && tx.inputs.len() <= 2 && tx.outputs.len() <= count + 1 && size <= first.len() + count * OUTPUT_SIZE + MAX_OWN_PART
}

/// Hat die Zahlung für sich genommen eine Form, in der sie warten darf?
fn is_shapely(tx: &Transaction, size: usize, fee: u64) -> Result<(), Error> {
    let is_state = tx.unlocks.first().is_some_and(|u| prescribed(u).is_some());
    if !is_state && tx.outputs.len() > tx.inputs.len() + MAX_FRESH {
        return Err(Error::Refused("Zahlung legt zu viele Guthaben an"));
    }
    if !is_lean(tx, size) {
        return Err(Error::Refused("Zu viel Beiwerk an einem Kanalstand"));
    }
    if fee < min_fee(size, tx.inputs.len(), tx.outputs.len()) {
        return Err(Error::Refused("Gebühr zu niedrig"));
    }
    Ok(())
}

/// Eine eigene Zahlung, die nicht im Wartebereich steht, siehe `cover` und `insist`.
struct Aside {
    id: Hash,
    step: Pending,
    /// Dürfen Peers wissen, dass wir sie kennen? Nur, wenn wir ohnehin offen senden. Hinter Tor nie, auch nicht, wenn sie über
    /// andere zurückkommt: Eine fremde Node, bei der etwas im Weg liegt, lehnt sie ab und kennt sie danach nicht. Und wir
    /// stellen sie weiter zu, sonst brächte uns jemand zum Schweigen, indem er sie uns zurückschickt.
    told: bool,
}

struct Pending {
    tx: Transaction,
    fee: u64,
    size: usize,
}

impl Pending {
    fn weight(&self) -> u128 {
        weight(self.size, self.tx.inputs.len(), self.tx.outputs.len()) as u128
    }

    /// Wer zahlt weniger für seinen Platz?
    fn compare(&self, other: &Self) -> Ordering {
        (u128::from(self.fee) * other.weight()).cmp(&(u128::from(other.fee) * self.weight()))
    }
}

/// Verdrängt eine Zahlung mit dieser Gebühr und diesem Gewicht alle `rivals`? Ihre Gebühren und die Mindestgebühr obendrauf
/// bezahlen das erneute Verteilen, sonst wäre es kostenloser Spam.
fn outbids(fee: u64, weight: u128, rivals: &[&Pending]) -> bool {
    let paid = rivals.iter().map(|p| u128::from(p.fee)).sum::<u128>() + weight * u128::from(MIN_FEE_PER_BYTE);
    rivals.is_empty() || u128::from(fee) >= paid && rivals.iter().all(|p| u128::from(fee) * p.weight() > u128::from(p.fee) * weight)
}

pub struct Mempool {
    txs: HashMap<Hash, Pending>,
    /// Welche Zahlung gibt dieses Guthaben aus?
    spent: HashMap<OutPoint, Hash>,
    /// Eigene Zahlungen, die noch niemand von uns wissen darf, siehe `hide`.
    hidden: HashSet<Hash>,
    /// Eigene Kanalschritte, die hier warten.
    own: HashSet<Hash>,
    aside: Vec<Aside>,
    bytes: usize,
    /// So viele Bytes dürfen warten.
    limit: usize,
}

impl Default for Mempool {
    fn default() -> Self {
        Self::with_limit(MAX_POOL_BYTES)
    }
}

impl Mempool {
    pub fn with_limit(limit: usize) -> Self {
        Mempool { txs: HashMap::new(), spent: HashMap::new(), hidden: HashSet::new(), own: HashSet::new(), aside: vec![], bytes: 0, limit }
    }

    /// Nimmt nur Transaktionen an, die bestätigte Coins ausgeben. Wer deutlich mehr
    /// Gebühr zahlt, ersetzt wartende Zahlungen mit denselben Coins.
    pub fn add(&mut self, chain: &Chain, tx: Transaction) -> Result<Hash, Error> {
        let (id, size) = (tx.txid(), tx.encode().len());
        if self.txs.contains_key(&id) {
            // Kam eine verborgene zu uns zurück, behandeln wir sie wie jede neue.
            return if self.hidden.remove(&id) { Ok(id) } else { Err(Error::Duplicate) };
        }
        let (fee, leaving) = self.judge(chain, &tx, size)?;
        for id in leaving {
            let old = self.txs.remove(&id).expect("eben gefunden");
            for at in &old.tx.inputs {
                self.spent.remove(at);
            }
            self.bytes -= old.size;
            self.hidden.remove(&id);
        }
        // Was von daneben über andere zurückkommt, bleibt unseres.
        if self.aside.iter().any(|a| a.id == id) {
            self.own.insert(id);
        }
        self.spent.extend(tx.inputs.iter().map(|i| (*i, id)));
        self.bytes += size;
        self.txs.insert(id, Pending { tx, fee, size });
        Ok(id)
    }

    /// Nähmen wir diese Zahlung an? Ihre Gebühr, und welche dafür weichen.
    fn judge(&self, chain: &Chain, tx: &Transaction, size: usize) -> Result<(u64, BTreeSet<Hash>), Error> {
        if size > MAX_TX_SIZE {
            return Err(Error::Refused("Transaktion zu groß"));
        }
        // Unterschriften zuletzt: Was ohnehin nicht bliebe, soll uns keine Rechenzeit kosten.
        // Fehlt ein Guthaben oder stimmt die Summe nicht, sagt das `check_tx`, ohne zu rechnen.
        let brought = tx.inputs.iter().try_fold(0u64, |sum, at| sum.checked_add(chain.utxo(at)?.output.amount));
        let spent = tx.outputs.iter().try_fold(0u64, |sum, o| sum.checked_add(o.amount));
        let fee = brought.zip(spent).and_then(|(brought, spent)| brought.checked_sub(spent));
        let rivals = self.rivals(tx);
        if let Some(fee) = fee {
            is_shapely(tx, size, fee)?;
            let old: Vec<_> = rivals.iter().map(|id| &self.txs[id]).collect();
            if !outbids(fee, weight(size, tx.inputs.len(), tx.outputs.len()) as u128, &old) {
                return Err(Error::Conflict);
            }
        }
        let Checked { fee, known } = check_tx(&chain.params, tx, When::after(chain.height(), chain.clock()), |p| chain.utxo(p)).map_err(|e| match e {
            Error::Invalid(why) if depends_on_tip(why) => Error::Refused(why),
            other => other,
        })?;
        // Weder weiterleiten noch minen, was wir nicht beurteilen können.
        if !known {
            return Err(Error::Unknown);
        }
        let freed: usize = rivals.iter().map(|id| self.txs[id].size).sum();
        let mut room = (self.limit + freed).saturating_sub(self.bytes);
        let mut leaving = rivals;
        if size > room {
            // Voll: Die schlechtesten weichen, aber nur für eine bessere.
            let mut rest: Vec<_> = self.txs.iter().filter(|(id, _)| !leaving.contains(id)).collect();
            rest.sort_by(|(ia, a), (ib, b)| a.compare(b).then(ia.cmp(ib)));
            let own = weight(size, tx.inputs.len(), tx.outputs.len()) as u128;
            for (id, p) in rest {
                if size <= room {
                    break;
                }
                if u128::from(fee) * p.weight() <= u128::from(p.fee) * own {
                    return Err(Error::Full);
                }
                room += p.size;
                leaving.insert(*id);
            }
            if size > room {
                return Err(Error::Full);
            }
        }
        Ok((fee, leaving))
    }

    /// Nimmt hinter Tor eine eigene Zahlung an. Sie liegt neben dem Wartebereich, bis sie über andere zurückkommt, und erst
    /// dann zählt sie wie jede fremde. Verdrängte sie vorher etwas, das die anderen noch kennen, oder hielte sie etwas fern,
    /// das sie annehmen, dann fände uns, wer alle Nodes danach fragt.
    pub fn cover(&mut self, chain: &Chain, tx: Transaction) -> Result<Hash, Error> {
        let (id, size) = (tx.txid(), tx.encode().len());
        if self.txs.contains_key(&id) || self.aside.iter().any(|a| a.id == id) {
            return Err(Error::Duplicate);
        }
        let (fee, _) = self.judge(chain, &tx, size)?;
        // Für eigene frühere Fassungen gilt dasselbe wie im Wartebereich.
        let new = Pending { tx, fee, size };
        let shares = |a: &Aside| a.step.tx.inputs.iter().any(|at| new.tx.inputs.contains(at));
        let old: Vec<_> = self.aside.iter().filter(|a| shares(a)).map(|a| &a.step).collect();
        if !outbids(fee, new.weight(), &old) {
            return Err(Error::Conflict);
        }
        self.has_room(size)?;
        self.aside.retain(|a| !shares(a));
        self.aside.push(Aside { id, step: new, told: false });
        Ok(id)
    }

    fn has_room(&self, size: usize) -> Result<(), Error> {
        let used: usize = self.aside.iter().map(|a| a.step.size).sum();
        if used + size > MAX_ASIDE { Err(Error::Full) } else { Ok(()) }
    }

    /// Nimmt einen eigenen Kanalschritt an, notfalls neben dem Wartebereich: Liegt darin etwas Fremdes, das wir nicht
    /// überbieten, dann vielleicht nur bei uns. Sonst sperrte uns jemand aus, indem er es allein unserer Node gibt, und kein
    /// Miner erführe, dass wir schließen wollen. `Ok(true)`: Er liegt daneben, mit `covered` immer.
    pub fn insist(&mut self, chain: &Chain, tx: Transaction, covered: bool) -> Result<(Hash, bool), Error> {
        let (id, at) = (tx.txid(), tx.inputs.first().copied());
        let same = |a: &Aside| a.step.tx.inputs.first().copied() == at;
        let taken = if covered { self.cover(chain, tx.clone()) } else { self.add(chain, tx.clone()) };
        match taken {
            Ok(id) if covered => return Ok((id, true)),
            Ok(id) => {
                self.own.insert(id);
                self.aside.retain(|a| !same(a));
                return Ok((id, false));
            }
            Err(Error::Conflict) => {}
            Err(e) => return Err(e),
        }
        // Eine eigene frühere Fassung ist kein Hindernis, die kennen auch die anderen.
        if self.rivals(&tx).iter().all(|id| self.own.contains(id)) || self.aside.iter().any(|a| same(a) && a.id != id && self.wins(a)) {
            return Err(Error::Conflict);
        }
        if self.aside.iter().any(|a| a.id == id) {
            return Err(Error::Duplicate);
        }
        let Checked { fee, known } = check_tx(&chain.params, &tx, When::after(chain.height(), chain.clock()), |p| chain.utxo(p))?;
        if !known {
            return Err(Error::Unknown);
        }
        let size = tx.encode().len();
        is_shapely(&tx, size, fee)?;
        self.has_room(size)?;
        // Es genügen die beiden letzten Fassungen, mit eigenem Geld und ohne.
        while self.aside.iter().filter(|a| same(a)).count() >= 2 {
            let oldest = self.aside.iter().position(same).expect("eben gezählt");
            self.aside.remove(oldest);
        }
        self.aside.push(Aside { id, step: Pending { tx, fee, size }, told: false });
        Ok((id, true))
    }

    /// Was hier wartet und dieselben Guthaben ausgibt.
    fn rivals(&self, tx: &Transaction) -> BTreeSet<Hash> {
        tx.inputs.iter().filter_map(|i| self.spent.get(i)).copied().collect()
    }

    /// Überbietet dieser Schritt alles, was hier gerade dieselben Guthaben ausgibt?
    fn wins(&self, a: &Aside) -> bool {
        let rivals: Vec<_> = self.rivals(&a.step.tx).iter().filter(|id| **id != a.id).map(|id| &self.txs[id]).collect();
        outbids(a.step.fee, a.step.weight(), &rivals)
    }

    /// Alles Wartende mit seiner Gebühr, wie es der Nutzer sehen soll: auch das Eigene, das hinter Tor erst noch zurückkommen
    /// muss, und dafür nicht mehr, was es verdrängen wird.
    pub fn listed(&self) -> impl Iterator<Item = (&Transaction, u64)> {
        let coming: Vec<_> = self.aside.iter().filter(|a| !self.txs.contains_key(&a.id) && self.wins(a)).map(|a| &a.step).collect();
        let leaving: HashSet<Hash> = coming.iter().flat_map(|p| self.rivals(&p.tx)).collect();
        self.txs.iter().filter(move |(id, _)| !leaving.contains(id)).map(|(_, p)| p).chain(coming).map(|p| (&p.tx, p.fee))
    }

    /// Eine wartende Zahlung mit ihrer Gebühr, auch von daneben. Nicht für Peers, siehe `offer`.
    pub fn find(&self, id: &Hash) -> Option<(&Transaction, u64)> {
        let aside = || self.aside.iter().find(|a| a.id == *id).map(|a| &a.step);
        self.txs.get(id).or_else(aside).map(|p| (&p.tx, p.fee))
    }

    /// Eigenes, von dem noch kein Peer wissen darf, auch von daneben.
    pub fn secret(&self) -> impl Iterator<Item = (Hash, &Transaction)> {
        let hidden = self.hidden.iter().filter_map(|id| Some((*id, self.get(id)?)));
        // Kam er zurück und wartet jetzt wie jede andere, bieten wir ihn auch so an.
        let is_open = |id: &Hash| self.txs.contains_key(id) && !self.hidden.contains(id);
        hidden.chain(self.aside.iter().filter(move |a| !a.told && !is_open(&a.id)).map(|a| (a.id, &a.step.tx)))
    }

    /// Nach Blöcken, die nur hinzukamen: Bestätigtes fällt raus. Neu zu prüfen gibt es nichts,
    /// denn Bedingungen kennen nur Fristen, die ablaufen, keine, die enden.
    pub fn extended(&mut self, chain: &Chain) {
        self.txs.retain(|_, p| {
            let open = p.tx.inputs.iter().all(|at| chain.utxo(at).is_some());
            if !open {
                p.tx.inputs.iter().for_each(|at| _ = self.spent.remove(at));
                self.bytes -= p.size;
            }
            open
        });
        self.tidy(chain);
    }

    /// Vergisst, was zu Zahlungen gehörte, die es nicht mehr gibt.
    fn tidy(&mut self, chain: &Chain) {
        self.hidden.retain(|id| self.txs.contains_key(id));
        self.own.retain(|id| self.txs.contains_key(id));
        self.aside.retain(|a| a.step.tx.inputs.iter().all(|at| chain.utxo(at).is_some()));
    }

    /// Nach einer Umschreibung: alles neu prüfen, Bestätigtes und Ungültiges fällt raus.
    pub fn refresh(&mut self, chain: &Chain) {
        let old = std::mem::replace(self, Self::with_limit(self.limit));
        for p in old.txs.into_values() {
            let _ = self.add(chain, p.tx);
        }
        (self.hidden, self.own, self.aside) = (old.hidden, old.own, old.aside);
        self.tidy(chain);
    }

    /// Verbirgt eine eigene Zahlung vor allen Peers: Wer sie als Erster von uns bekäme, wüsste,
    /// von wem sie ist. Kommt sie über andere zurück, ist sie eine von vielen.
    pub fn hide(&mut self, id: Hash) {
        if self.txs.contains_key(&id) {
            self.hidden.insert(id);
        }
    }

    /// Hebt das für alle auf und liefert sie. Was danebenliegt, kommt dabei in den Wartebereich, wenn es das kann.
    pub fn show_all(&mut self, chain: &Chain) -> Vec<Hash> {
        let mut shown: Vec<_> = self.hidden.drain().collect();
        let untold: Vec<_> = self.aside.iter().filter(|a| !a.told).map(|a| (a.id, a.step.tx.clone())).collect();
        self.aside.iter_mut().for_each(|a| a.told = true);
        for (id, tx) in untold {
            if !matches!(self.add(chain, tx), Err(Error::Conflict | Error::Full)) {
                self.aside.retain(|a| a.id != id);
            }
            shown.push(id);
        }
        shown
    }

    /// Was wir Peers gegenüber zugeben. Eine verborgene ist für sie unbekannt.
    pub fn offer(&self, id: &Hash) -> Option<&Transaction> {
        let aside = || self.aside.iter().find(|a| a.told && a.id == *id).map(|a| &a.step.tx);
        self.get(id).filter(|_| !self.hidden.contains(id)).or_else(aside)
    }

    pub fn get(&self, id: &Hash) -> Option<&Transaction> {
        self.txs.get(id).map(|p| &p.tx)
    }

    pub fn fee(&self, id: &Hash) -> Option<u64> {
        self.txs.get(id).map(|p| p.fee)
    }

    /// Ohne die verborgenen.
    pub fn ids(&self) -> Vec<Hash> {
        let aside = self.aside.iter().filter(|a| a.told && !self.txs.contains_key(&a.id)).map(|a| a.id);
        self.txs.keys().filter(|id| !self.hidden.contains(id)).copied().chain(aside).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.txs.is_empty() && self.aside.is_empty()
    }

    /// Was dieses Guthaben gerade ausgeben will, seine Gebühr und die Mindestgebühr dafür. Liegt daneben ein eigener Schritt,
    /// der das Wartende überbietet, dann er: Hinter Tor liegt er dort nur, bis er zurückkommt, und wir böten sonst gegen
    /// etwas, das wir längst geschlagen haben.
    pub fn spender(&self, at: &OutPoint) -> Option<(&Transaction, u64, u64)> {
        let ours = self.aside.iter().rev().find(|a| a.step.tx.inputs.contains(at) && self.wins(a)).map(|a| &a.step);
        let p = ours.or_else(|| self.txs.get(self.spent.get(at)?))?;
        Some((&p.tx, p.fee, p.weight() as u64 * MIN_FEE_PER_BYTE))
    }

    pub fn is_spent(&self, at: &OutPoint) -> bool {
        self.spent.contains_key(at) || self.aside.iter().any(|a| a.step.tx.inputs.contains(at))
    }

    pub fn transactions(&self) -> impl Iterator<Item = &Transaction> {
        self.txs.values().map(|p| &p.tx)
    }

    /// Füllt einen Block, beste Gebühr für den verbrauchten Platz zuerst. Liefert auch die Gebührensumme.
    pub fn select(&self) -> (Vec<Transaction>, u64) {
        let chosen = self.fill().0;
        (chosen.iter().map(|p| p.tx.clone()).collect(), chosen.iter().map(|p| p.fee).sum())
    }

    /// Was man bieten muss, um in den nächsten Block zu kommen.
    pub fn rate(&self) -> u64 {
        self.fill().1.map_or(CALM, |p| above(p.fee.into(), p.weight()))
    }

    /// Zahlungen für einen Block. Wird er voll, dazu die beste, die man überbieten müsste.
    fn fill(&self) -> (Vec<&Pending>, Option<&Pending>) {
        // In unserem Block stünde von einer verborgenen, von wem sie ist.
        let mut all: Vec<_> = self.txs.iter().filter(|(id, _)| !self.hidden.contains(id)).collect();
        all.sort_by(|(ia, a), (ib, b)| b.compare(a).then(ia.cmp(ib)));
        let (mut room, mut chosen, mut missed) = (MAX_BLOCK_SIZE - RESERVED, vec![], None);
        // Ein Guthaben braucht die Coinbase.
        let mut coins = MAX_NEW_COINS - 1;
        for (_, p) in all {
            let (used, made) = (p.tx.inputs.len(), p.tx.outputs.len());
            if p.size <= room && made <= coins + used {
                room -= p.size;
                coins = coins + used - made;
                chosen.push(p);
            } else {
                missed = missed.or(Some(p));
            }
        }
        let full = room < SPARE_ROOM || coins < SPARE_COINS;
        let rival = missed.or(chosen.last().copied()).filter(|_| full);
        (chosen, rival)
    }
}
