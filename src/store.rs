//! Blockdatei: Inhalte werden nur angehängt und bei Bedarf einzeln gelesen.
//!
//! Die Freigaben (Schlüssel und Signaturen, rund 96 % der Daten) liegen getrennt im
//! Ordner `signatures`, je 1000 Blockhöhen eine Datei. Alte lassen sich löschen, ohne
//! dass der Verlauf verloren geht.
//!
//! Satz der Blockdatei = Länge (u32) + Prüfsumme (4 Bytes) + Verweis auf die Freigaben +
//! Block ohne sie. Statt ihrer steht dort ihr Hash, damit bleibt der Inhalt prüfbar.

use crate::codec::{DecodeError, Reader};
use crate::crypto::{Hash, tagged_hash};
use crate::params::{MAX_BLOCK_SIZE, Params};
use crate::types::{Block, Header, TX_OVERHEAD, Transaction};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Wo ein Block liegt.
pub type Place = u64;
/// So viele Höhen teilen sich eine Datei mit Freigaben.
pub const SEGMENT: u64 = 1000;
const TAG_LEN: usize = 8;

enum Data {
    File { blocks: RefCell<File>, folder: PathBuf },
    /// Für Tests und Werkzeuge ohne Datenordner.
    Memory { blocks: RefCell<io::Cursor<Vec<u8>>>, unlocks: HashMap<u64, Vec<u8>> },
}

pub struct Store {
    data: Data,
    end: u64,
    /// Siehe `vouch`.
    vouched: Option<Vouched>,
}

/// Unterhalb dieser Höhe hatte die Node alle Blöcke geprüft, bevor sie die Freigaben löschte: der Block mit
/// dieser Kennung direkt darunter und alle seine Vorgänger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vouched {
    pub below: u64,
    pub last: Hash,
}

/// Datei dafür im Ordner der Freigaben. Sie übersteht auch den Verlust von `state.db`.
const VOUCHED: &str = "checked";

/// Ein gelesener Block.
pub struct Stored {
    pub block: Block,
    /// `false`: Die Freigaben sind gelöscht oder wurden nicht mitgelesen.
    pub complete: bool,
    /// Hash der Freigaben je Transaktion.
    pub witness: Vec<Hash>,
    link: Link,
}

/// Verweis auf die Freigaben eines Blocks.
struct Link {
    /// Zufälliger Name der Datei. Entsteht sie nach dem Löschen neu, passen alte
    /// Verweise nicht mehr.
    tag: [u8; TAG_LEN],
    offset: u64,
    len: u32,
    checksum: [u8; 4],
}

fn checksum(data: &[u8]) -> [u8; 4] {
    let h = tagged_hash("marbles/store", &[data]);
    [h.0[0], h.0[1], h.0[2], h.0[3]]
}

fn corrupt(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what} beschädigt"))
}

fn encode(block: &Block, link: &Link) -> Vec<u8> {
    let mut b = link.tag.to_vec();
    b.extend(link.offset.to_le_bytes());
    b.extend(link.len.to_le_bytes());
    b.extend(link.checksum);
    b.extend(block.header.encode());
    b.extend((block.txs.len() as u32).to_le_bytes());
    for tx in &block.txs {
        b.extend(tx.body());
        b.extend(tx.witness_hash().0);
    }
    b
}

fn decode(data: &[u8]) -> Result<Stored, DecodeError> {
    let mut r = Reader::new(data);
    let link = Link { tag: r.array()?, offset: r.u64()?, len: r.u32()?, checksum: r.array()? };
    let header = Header::read(&mut r)?;
    let (mut txs, mut witness) = (vec![], vec![]);
    for _ in 0..r.count(TX_OVERHEAD)? {
        txs.push(Transaction::read_body(&mut r)?);
        witness.push(Hash(r.array()?));
    }
    r.finish()?;
    Ok(Stored { block: Block { header, txs }, complete: false, witness, link })
}

/// Liest einen Satz. `None`, wenn er unvollständig ist (Absturz beim Schreiben).
fn read_at(from: &mut (impl Read + Seek), at: u64, end: u64) -> io::Result<Option<(Stored, u64)>> {
    let Some((data, next)) = read_raw(from, at, end)? else { return Ok(None) };
    Ok(Some((decode(&data).map_err(|_| corrupt(format_args!("Blockdatei bei Byte {at}")))?, next)))
}

