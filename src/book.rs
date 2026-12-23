//! Adressbuch der Wallet: welche Adressen uns gehören und welche als nächste dran ist.
//!
//! Ein ML-DSA-Schlüssel lässt sich nicht ohne Geheimnis ableiten. Deshalb liegt hier
//! ein Vorrat fertiger Adressen: Guthaben ansehen, empfangen und minen geht so ohne
//! Passwort. Alles in dieser Datei lässt sich aus den 24 Wörtern neu erzeugen.

use crate::chain::Chain;
use crate::contacts::replace;
use crate::crypto::{Address, Hash};
use crate::mailbox::{Reach, Recipient, SECRET_LEN, Secret};
use crate::wallet::{Wallet, WalletFile};
use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Zu jeder Nummer gibt es zwei Adressen. Sie haben nichts gemeinsam: Wer von einer ausgibt, verrät die andere nicht.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Form {
    /// Wie bis 0.7.3.
    Short,
    /// Mit Postfach, siehe `mailbox`.
    Long,
}

/// Eine eigene Adresse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Own {
    pub index: u32,
    pub form: Form,
}

impl Own {
    pub const fn short(index: u32) -> Self {
        Own { index, form: Form::Short }
    }

    pub const fn long(index: u32) -> Self {
        Own { index, form: Form::Long }
    }
}

/// Belohnungen gehen immer an diese Adresse: Eine gemeinsame Freigabe spart viel Gebühr. An ihr erkennen
/// wir auch die Wallet, deshalb bleibt sie für immer kurz.
pub const MINING: Own = Own::short(0);
/// So viele unbenutzte Adressen liegen auf Vorrat.
pub const STOCK: usize = 1000;
const LOW: usize = STOCK / 2;
/// So weit wird nach einer Umschreibung zurückgegangen.
const RESCAN: u64 = 1440;
const HEADER: &str = "marbles-addresses-v3";
const OLD_HEADER: &str = "marbles-addresses-v2";
const EMPTY: &str = "Adressvorrat aufgebraucht, auffüllen mit: marbles wallet-refill";

/// Beide Adressen einer Nummer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub short: Address,
    pub long: Address,
    /// Steht im Text zum Weitergeben. An das Geld kommt damit niemand.
    pub secret: Secret,
}

impl Row {
    pub const LEN: usize = 2 * Address::LEN + SECRET_LEN;

    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let all = [&self.short.to_bytes()[..], &self.long.to_bytes(), &self.secret.0].concat();
        all.try_into().expect("feste Länge")
    }

    pub fn from_bytes(b: &[u8; Self::LEN]) -> Self {
        let address = |at: usize| Address::from_bytes(b[at..at + Address::LEN].try_into().expect("feste Länge"));
        Row { short: address(0), long: address(Address::LEN), secret: Secret(b[2 * Address::LEN..].try_into().expect("feste Länge")) }
    }
}

pub struct Book {
    wallet_path: PathBuf,
    short: Vec<Address>,
    /// Genauso viele, oder keine: Dann hat seit dem Update noch niemand das Passwort eingegeben.
    long: Vec<(Address, Secret)>,
    index: HashMap<Address, Own>,
    /// Wird gerade zum Empfangen angezeigt.
    receive: u32,
    /// Ab hier wurde noch keine Adresse herausgegeben. Eine Zahlung auf eine der beiden verbraucht die Nummer.
    next: u32,
    /// Bis zu diesem Block nach eigenen Adressen durchsucht.
    scanned: (u64, Hash),
    /// Damit fällt beim Entsperren auf, wenn jemand Adressen ausgetauscht hat.
    seal: Hash,
}

/// Neben `wallet.txt` liegt `wallet.addresses-v3`. Die Fassungen bis 0.7.3 kennen nur `wallet.addresses`. Die bleibt
/// liegen, damit man zu ihnen zurückkann.
fn path_for(wallet: &Path, form: Form) -> PathBuf {
    wallet.with_extension(if form == Form::Long { "addresses-v3" } else { "addresses" })
}

/// Eine Datei, die beschädigt ist oder zu einer anderen Wallet gehört, kommt zur Seite. Gelöscht wird sie nicht.
/// Liefert, ob es eine gab.
fn set_aside(wallet: &Path, owner: &Address) -> io::Result<bool> {
    let path = path_for(wallet, Form::Long);
    if !path.exists() || Book::read(wallet, Form::Long).is_ok_and(|b| b.short[0] == *owner) {
        return Ok(false);
    }
    let free = (1..).map(|n| wallet.with_extension(format!("addresses-v3.alt{n}"))).find(|p| !p.exists());
    std::fs::rename(path, free.expect("irgendeine ist frei")).map(|()| true)
}

impl Book {
    pub fn create(wallet_path: &Path, wallet: &Wallet) -> io::Result<Self> {
        let rows = wallet.rows(0..STOCK as u32);
        let mut book = Self::with_stock(wallet_path, &rows, wallet.seal_rows(&rows)).expect("frisch erzeugt");
        book.save_both(wallet.seal_old(&rows))?;
        Ok(book)
    }

