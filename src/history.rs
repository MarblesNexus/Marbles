//! Fingerabdruck aller bisherigen Blöcke (Merkle Mountain Range).
//!
//! Jeder Block-Kopf enthält die Wurzel über alle Vorgänger samt ihrer Arbeit. Damit
//! lässt sich mit wenigen Hashes beweisen, dass ein Block zu einer Kette gehört.

use crate::codec::{DecodeError, Reader};
use crate::crypto::{Hash, tagged_hash};

/// `levels[k][i]` fasst die Blätter `i << k` bis `(i + 1) << k` zusammen. Es gibt
/// nur vollständige Knoten, deshalb genügt zum Zurücknehmen einfaches Abschneiden.
#[derive(Default)]
pub struct History {
    levels: Vec<Vec<Hash>>,
}

/// Beweis, dass Block `index` mit Gesamtarbeit `work` zu den ersten `count` gehört.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryProof {
    pub index: u64,
    pub count: u64,
    pub id: Hash,
    pub work: u128,
    /// Geschwister bis zum Gipfel, von unten nach oben.
    pub path: Vec<Hash>,
    /// Alle Gipfel, der größte zuerst.
    pub peaks: Vec<Hash>,
}

fn leaf(id: &Hash, work: u128) -> Hash {
    tagged_hash("marbles/history-leaf", &[&id.0, &work.to_le_bytes()])
}

fn node(l: &Hash, r: &Hash) -> Hash {
    tagged_hash("marbles/history-node", &[&l.0, &r.0])
}

fn root_of(count: u64, peaks: &[Hash]) -> Hash {
    let mut data = Vec::with_capacity(32 * peaks.len());
    peaks.iter().for_each(|p| data.extend(p.0));
    tagged_hash("marbles/history-root", &[&count.to_le_bytes(), &data])
}

/// Höhe des Gipfels über `index` und seine Position unter den Gipfeln.
fn peak_of(index: u64, count: u64) -> Option<(u32, usize)> {
    // Das höchste Bit, in dem sich beide unterscheiden, gehört zum passenden Gipfel.
    let level = (index < count).then(|| (index ^ count).ilog2())?;
    Some((level, (count >> level).count_ones() as usize - 1))
}

impl History {
    pub fn len(&self) -> u64 {
        self.levels.first().map_or(0, |l| l.len() as u64)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn push(&mut self, id: &Hash, work: u128) {
        let mut next = leaf(id, work);
        for k in 0.. {
            if self.levels.len() == k {
                self.levels.push(vec![]);
            }
            let level = &mut self.levels[k];
            level.push(next);
            let [.., l, r] = level.as_slice() else { return };
            if level.len() % 2 == 1 {
                return;
            }
            next = node(l, r);
        }
    }

    /// Behält nur die ersten `count` Blöcke.
    pub fn truncate(&mut self, count: u64) {
        for (k, level) in self.levels.iter_mut().enumerate() {
            level.truncate((count >> k) as usize);
        }
    }

    fn peaks(&self, count: u64) -> Vec<Hash> {
        (0..self.levels.len())
            .rev()
            .filter(|k| count >> k & 1 == 1)
            .map(|k| self.levels[k][(count >> k) as usize - 1])
            .collect()
    }

    pub fn root(&self) -> Hash {
        let count = self.len();
        root_of(count, &self.peaks(count))
    }

    /// Beweis für Block `index` gegen den Stand nach `count` Blöcken.
    pub fn prove(&self, index: u64, count: u64, id: Hash, work: u128) -> Option<HistoryProof> {
        if count > self.len() {
            return None;
        }
        let (height, _) = peak_of(index, count)?;
        let path = (0..height as usize).map(|k| self.levels[k][(index >> k) as usize ^ 1]).collect();
        Some(HistoryProof { index, count, id, work, path, peaks: self.peaks(count) })
    }
}

impl HistoryProof {
    pub(crate) fn write(&self, b: &mut Vec<u8>) {
        b.extend(self.index.to_le_bytes());
        b.extend(self.count.to_le_bytes());
        b.extend(self.id.0);
        b.extend(self.work.to_le_bytes());
        for list in [&self.path, &self.peaks] {
            b.extend((list.len() as u32).to_le_bytes());
            list.iter().for_each(|h| b.extend(h.0));
        }
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let (index, count) = (r.u64()?, r.u64()?);
        let (id, work) = (Hash(r.array()?), u128::from_le_bytes(r.array()?));
        let mut list = || (0..r.count(32)?).map(|_| Ok(Hash(r.array()?))).collect::<Result<Vec<_>, _>>();
        Ok(HistoryProof { index, count, id, work, path: list()?, peaks: list()? })
    }

    pub fn verify(&self, root: &Hash) -> bool {
        let Some((height, position)) = peak_of(self.index, self.count) else { return false };
        let mut at = leaf(&self.id, self.work);
        for (k, side) in self.path.iter().enumerate() {
            at = if self.index >> k.min(63) & 1 == 0 { node(&at, side) } else { node(side, &at) };
        }
        self.path.len() == height as usize
            && self.peaks.len() == self.count.count_ones() as usize
            && self.peaks[position] == at
            && root_of(self.count, &self.peaks) == *root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(i: u64) -> Hash {
        tagged_hash("test", &[&i.to_le_bytes()])
    }
    fn build(n: u64) -> History {
        let mut h = History::default();
        (0..n).for_each(|i| h.push(&id(i), u128::from(i) * 7));
        h
    }

    #[test]
    fn proofs_hold_for_every_block_and_every_state() {
        let full = build(70);
        for count in 1..=70 {
            let root = build(count).root();
            for i in 0..count {
                let proof = full.prove(i, count, id(i), u128::from(i) * 7).unwrap();
                assert!(proof.verify(&root), "{i}/{count}");
                let mut data = vec![];
                proof.write(&mut data);
                assert_eq!(HistoryProof::read(&mut Reader::new(&data)), Ok(proof.clone()));
                let mut bad = proof.clone();
                bad.work += 1;
                assert!(!bad.verify(&root));
                bad = proof.clone();
                bad.index ^= 1;
                assert!(!bad.verify(&root));
                bad = proof.clone();
                bad.count += 1;
                assert!(!bad.verify(&root));
                bad = proof;
                bad.path.push(root);
                assert!(!bad.verify(&root));
            }
            assert_eq!(full.prove(count, count, id(count), 0), None);
        }
        assert_eq!(full.prove(0, 71, id(0), 0), None);
    }

    #[test]
    fn truncate_is_the_inverse_of_push() {
        for keep in 0..40 {
            let mut h = build(40);
            h.truncate(keep);
            assert_eq!((h.len(), h.root()), (keep, build(keep).root()));
            (keep..40).for_each(|i| h.push(&id(i), u128::from(i) * 7));
            assert_eq!(h.root(), build(40).root());
        }
    }
}
