//! Stand der Kette auf der Platte: Guthaben, beste Kette, Köpfe, Rücknahme-Daten.
//!
//! Alles hier lässt sich aus der Blockdatei neu berechnen. Geschrieben wird immer
//! ein vollständiger, in sich stimmiger Stand oder gar nichts. Nach einem Absturz
//! fehlen höchstens die letzten Blöcke, sie werden aus der Blockdatei nachgeholt.

use redb::{Database, ReadOnlyTable, ReadableDatabase, ReadableTable, StorageError, TableDefinition};
use std::io;
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};

type Bytes = &'static [u8];
const META: TableDefinition<&str, Bytes> = TableDefinition::new("meta");
const COINS: TableDefinition<Bytes, Bytes> = TableDefinition::new("coins");
const NODES: TableDefinition<Bytes, Bytes> = TableDefinition::new("nodes");
const ENTRIES: TableDefinition<Bytes, Bytes> = TableDefinition::new("entries");
const MAIN: TableDefinition<u64, Bytes> = TableDefinition::new("main");
const UNDO: TableDefinition<u64, Bytes> = TableDefinition::new("undo");
/// Lesezwischenspeicher der Datenbank.
const CACHE: usize = 64 << 20;

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("Datenbank: {e}"))
}

pub struct State {
    db: Database,
    path: PathBuf,
}

/// Liest Guthaben und Baum im zuletzt gesicherten Stand.
pub struct CoinReader {
    coins: ReadOnlyTable<Bytes, Bytes>,
    nodes: ReadOnlyTable<Bytes, Bytes>,
}

fn get(table: &ReadOnlyTable<Bytes, Bytes>, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
    Ok(table.get(key).map_err(|e| e.to_string())?.map(|v| v.value().to_vec()))
}

impl CoinReader {
    pub fn coin(&self, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        get(&self.coins, key)
    }

    pub fn node(&self, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        get(&self.nodes, key)
    }
}

/// Gesicherter Stand ohne Guthaben.
pub struct Saved {
    /// Beliebige Angaben der Kette.
    pub chain: Vec<u8>,
    pub coins: Vec<u8>,
    pub entries: Vec<Vec<u8>>,
    /// IDs ab Höhe 0.
    pub main: Vec<Vec<u8>>,
}

/// Was sich seit dem letzten Sichern geändert hat.
pub struct Changes<'a> {
    pub format: &'a [u8],
    /// Wartende Umschreibungen. Sie überstehen auch `reset`-Anlässe, siehe `waits`.
    pub waits: &'a [u8],
    pub chain: Vec<u8>,
    pub summary: Vec<u8>,
    pub coins: &'a mut dyn Iterator<Item = ([u8; 36], Option<Vec<u8>>)>,
    pub nodes: &'a mut dyn Iterator<Item = (Vec<u8>, Option<Vec<u8>>)>,
    pub entries: Vec<([u8; 32], Vec<u8>)>,
    /// Ab dieser Höhe gilt `main`, alles Gespeicherte darüber entfällt.
    pub main_from: u64,
    pub main: Vec<[u8; 32]>,
    pub undo: Vec<(u64, Vec<u8>)>,
    /// Ältere Rücknahme-Daten werden gelöscht.
    pub undo_from: u64,
    /// Die Guthaben entstehen ganz neu.
    pub clear_coins: bool,
}

impl State {
    /// Öffnet die Datenbank. Ist sie beschädigt, beginnt sie leer: Sie enthält nichts,
    /// was nicht auch in der Blockdatei steht. Die Sperre auf der Blockdatei sorgt
    /// dafür, dass keine zweite Node zugreift.
    pub fn open(path: &Path) -> io::Result<Self> {
        let create = || Database::builder().set_cache_size(CACHE).create(path);
        // Beim Lesen prüft die Datenbank ihre Prüfsummen nicht. Ein gekipptes Bit könnte
        // sonst unbemerkt Guthaben verändern.
        let checked = || {
            let mut db = create()?;
            db.check_integrity().map(|_| db)
        };
        // Manche Schäden beantwortet die Datenbank mit einem Absturz statt mit einem Fehler. Dabei
        // schließt sie die Datei, und von ihr bleibt nichts übrig, was wir weiter benutzten.
        let db = match catch_unwind(checked).unwrap_or_else(|_| Err(StorageError::Corrupted("panic".into()).into())) {
            Ok(db) => db,
            Err(_) if path.exists() => {
                std::fs::remove_file(path)?;
                create().map_err(other)?
            }
            Err(e) => return Err(other(e)),
        };
        Ok(State { db, path: path.into() })
    }