    pub fn open(wallet_path: &Path) -> io::Result<Self> {
        let owner = WalletFile::open(wallet_path)?.address;
        // Sie fehlt, ist beschädigt, oder mit 0.7.3 kam inzwischen eine andere Wallet hierher. Dann gilt die alte, bis
        // jemand das Passwort eingibt.
        let Some(mut book) = Self::read(wallet_path, Form::Long).ok().filter(|b| b.short[0] == owner) else {
            return Self::read(wallet_path, Form::Short);
        };
        book.catch_up();
        Ok(book)
    }

    /// Vielleicht hat 0.7.3 inzwischen Adressen herausgegeben. Durchsucht hat sie nur nach kurzen.
    fn catch_up(&mut self) {
        if let Some(old) = Self::read(&self.wallet_path, Form::Short).ok().filter(|old| old.short[0] == self.short[0]) {
            self.skip_to(old.next);
        }
    }

    fn read(wallet_path: &Path, form: Form) -> io::Result<Self> {
        let path = path_for(wallet_path, form);
        let fail = |why| {
            io::Error::other(format!("{}: {why}, neu erzeugen mit: marbles wallet-refill", path.display()))
        };
        let text = std::fs::read_to_string(&path).map_err(|_| fail("Adressbuch fehlt"))?;
        let parse = || {
            let mut lines = text.lines();
            if lines.next()? != (if form == Form::Long { HEADER } else { OLD_HEADER }) {
                return None;
            }
            let state: Vec<_> = lines.next()?.split(' ').collect();
            let [receive, next, height, id, seal] = state[..] else { return None };
            let hash = |s: &str| Some(Hash(hex::decode(s).ok()?.try_into().ok()?));
            let (mut short, mut long) = (vec![], vec![]);
            for line in lines {
                let raw = hex::decode(line).ok()?;
                if form == Form::Long {
                    let row = Row::from_bytes(&raw.try_into().ok()?);
                    short.push(row.short);
                    long.push((row.long, row.secret));
                } else {
                    short.push(Address::from_bytes(raw.try_into().ok()?));
                }
            }
            let (receive, next) = (receive.parse().ok()?, next.parse().ok()?);
            let scanned = (height.parse().ok()?, hash(id)?);
            let mut book =
                Book { wallet_path: wallet_path.into(), short, long, index: HashMap::new(), receive, next, scanned, seal: hash(seal)? };
            book.index = book.addresses().map(|(own, a)| (a, own)).collect();
            (receive > MINING.index && receive < next && next as usize <= book.len()).then_some(book)
        };
        parse().ok_or_else(|| fail("Adressbuch beschädigt"))
    }

    pub fn save(&self) -> io::Result<()> {
        if self.has_long() { self.write(Form::Long, &self.seal) } else { self.write(Form::Short, &self.seal) }
    }

    /// Für eine ganz neue Liste. `old_seal` gilt für die Datei, die 0.7.3 liest.
    pub fn save_both(&mut self, old_seal: Hash) -> io::Result<()> {
        set_aside(&self.wallet_path, &self.short[0])?;
        self.write(Form::Short, &old_seal)?;
        self.write(Form::Long, &self.seal)
    }

    fn write(&self, form: Form, seal: &Hash) -> io::Result<()> {
        let header = if form == Form::Long { HEADER } else { OLD_HEADER };
        let mut text = format!("{header}\n{} {} {} {} {seal}\n", self.receive, self.next, self.scanned.0, self.scanned.1);
        if form == Form::Long {
            self.rows().iter().for_each(|r| text += &(hex::encode(r.to_bytes()) + "\n"));
        } else {
            self.short.iter().for_each(|a| text += &(hex::encode(a.to_bytes()) + "\n"));
        }
        replace(&path_for(&self.wallet_path, form), text.as_bytes())
    }

    /// Kennt das Buch schon beide Formen?
    pub fn has_long(&self) -> bool {
        !self.long.is_empty()
    }

    fn rows(&self) -> Vec<Row> {
        self.short.iter().zip(&self.long).map(|(short, (long, secret))| Row { short: *short, long: *long, secret: *secret }).collect()
    }

    /// Nach dem Entsperren: Sind die Adressen echt?
    pub fn check_seal(&self, wallet: &Wallet) -> Result<(), String> {
        let right = if self.has_long() { wallet.seal_rows(&self.rows()) } else { wallet.seal_short(&self.short) };
        if self.seal != right {
            return Err("ACHTUNG: Das Adressbuch wurde verändert. Gib keine Adresse daraus weiter, \
                        bis du es neu erzeugt hast: marbles wallet-refill"
                .into());
        }
        Ok(())
    }

    /// Diese Nummern fehlen: alle langen Adressen nach dem Update, oder ein knapper Vorrat.
    fn missing(&self) -> Range<u32> {
        let from = if self.has_long() { self.len() } else { 0 };
        let to = if self.is_low() { self.next as usize + STOCK } else { self.len() };
        from as u32..to as u32
    }