fn read_raw(from: &mut (impl Read + Seek), at: u64, end: u64) -> io::Result<Option<(Vec<u8>, u64)>> {
    let corrupt = || corrupt(format_args!("Blockdatei bei Byte {at}"));
    if end.saturating_sub(at) < 8 {
        return Ok(None);
    }
    from.seek(SeekFrom::Start(at))?;
    let mut head = [0u8; 8];
    from.read_exact(&mut head)?;
    let size = u64::from(u32::from_le_bytes([head[0], head[1], head[2], head[3]]));
    // Je Transaktion kommt höchstens ihr Hash zum Block dazu.
    if size > 3 * MAX_BLOCK_SIZE as u64 {
        return Err(corrupt());
    }
    let next = at + 8 + size;
    if next > end {
        return Ok(None);
    }
    let mut data = vec![0; size as usize];
    from.read_exact(&mut data)?;
    if checksum(&data) != head[4..] {
        return Err(corrupt());
    }
    Ok(Some((data, next)))
}

impl Vouched {
    fn encode(&self) -> Vec<u8> {
        let mut b = self.below.to_le_bytes().to_vec();
        b.extend(self.last.0);
        b.extend(checksum(&b));
        b
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let (body, sum) = data.split_last_chunk::<4>()?;
        let mut r = Reader::new(body);
        let vouched = Vouched { below: r.u64().ok()?, last: Hash(r.array().ok()?) };
        (r.finish().is_ok() && checksum(body) == *sum).then_some(vouched)
    }
}

impl Store {
    pub fn in_memory() -> Self {
        Store { data: Data::Memory { blocks: RefCell::default(), unlocks: HashMap::new() }, end: 0, vouched: None }
    }