    /// Verwirft alles.
    pub fn reset(self) -> io::Result<Self> {
        let path = self.path;
        drop(self.db);
        std::fs::remove_file(&path)?;
        Self::open(&path)
    }

    /// `None`, wenn noch nichts oder etwas in anderem Format gespeichert ist.
    pub fn load(&self, format: &[u8]) -> io::Result<Option<Saved>> {
        let tx = self.db.begin_read().map_err(other)?;
        let Ok(meta) = tx.open_table(META) else { return Ok(None) };
        let field = |name: &str| -> io::Result<Vec<u8>> {
            Ok(meta.get(name).map_err(other)?.map(|v| v.value().to_vec()).unwrap_or_default())
        };
        if field("format")? != format {
            return Ok(None);
        }
        let mut entries = vec![];
        for row in tx.open_table(ENTRIES).map_err(other)?.iter().map_err(other)? {
            entries.push(row.map_err(other)?.1.value().to_vec());
        }
        let mut main = vec![];
        for row in tx.open_table(MAIN).map_err(other)?.iter().map_err(other)? {
            main.push(row.map_err(other)?.1.value().to_vec());
        }
        Ok(Some(Saved { chain: field("chain")?, coins: field("coins")?, entries, main }))
    }

    /// Unabhängig vom Format des übrigen Stands. `None`, wenn sie nie gesichert wurden.
    pub fn waits(&self) -> Option<Vec<u8>> {
        let tx = self.db.begin_read().ok()?;
        let meta = tx.open_table(META).ok()?;
        Some(meta.get("waits").ok()??.value().to_vec())
    }

    pub fn coin_reader(&self) -> io::Result<CoinReader> {
        let tx = self.db.begin_read().map_err(other)?;
        let open = |table| tx.open_table(table).map_err(other);
        Ok(CoinReader { coins: open(COINS)?, nodes: open(NODES)? })
    }

    pub fn undo(&self, height: u64) -> io::Result<Option<Vec<u8>>> {
        let tx = self.db.begin_read().map_err(other)?;
        let Ok(table) = tx.open_table(UNDO) else { return Ok(None) };
        Ok(table.get(height).map_err(other)?.map(|v| v.value().to_vec()))
    }

    /// Schreibt alles auf einmal oder nichts.
    pub fn save(&self, c: Changes) -> io::Result<()> {
        let mut tx = self.db.begin_write().map_err(other)?;
        // Sonst müsste nach einem Absturz die ganze Datei geprüft werden.
        tx.set_quick_repair(true);
        if c.clear_coins {
            tx.delete_table(COINS).map_err(other)?;
            tx.delete_table(NODES).map_err(other)?;
        }
        {
            let mut meta = tx.open_table(META).map_err(other)?;
            for (name, value) in [("format", c.format), ("waits", c.waits), ("chain", &c.chain), ("coins", &c.summary)] {
                meta.insert(name, value).map_err(other)?;
            }
            let mut coins = tx.open_table(COINS).map_err(other)?;
            for (key, value) in c.coins {
                match value {
                    Some(value) => coins.insert(&key[..], &value[..]).map_err(other)?,
                    None => coins.remove(&key[..]).map_err(other)?,
                };
            }
            let mut nodes = tx.open_table(NODES).map_err(other)?;
            for (key, value) in c.nodes {
                match value {
                    Some(value) => nodes.insert(&key[..], &value[..]).map_err(other)?,
                    None => nodes.remove(&key[..]).map_err(other)?,
                };
            }
            let mut entries = tx.open_table(ENTRIES).map_err(other)?;
            for (id, entry) in &c.entries {
                entries.insert(&id[..], &entry[..]).map_err(other)?;
            }
            let mut main = tx.open_table(MAIN).map_err(other)?;
            main.retain_in(c.main_from.., |_, _| false).map_err(other)?;
            for (height, id) in (c.main_from..).zip(&c.main) {
                main.insert(height, &id[..]).map_err(other)?;
            }
            let mut undo = tx.open_table(UNDO).map_err(other)?;
            undo.retain_in(c.main_from.., |_, _| false).map_err(other)?;
            for (height, data) in &c.undo {
                undo.insert(*height, &data[..]).map_err(other)?;
            }
            undo.retain_in(..c.undo_from, |_, _| false).map_err(other)?;
        }
        tx.commit().map_err(other)
    }
}
