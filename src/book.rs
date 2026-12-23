//! Adressbuch der Wallet: welche Adressen uns gehören und welche als nächste dran ist.
//!
//! Ein ML-DSA-Schlüssel lässt sich nicht ohne Geheimnis ableiten. Deshalb liegt hier
//! ein Vorrat fertiger Adressen: Guthaben ansehen, empfangen und minen geht so ohne
//! Passwort. Alles in dieser Datei lässt sich aus den 24 Wörtern neu erzeugen.

use crate::chain::Chain;
use crate::crypto::{Address, Hash};
use crate::wallet::Wallet;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Belohnungen gehen immer an diese Adresse: Eine gemeinsame Freigabe spart viel Gebühr.
pub const MINING: u32 = 0;
/// So viele unbenutzte Adressen liegen auf Vorrat.
pub const STOCK: usize = 1000;
const LOW: usize = STOCK / 2;
/// So weit wird nach einer Umschreibung zurückgegangen.
const RESCAN: u64 = 1440;
const FILE_HEADER: &str = "marbles-addresses-v2";
const EMPTY: &str = "Adressvorrat aufgebraucht, auffüllen mit: marbles wallet-refill";

pub struct Book {
    path: PathBuf,
    addresses: Vec<Address>,
    index: HashMap<Address, u32>,
    /// Wird gerade zum Empfangen angezeigt.
    receive: u32,
    /// Ab hier wurde noch keine Adresse herausgegeben.
    next: u32,
    /// Bis zu diesem Block nach eigenen Adressen durchsucht.
    scanned: (u64, Hash),
    /// Damit fällt beim Entsperren auf, wenn jemand Adressen ausgetauscht hat.
    seal: Hash,
}

/// Neben `wallet.txt` liegt `wallet.addresses`.
pub fn path_for(wallet: &Path) -> PathBuf {
    wallet.with_extension("addresses")
}

impl Book {
    pub fn create(wallet_path: &Path, wallet: &Wallet) -> io::Result<Self> {
        let mut book = Book {
            path: path_for(wallet_path),
            addresses: vec![],
            index: HashMap::new(),
            receive: 1,
            next: 2,
            scanned: (0, Hash::default()),
            seal: Hash::default(),
        };
        book.extend(wallet, STOCK);
        book.save()?;
        Ok(book)
    }

    pub fn open(wallet_path: &Path) -> io::Result<Self> {
        let path = path_for(wallet_path);
        let fail = |why| {
            io::Error::other(format!("{}: {why}, neu erzeugen mit: marbles wallet-refill", path.display()))
        };
        let text = std::fs::read_to_string(&path).map_err(|_| fail("Adressbuch fehlt"))?;
        let parse = || {
            let mut lines = text.lines();
            if lines.next()? != FILE_HEADER {
                return None;
            }
            let state: Vec<_> = lines.next()?.split(' ').collect();
            let [receive, next, height, id, seal] = state[..] else { return None };
            let hash = |s: &str| Some(Hash(hex::decode(s).ok()?.try_into().ok()?));
            let addresses = lines
                .map(|l| Some(Address::from_bytes(hex::decode(l).ok()?.try_into().ok()?)))
                .collect::<Option<Vec<_>>>()?;
            let book = Book {
                path: path.clone(),
                index: addresses.iter().zip(0..).map(|(a, i)| (*a, i)).collect(),
                receive: receive.parse().ok()?,
                next: next.parse().ok()?,
                scanned: (height.parse().ok()?, hash(id)?),
                seal: hash(seal)?,
                addresses,
            };
            let len = book.addresses.len();
            (book.receive > MINING && book.receive < book.next && book.next as usize <= len).then_some(book)
        };
        parse().ok_or_else(|| fail("Adressbuch beschädigt"))
    }

