//! Prüft und erzeugt Unterschriften auf Zuruf, zum Vergleich mit einer fremden Umsetzung.
//! Benutzt von tools/signaturen.py.

use marbles::crypto::{Hash, KeyPair, verify};
use std::io::BufRead;

fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("Eingabe");
        let words: Vec<_> = line.split(' ').collect();
        let raw = |i: usize| hex::decode(words[i]).expect("Hex");
        let fixed = |i: usize| -> [u8; 32] { raw(i).try_into().expect("32 Bytes") };
        let scheme: u8 = words[1].parse().expect("Verfahren");
        match words[0] {
            "verify" => println!("{}", u8::from(verify(scheme, &raw(2), &Hash(fixed(3)), &raw(4)))),
            _ => {
                let key = if scheme == 1 { KeyPair::ml_dsa(&fixed(2)) } else { KeyPair::slh_dsa(&fixed(2)) };
                println!("{} {}", hex::encode(&key.public), hex::encode(key.sign(&Hash(fixed(3))).expect("unterschreiben")));
            }
        }
    }
}
