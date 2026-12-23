//! Karten beim Vermittler: Wer an eine lange Adresse zahlen will, braucht den Schlüssel ihres Postfachs, siehe `mailbox`.
//! Er liegt beim Vermittler des Empfängers, verschlossen mit dem Geheimnis aus dem Text zum Weitergeben. Der Vermittler
//! kann also nicht nachsehen, zu welcher Adresse eine Karte gehört.
//!
//! Die Nummer einer Karte kennt jeder, der den Text einmal bekam. Ersetzen und auf eine andere Leitung umziehen darf sie
//! deshalb nur, wer das Eigentümergeheimnis vom ersten Ablegen zeigt. Endet der letzte Kanal des Kunden, bleibt die Nummer
//! noch ein Jahr reserviert.

use super::Bytes32;
use super::vault::Vault;
use crate::codec::{DecodeError, Reader};
use crate::crypto::{Hash, tagged_hash};
use crate::mailbox::{SEALED_CARD, number_of};
use std::collections::{HashMap, HashSet};

/// So viele Karten hat ein Kunde bei einem Vermittler.
pub const MAX_CARDS: usize = 64;
/// So viele passen in ein Paket.
pub const MAX_BUNDLE: usize = 12;

/// Eine Karte zum Ablegen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deposit {
    /// Vorläufer der Nummer, siehe `mailbox::stem`.
    pub stem: Bytes32,
    /// Eigentümergeheimnis. Für jeden Vermittler ein anderes, einem zweiten nützt es also nichts.
    pub owner: Bytes32,
    pub blob: Box<[u8; SEALED_CARD]>,
}

impl Deposit {
    pub const LEN: usize = 64 + SEALED_CARD;

    pub fn number(&self) -> Bytes32 {
        number_of(&self.stem)
    }

    pub fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.stem);
        b.extend(self.owner);
        b.extend(&self.blob[..]);
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(Deposit { stem: r.array()?, owner: r.array()?, blob: Box::new(r.array()?) })
    }
}

/// In der Ablage steht die Nummer nur als Hash, wie bei den Päckchen in `safe`.
fn place(number: &Bytes32) -> String {
    hex::encode(&tagged_hash("marbles/card-place", &[number]).0[..16])
}

fn proof(owner: &Bytes32) -> Hash {
    tagged_hash("marbles/card-owner", &[owner])
}

fn record(customer: &str, place: &str) -> String {
    format!("{customer}-{place}.card")
}

/// Inhalt eines Eintrags: Fingerabdruck des Eigentümergeheimnisses, seit wann der Kunde weg ist, wann sie kam, dahinter
/// die Karte.
fn entry(proof: &[u8], gone: u64, came: u64, blob: &[u8]) -> Vec<u8> {
    [proof, &gone.to_le_bytes(), &came.to_le_bytes(), blob].concat()
}

const HEAD: usize = 48;

fn number_at(data: &[u8], at: usize) -> u64 {
    data.get(at..at + 8).and_then(|b| b.try_into().ok()).map_or(0, u64::from_le_bytes)
}

/// Wo die Karten liegen. Den Inhalt liest erst, wer ihn braucht.
#[derive(Default)]
pub struct Cards {
    customers: HashMap<String, HashSet<String>>,
    places: HashMap<String, String>,
    /// Wann die letzte kam, siehe `entry`.
    last: u64,
    /// Kunden, die gegangen sind, und wann. Sonst läse ein großer Vermittler sie bei jedem Block neu von der Platte.
    gone: HashMap<String, u64>,
}

impl Cards {
    pub fn open(vault: &Vault) -> Result<Self, String> {
        let mut cards = Cards::default();
        for name in vault.names("card")? {
            if let Some((customer, place)) = name.split_once('-') {
                cards.note(customer, place);
            }
        }
        Ok(cards)
    }

    fn note(&mut self, customer: &str, place: &str) {
        self.customers.entry(customer.into()).or_default().insert(place.into());
        self.places.insert(place.into(), customer.into());
    }

    fn drop(&mut self, vault: &mut Vault, place: &str) {
        let Some(customer) = self.places.remove(place) else { return };
        vault.remove(&record(&customer, place));
        if let Some(own) = self.customers.get_mut(&customer) {
            own.remove(place);
            if own.is_empty() {
                self.customers.remove(&customer);
            }
        }
    }

