//! Kennungen aller eigenen Ein- und Auszahlungen für Marble Run, eine je Zeile.
//!
//! Die Oberflächen zeigen sie auch ohne Passwort nicht als Zahlungen. Und beschleunigen darf man eine
//! Einzahlung nicht: Sie bekäme eine neue Kennung, und der Kanal fände sein Geld nie.
//!
//! Es wird nur angehängt, denn Dienst und Oberfläche schreiben beide.

use crate::codec::Reader;
use crate::coins::{point_bytes, read_point};
use crate::contacts::replace;
use crate::types::OutPoint;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

const FILE: &str = "moves";

/// `dir`: Ordner der Sofortzahlungen.
pub fn all(dir: &Path) -> Result<Vec<String>, String> {
    match std::fs::read(dir.join(FILE)) {
        Ok(data) => Ok(String::from_utf8_lossy(&data).lines().filter(|l| !l.is_empty()).map(Into::into).collect()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("{}: {e}", dir.join(FILE).display())),
    }
}

/// Merkt sich, was davon noch nicht dasteht.
pub fn note(dir: &Path, ids: &[String]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let known = all(dir)?;
    let mut new: Vec<_> = ids.iter().filter(|id| !known.contains(id)).cloned().collect();
    // Eine Gruppe hat für alle Plätze dieselbe Einzahlung.
    new.dedup();
    if new.is_empty() {
        return Ok(());
    }
    // Vorn ein Zeilenende: Bis 0.7.2 endete die Datei ohne, und nach einem Stromausfall kann eine Zeile halb sein.
    let write = || {
        let mut file = OpenOptions::new().append(true).create(true).open(dir.join(FILE))?;
        file.write_all(format!("\n{}\n", new.join("\n")).as_bytes())?;
        file.sync_all()
    };
    write().map_err(|e: std::io::Error| format!("{}: {e}", dir.join(FILE).display()))
}

const PLEDGED: &str = "pledged";

/// Guthaben, die ein Auftrag aus `direct` festhält. Hier steht nur ein Merkzettel für alle, die `channels.db` nicht lesen
/// können: Fehlt er, geht höchstens ein Rückfall über die Kette nicht mehr. Doppelt zahlt deshalb niemand.
pub fn pledged(dir: &Path) -> HashSet<OutPoint> {
    let text = std::fs::read_to_string(dir.join(PLEDGED)).unwrap_or_default();
    let read = |line: &str| read_point(&mut Reader::new(&hex::decode(line).ok()?)).ok();
    text.lines().filter_map(read).collect()
}

pub fn pledge(dir: &Path, coins: &HashSet<OutPoint>) {
    if *coins != pledged(dir) {
        let text: String = coins.iter().map(|at| hex::encode(point_bytes(at)) + "\n").collect();
        let _ = replace(&dir.join(PLEDGED), text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_move_is_noted_once() {
        let dir = std::env::temp_dir().join(format!("marbles-moves-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(all(&dir), Ok(vec![]));
        // So sah die Datei bis 0.7.2 aus.
        std::fs::write(dir.join(FILE), "a\nb").unwrap();
        let ids = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
        note(&dir, &ids("b c c")).unwrap();
        note(&dir, &ids("c d")).unwrap();
        assert_eq!(all(&dir), Ok(ids("a b c d")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
