//! Gemeinsames für die Zufallstests.
#![allow(dead_code)]

use marbles::crypto::tagged_hash;

/// Reproduzierbarer Zufall.
pub struct Dice([u8; 32]);
impl Dice {
    pub fn new(name: &str, n: usize) -> Self {
        // Mit MARBLES_DICE=beliebig fällt alles anders, mit demselben Wort wieder gleich.
        let other = std::env::var("MARBLES_DICE").unwrap_or_default();
        Dice(tagged_hash("dice", &[name.as_bytes(), &n.to_le_bytes(), other.as_bytes()]).0)
    }
    pub fn roll(&mut self, below: usize) -> usize {
        self.0 = tagged_hash("dice", &[&self.0]).0;
        (u64::from_le_bytes(self.0[..8].try_into().unwrap()) % below.max(1) as u64) as usize
    }
    /// Beschädigt Daten so, wie es ein Angreifer oder eine kaputte Platte täte.
    pub fn damage(&mut self, data: &[u8]) -> Vec<u8> {
        let mut d = data.to_vec();
        for _ in 0..=self.roll(3) {
            let at = self.roll(d.len());
            match self.roll(6) {
                0 if !d.is_empty() => d[at] ^= 1 << self.roll(8),
                1 if !d.is_empty() => d[at] = [0, 1, 2, 0x7f, 0x80, 0xff][self.roll(6)],
                2 => d.truncate(at),
                3 => d.splice(at..at, [self.roll(256) as u8]).for_each(drop),
                4 if d.len() >= at + 4 => {
                    let n = [u32::MAX, 0, 1 << 31, 500, 1001][self.roll(5)];
                    d[at..at + 4].copy_from_slice(&n.to_le_bytes());
                }
                _ => {
                    // Ein Stück von woanders.
                    let (from, len) = (self.roll(d.len()), self.roll(40));
                    let piece: Vec<_> = d.iter().skip(from).take(len).copied().collect();
                    let end = (at + piece.len()).min(d.len());
                    d.splice(at.min(end)..end, piece).for_each(drop);
                }
            }
        }
        d
    }
}

pub fn rounds(normal: usize) -> usize {
    normal * std::env::var("MARBLES_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(1)
}
