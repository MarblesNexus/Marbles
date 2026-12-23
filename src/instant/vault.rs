//! Ablage der Kanäle: eine Datei für alles, und viele Änderungen mit einem Schreibvorgang.
//!
//! Jeder Stand muss auf der Platte liegen, bevor die Gegenseite von ihm erfährt. Einzeln kostet das
//! den größten Teil einer Zahlung. Deshalb sammelt `put` nur, und `commit` sichert alles zusammen:
//! ganz oder gar nicht, auch bei einem Stromausfall. Erst danach gehen die Nachrichten hinaus.
//! `launch` tut dasselbe nebenher: Während die Platte schreibt, sammelt sich schon das Nächste.
//!
//! Was hineinkommt, ist schon verschlüsselt. Die Ablage kennt nur Namen und Inhalte, wie ein Ordner.

use crate::contacts::replace;
use redb::{Database, ReadableDatabase, ReadableTable, StorageError, TableDefinition};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::ErrorKind;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

pub const FILE: &str = "channels.db";
const RECORDS: TableDefinition<&str, &[u8]> = TableDefinition::new("records");
/// Lesezwischenspeicher. Was ständig gebraucht wird, hält der Dienst selbst im Speicher.
const CACHE: usize = 16 << 20;
/// Liegt daneben, solange es Kanäle gibt. So wissen es auch die App ohne Passwort und `node.sh`, bevor
/// jemand einen Vermittler entfernt.
const MARK: &str = "open";

/// Gibt es in diesem Ordner Kanäle? Im Zweifel ja.
pub fn in_use(dir: &Path) -> bool {
    dir.join(MARK).try_exists().unwrap_or(true)
}

/// Neuer Inhalt je Name. `None`: gelöscht.
type Changes = BTreeMap<String, Option<Vec<u8>>>;
/// Was nebenher geschrieben wird, und woher das Ergebnis kommt.
type Flight = (Arc<Changes>, Receiver<Result<(), String>>);

pub struct Vault {
    db: Arc<Database>,
    path: PathBuf,
    /// Noch nicht gesichert.
    changes: Changes,
    flight: Option<Flight>,
    /// Namen aller gesicherten Kanäle.
    channels: BTreeSet<String>,
    /// Alle Namen, auch die noch nicht gesicherten. Bei jeder Zahlung fragt ein Vermittler, ob es seine eigene
    /// Rechnung ist. Fast nie ist sie das, und in einer großen Datei kostete die Suche mehr als alles andere.
    known: HashSet<String>,
}

/// Der Name ohne diese Endung, falls er sie hat.
fn stem<'a>(name: &'a str, kind: &str) -> Option<&'a str> {
    if kind.is_empty() { Some(name) } else { name.strip_suffix(kind)?.strip_suffix('.') }
}

fn broken(path: &Path) -> String {
    format!("Kanal-Datei beschädigt: {}", path.display())
}

fn unsaved(e: impl std::fmt::Display) -> String {
    format!("Der Kanal ließ sich nicht speichern: {e}")
}

