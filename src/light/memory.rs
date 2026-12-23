//! Was sich die leichte Wallet merkt, samt Verlauf.
//!
//! Den Verlauf erzählt uns niemand: Er entsteht aus den geprüften Guthaben, die von Mal zu
//! Mal dazukommen, und den eigenen Zahlungen. Nach dem Wiederherstellen fehlt deshalb, was
//! schon vorher ausgegeben war.

use crate::activity::Line;
use crate::book::Book;
use crate::chain::Utxo;
use crate::codec::{DecodeError, Reader};
use crate::coins::{point_bytes, read_point};
use crate::crypto::{Address, Hash};
use crate::params::Params;
use crate::types::{Header, OutPoint, TX_OVERHEAD, Transaction};
use std::collections::{HashMap, HashSet};

const STATE_VERSION: u8 = 3;
/// Tiefer wird keine Zahlung mehr rückgängig gemacht, ihre Unterschriften dürfen weg.
const FINAL: u64 = 1440;

pub(super) struct Coin {
    pub at: OutPoint,
    pub utxo: Utxo,
    /// Zeitstempel seines Blocks, 0: noch nicht erfragt.
    pub time: u64,
    /// Von uns ausgegeben, in einem Block.
    pub spent: bool,
}

pub(super) struct Payment {
    /// Alle Fassungen mit ihrer Gebühr, die neueste zuletzt. Welche in einen Block kommt,
    /// entscheidet der Miner.
    pub versions: Vec<(Transaction, u64)>,
    /// 0: wartet noch.
    pub height: u64,
    pub time: u64,
}

impl Payment {
    pub fn newest(&self) -> &(Transaction, u64) {
        self.versions.last().expect("nie leer")
    }
}

#[derive(Default)]
pub(super) struct Memory {
    /// Größte Arbeit, die wir je geprüft haben. Weniger zeigt nur, wer veraltet ist
    /// oder uns etwas vorenthält.
    pub work: u128,
    /// Spitze der zuletzt geprüften Kette.
    pub tip: Hash,
    pub height: u64,
    pub clock: u64,
    pub tip_time: u64,
    /// Der ganze Adressvorrat wurde schon einmal abgefragt.
    pub searched: bool,
    pub coins: Vec<Coin>,
    pub payments: Vec<Payment>,
}

