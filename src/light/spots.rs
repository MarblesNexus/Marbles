//! Ein einzelnes Guthaben verfolgen, wenn seine Adresse überfüllt ist.
//!
//! Eine Node beweist immer nur alles, was auf einer Adresse liegt. Die Adresse eines Kanals kennt auch der andere, und
//! mit Tausenden Kleinstbeträgen passt der Beweis in keine Antwort mehr. Dann lesen wir die Blöcke selbst: wo das
//! Guthaben ankam und ob es jemand ausgegeben hat. Damit das kurz bleibt, merken wir uns auf der Platte, bis zu welchem
//! Block wir Bescheid wissen.

use crate::codec::Reader;
use crate::coins::{Utxo, point_bytes, read_point};
use crate::crypto::{Hash, tagged_hash};
use crate::types::{Block, OutPoint};
use std::collections::HashMap;

/// So weit zurück merken wir uns Zwischenstände, die letzten `CLOSE` Blöcke lückenlos, davor jeden zehnten.
const FAR: u64 = 100;
const CLOSE: u64 = 10;
/// Fragt so viele Blöcke lang (90 Tage) niemand nach einem Guthaben, vergessen wir es.
const KEEP: u64 = 90 * 1440;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    /// Noch nicht gefunden. Vielleicht liegt es weiter zurück, als wir gelesen haben.
    Unsure,
    Absent,
    There(Utxo),
}

/// Was nach diesem Block galt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mark {
    height: u64,
    id: Hash,
    state: State,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Spot(Vec<Mark>);

impl Spot {
    /// Bis hierher wissen wir Bescheid.
    pub fn last(&self) -> Option<(u64, Hash)> {
        self.0.last().map(|m| (m.height, m.id))
    }

    /// Der Stand nach genau diesem Block.
    pub fn at(&self, tip: (u64, Hash)) -> State {
        self.0.last().filter(|m| (m.height, m.id) == tip).map_or(State::Unsure, |m| m.state)
    }

    /// Der letzte Block gehört nicht mehr zur Kette. Es gilt wieder, was davor war.
    pub fn back(&mut self) {
        self.0.pop();
    }

    pub fn note(&mut self, (height, id): (u64, Hash), state: State) {
        while self.0.last().is_some_and(|m| m.height >= height) {
            self.0.pop();
        }
        self.0.push(Mark { height, id, state });
        // Der jüngste von den ganz alten bleibt immer, sonst fingen wir nach einer langen Pause von vorn an.
        let oldest = self.0.iter().rposition(|m| m.height + FAR < height).unwrap_or(0);
        self.0.drain(..oldest);
        let mut first = true;
        self.0.retain(|m| std::mem::take(&mut first) || m.height + CLOSE > height || m.height % CLOSE == 0);
    }

    /// Trägt den nächsten Block ein. `ids`: die Kennungen seiner Zahlungen.
    pub fn read(&mut self, at: &OutPoint, block: &Block, ids: &[Hash]) {
        let mut state = self.0.last().map_or(State::Unsure, |m| m.state);
        for (i, (tx, id)) in block.txs.iter().zip(ids).enumerate() {
            if *id == at.txid
                && let Some(output) = tx.outputs.get(at.index as usize)
            {
                state = State::There(Utxo { output: *output, height: block.header.height, clock: block.header.clock, coinbase: i == 0 });
            }
            if tx.inputs.contains(at) {
                state = State::Absent;
            }
        }
        self.note((block.header.height, block.header.id()), state);
    }
}

pub(super) type Spots = HashMap<OutPoint, Spot>;

fn checksum(data: &[u8]) -> Hash {
    tagged_hash("marbles/light-spots", &[data])
}

pub(super) fn encode(spots: &Spots, genesis: &Hash) -> Vec<u8> {
    let mut b = genesis.0.to_vec();
    for (at, spot) in spots {
        b.extend(point_bytes(at));
        b.extend((spot.0.len() as u32).to_le_bytes());
        for m in &spot.0 {
            b.extend(m.height.to_le_bytes());
            b.extend(m.id.0);
            match m.state {
                State::Unsure => b.push(0),
                State::Absent => b.push(1),
                State::There(utxo) => {
                    b.push(2);
                    b.extend(utxo.encode());
                }
            }
        }
    }
    b.extend(checksum(&b).0);
    b
}

/// `None`: beschädigt oder aus einem anderen Netz. Dann suchen wir eben neu.
pub(super) fn decode(data: &[u8], genesis: &Hash) -> Option<Spots> {
    let (body, sum) = data.split_last_chunk::<32>()?;
    let mut r = Reader::new(body);
    if checksum(body).0 != *sum || r.array::<32>().ok()? != genesis.0 {
        return None;
    }
    let mut spots = Spots::new();
    while !r.is_empty() {
        let at = read_point(&mut r).ok()?;
        let mut marks = vec![];
        for _ in 0..r.count(41).ok()? {
            let (height, id) = (r.u64().ok()?, Hash(r.array().ok()?));
            let state = match r.u8().ok()? {
                0 => State::Unsure,
                1 => State::Absent,
                2 => State::There(Utxo::read(&mut r).ok()?),
                _ => return None,
            };
            marks.push(Mark { height, id, state });
        }
        spots.insert(at, Spot(marks));
    }
    Some(spots)
}