impl Vault {
    /// Prüft beim Öffnen alles. Ein beschädigter Stand darf nie als guter gelten.
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join(FILE);
        let create = || Database::builder().set_cache_size(CACHE).set_check_integrity_on_open(true).create(&path);
        // Manche Schäden beantwortet die Datenbank mit einem Absturz statt mit einem Fehler.
        let db = catch_unwind(create).unwrap_or_else(|_| Err(StorageError::Corrupted("panic".into()).into()));
        let db = db.map_err(|e| format!("{} ({e})", broken(&path)))?;
        let mut vault = Vault { db: Arc::new(db), path, changes: BTreeMap::new(), flight: None, channels: BTreeSet::new(), known: HashSet::new() };
        vault.known = vault.names("")?.into_iter().collect();
        vault.channels = vault.known.iter().filter_map(|name| stem(name, "channel")).map(String::from).collect();
        vault.mark()?;
        // Auch der Name der Datei soll einen Stromausfall überstehen.
        #[cfg(unix)]
        std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(unsaved)?;
        Ok(vault)
    }

    /// Legt die Merkdatei an oder entfernt sie, je nachdem, ob es Kanäle gibt.
    fn mark(&self) -> Result<(), String> {
        let mark = self.path.with_file_name(MARK);
        match (self.channels.is_empty(), mark.try_exists().map_err(unsaved)?) {
            (false, false) => replace(&mark, b"").map_err(unsaved),
            (true, true) => std::fs::remove_file(&mark).map_err(unsaved),
            _ => Ok(()),
        }
    }

    fn read<T>(&self, read: impl FnOnce(&redb::ReadOnlyTable<&'static str, &'static [u8]>) -> Result<T, StorageError>) -> Result<Option<T>, String> {
        let table = || match self.db.begin_read().map_err(|e| e.to_string())?.open_table(RECORDS) {
            Ok(table) => Ok(Some(table)),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        };
        let found = catch_unwind(AssertUnwindSafe(|| table()?.map(|t| read(&t).map_err(|e| e.to_string())).transpose()));
        found.unwrap_or_else(|_| Err("panic".into())).map_err(|e| format!("{} ({e})", broken(&self.path)))
    }

    pub fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let flying = || self.flight.as_ref()?.0.get(name);
        if let Some(change) = self.changes.get(name).or_else(flying) {
            return Ok(change.clone());
        }
        if !self.known.contains(name) {
            return Ok(None);
        }
        Ok(self.read(|t| Ok(t.get(name)?.map(|v| v.value().to_vec())))?.flatten())
    }

    /// Alles mit dieser Endung: Name ohne Endung und Inhalt. Sieht nur, was schon gesichert ist.
    pub fn all(&self, kind: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
        let mut found = vec![];
        self.read(|t| {
            for row in t.iter()? {
                let (name, data) = row?;
                if let Some(stem) = stem(name.value(), kind) {
                    found.push((stem.into(), data.value().to_vec()));
                }
            }
            Ok(())
        })?;
        Ok(found)
    }

    /// Wie `all`, nur die Namen. Ohne Endung: alle, wie sie sind.
    pub fn names(&self, kind: &str) -> Result<Vec<String>, String> {
        let mut found = vec![];
        self.read(|t| {
            for row in t.iter()? {
                found.extend(stem(row?.0.value(), kind).map(String::from));
            }
            Ok(())
        })?;
        Ok(found)
    }

    #[cfg(test)]
    pub fn list(&self) -> Result<Vec<String>, String> {
        Ok(self.read(|t| t.iter()?.map(|row| Ok(row?.0.value().to_string())).collect())?.unwrap_or_default())
    }

    pub fn put(&mut self, name: &str, data: Vec<u8>) {
        self.known.insert(name.into());
        self.changes.insert(name.into(), Some(data));
    }

    pub fn remove(&mut self, name: &str) {
        self.known.remove(name);
        self.changes.insert(name.into(), None);
    }

    /// Kehrt erst zurück, wenn alles sicher auf der Platte liegt.
    #[cfg(test)]
    pub fn commit(&mut self) -> Result<(), String> {
        self.landed(true)?;
        self.launch(|| {})?;
        self.landed(true).map(drop)
    }

    /// Liegt alles, was `launch` bekam, sicher auf der Platte? Mit `wait` erst antworten, wenn es so ist.
    pub fn landed(&mut self, wait: bool) -> Result<bool, String> {
        let Some((_, result)) = &self.flight else { return Ok(true) };
        let result = if wait { result.recv().map_err(|_| TryRecvError::Disconnected) } else { result.try_recv() };
        match result {
            Err(TryRecvError::Empty) => return Ok(false),
            // Bricht das Schreiben ab, darf nichts mehr hinaus. Beim nächsten Start zeigt sich, was gilt.
            Err(TryRecvError::Disconnected) => return Err(unsaved("abgebrochen")),
            Ok(result) => result?,
        }
        self.flight = None;
        if self.channels.is_empty() { self.mark().map(|()| true) } else { Ok(true) }
    }

    /// Schreibt alles nebenher, `done` läuft danach. Vorher muss `landed` das Vorige bestätigt haben.
    /// `false`: Es gab nichts zu schreiben.
    pub fn launch(&mut self, done: impl FnOnce() + Send + 'static) -> Result<bool, String> {
        debug_assert!(self.flight.is_none());
        if self.changes.is_empty() {
            return Ok(false);
        }
        // Eine gelöschte Datei ließe sich unbemerkt weiter beschreiben, und beim nächsten Start wäre alles weg.
        std::fs::metadata(&self.path).map_err(|e| if e.kind() == ErrorKind::NotFound { unsaved("Die Datei ist verschwunden") } else { unsaved(e) })?;
        let is_new = self.channels.is_empty();
        for (name, change) in &self.changes {
            let Some(stem) = name.strip_suffix(".channel") else { continue };
            if change.is_none() {
                self.channels.remove(stem);
            } else if !self.channels.contains(stem) {
                self.channels.insert(stem.into());
            }
        }
        // Lieber einmal zu früh angelegt als einmal zu spät.
        if is_new {
            self.mark()?;
        }
        let changes = Arc::new(std::mem::take(&mut self.changes));
        let (db, given, (tell, result)) = (self.db.clone(), changes.clone(), channel());
        let work = move || {
            let written = catch_unwind(AssertUnwindSafe(|| write(&db, &given)));
            // Erst loslassen, dann melden: Danach darf die Ablage gleich wieder aufgehen.
            drop((db, given));
            let _ = tell.send(written.unwrap_or_else(|_| Err(redb::Error::Corrupted("panic".into()))).map_err(unsaved));
            done();
        };
        std::thread::Builder::new().spawn(work).map_err(unsaved)?;
        self.flight = Some((changes, result));
        Ok(true)
    }
}