    /// Öffnet die Datei exklusiv. Zwei Nodes im selben Ordner sind unmöglich.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = lock(path)?;
        let folder = path.with_extension("signatures");
        std::fs::create_dir_all(&folder)?;
        let end = file.metadata()?.len();
        let vouched = match std::fs::read(folder.join(VOUCHED)) {
            // Beschädigt ist sie so viel wert wie gar keine.
            Ok(data) => Vouched::decode(&data),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Store { data: Data::File { blocks: RefCell::new(file), folder }, end, vouched })
    }

    pub fn vouched(&self) -> Option<Vouched> {
        self.vouched
    }

    /// Hält fest, welche Blöcke geprüft sind. Das muss auf der Platte stehen, bevor ihre Freigaben verschwinden: Danach
    /// lässt sich nicht mehr unterscheiden, ob ein Block geprüft oder nur nebenbei geladen wurde.
    pub fn vouch(&mut self, vouched: Vouched) -> io::Result<()> {
        if self.vouched == Some(vouched) {
            return Ok(());
        }
        if let Data::File { folder, .. } = &self.data {
            let half = folder.join("checked.tmp");
            let mut file = File::create(&half)?;
            file.write_all(&vouched.encode())?;
            file.sync_all()?;
            drop(file);
            crate::contacts::move_over(&half, &folder.join(VOUCHED))?;
            #[cfg(unix)]
            File::open(folder)?.sync_all()?;
        }
        self.vouched = Some(vouched);
        Ok(())
    }

    /// Nur der Inhalt, ohne Freigaben.
    fn read(&self, at: Place) -> io::Result<Option<(Stored, u64)>> {
        match &self.data {
            Data::File { blocks, .. } => read_at(&mut *blocks.borrow_mut(), at, self.end),
            Data::Memory { blocks, .. } => read_at(&mut *blocks.borrow_mut(), at, self.end),
        }
    }

    /// Holt die Freigaben dazu, falls es sie noch gibt.
    fn complete(&self, stored: &mut Stored) -> io::Result<()> {
        let (segment, link) = (stored.block.header.height / SEGMENT, &stored.link);
        let bad = || corrupt(format_args!("Signaturdatei {segment}"));
        let mut data = vec![0; link.len as usize];
        match &self.data {
            Data::File { folder, .. } => {
                let mut file = match File::open(segment_path(folder, segment)) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    file => file?,
                };
                let mut tag = [0; TAG_LEN];
                if file.read_exact(&mut tag).is_err() || tag != link.tag {
                    return Ok(());
                }
                file.seek(SeekFrom::Start(link.offset))?;
                file.read_exact(&mut data).map_err(|_| bad())?;
            }
            Data::Memory { unlocks, .. } => {
                let Some(all) = unlocks.get(&segment) else { return Ok(()) };
                data.copy_from_slice(&all[link.offset as usize..][..link.len as usize]);
            }
        }
        if checksum(&data) != link.checksum {
            return Err(bad());
        }
        let mut r = Reader::new(&data);
        for tx in &mut stored.block.txs {
            tx.unlocks = Transaction::read_unlocks(&mut r).map_err(|_| bad())?;
        }
        r.finish().map_err(|_| bad())?;
        stored.complete = true;
        Ok(())
    }

    /// Block ohne Freigaben, deutlich schneller als `get`.
    pub fn content(&self, at: Place) -> io::Result<Stored> {
        let missing = || io::Error::new(io::ErrorKind::UnexpectedEof, "Block fehlt in der Blockdatei");
        Ok(self.read(at)?.ok_or_else(missing)?.0)
    }

    pub fn get(&self, at: Place) -> io::Result<Stored> {
        let mut stored = self.content(at)?;
        self.complete(&mut stored)?;
        Ok(stored)
    }

    /// Kann bei `at` ein Satz liegen, den ein Stromausfall unterbrach? Jeder ist auf der Platte,
    /// bevor der nächste beginnt, also nur der letzte. Manche Dateisysteme geben der Datei dabei
    /// schon ihre volle Länge, aber der Inhalt fehlt noch oder besteht aus Nullen.
    fn is_unfinished(&self, at: Place) -> io::Result<bool> {
        let rest = self.end - at;
        if rest > 8 + 3 * MAX_BLOCK_SIZE as u64 {
            return Ok(false);
        }
        let mut data = vec![0; rest as usize];
        match &self.data {
            Data::File { blocks, .. } => {
                let mut f = blocks.borrow_mut();
                f.seek(SeekFrom::Start(at))?;
                f.read_exact(&mut data)?;
            }
            Data::Memory { .. } => return Ok(false),
        }
        let size = data.first_chunk().map_or(0, |b| u64::from(u32::from_le_bytes(*b)));
        Ok(8 + size == rest || data.iter().all(|b| *b == 0))
    }

    /// Nächster Satz ab `at` beim Einlesen. Schneidet einen halben Satz am Ende ab.
    pub fn scan(&mut self, at: Place) -> io::Result<Option<(Stored, Place)>> {
        let mut found = match self.read(at) {
            Err(e) if e.kind() == io::ErrorKind::InvalidData && self.is_unfinished(at)? => None,
            found => found?,
        };
        if let Some((stored, _)) = &mut found {
            self.complete(stored)?;
        } else if at < self.end {
            if let Data::File { blocks, .. } = &self.data {
                blocks.borrow_mut().set_len(at)?;
            }
            self.end = at;
        }
        Ok(found)
    }

    pub fn append(&mut self, block: &Block) -> io::Result<Place> {
        let segment = block.header.height / SEGMENT;
        let unlocks: Vec<u8> = block.txs.iter().flat_map(Transaction::witness).collect();
        let mut link = Link { tag: [0; TAG_LEN], offset: 0, len: unlocks.len() as u32, checksum: checksum(&unlocks) };
        // Zuerst die Freigaben: Ein Satz der Blockdatei verweist nie ins Leere.
        match &mut self.data {
            Data::File { folder, .. } => (link.tag, link.offset) = append_unlocks(folder, segment, &unlocks)?,
            Data::Memory { unlocks: all, .. } => {
                let all = all.entry(segment).or_default();
                link.offset = all.len() as u64;
                all.extend(&unlocks);
            }
        }
        let data = encode(block, &link);
        let mut record = Vec::with_capacity(8 + data.len());
        record.extend((data.len() as u32).to_le_bytes());
        record.extend(checksum(&data));
        record.extend(data);
        match &self.data {
            Data::File { blocks, .. } => {
                let mut f = blocks.borrow_mut();
                let written = f.seek(SeekFrom::Start(self.end)).and_then(|_| f.write_all(&record));
                if let Err(e) = written.and_then(|()| f.sync_data()) {
                    let _ = f.set_len(self.end); // etwa volle Platte: halben Satz entfernen
                    return Err(e);
                }
            }
            Data::Memory { blocks, .. } => blocks.borrow_mut().get_mut().extend(&record),
        }
        let at = self.end;
        self.end += record.len() as u64;
        Ok(at)
    }

    /// Nummern der vorhandenen Dateien mit Freigaben.
    fn segments(&self) -> io::Result<Vec<u64>> {
        match &self.data {
            Data::Memory { unlocks, .. } => Ok(unlocks.keys().copied().collect()),
            Data::File { folder, .. } => std::fs::read_dir(folder)?
                .filter_map(|f| f.map(|f| f.file_name().to_str()?.strip_suffix(".dat")?.parse().ok()).transpose())
                .collect(),
        }
    }

    /// Ab dieser Höhe sind alle Blöcke vollständig vorhanden.
    pub fn complete_from(&self) -> io::Result<u64> {
        // Eine gelöschte Datei kann für einen Nebenzweig neu entstanden sein, sie enthält dann nur dessen Freigaben.
        Ok(self.oldest_unlocks()?.max(self.vouched.map_or(0, |v| v.below)))
    }

    fn oldest_unlocks(&self) -> io::Result<u64> {
        let mut segments = self.segments()?;
        segments.sort_unstable();
        // Fehlt mittendrin eine Datei, zählt erst der lückenlose Teil danach.
        let gap = segments.windows(2).rev().find(|w| w[1] > w[0] + 1).map(|w| w[1]);
        let first = gap.or(segments.first().copied());
        Ok(first.map_or(if self.end > 0 { u64::MAX } else { 0 }, |s| s * SEGMENT))
    }

    /// Bis zu dieser Höhe fallen Dateien weg, wenn unterhalb von `height` gelöscht wird.
    /// 0, wenn es dort nichts zu löschen gibt.
    pub fn forgettable(&self, height: u64) -> io::Result<u64> {
        let old = self.segments()?.into_iter().map(|s| (s + 1) * SEGMENT).filter(|end| *end <= height);
        Ok(old.max().unwrap_or(0))
    }

    /// Löscht Freigaben unterhalb von `height`, soweit ganze Dateien wegfallen.
    pub fn forget_unlocks_below(&mut self, height: u64) -> io::Result<()> {
        for segment in self.segments()? {
            if (segment + 1) * SEGMENT <= height {
                match &mut self.data {
                    Data::File { folder, .. } => std::fs::remove_file(segment_path(folder, segment))?,
                    Data::Memory { unlocks, .. } => drop(unlocks.remove(&segment)),
                }
            }
        }
        Ok(())
    }
}