    /// Ergänzt, was fehlt, aber nur im Speicher. Die Datei schreibt die Node, sie bekommt dafür diese Zeilen.
    pub fn fill(&mut self, wallet: &Wallet) -> Result<Vec<Row>, String> {
        let rows = wallet.rows(self.missing());
        if !rows.is_empty() {
            self.grow(&rows, Hash::default())?;
            self.seal = wallet.seal_rows(&self.rows());
        }
        Ok(rows)
    }

    fn grow(&mut self, rows: &[Row], seal: Hash) -> Result<(), String> {
        let known = if self.has_long() { 0 } else { self.len() };
        let fits = rows.len() >= known && rows.iter().zip(&self.short[..known]).all(|(row, short)| row.short == *short);
        let from = self.len() - known;
        let mut index = self.index.clone();
        let new = (from as u32..).zip(rows).all(|(i, row)| {
            (i < self.len() as u32 || index.insert(row.short, Own::short(i)).is_none()) && index.insert(row.long, Own::long(i)).is_none()
        });
        if !fits || !new {
            return Err("Adressen sind schon im Vorrat".into());
        }
        self.index = index;
        self.short.extend(rows[known..].iter().map(|r| r.short));
        self.long.extend(rows.iter().map(|r| (r.long, r.secret)));
        self.seal = seal;
        Ok(())
    }

    /// Für die Node: übernimmt die Zeilen aus `fill` und speichert sie.
    pub fn adopt(&mut self, rows: &[Row], seal: Hash) -> Result<(), String> {
        self.grow(rows, seal)?;
        // Bisher reichte der Vorrat vielleicht nicht so weit.
        self.catch_up();
        if set_aside(&self.wallet_path, &self.short[0]).map_err(|e| e.to_string())? {
            // Was seither auf langen Adressen ankam, hat niemand gesehen.
            self.rescan_from_start();
        }
        self.save().map_err(|e| e.to_string())
    }

    /// Ganz neue Liste. Das Siegel prüft, wer das Passwort hat.
    pub fn with_stock(wallet_path: &Path, rows: &[Row], seal: Hash) -> Option<Self> {
        let mut book = Book {
            wallet_path: wallet_path.into(),
            short: vec![],
            long: vec![],
            index: HashMap::new(),
            receive: 1,
            next: 2,
            scanned: (0, Hash::default()),
            seal,
        };
        (rows.len() >= 2 && book.grow(rows, seal).is_ok()).then_some(book)
    }

    pub fn seal(&self) -> Hash {
        self.seal
    }

    pub fn left(&self) -> usize {
        self.len() - self.next as usize
    }

    pub fn is_low(&self) -> bool {
        self.left() < LOW
    }

    pub fn len(&self) -> usize {
        self.short.len()
    }

    pub fn is_empty(&self) -> bool {
        self.short.is_empty()
    }

    /// Alle eigenen, je Nummer erst die kurze.
    pub fn addresses(&self) -> impl Iterator<Item = (Own, Address)> {
        (0..).zip(&self.short).flat_map(|(i, short)| {
            let long = self.long.get(i as usize).map(|(long, _)| (Own::long(i), *long));
            [(Own::short(i), *short)].into_iter().chain(long)
        })
    }

    pub fn find(&self, address: &Address) -> Option<Own> {
        self.index.get(address).copied()
    }

    /// Diese Adresse bleibt, bis darauf eine Zahlung bestätigt ist.
    pub fn receive(&self) -> Address {
        self.short[self.receive as usize]
    }

    /// Dieselbe Nummer als langer Text. Solange kein Vermittler das Postfach kennt, zeigt ihn keine App.
    pub fn receive_long(&self, hosts: Vec<[u8; 32]>) -> Option<Recipient> {
        let (address, secret) = *self.long.get(self.receive as usize)?;
        Some(Recipient { address, mailbox: Some(Reach::new(secret, hosts)?) })
    }

    /// Nummer der Adresse, die gerade angezeigt wird.
    pub(crate) fn shown(&self) -> u32 {
        self.receive
    }

    /// Die Geheimnisse aller Postfächer.
    pub(crate) fn boxes(&self) -> impl Iterator<Item = (u32, Secret)> {
        (0..).zip(self.long.iter().map(|(_, secret)| *secret))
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
        let list = (0..count).map(|_| self.fresh().map(|i| self.short[i as usize])).collect::<Result<_, _>>()?;
        self.save().map_err(|e| e.to_string())?;
        Ok(list)
    }

    pub fn new_receive(&mut self) -> Result<Address, String> {
        self.receive = self.fresh()?;
        Ok(self.receive())
    }

    /// Auf einer der beiden Adressen von Nummer `i` ist etwas eingegangen.
    pub(crate) fn seen(&mut self, i: u32) {
        self.next = self.next.max(i + 1);
        if i == self.receive {
            // Ist der Vorrat leer, bleibt es bei der alten: besser als gar keine.
            let _ = self.new_receive();
        }
    }

    /// Gibt Adressen unter `next` nicht noch einmal heraus.
    pub fn skip_to(&mut self, next: u32) {
        // Reicht der Vorrat nicht so weit, ist er danach leer und wird beim nächsten Entsperren aufgefüllt.
        let next = next.min(self.len() as u32);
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
                if let Some(own) = self.find(&output.to) {
                    self.seen(own.index);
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