    /// Welchem Kunden gehört diese Nummer?
    pub fn customer(&self, number: &Bytes32) -> Option<&str> {
        self.places.get(&place(number)).map(String::as_str)
    }

    /// `None`: Die Karte gibt es nicht, oder ihr Kunde ist gegangen.
    pub fn find(&self, vault: &Vault, number: &Bytes32) -> Option<Box<[u8; SEALED_CARD]>> {
        let place = place(number);
        let data = vault.get(&record(self.places.get(&place)?, &place)).ok()??;
        data.get(HEAD..)?.to_vec().try_into().ok().map(Box::new)
    }

    /// `false`: Die Nummer gehört jemand anderem. Hat der Kunde schon genug, geht dafür seine älteste. `now`: Uhrzeit.
    pub fn put(&mut self, vault: &mut Vault, customer: &str, new: &Deposit, now: u64) -> Result<bool, String> {
        let (place, proof) = (place(&new.number()), proof(&new.owner));
        let before = self.places.get(&place).cloned();
        if let Some(before) = &before {
            // Ist der Eintrag nicht zu lesen, gehört die Nummer im Zweifel weiter dem Ersten.
            if !vault.get(&record(before, &place))?.is_some_and(|data| data.starts_with(&proof.0)) {
                return Ok(false);
            }
        }
        if before.as_deref() != Some(customer) {
            if let Some(own) = self.customers.get(customer).filter(|own| own.len() >= MAX_CARDS) {
                let came = |place: &String| Ok((number_at(&vault.get(&record(customer, place))?.unwrap_or_default(), 40), place.clone()));
                let all = own.iter().map(came).collect::<Result<Vec<_>, String>>()?;
                let (_, oldest) = all.into_iter().min().expect("nicht leer");
                self.drop(vault, &oldest);
            }
            self.drop(vault, &place);
            self.note(customer, &place);
        }
        // Auch mehrere in derselben Sekunde behalten ihre Reihenfolge.
        self.last = (now << 16).max(self.last + 1);
        vault.put(&record(customer, &place), entry(&proof.0, 0, self.last, &new.blob[..]));
        Ok(true)
    }

