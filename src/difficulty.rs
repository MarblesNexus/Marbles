//! Schwierigkeit: Prüfung und Anpassung nach jedem Block (ASERT).
//!
//! Gerechnet wird gegen einen festen Zeitplan ab Block 1: Je `HALF_LIFE` Sekunden
//! Rückstand halbiert sich die Schwierigkeit, je so viel Vorsprung verdoppelt sie
//! sich. Falsche Zeitstempel wirken dadurch nur, bis ein ehrlicher Block kommt.
//! Vergleich mit einem Schnitt über die letzten Blöcke: `sim/difficulty.py`.

use crate::crypto::Hash;
use crate::params::{HALF_LIFE, Params};

/// Erfüllt `hash` die Schwierigkeit? Also: hash * difficulty < 2^256.
pub fn meets(hash: &Hash, difficulty: u64) -> bool {
    let mut carry: u128 = 0;
    for limb in hash.0.rchunks(8) {
        let limb = u64::from_be_bytes(limb.try_into().expect("8 Bytes"));
        carry = (u128::from(limb) * u128::from(difficulty) + carry) >> 64;
    }
    difficulty > 0 && carry == 0
}

/// Schwierigkeit des Blocks nach `height`, der den Zeitstempel `time` trägt.
/// `start` ist der Zeitstempel von Block 1.
pub fn next(params: &Params, start: u64, height: u64, time: u64) -> u64 {
    if params.fixed_difficulty || height == 0 {
        return params.initial_difficulty;
    }
    let planned = i128::from(height - 1) * i128::from(params.target_secs);
    let ahead = planned - (i128::from(time) - i128::from(start));
    // Exponent mit 16 Nachkommabits. Nur Ganzzahlen: Alle Nodes müssen exakt
    // dasselbe herausbekommen.
    let exponent = (ahead * 65536).div_euclid(i128::from(HALF_LIFE)).clamp(-(64 << 16), 64 << 16);
    let shift = exponent >> 16;
    let f = (exponent & 0xffff) as u128;
    // 2^x für 0 <= x < 1, Näherung aus aserti3-2d (Bitcoin Cash), Fehler < 0,013 %.
    let factor = 65536
        + ((195_766_423_245_049 * f + 971_821_376 * f * f + 5_127 * f * f * f + (1 << 47)) >> 48);
    let scaled = u128::from(params.initial_difficulty) * factor;
    let result = if shift >= 0 {
        // initial (64) + factor (17) + shift (64) Bits können 128 übersteigen.
        if scaled.leading_zeros() as i128 <= shift { u128::MAX } else { (scaled << shift) >> 16 }
    } else {
        scaled >> (16 - shift)
    };
    u64::try_from(result).unwrap_or(u64::MAX).max(params.min_difficulty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meets_boundaries() {
        assert!(meets(&Hash([0xff; 32]), 1));
        assert!(!meets(&Hash([0xff; 32]), 2));
        let mut half = [0; 32];
        half[0] = 0x80; // genau 2^255
        assert!(!meets(&Hash(half), 2));
        half = [0xff; 32];
        half[0] = 0x7f; // 2^255 - 1
        assert!(meets(&Hash(half), 2));
        assert!(!meets(&Hash([0; 32]), 0));
        assert!(meets(&Hash([0; 32]), u64::MAX));
    }

    #[test]
    fn follows_the_schedule() {
        let p = Params::testnet();
        let d = p.initial_difficulty;
        let at = |height: u64, elapsed: u64| next(&p, 1000, height, 1000 + elapsed);
        assert_eq!(next(&p, 0, 0, 0), d);
        assert_eq!(at(1, 0), d);
        assert_eq!(at(101, 6000), d); // genau im Plan
        assert_eq!(at(121, 0), 2 * d); // 2 h Vorsprung
        assert_eq!(at(1, HALF_LIFE), d / 2);
        assert_eq!(at(1, 10 * HALF_LIFE), p.min_difficulty);
        let root = at(61, 0) as f64 / d as f64; // 1 h Vorsprung: Wurzel 2
        assert!((root - 2f64.sqrt()).abs() < 0.001, "{root}");
        // Mehr Vorsprung bedeutet immer mindestens gleich viel Schwierigkeit.
        let mut last = 0;
        for h in 1..5000 {
            let now = at(h, 100_000);
            assert!(now >= last);
            last = now;
        }
    }

    #[test]
    fn extreme_input_does_not_panic() {
        let p = Params::testnet();
        assert_eq!(next(&p, 0, u64::MAX, 0), u64::MAX);
        assert_eq!(next(&p, 0, 1, u64::MAX), p.min_difficulty);
        assert!(next(&p, u64::MAX, 1, 0) >= p.min_difficulty);
    }
}