/// Öffnet und sperrt die Blockdatei, und damit den ganzen Datenordner.
pub(crate) fn lock(path: &Path) -> io::Result<File> {
    // Nicht zum Anhängen öffnen: Unter Windows ließe sich die Datei dann nicht kürzen.
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    file.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => io::Error::other("Datenordner wird schon benutzt"),
        TryLockError::Error(e) => e,
    })?;
    Ok(file)
}

const WALLET: &str = "wallet.txt";

/// Alles im Datenordner, was nur in einem Netz gilt. Die Wallet gehört nicht dazu. Die Blockdatei steht
/// am Ende: An ihr erkennen wir ein fremdes Netz, auch wenn das Umräumen unterbrochen wurde.
const OF_ONE_NET: [&str; 14] = [
    "state.db", "blocks.signatures", "pending.dat", "pending-hidden.txt", "peers.txt", "peers-proven.txt", "light.dat",
    "light-spots.dat", "contacts.txt", "contacts.known", "contacts-long.txt", "contacts-long.known", "instant", "blocks.dat",
];

/// Worauf Block 1 aufbaut. Bis `testnet2` stand im Kopf noch keine Uhr, und der Vorgänger kam gleich nach
/// der Höhe. Die Uhr zeigt dort höchstens 1, ein Hash fängt nie so an.
fn parent_of_first(data: &[u8]) -> Option<Hash> {
    // Vor dem Kopf steht der Verweis auf die Freigaben.
    let data = data.get(TAG_LEN + 16..)?;
    let number = |at: usize| Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?));
    let at = if number(12)? <= 1 { 20 } else { 12 };
    let prev = data.get(at..at + 32)?.try_into().ok()?;
    (number(4)? == 1).then_some(Hash(prev))
}

/// Macht den Datenordner bereit für dieses Netz. Jedes Programm ruft das auf, bevor es darin etwas liest. Liefert, wohin
/// die Kette eines anderen Netzes kam.
pub fn prepare(dir: &Path, params: &Params) -> io::Result<Option<PathBuf>> {
    bring_wallet(dir, params)?;
    set_aside(dir, &Block::genesis(params).header.id())
}