    /// Von Kunden ohne Kanal bleibt nur die Nummer, und nach `keep` Schlägen der ruhigen Uhr auch die nicht mehr.
    pub fn tidy(&mut self, vault: &mut Vault, is_customer: impl Fn(&str) -> bool, clock: u64, keep: u64) -> Result<(), String> {
        self.gone.retain(|customer, _| !is_customer(customer));
        let is_waiting = |customer: &String| self.gone.get(customer).is_some_and(|since| clock <= since.saturating_add(keep));
        let gone = self.customers.iter().filter(|(customer, _)| !is_customer(customer) && !is_waiting(customer));
        let gone: Vec<_> = gone.flat_map(|(customer, own)| own.iter().map(|place| (customer.clone(), place.clone()))).collect();
        for (customer, place) in gone {
            let name = record(&customer, &place);
            let Some(data) = vault.get(&name)? else { continue };
            let since = number_at(&data, 32);
            // Der jüngste seiner Einträge entscheidet, wann wir wieder nachsehen. Früher als nötig fällt so keiner weg.
            let known = if data.len() > HEAD { clock.max(1) } else { since };
            self.gone.entry(customer).and_modify(|at| *at = known.max(*at)).or_insert(known);
            if data.len() > HEAD {
                vault.put(&name, entry(&data[..32], clock.max(1), number_at(&data, 40), &[]));
            } else if clock > since.saturating_add(keep) {
                self.drop(vault, &place);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(stem: u8, owner: u8, blob: u8) -> Deposit {
        Deposit { stem: [stem; 32], owner: [owner; 32], blob: Box::new([blob; SEALED_CARD]) }
    }

    fn at(stem: u8) -> Bytes32 {
        number_of(&[stem; 32])
    }

    #[test]
    fn a_number_belongs_to_whoever_came_first() {
        let dir = std::env::temp_dir().join(format!("marbles-cards-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut vault = Vault::open(&dir).unwrap();
        let v = &mut vault;
        let mut cards = Cards::open(v).unwrap();
        let found = |cards: &Cards, v: &Vault, n: u8| cards.find(v, &at(n)).map(|b| b[0]);
        assert_eq!(cards.put(v, "max", &card(1, 7, 1), 1), Ok(true));
        assert_eq!(cards.put(v, "max", &card(1, 7, 2), 1), Ok(true), "ersetzen");
        assert_eq!(cards.put(v, "eve", &card(1, 8, 3), 1), Ok(false), "fremdes Geheimnis");
        assert_eq!(cards.put(v, "max", &card(1, 8, 3), 1), Ok(false), "auch auf derselben Leitung");
        assert_eq!((found(&cards, v, 1), found(&cards, v, 2)), (Some(2), None));
        v.commit().unwrap();

        // Nach einem Neustart ist alles noch da. Umziehen geht mit dem Geheimnis.
        let mut cards = Cards::open(v).unwrap();
        assert_eq!((cards.customer(&at(1)), found(&cards, v, 1)), (Some("max"), Some(2)));
        assert_eq!(cards.put(v, "neu", &card(1, 7, 4), 1), Ok(true));
        v.commit().unwrap();
        assert_eq!((cards.customer(&at(1)), cards.customers.len(), v.names("card").unwrap().len()), (Some("neu"), 1, 1));

        // Kein Kanal mehr: Die Karte ist weg, die Nummer bleibt reserviert.
        cards.tidy(v, |_| true, 100, 50).unwrap();
        assert_eq!(found(&cards, v, 1), Some(4));
        cards.tidy(v, |_| false, 100, 50).unwrap();
        assert_eq!((found(&cards, v, 1), cards.put(v, "eve", &card(1, 8, 5), 1)), (None, Ok(false)));
        cards.tidy(v, |_| false, 150, 50).unwrap();
        assert_eq!(cards.put(v, "eve", &card(1, 8, 5), 1), Ok(false));
        assert_eq!(cards.put(v, "max", &card(1, 7, 6), 1), Ok(true), "er kommt zurück");
        cards.tidy(v, |_| false, 160, 50).unwrap();
        cards.tidy(v, |_| false, 211, 50).unwrap();
        v.commit().unwrap();
        assert_eq!((cards.places.len(), v.names("card").unwrap().len()), (0, 0));
        assert_eq!(cards.put(v, "eve", &card(1, 8, 5), 1), Ok(true));
        drop(vault);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Zwei Geräte mit denselben Wörtern, jedes mit eigenem Kanal: Beide rechnen dasselbe Eigentümergeheimnis aus.
    #[test]
    fn two_devices_share_a_number_for_good() {
        let dir = std::env::temp_dir().join(format!("marbles-cards-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut vault = Vault::open(&dir).unwrap();
        let mut cards = Cards::open(&vault).unwrap();
        for turn in 0..200u8 {
            let device = ["pc", "handy"][usize::from(turn % 2)];
            assert_eq!(cards.put(&mut vault, device, &card(1, 7, turn), 5), Ok(true));
            assert_eq!((cards.find(&vault, &at(1)).map(|b| b[0]), cards.customer(&at(1))), (Some(turn), Some(device)));
        }
        vault.commit().unwrap();
        assert_eq!((cards.places.len(), cards.customers.len(), vault.names("card").unwrap().len()), (1, 1, 1));
        drop(vault);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nobody_fills_the_shelf() {
        let dir = std::env::temp_dir().join(format!("marbles-cards-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut vault = Vault::open(&dir).unwrap();
        let mut cards = Cards::default();
        assert_eq!(cards.put(&mut vault, "eve", &card(200, 7, 1), 5), Ok(true));
        for n in 0..MAX_CARDS as u8 {
            assert_eq!(cards.put(&mut vault, "max", &card(n, 7, 1), 5), Ok(true));
        }
        assert_eq!(cards.put(&mut vault, "max", &card(0, 7, 2), 5), Ok(true), "erneuert");
        for n in 100..103 {
            assert_eq!(cards.put(&mut vault, "max", &card(n, 7, 1), 5), Ok(true));
        }
        assert_eq!(cards.customers["max"].len(), MAX_CARDS);
        let gone: Vec<_> = (0..MAX_CARDS as u8).filter(|n| cards.customer(&at(*n)).is_none()).collect();
        assert_eq!(gone, [1, 2, 3], "die ältesten, nicht die erneuerte");
        assert_eq!(cards.customer(&at(200)), Some("eve"), "nur eigene");
        drop(vault);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