impl Memory {
    pub fn read(data: &[u8], genesis: &Hash) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let version = r.u8()?;
        if version > STATE_VERSION {
            return Err(DecodeError);
        }
        // Ein früheres Testnetz oder eine ältere Fassung: Alles lässt sich neu erfragen.
        if version < STATE_VERSION || r.array()? != genesis.0 {
            return Ok(Memory::default());
        }
        let mut m = Memory {
            work: u128::from_le_bytes(r.array()?),
            tip: Hash(r.array()?),
            height: r.u64()?,
            clock: r.u64()?,
            tip_time: r.u64()?,
            searched: r.u8()? == 1,
            ..Memory::default()
        };
        for _ in 0..r.count(36)? {
            m.coins.push(Coin { at: read_point(&mut r)?, utxo: Utxo::read(&mut r)?, time: r.u64()?, spent: r.u8()? == 1 });
        }
        for _ in 0..r.count(TX_OVERHEAD)? {
            let (height, time) = (r.u64()?, r.u64()?);
            let versions = (0..r.count(TX_OVERHEAD)?).map(|_| Ok((Transaction::read(&mut r)?, r.u64()?))).collect::<Result<Vec<_>, _>>()?;
            if versions.is_empty() {
                return Err(DecodeError);
            }
            m.payments.push(Payment { versions, height, time });
        }
        r.finish()?;
        Ok(m)
    }

    pub fn encode(&self, genesis: &Hash) -> Vec<u8> {
        let mut b = vec![STATE_VERSION];
        b.extend(genesis.0);
        b.extend(self.work.to_le_bytes());
        b.extend(self.tip.0);
        b.extend(self.height.to_le_bytes());
        b.extend(self.clock.to_le_bytes());
        b.extend(self.tip_time.to_le_bytes());
        b.push(u8::from(self.searched));
        b.extend((self.coins.len() as u32).to_le_bytes());
        for c in &self.coins {
            b.extend(point_bytes(&c.at));
            b.extend(c.utxo.encode());
            b.extend(c.time.to_le_bytes());
            b.push(u8::from(c.spent));
        }
        b.extend((self.payments.len() as u32).to_le_bytes());
        for p in &self.payments {
            b.extend(p.height.to_le_bytes());
            b.extend(p.time.to_le_bytes());
            b.extend((p.versions.len() as u32).to_le_bytes());
            for (tx, fee) in &p.versions {
                b.extend(tx.encode());
                b.extend(fee.to_le_bytes());
            }
        }
        b
    }

    /// Übernimmt geprüfte Guthaben. `found` ist alles, was uns gerade gehört.
    pub fn adopt(&mut self, tip: &Header, work: u128, found: Vec<(OutPoint, Utxo)>, book: &Book) {
        let found: HashMap<_, _> = found.into_iter().collect();
        let own = |tx: &Transaction| -> Vec<OutPoint> {
            let txid = tx.txid();
            let ours = (0..).zip(&tx.outputs).filter(|(_, o)| book.find(&o.to).is_some());
            ours.map(|(index, _)| OutPoint { txid, index }).collect()
        };
        self.payments.retain_mut(|p| {
            if p.height > 0 {
                // Nach einer Umschreibung sind die ausgegebenen Guthaben wieder da.
                if tip.height < p.height + FINAL && p.newest().0.inputs.iter().any(|at| found.contains_key(at)) {
                    (p.height, p.time) = (0, 0);
                }
                return true;
            }
            if p.newest().0.inputs.iter().all(|at| found.contains_key(at)) {
                return true;
            }
            // Die Guthaben sind weg, also steht eine der Fassungen in einem Block. Welche,
            // verrät das Wechselgeld.
            let seen = p.versions.iter().position(|(tx, _)| own(tx).iter().any(|at| found.contains_key(at)));
            let (i, height) = match seen {
                Some(i) => {
                    let at = own(&p.versions[i].0).into_iter().find_map(|at| found.get(&at));
                    (i, at.expect("eben gefunden").height)
                }
                None if own(&p.newest().0).is_empty() => (p.versions.len() - 1, tip.height),
                // Jemand mit denselben 24 Wörtern war schneller.
                None => return false,
            };
            p.versions = vec![p.versions.swap_remove(i)];
            (p.height, p.time) = (height, 0);
            true
        });
        let done = self.payments.iter().filter(|p| p.height > 0);
        let spent: HashSet<_> = done.flat_map(|p| &p.newest().0.inputs).copied().collect();
        self.coins.retain_mut(|c| {
            let now = found.get(&c.at);
            if let Some(utxo) = now
                && utxo.height != c.utxo.height
            {
                (c.utxo, c.time) = (*utxo, 0);
            }
            c.spent = now.is_none();
            now.is_some() || spent.contains(&c.at)
        });
        let known: HashSet<_> = self.coins.iter().map(|c| c.at).collect();
        let new = found.into_iter().filter(|(at, _)| !known.contains(at));
        self.coins.extend(new.map(|(at, utxo)| Coin { at, utxo, time: 0, spent: false }));
        for p in &mut self.payments {
            if p.height > 0 && p.height + FINAL <= tip.height {
                p.versions.iter_mut().for_each(|(tx, _)| tx.unlocks.clear());
            }
        }
        (self.work, self.tip, self.height, self.clock, self.tip_time, self.searched) = (work, tip.id(), tip.height, tip.clock, tip.time, true);
    }

    /// Was wir von Adressen schon wissen, die gerade niemand vollständig zeigen kann. Ohne
    /// Guthaben, die eine eigene Zahlung ausgab: Das zeigt ihr Wechselgeld in `found`.
    pub fn kept(&self, crowded: &[Address], found: &[(OutPoint, Utxo)]) -> Vec<(OutPoint, Utxo)> {
        let seen: HashSet<_> = found.iter().map(|(at, _)| at.txid).collect();
        let paid = self.payments.iter().flat_map(|p| &p.versions).filter(|(tx, _)| seen.contains(&tx.txid()));
        let gone: HashSet<_> = paid.flat_map(|(tx, _)| &tx.inputs).collect();
        let ours = self.coins.iter().filter(|c| !c.spent && crowded.contains(&c.utxo.output.to) && !gone.contains(&c.at));
        ours.map(|c| (c.at, c.utxo)).collect()
    }

    /// Höhen, zu denen der Zeitstempel fehlt, die neuesten zuerst.
    pub fn missing_times(&self) -> Vec<u64> {
        let coins = self.coins.iter().filter(|c| c.time == 0).map(|c| c.utxo.height);
        let mut all: Vec<_> = coins.chain(self.payments.iter().filter(|p| p.height > 0 && p.time == 0).map(|p| p.height)).collect();
        all.sort_unstable_by(|a, b| b.cmp(a));
        all.dedup();
        all
    }

    pub fn set_time(&mut self, height: u64, time: u64) {
        self.coins.iter_mut().filter(|c| c.utxo.height == height).for_each(|c| c.time = time);
        self.payments.iter_mut().filter(|p| p.height == height).for_each(|p| p.time = time);
    }

    pub fn waiting(&self) -> impl Iterator<Item = &Payment> {
        self.payments.iter().filter(|p| p.height == 0)
    }

    /// Merkt sich eine eigene Zahlung. Gibt sie dieselben Guthaben aus wie eine wartende,
    /// ist sie deren neue Fassung.
    pub fn pay(&mut self, tx: Transaction, fee: u64) {
        // Nur noch einmal verschickt.
        if self.payments.iter().any(|p| p.versions.iter().any(|(t, _)| t.txid() == tx.txid())) {
            return;
        }
        let old = self.payments.iter_mut().find(|p| p.height == 0 && p.newest().0.inputs.iter().any(|at| tx.inputs.contains(at)));
        match old {
            Some(p) => p.versions.push((tx, fee)),
            None => self.payments.push(Payment { versions: vec![(tx, fee)], height: 0, time: 0 }),
        }
    }

    /// Was uns eine fremde Zahlung bringt, die noch in keinem Block steht. 0 auch dann, wenn
    /// wir sie schon kennen oder sie von uns selbst kommt, etwa von einem zweiten Gerät.
    pub fn announced(&self, tx: &Transaction, book: &Book) -> u64 {
        let id = tx.txid();
        let own = self.coins.iter().any(|c| c.at.txid == id || tx.inputs.contains(&c.at))
            || self.payments.iter().any(|p| p.versions.iter().any(|(t, _)| t.txid() == id));
        if own { 0 } else { tx.outputs.iter().filter(|o| book.find(&o.to).is_some()).map(|o| o.amount).sum() }
    }

    /// Der Verlauf, Wartendes zuerst, dann das Neueste.
    pub fn lines(&self, book: &Book, params: &Params) -> Vec<Line> {
        // Noch nicht erfragte Zeiten schätzen wir aus dem Abstand zur Spitze.
        let time = |height: u64, time: u64| match time {
            0 => self.tip_time.saturating_sub(self.height.saturating_sub(height) * params.target_secs),
            time => time,
        };
        let mut lines = vec![];
        let mut own = HashSet::new();
        for p in &self.payments {
            let (tx, fee) = p.newest();
            let txid = tx.txid();
            own.insert(txid);
            let sum = |ours: bool| tx.outputs.iter().filter(|o| book.find(&o.to).is_some() == ours).map(|o| o.amount).sum();
            let (kind, amount) = match sum(false) {
                0 => ("self", sum(true)),
                sent => ("out", sent),
            };
            lines.push(Line { kind, height: p.height, time: time(p.height, p.time), amount, fee: *fee, txid });
        }
        let mut incoming: HashMap<Hash, Line> = HashMap::new();
        for c in self.coins.iter().filter(|c| !own.contains(&c.at.txid)) {
            let kind = if c.utxo.coinbase { "mined" } else { "in" };
            let new = Line { kind, height: c.utxo.height, time: time(c.utxo.height, c.time), amount: 0, fee: 0, txid: c.at.txid };
            incoming.entry(c.at.txid).or_insert(new).amount += c.utxo.output.amount;
        }
        lines.extend(incoming.into_values());
        lines.sort_by_key(|l| std::cmp::Reverse((if l.height == 0 { u64::MAX } else { l.height }, l.txid.0)));
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Address;
    use crate::types::{TX_VERSION, TxOutput};

    /// Jeder abgeschnittene oder verfälschte Stand wird gelesen oder abgelehnt, nie stürzt es ab.
    #[test]
    fn stored_state_survives_and_damage_does_no_harm() {
        let genesis = Hash([7; 32]);
        let at = OutPoint { txid: Hash([1; 32]), index: 3 };
        let output = TxOutput { amount: 500, to: Address { version: 1, hash: [2; 32] } };
        let mut m = Memory { work: 99, height: 12, tip_time: 1000, searched: true, ..Memory::default() };
        m.coins.push(Coin { at, utxo: Utxo { output, height: 5, clock: 5, coinbase: true }, time: 77, spent: true });
        let tx = Transaction { version: TX_VERSION, height: 0, inputs: vec![at], outputs: vec![output], unlocks: vec![vec![1; 40]] };
        m.pay(tx.clone(), 10);
        m.pay(Transaction { outputs: vec![], ..tx }, 20);
        let good = m.encode(&genesis);
        let back = Memory::read(&good, &genesis).unwrap();
        assert_eq!(back.encode(&genesis), good);
        assert_eq!((back.payments.len(), back.payments[0].versions.len(), back.coins[0].time), (1, 2, 77));
        for len in 0..good.len() {
            assert!(Memory::read(&good[..len], &genesis).is_err(), "{len}");
        }
        for i in 0..good.len() {
            for bit in 0..8 {
                let mut bad = good.clone();
                bad[i] ^= 1 << bit;
                let _ = Memory::read(&bad, &genesis);
            }
        }
        // Aus einem anderen Netz zählt nichts davon.
        assert!(Memory::read(&good, &Hash([8; 32])).unwrap().coins.is_empty());
    }
}