/// Der übliche Ordner heißt wie das Netz. Beginnt das neu, läge im neuen Ordner keine Wallet, und wer nur aktualisiert
/// hat, hielte seine für verloren. Deshalb kommt eine Kopie mit, die alte bleibt liegen.
fn bring_wallet(dir: &Path, params: &Params) -> io::Result<()> {
    let is_usual = dir.file_name().is_some_and(|n| n == params.name);
    let Some(old) = params.before.filter(|_| is_usual).map(|name| dir.with_file_name(name)) else { return Ok(()) };
    if dir.join(WALLET).exists() || !old.join(WALLET).is_file() {
        return Ok(());
    }
    // Alles, was auch `set_aside` liegen lässt, etwa das Adressbuch und die Sprache.
    let mut names = vec![];
    for file in std::fs::read_dir(&old)? {
        let file = file?;
        names.extend(file.file_name().into_string().ok().filter(|_| file.path().is_file()));
    }
    names.retain(|n| n != WALLET && !OF_ONE_NET.contains(&n.as_str()));
    // Die Wallet zuletzt: Bricht es vorher ab, beginnt der nächste Start noch einmal.
    names.push(WALLET.into());
    for name in names {
        let half = dir.join("half.tmp");
        std::fs::copy(old.join(&name), &half)?;
        OpenOptions::new().write(true).open(&half)?.sync_all()?;
        std::fs::rename(half, dir.join(name))?;
    }
    Ok(())
}

/// Liegt im Ordner noch die Kette eines anderen Netzes, kommt sie in einen Unterordner. So wechselt ein
/// Server mit festem `--data` allein durch eine neue Version ins echte Netz. Gelöscht wird nichts. Läuft
/// noch eine Node darin, bleibt alles, wie es ist. Liefert den Unterordner.
pub fn set_aside(dir: &Path, genesis: &Hash) -> io::Result<Option<PathBuf>> {
    let path = dir.join("blocks.dat");
    if !path.exists() {
        return Ok(None);
    }
    let first = {
        let Ok(mut file) = lock(&path) else { return Ok(None) };
        let end = file.metadata()?.len();
        match read_raw(&mut file, 0, end) {
            Ok(Some((data, _))) => data,
            // Leer oder beschädigt: Darum kümmert sich, wer sie öffnet.
            _ => return Ok(None),
        }
    };
    let Some(prev) = parent_of_first(&first).filter(|p| p != genesis) else { return Ok(None) };
    let old = dir.join(format!("old-network-{}", hex::encode(&prev.0[..4])));
    std::fs::create_dir_all(&old)?;
    for name in OF_ONE_NET {
        let (from, to) = (dir.join(name), old.join(name));
        if from.exists() && !to.exists() {
            std::fs::rename(from, to)?;
        }
    }
    Ok(Some(old))
}

/// Kopiert eine Blockdatei samt Freigaben, für Tests.
#[doc(hidden)]
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::copy(from, to)?;
    let folder = to.with_extension("signatures");
    std::fs::create_dir_all(&folder)?;
    for file in std::fs::read_dir(from.with_extension("signatures"))? {
        let file = file?;
        std::fs::copy(file.path(), folder.join(file.file_name()))?;
    }
    Ok(())
}

fn segment_path(folder: &Path, segment: u64) -> PathBuf {
    folder.join(format!("{segment:06}.dat"))
}

/// Liefert Name der Datei und Stelle darin.
fn append_unlocks(folder: &Path, segment: u64, data: &[u8]) -> io::Result<([u8; TAG_LEN], u64)> {
    let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(segment_path(folder, segment))?;
    let mut end = f.metadata()?.len();
    let mut tag = [0; TAG_LEN];
    if end < TAG_LEN as u64 {
        getrandom::fill(&mut tag).map_err(|e| io::Error::other(e.to_string()))?;
        f.set_len(0)?;
        f.write_all(&tag)?;
        // Auch der Eintrag im Ordner muss einen Stromausfall überstehen.
        #[cfg(unix)]
        File::open(folder)?.sync_all()?;
        end = TAG_LEN as u64;
    } else {
        f.read_exact(&mut tag)?;
    }
    let written = f.seek(SeekFrom::Start(end)).and_then(|_| f.write_all(data));
    if let Err(e) = written.and_then(|()| f.sync_data()) {
        let _ = f.set_len(end);
        return Err(e);
    }
    Ok((tag, end))
}