fn write(db: &Database, changes: &Changes) -> Result<(), redb::Error> {
    let tx = db.begin_write()?;
    {
        let mut table = tx.open_table(RECORDS)?;
        for (name, change) in changes {
            match change {
                Some(data) => drop(table.insert(name.as_str(), data.as_slice())?),
                None => drop(table.remove(name.as_str())?),
            }
        }
    }
    Ok(tx.commit()?)
}

/// Sonst hielte das Schreiben die Datei noch offen, wenn sie gleich wieder jemand braucht.
impl Drop for Vault {
    fn drop(&mut self) {
        let _ = self.landed(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marbles-vault-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn content(vault: &Vault) -> BTreeMap<String, Vec<u8>> {
        vault.all("channel").unwrap().into_iter().collect()
    }

    #[test]
    fn only_what_is_committed_stays() {
        let dir = folder("commit");
        let mut v = Vault::open(&dir).unwrap();
        assert!(v.all("channel").unwrap().is_empty() && v.get("a.channel").unwrap().is_none());
        v.put("a.channel", vec![1; 5000]);
        v.put("b.team", vec![2]);
        v.put("c.channel", vec![3]);
        v.remove("c.channel");
        assert_eq!(v.get("a.channel").unwrap().unwrap().len(), 5000, "auch vor dem Sichern lesbar");
        v.commit().unwrap();
        v.put("a.channel", vec![9]);
        v.remove("b.team");
        assert_eq!((v.get("a.channel").unwrap(), v.get("b.team").unwrap()), (Some(vec![9]), None));
        drop(v);
        let v = Vault::open(&dir).unwrap();
        assert_eq!(content(&v), [("a".to_string(), vec![1; 5000])].into());
        assert_eq!((v.names("team").unwrap(), v.names("safe").unwrap()), (vec!["b".to_string()], vec![]));
        drop(v);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Die App muss es auch ohne Passwort wissen, und `node.sh`, bevor es einen Vermittler entfernt.
    #[test]
    fn everyone_sees_whether_channels_exist() {
        let dir = folder("mark");
        let mut v = Vault::open(&dir).unwrap();
        assert!(!in_use(&dir));
        v.put("b.channel", vec![2]);
        v.commit().unwrap();
        assert!(in_use(&dir));
        v.remove("b.channel");
        v.put("c.team", vec![2]);
        assert!(in_use(&dir), "noch nicht gesichert");
        v.commit().unwrap();
        assert!(!in_use(&dir));
        v.put("d.channel", vec![2]);
        v.commit().unwrap();
        // Fehlt die Datei oder ist sie übrig, heilt das beim nächsten Öffnen.
        std::fs::remove_file(dir.join(MARK)).unwrap();
        drop(v);
        let mut v = Vault::open(&dir).unwrap();
        assert!(in_use(&dir));
        v.remove("d.channel");
        v.commit().unwrap();
        std::fs::write(dir.join(MARK), b"").unwrap();
        drop(v);
        drop(Vault::open(&dir).unwrap());
        assert!(!in_use(&dir));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Unter Windows lässt sich eine offene Datei gar nicht erst löschen.
    #[cfg(not(windows))]
    #[test]
    fn a_missing_file_is_noticed() {
        let dir = folder("missing");
        let mut v = Vault::open(&dir).unwrap();
        v.put("a.channel", vec![1]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(v.commit().unwrap_err().contains("nicht speichern"));
    }

    /// Während die Platte schreibt, geht es weiter: Lesen sieht immer das Neueste, und das Nächste wartet.
    #[test]
    fn writing_happens_aside() {
        let dir = folder("aside");
        let mut v = Vault::open(&dir).unwrap();
        assert!(!v.launch(|| {}).unwrap(), "nichts zu tun");
        let (tell, told) = channel();
        for round in 0..20_u8 {
            v.put("a.channel", vec![round; 3000]);
            v.put("b.team", vec![round]);
            let tell = tell.clone();
            assert!(v.launch(move || tell.send(()).unwrap()).unwrap());
            assert_eq!(v.get("a.channel").unwrap(), Some(vec![round; 3000]), "unterwegs");
            v.put("b.team", vec![99]);
            v.remove("c.safe");
            assert_eq!((v.get("b.team").unwrap(), v.get("c.safe").unwrap()), (Some(vec![99]), None));
            told.recv().unwrap();
            assert!(v.landed(false).unwrap(), "gemeldet, also fertig");
        }
        assert_eq!(content(&v), [("a".to_string(), vec![19; 3000])].into());
        // Wer aufhört, wartet noch auf das, was unterwegs ist. Was nur vorgemerkt war, zählt nicht.
        v.launch(|| {}).unwrap();
        v.put("b.team", vec![7]);
        drop(v);
        assert_eq!(Vault::open(&dir).unwrap().get("b.team").unwrap(), Some(vec![99]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Ein gekipptes Bit: Entweder fällt es auf, oder es traf eine unbenutzte Stelle. Nie kommt still ein
    /// falscher oder älterer Stand zurück.
    #[test]
    fn a_flipped_bit_never_brings_back_something_wrong() {
        let dir = folder("flip");
        let mut v = Vault::open(&dir).unwrap();
        for round in 1..=3_u8 {
            for n in 0..20 {
                v.put(&format!("{n:02}.channel"), vec![round; 3000]);
            }
            v.commit().unwrap();
        }
        let good = content(&v);
        drop(v);
        let path = dir.join(FILE);
        let data = std::fs::read(&path).unwrap();
        let (mut noticed, mut unused) = (0, 0);
        // Den Kopf der Datei ganz, dahinter Stichproben.
        for at in (0..320).chain((320..data.len()).step_by(4093)) {
            let mut bad = data.clone();
            bad[at] ^= 1;
            std::fs::write(&path, bad).unwrap();
            match Vault::open(&dir) {
                Err(why) => {
                    assert!(why.contains("beschädigt"), "{why}");
                    noticed += 1;
                }
                Ok(v) => {
                    assert_eq!(content(&v), good, "Byte {at}");
                    unused += 1;
                }
            }
        }
        println!("{noticed} bemerkt, {unused} ohne Folgen");
        assert!(noticed > 10);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Bricht der Strom mitten im Schreiben ab, steht dort der Stand davor oder danach, aber kein halber.
    #[test]
    fn a_torn_write_is_all_or_nothing() {
        let dir = folder("torn");
        let mut v = Vault::open(&dir).unwrap();
        let fill = |v: &mut Vault, round: u8| {
            (0..12).for_each(|n| v.put(&format!("{n:02}.channel"), vec![round; 3000]));
            v.commit().unwrap();
        };
        fill(&mut v, 1);
        fill(&mut v, 2);
        let path = dir.join(FILE);
        let (before, old) = (std::fs::read(&path).unwrap(), content(&v));
        fill(&mut v, 3);
        let (after, new) = (std::fs::read(&path).unwrap(), content(&v));
        std::mem::forget(v);
        let other = folder("torn-copy");
        let mut results = [0; 2];
        // Welche Blöcke die Platte schon geschrieben hat, ist Zufall.
        for seed in 0..60_u64 {
            let mut mixed = after.clone();
            for (n, (page, old)) in mixed.chunks_mut(4096).zip(before.chunks(4096)).enumerate() {
                if crate::crypto::tagged_hash("torn", &[&seed.to_le_bytes(), &n.to_le_bytes()]).0[0] % 4 < (seed % 4) as u8 {
                    page[..old.len()].copy_from_slice(old);
                }
            }
            std::fs::write(other.join(FILE), mixed).unwrap();
            let got = content(&Vault::open(&other).unwrap());
            assert!(got == old || got == new, "Mischung {seed}");
            results[usize::from(got == new)] += 1;
        }
        assert!(results.iter().all(|n| *n > 0), "{results:?}");
        std::fs::remove_dir_all(other).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