    pub fn save(&self) -> io::Result<()> {
        let mut text = format!(
            "{FILE_HEADER}\n{} {} {} {} {}\n",
            self.receive, self.next, self.scanned.0, self.scanned.1, self.seal
        );
        for a in &self.addresses {
            text.push_str(&hex::encode(a.to_bytes()));
            text.push('\n');
        }
        let tmp = self.path.with_extension("addresses.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(tmp, &self.path)
    }

    /// Hängt `count` Adressen an.
    pub fn extend(&mut self, wallet: &Wallet, count: usize) {
        let from = self.addresses.len() as u32;
        for i in from..from + count as u32 {
            let address = wallet.address_at(i);
            self.index.insert(address, i);
            self.addresses.push(address);
        }
        self.seal = wallet.seal(&self.addresses);
    }

    /// Nach dem Entsperren: Sind die Adressen echt? Füllt den Vorrat bei Bedarf auf.
    pub fn check(&mut self, wallet: &Wallet) -> Result<(), String> {
        self.check_seal(wallet)?;
        if self.is_low() {
            self.extend(wallet, STOCK - self.left());
            self.save().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn check_seal(&self, wallet: &Wallet) -> Result<(), String> {
        if self.seal != wallet.seal(&self.addresses) {
            return Err("ACHTUNG: Das Adressbuch wurde verändert. Gib keine Adresse daraus weiter, \
                        bis du es neu erzeugt hast: marbles wallet-refill"
                .into());
        }
        Ok(())
    }

    /// Ganz neue Liste. Das Siegel prüft, wer das Passwort hat.
    pub fn with_stock(wallet_path: &Path, addresses: Vec<Address>, seal: Hash) -> Option<Self> {
        let index: HashMap<_, _> = addresses.iter().zip(0..).map(|(a, i)| (*a, i)).collect();
        let (path, scanned) = (path_for(wallet_path), (0, Hash::default()));
        (addresses.len() >= 2 && index.len() == addresses.len())
            .then_some(Book { path, addresses, index, receive: 1, next: 2, scanned, seal })
    }

    pub fn append(&mut self, more: &[Address], seal: Hash) -> Result<(), String> {
        if more.iter().any(|a| self.index.contains_key(a)) {
            return Err("Adressen sind schon im Vorrat".into());
        }
        for a in more {
            self.index.insert(*a, self.addresses.len() as u32);
            self.addresses.push(*a);
        }
        self.seal = seal;
        self.save().map_err(|e| e.to_string())
    }

    pub fn seal(&self) -> Hash {
        self.seal
    }

    pub fn left(&self) -> usize {
        self.addresses.len() - self.next as usize
    }

    pub fn is_low(&self) -> bool {
        self.left() < LOW
    }

    pub fn len(&self) -> usize {
        self.addresses.len()
    }

    pub fn is_empty(&self) -> bool {
        self.addresses.is_empty()
    }

    pub fn addresses(&self) -> impl Iterator<Item = (u32, Address)> {
        (0..).zip(self.addresses.iter().copied())
    }

    pub fn find(&self, address: &Address) -> Option<u32> {
        self.index.get(address).copied()
    }

    /// Diese Adresse bleibt, bis darauf eine Zahlung bestätigt ist.
    pub fn receive(&self) -> Address {
        self.addresses[self.receive as usize]
    }

    /// Nächste frische Adresse, etwa für Wechselgeld.
    pub fn fresh(&mut self) -> Result<u32, String> {
        if self.left() == 0 {
            return Err(EMPTY.into());
        }
        self.next += 1;
        Ok(self.next - 1)
    }

    /// Viele frische auf einmal, gleich gespeichert. In einer Zeile, damit sie in ein Terminal passen.
    pub fn fresh_list(&mut self, count: usize) -> Result<Vec<Address>, String> {
        if self.left() < count {
            return Err(EMPTY.into());
        }
        let list = (0..count).map(|_| self.fresh().map(|i| self.addresses[i as usize])).collect::<Result<_, _>>()?;
        self.save().map_err(|e| e.to_string())?;
        Ok(list)
    }

    pub fn new_receive(&mut self) -> Result<Address, String> {
        self.receive = self.fresh()?;
        Ok(self.receive())
    }

    /// Auf Adresse `i` ist etwas eingegangen.
    pub(crate) fn seen(&mut self, i: u32) {
        self.next = self.next.max(i + 1);
        if i == self.receive {
            // Ist der Vorrat leer, bleibt es bei der alten: besser als gar keine.
            let _ = self.new_receive();
        }
    }

    /// Gibt Adressen unter `next` nicht noch einmal heraus.
    pub fn skip_to(&mut self, next: u32) {
        if next > self.next {
            self.next = next;
            let _ = self.new_receive();
        }
    }

    pub fn next(&self) -> u32 {
        self.next
    }

    pub fn rescan_from_start(&mut self) {
        self.scanned = (0, Hash::default());
    }

    /// Sucht neue Blöcke nach Zahlungen an uns ab.
    pub fn scan(&mut self, chain: &Chain) -> Result<(), String> {
        let (height, id) = self.scanned;
        let known = chain.id_at(height) == Some(id);
        let from = if known { height } else { height.min(chain.height()).saturating_sub(RESCAN) };
        if known && from == chain.height() {
            return Ok(());
        }
        let before = (self.receive, self.next);
        for h in from + 1..=chain.height() {
            let id = chain.id_at(h).expect("Höhe eben geprüft");
            let block = chain.content(&id).map_err(|e| e.to_string())?.ok_or("Blockinhalt fehlt")?;
            for output in block.txs.iter().flat_map(|tx| &tx.outputs) {
                if let Some(i) = self.find(&output.to) {
                    self.seen(i);
                }
            }
        }
        self.scanned = (chain.height(), chain.tip());
        // Ein verlorener Suchstand kostet nur Zeit, eine verlorene Adresse mehr.
        if before != (self.receive, self.next) || chain.height().is_multiple_of(RESCAN) {
            self.save().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