pub(super) fn tidy(spots: &mut Spots, height: u64) {
    spots.retain(|_, spot| spot.last().is_some_and(|(last, _)| last + KEEP > height));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Params;
    use crate::types::{Transaction, TxOutput};
    use crate::wallet::Wallet;

    fn id(n: u64) -> Hash {
        tagged_hash("test", &[&n.to_le_bytes()])
    }

    fn there(spot: &Spot, height: u64, id: Hash) -> bool {
        matches!(spot.at((height, id)), State::There(_))
    }

    /// Wie immer steht vorn die Belohnung.
    fn block(height: u64, mut txs: Vec<Transaction>) -> (Block, Vec<Hash>) {
        txs.insert(0, Transaction::coinbase(height, 1, Wallet::from_seed(&[7; 32]).address()));
        let header = crate::types::Header { height, clock: height, ..Block::genesis(&Params::regtest()).header };
        let ids = txs.iter().map(Transaction::txid).collect();
        (Block { header, txs }, ids)
    }

    /// Ankommen, liegen bleiben, ausgegeben werden, und jedes Mal wieder zurück.
    #[test]
    fn a_coin_is_followed_through_blocks_and_back() {
        let to = Wallet::from_seed(&[7; 32]).address();
        let pay = Transaction { version: 1, height: 0, inputs: vec![OutPoint { txid: id(1), index: 0 }], outputs: vec![TxOutput { amount: 5, to }; 2], unlocks: vec![] };
        let at = OutPoint { txid: pay.txid(), index: 1 };
        let spend = Transaction { inputs: vec![OutPoint { txid: id(2), index: 0 }, at], ..pay.clone() };
        let mut spot = Spot::default();
        let mut tips = vec![];
        for (height, txs) in [(3, vec![]), (4, vec![pay.clone()]), (5, vec![]), (6, vec![spend.clone()])] {
            let (block, ids) = block(height, txs);
            spot.read(&at, &block, &ids);
            tips.push((height, block.header.id()));
        }
        assert_eq!(spot.at(tips[3]), State::Absent, "auch als zweites Guthaben einer Zahlung");
        assert_eq!(spot.at(tips[2]), State::Unsure, "gilt nur für den neuesten Block");
        spot.back();
        assert_eq!(spot.at(tips[2]), State::There(Utxo { output: pay.outputs[1], height: 4, clock: 4, coinbase: false }));
        spot.back();
        spot.back();
        assert_eq!(spot.at(tips[0]), State::Unsure, "vor der Zahlung wissen wir nichts");
        // Kommt es und geht es im selben Block, ist es weg.
        let (both, ids) = block(4, vec![pay, spend]);
        spot.read(&at, &both, &ids);
        assert_eq!(spot.at((4, both.header.id())), State::Absent);
    }

    /// Nach einer langen Pause führt ein ersetzter Block nicht bis ganz an den Anfang zurück.
    #[test]
    fn old_marks_thin_out_but_one_always_stays() {
        let to = Wallet::from_seed(&[7; 32]).address();
        let coin = State::There(Utxo { output: TxOutput { amount: 5, to }, height: 7, clock: 7, coinbase: false });
        let mut spot = Spot::default();
        (1..=1000).for_each(|n| spot.note((n, id(n)), coin));
        spot.note((5000, id(5000)), State::Absent);
        spot.back();
        assert!(there(&spot, 1000, id(1000)));
        (5001..=5300).for_each(|n| spot.note((n, id(n)), coin));
        assert!(spot.0.len() < 30, "{}", spot.0.len());
        for n in (5291..=5300).rev() {
            assert!(there(&spot, n, id(n)));
            spot.back();
        }
        assert!(there(&spot, 5290, id(5290)));
        (0..30).for_each(|_| spot.back());
        assert_eq!(spot.last(), None);
    }

    #[test]
    fn the_file_survives_nothing_but_itself() {
        let to = Wallet::from_seed(&[7; 32]).address();
        let mut spots = Spots::new();
        for (n, state) in [(1, State::Unsure), (2, State::Absent), (3, State::There(Utxo { output: TxOutput { amount: 5, to }, height: 7, clock: 8, coinbase: true }))] {
            let spot: &mut Spot = spots.entry(OutPoint { txid: id(n), index: 3 }).or_default();
            spot.note((n, id(n)), State::Absent);
            spot.note((n + 1, id(n + 1)), state);
        }
        let raw = encode(&spots, &id(0));
        assert_eq!(decode(&raw, &id(0)), Some(spots.clone()));
        assert_eq!(decode(&raw, &id(9)), None, "anderes Netz");
        assert_eq!(decode(&raw[..raw.len() - 1], &id(0)), None);
        for at in 0..raw.len() {
            let mut bad = raw.clone();
            bad[at] ^= 1;
            assert_eq!(decode(&bad, &id(0)), None);
        }
        tidy(&mut spots, KEEP + 3);
        assert_eq!(spots.len(), 1, "nur das jüngste ist noch keine 90 Tage alt");
    }
}
