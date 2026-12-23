//! Rechnungen, die wir schon bezahlt haben oder gerade bezahlen. Jede geht nur einmal hinaus.
//!
//! Beim zweiten Mal wüsste ein Vermittler den Geheimcode noch vom ersten Mal und behielte das
//! Geld. Und wo sofort nichts geht, ginge derselbe Betrag noch einmal über die Kette.
//!
//! Eine Zeile je Rechnung, eine freigegebene beginnt mit `-`. Es wird nur angehängt, bevor das
//! Geld hinausgeht. Nach einem Absturz ist eine Rechnung also höchstens zu Unrecht gesperrt, und
//! dann hilft eine neue.

use crate::crypto::{Hash, tagged_hash};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;

/// `dir`: Ordner der Sofortzahlungen.
const FILE: &str = "paid";
pub const PAID: &str = "Diese Rechnung ist schon bezahlt oder noch unterwegs, der Verlauf zeigt es. Lass dir für eine weitere Zahlung eine neue geben";

fn line(hash: &Hash) -> String {
    tagged_hash("marbles/paid", &[&hash.0]).to_string()
}

fn broken(e: std::io::Error) -> String {
    format!("Bezahlte Rechnungen sind nicht lesbar, deshalb ist nichts bezahlt: {e}")
}

fn holds(mut file: &File, line: &str) -> Result<bool, String> {
    let mut data = vec![];
    file.read_to_end(&mut data).map_err(broken)?;
    // Nach einem Stromausfall kann eine Zeile halb sein. Sie gilt nicht, die anderen schon.
    let text = String::from_utf8_lossy(&data);
    Ok(text.lines().rfind(|l| l.strip_prefix('-').unwrap_or(l) == line).is_some_and(|l| !l.starts_with('-')))
}

fn append(mut file: &File, line: &str) -> Result<(), String> {
    file.write_all(format!("\n{line}\n").as_bytes()).and_then(|()| file.sync_all()).map_err(broken)
}

/// Gesperrt, bis die Datei zugeht: Terminal und App könnten dieselbe Rechnung zugleich bezahlen.
fn open(dir: &Path) -> Result<File, String> {
    std::fs::create_dir_all(dir).map_err(broken)?;
    let file = OpenOptions::new().read(true).append(true).create(true).open(dir.join(FILE)).map_err(broken)?;
    file.lock().map_err(broken)?;
    #[cfg(unix)]
    File::open(dir).and_then(|d| d.sync_all()).map_err(broken)?;
    Ok(file)
}

/// Fehler, wenn diese Rechnung schon bezahlt ist.
pub fn check(dir: &Path, hash: &Hash) -> Result<(), String> {
    match File::open(dir.join(FILE)) {
        Ok(file) => if holds(&file, &line(hash))? { Err(PAID.into()) } else { Ok(()) },
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(broken(e)),
    }
}

/// Erst wenn das gelingt, darf Geld für diese Rechnung hinaus.
pub fn claim(dir: &Path, hash: &Hash) -> Result<(), String> {
    let (file, line) = (open(dir)?, line(hash));
    if holds(&file, &line)? { Err(PAID.into()) } else { append(&file, &line) }
}

/// Das Geld ist sicher noch da oder zurück. Klappt es nicht, bleibt sie gesperrt.
pub fn release(dir: &Path, hash: &Hash) {
    let _ = open(dir).and_then(|file| append(&file, &format!("-{}", line(hash))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bill_is_paid_once() {
        let dir = std::env::temp_dir().join(format!("marbles-paid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let [a, b, c] = [1, 2, 3].map(|n| Hash([n; 32]));
        assert!(check(&dir, &a).is_ok());
        claim(&dir, &a).unwrap();
        assert_eq!(check(&dir, &a).unwrap_err(), PAID);
        assert_eq!(claim(&dir, &a).unwrap_err(), PAID);
        assert!(check(&dir, &b).is_ok());
        release(&dir, &a);
        assert!(check(&dir, &a).is_ok());
        claim(&dir, &a).unwrap();
        // Stromausfall mitten im Schreiben: Alles davor und danach gilt trotzdem.
        let mut file = OpenOptions::new().append(true).open(dir.join(FILE)).unwrap();
        file.write_all(&[b"\n", &line(&b).as_bytes()[..20], &[0xff, 0]].concat()).unwrap();
        // Windows gibt den Namen sonst nach dem Löschen unten nicht frei.
        drop(file);
        claim(&dir, &c).unwrap();
        assert_eq!([&a, &b, &c].map(|h| check(&dir, h).is_ok()), [false, true, false]);
        // Zehn auf einmal: Nur einer darf.
        let won = std::thread::scope(|s| {
            let all: Vec<_> = (0..10).map(|_| s.spawn(|| claim(&dir, &b).is_ok())).collect();
            all.into_iter().map(|t| t.join().unwrap()).filter(|ok| *ok).count()
        });
        assert_eq!(won, 1);
        // Unlesbar heißt nicht unbezahlt.
        std::fs::remove_file(dir.join(FILE)).unwrap();
        std::fs::create_dir(dir.join(FILE)).unwrap();
        assert!(claim(&dir, &a).is_err() && check(&dir, &a).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
