//! Wallet: 32 Byte Zufall, daraus alle Schlüssel. Als Backup 24 Wörter.
//!
//! Jede Adresse lässt zwei Wege zu: den ML-DSA-Schlüssel für den Alltag und einen
//! verborgenen Ersatzschlüssel, der nur auf Hashes beruht. Wird ML-DSA je gebrochen
//! und vom Netz gesperrt, sind die Coins darüber noch zu retten.
//!
//! ML-DSA merkt sich anders als XMSS keinen Zustand. Ein altes Backup ist daher
//! genauso sicher wie ein neues. Adressen stehen offen auf der Platte: Zum Minen
//! und für das Guthaben ist kein Passwort nötig, nur zum Bezahlen.

use crate::book::{Book, Form, MINING, Own, Row};
use crate::chain::{Chain, Utxo};
use crate::conditions::{Condition, KeyId, address_of, fingerprint, unlock, unlock_size};
use crate::crypto::{Address, Hash, KeyPair, SCHEME_ML_DSA_65, SCHEME_SLH_DSA_128S, tagged_hash};
use crate::mailbox::{self, Card, Host, Mailbox, Recipient};
use crate::mempool::{CALM, MAX_TX_SIZE, Mempool, fee_at, min_fee};
use crate::params::{MAX_MONEY, Params};
use crate::shared::Member;
use crate::types::{INPUT_SIZE, OUTPUT_SIZE, OutPoint, TX_OVERHEAD, TX_VERSION, Transaction, TxOutput};
use argon2::{Algorithm, Argon2, Params as ArgonParams, Version};
use bip39::{Language, Mnemonic};
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use zeroize::Zeroizing;

const FILE_HEADER: &str = "marbles-wallet-v3";

type Seed = Zeroizing<[u8; 32]>;

/// Liegt diese Datei bei den Kanälen, hat die Wallet noch nicht alle Vermittler gefragt, ob
/// sie Kanäle von früher kennen. Siehe `instant::safe`.
pub(crate) const SEARCH: &str = "search";

pub(crate) const NOT_ENOUGH: &str = "nicht genug verfügbares Guthaben (inklusive Gebühr)";
/// Das Guthaben, das in die Zahlung muss, ist nicht zu haben. Nie durch ein anderes ersetzen, siehe `Funds::must`.
pub(crate) const NO_PLEDGE: &str = "Das vorgemerkte Guthaben ist nicht verfügbar";

/// Woran wir eben erzeugte Wörter erkennen, bis daraus eine Wallet wird. Zu ihnen kann es
/// noch keine Kanäle geben.
static FRESH: Mutex<Vec<Hash>> = Mutex::new(vec![]);

fn mark_of(seed: &Seed) -> Hash {
    tagged_hash("marbles/fresh-words", &[&seed[..]])
}

/// Entsperrte Wallet mit geheimen Schlüsseln.
pub struct Wallet {
    seed: Seed,
    /// Für alle Adressen derselbe, weil seine Erzeugung dauert.
    backup: KeyPair,
}

/// Schlüssel und Bedingungen einer einzelnen Adresse.
pub(crate) struct Slot {
    pub(crate) everyday: KeyPair,
    /// In der Reihenfolge von `Key`: Jeder Weg darf allein ausgeben.
    pub(crate) conditions: [Condition; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Everyday = 0,
    /// Nur im Notfall, siehe `EMERGENCY.md`: Die Zahlung ist rund anderthalbmal so groß.
    Backup = 1,
}

/// Verschlüsselte Wallet, wie sie auf der Platte liegt. Wird nach dem Anlegen nie mehr
/// verändert, alles Veränderliche steht im Adressbuch daneben (siehe `book`).
pub struct WalletFile {
    /// Adresse für Belohnungen.
    pub address: Address,
    salt: [u8; 16],
    nonce: [u8; 24],
    data: Vec<u8>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Balance {
    pub spendable: u64,
    /// Mining-Belohnungen, die noch reifen.
    pub immature: u64,
    /// In wartenden Zahlungen gebunden.
    pub pending: u64,
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(b)
}

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// Argon2id macht jedes Raten eines Passworts teuer (64 MB, 3 Durchgänge).
fn cipher(password: &str, salt: &[u8; 16]) -> io::Result<XChaCha20Poly1305> {
    let params = ArgonParams::new(64 * 1024, 3, 1, Some(32)).map_err(|e| io::Error::other(e.to_string()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut key[..])
        .map_err(|e| io::Error::other(e.to_string()))?;
    XChaCha20Poly1305::new_from_slice(&key[..]).map_err(|_| io::Error::other("Schlüssellänge"))
}

fn words_of(seed: &Seed) -> Zeroizing<String> {
    let words = Mnemonic::from_entropy_in(Language::English, &seed[..]).expect("32 Bytes sind gültig");
    Zeroizing::new(words.to_string())
}

/// Liest 24 Wörter. Die eingebaute Prüfsumme entdeckt fast alle Schreibfehler.
fn seed_of(words: &str) -> io::Result<Seed> {
    let clean = Zeroizing::new(words.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase());
    let parsed = Mnemonic::parse_in_normalized(Language::English, &clean)
        .map_err(|_| invalid("Backup-Wörter ungültig (Schreibfehler oder falsche Reihenfolge?)"))?;
    let entropy = Zeroizing::new(parsed.to_entropy());
    let seed = <[u8; 32]>::try_from(&entropy[..]).map_err(|_| invalid("es müssen genau 24 Wörter sein"))?;
    Ok(Zeroizing::new(seed))
}

/// Eine neue Wallet neben ihrem Platz. Gesperrt, damit nie zwei zugleich entstehen: Die zweite
/// überschriebe der ersten den Adressvorrat.
struct Place<'a> {
    path: &'a Path,
    tmp: PathBuf,
    file: File,
}

impl<'a> Place<'a> {
    fn new(path: &'a Path) -> io::Result<Self> {
        let tmp = path.with_extension("txt.new");
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&tmp)?;
        file.try_lock().map_err(|_| io::Error::other("Hier entsteht gerade schon eine Wallet"))?;
        // Auch ein Rest von früher darf nur für uns lesbar sein.
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        let place = Place { path, tmp, file };
        place.is_free()?;
        Ok(place)
    }

    /// Auch ein Verweis ins Leere ist eine Wallet, etwa auf einem abgezogenen Stick.
    fn is_free(&self) -> io::Result<()> {
        match self.path.symlink_metadata() {
            Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "Hier gibt es schon eine Wallet")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Überschreibt nie etwas.
    fn publish(self) -> io::Result<()> {
        match std::fs::hard_link(&self.tmp, self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            // Manche Laufwerke, etwa USB-Sticks, können das nicht.
            Err(_) => {
                self.is_free()?;
                std::fs::rename(&self.tmp, self.path)?;
            }
        }
        // Auch der Eintrag im Ordner muss einen Stromausfall überstehen.
        #[cfg(unix)]
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = File::open(dir).and_then(|d| d.sync_all());
        }
        Ok(())
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tmp);
    }
}

impl WalletFile {
    /// Neue Wallet. Liefert auch die Backup-Wörter, sie werden nie gespeichert.
    /// Überschreibt nie eine vorhandene Datei.
    pub fn create(path: &Path, password: &str) -> io::Result<(Self, Zeroizing<String>)> {
        let seed = Zeroizing::new(random::<32>()?);
        Ok((Self::write(path, &seed, password, false)?, words_of(&seed)))
    }

    /// Neue Wörter, ohne schon eine Datei anzulegen. Weiter mit `restore`.
    pub fn new_words() -> io::Result<Zeroizing<String>> {
        let seed = Zeroizing::new(random::<32>()?);
        FRESH.lock().unwrap_or_else(PoisonError::into_inner).push(mark_of(&seed));
        Ok(words_of(&seed))
    }

    /// Prüft die Wörter, ohne etwas anzulegen.
    pub fn check_words(words: &str) -> io::Result<()> {
        seed_of(words).map(|_| ())
    }

    pub fn restore(path: &Path, words: &str, password: &str) -> io::Result<Self> {
        let seed = seed_of(words)?;
        let (mark, fresh) = (mark_of(&seed), || FRESH.lock().unwrap_or_else(PoisonError::into_inner));
        let is_fresh = fresh().contains(&mark);
        let file = Self::write(path, &seed, password, !is_fresh)?;
        fresh().retain(|m| *m != mark);
        Ok(file)
    }

    /// Alles oder nichts: Die Wallet selbst erscheint erst, wenn auch der Adressvorrat und der
    /// Suchauftrag liegen. Scheitert vorher etwas, geht es einfach noch einmal.
    fn write(path: &Path, seed: &Seed, password: &str, search: bool) -> io::Result<Self> {
        crate::passwords::check(password).map_err(|why| invalid(&why))?;
        let wallet = Wallet::from_seed(seed);
        let address = wallet.address();
        let (salt, nonce) = (random()?, random()?);
        let data = cipher(password, &salt)?
            .encrypt(&nonce.into(), Payload { msg: &seed[..], aad: &address.to_bytes() })
            .map_err(|_| io::Error::other("Verschlüsselung fehlgeschlagen"))?;
        let place = Place::new(path)?;
        place.file.set_len(0)?;
        writeln!(
            &place.file,
            "{FILE_HEADER}\n{}\n{}\n{}\n{}",
            hex::encode(address.to_bytes()),
            hex::encode(salt),
            hex::encode(nonce),
            hex::encode(&data)
        )?;
        place.file.sync_all()?;
        Book::create(path, &wallet)?;
        if search {
            let dir = path.with_file_name("instant");
            std::fs::create_dir_all(&dir)?;
            File::create(dir.join(SEARCH))?.sync_all()?;
        }
        place.publish()?;
        Ok(WalletFile { address, salt, nonce, data })
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        if ["marbles-wallet-v1\n", "marbles-wallet-v2\n"].iter().any(|old| text.starts_with(old)) {
            return Err(invalid(
                "Wallet aus einer älteren Testversion. Datei umbenennen und mit wallet-restore und den 24 Wörtern neu anlegen",
            ));
        }
        let parse = || {
            let mut lines = text.lines();
            if lines.next()? != FILE_HEADER {
                return None;
            }
            let mut field = || hex::decode(lines.next()?).ok();
            Some(WalletFile {
                address: Address::from_bytes(field()?.try_into().ok()?),
                salt: field()?.try_into().ok()?,
                nonce: field()?.try_into().ok()?,
                data: field()?,
            })
        };
        parse().ok_or_else(|| invalid("Wallet-Datei beschädigt"))
    }

    pub fn unlock(&self, password: &str) -> io::Result<Wallet> {
        let raw = cipher(password, &self.salt)?
            .decrypt(&self.nonce.into(), Payload { msg: &self.data, aad: &self.address.to_bytes() })
            .map_err(|_| invalid("Passwort falsch"))?;
        let raw = Zeroizing::new(raw);
        let seed = <[u8; 32]>::try_from(&raw[..]).map_err(|_| invalid("Wallet-Datei beschädigt"))?;
        Ok(Wallet::from_seed(&Zeroizing::new(seed)))
    }

    /// Gehören diese Backup-Wörter zu dieser Wallet?
    pub fn matches(&self, words: &str) -> io::Result<bool> {
        Ok(Wallet::from_seed(&*seed_of(words)?).address() == self.address)
    }
}

/// Wo die Wallet ihre Guthaben findet: eigene Kette oder geprüfte Beweise.
pub trait Funds {
    fn params(&self) -> &Params;
    fn height(&self) -> u64;
    /// Stand der ruhigen Uhr, danach richten sich alle Fristen.
    fn clock(&self) -> u64;
    fn utxos_of(&self, address: Address) -> Vec<(OutPoint, Utxo)>;
    fn utxo(&self, at: &OutPoint) -> Option<Utxo>;
    /// Was man gerade bieten muss, siehe `mempool::fee_at`.
    fn rate(&self) -> u64 {
        CALM
    }
    /// Dieses Guthaben muss die Zahlung ausgeben. So schließen sich zwei auf der Kette gegenseitig aus.
    fn must(&self) -> Option<OutPoint> {
        None
    }
    /// Dieses hält ein Auftrag fest. Andere nehmen es nur, wenn es sonst nicht reicht.
    fn avoids(&self, _: &OutPoint) -> bool {
        false
    }
}

impl Funds for Chain {
    fn params(&self) -> &Params {
        &self.params
    }
    fn height(&self) -> u64 {
        self.height()
    }
    fn clock(&self) -> u64 {
        self.clock()
    }
    fn utxos_of(&self, address: Address) -> Vec<(OutPoint, Utxo)> {
        self.utxos_of(address)
    }
    fn utxo(&self, at: &OutPoint) -> Option<Utxo> {
        self.utxo(at)
    }
}

pub fn is_mature(chain: &impl Funds, utxo: &Utxo) -> bool {
    !utxo.coinbase || chain.height() + 1 >= utxo.height + chain.params().coinbase_maturity
}

pub fn balance(chain: &impl Funds, pool: &Mempool, addresses: impl IntoIterator<Item = Address>) -> Balance {
    let mut b = Balance::default();
    for (at, utxo) in addresses.into_iter().flat_map(|a| chain.utxos_of(a)) {
        let slot = if pool.is_spent(&at) {
            &mut b.pending
        } else if is_mature(chain, &utxo) {
            &mut b.spendable
        } else {
            &mut b.immature
        };
        *slot += utxo.output.amount;
    }
    b
}

type Coin = (OutPoint, TxOutput);
/// So viele Beträge räumen wir bei einer Zahlung höchstens mit auf.
const MAX_EXTRA: usize = 20;

/// Womit eine Zahlung bezahlt wird.
struct Choice {
    coins: Vec<(Own, Coin)>,
    /// Wechselgeld, 0 für keins.
    change: u64,
    fee: u64,
}

/// Größe einer Freigabe je Form. Bei jeder Wallet gleich, deshalb braucht es dafür keine Geheimnisse.
fn unlock_sizes(key: Key) -> [usize; 2] {
    let any = |scheme, salt| Condition { salt, ..Condition::keys(1, vec![KeyId { scheme, hash: Hash::default() }]) };
    [None, Some(Hash::default())].map(|salt| {
        unlock_size(&[any(SCHEME_ML_DSA_65, salt), any(SCHEME_SLH_DSA_128S, Some(Hash::default()))], key as usize)
    })
}

/// Sucht Guthaben aus `sources` für `amount`, ausgegeben mit `key`.
fn choose(chain: &impl Funds, pool: &Mempool, sources: impl IntoIterator<Item = (Own, Address)>, key: Key, amount: u64) -> Result<Choice, String> {
    let sources: Vec<_> = sources.into_iter().collect();
    match choose_from(chain, pool, &sources, key, amount, true) {
        Err(why) if why == NOT_ENOUGH => choose_from(chain, pool, &sources, key, amount, false),
        found => found,
    }
}

/// `spares`: ohne das, was ein Auftrag festhält.
fn choose_from(chain: &impl Funds, pool: &Mempool, sources: &[(Own, Address)], key: Key, amount: u64, spares: bool) -> Result<Choice, String> {
    if amount == 0 || amount > MAX_MONEY {
        return Err("ungültiger Betrag".into());
    }
    let rate = chain.rate();
    let sizes = unlock_sizes(key);
    let unlock = |own: &Own| sizes[own.form as usize];
    let sum = |coins: &[Coin]| coins.iter().map(|(_, o)| o.amount).sum::<u64>();
    let mut groups: Vec<(Own, Vec<Coin>)> = vec![];
    let must = chain.must();
    for (i, address) in sources.iter().copied() {
        let usable = |(at, u): (OutPoint, Utxo)| {
            let is_free = Some(at) == must || !(spares && chain.avoids(&at));
            (is_mature(chain, &u) && !pool.is_spent(&at) && is_free).then_some((at, u.output))
        };
        let mut coins: Vec<Coin> = chain.utxos_of(address).into_iter().filter_map(usable).collect();
        // Was weniger wert ist als seine eigene Gebühr, hilft nicht.
        coins.retain(|(_, o)| o.amount > fee_at(rate, INPUT_SIZE, 0, 0));
        if sum(&coins) > fee_at(rate, unlock(&i) + INPUT_SIZE, 0, 0) {
            coins.sort_by_key(|(_, o)| Reverse(o.amount));
            groups.push((i, coins));
        }
    }
    // Volle Adressen zuerst: Jede weitere kostet eine Freigabe und verrät, dass
    // sie zur selben Wallet gehört.
    groups.sort_by_key(|(_, coins)| Reverse(sum(coins)));

    // `unlocks`: alle Freigaben zusammen, in Bytes.
    let size = |inputs: usize, unlocks: usize| TX_OVERHEAD + unlocks + inputs * INPUT_SIZE + 2 * OUTPUT_SIZE;
    let weight = |open: &BTreeSet<Own>| open.iter().map(unlock).sum::<usize>();
    let cost = |inputs, unlocks| amount + fee_at(rate, size(inputs, unlocks), inputs, 2);
    // Nimmt der Reihe nach, bis es reicht. `Err(true)`: Es reichte, passt aber nicht hinein.
    let gather = |order: &mut dyn Iterator<Item = (Own, Coin)>| {
        let (mut total, mut coins, mut open) = (0u64, vec![], BTreeSet::new());
        for (i, coin) in order {
            open.insert(i);
            if size(coins.len() + 1, weight(&open)) > MAX_TX_SIZE {
                return Err(true);
            }
            total += coin.1.amount;
            coins.push((i, coin));
            if total >= cost(coins.len(), weight(&open)) {
                return Ok((total, coins, open));
            }
        }
        Err(false)
    };
    // Zwei Reihenfolgen, die kleinere Zahlung gewinnt: Adresse für Adresse, oder die größten
    // Beträge zuerst. Sonst könnte jeder eine Adresse mit Kleinstbeträgen verstopfen.
    let all = || groups.iter().flat_map(|(i, coins)| coins.iter().map(|c| (*i, *c)));
    let is_must = |(_, (at, _)): &(Own, Coin)| Some(*at) == must;
    if must.is_some() && !all().any(|c| is_must(&c)) {
        return Err(NO_PLEDGE.into());
    }
    // Was hinein muss, kommt in beiden zuerst.
    let each = || all().filter(is_must).chain(all().filter(|c| !is_must(c)));
    let mut largest: Vec<_> = each().collect();
    largest.sort_by_key(|c| (!is_must(c), Reverse(c.1.1.amount)));
    let found = [gather(&mut each()), gather(&mut largest.into_iter())];
    let is_full = found.contains(&Err(true));
    let best = found.into_iter().flatten().min_by_key(|(_, coins, open)| size(coins.len(), weight(open)));
    let Some((mut total, mut coins, open)) = best else {
        let full = "Guthaben liegt auf zu vielen Adressen, bitte in kleineren Beträgen senden";
        return Err(if is_full { full } else { NOT_ENOUGH }.into());
    };
    // Benutzte Adressen leeren wir möglichst ganz, dann brauchen wir sie nie wieder. Aber nur
    // ein Stück weit: Sonst triebe jeder unsere Gebühr hoch, der uns Krümel schickt.
    // Belohnungen nur nach Bedarf, sonst steckt beim Bezahlen alles fest.
    let taken: HashSet<_> = coins.iter().map(|(_, (at, _))| *at).collect();
    let left = each().filter(|(i, (at, _))| *i != MINING && open.contains(i) && !taken.contains(at));
    let mut left: Vec<_> = left.collect();
    left.sort_by_key(|(_, (_, o))| Reverse(o.amount));
    for (i, coin) in left.into_iter().take(MAX_EXTRA) {
        if size(coins.len() + 1, weight(&open)) <= MAX_TX_SIZE {
            total += coin.1.amount;
            coins.push((i, coin));
        }
    }
    let rest = total - cost(coins.len(), weight(&open));
    // Kleinstbeträge wären beim Ausgeben teurer als ihr Wert. Wechselgeld liegt immer auf kurzen Adressen.
    let change = if rest > fee_at(rate, unlock(&MINING) + INPUT_SIZE, 0, 0) { rest } else { 0 };
    Ok(Choice { coins, change, fee: total - amount - change })
}

/// Gebühr, die `Wallet::pay_from` mit dem Alltagsschlüssel zahlen würde. Braucht keine Geheimnisse.
pub(crate) fn fee_for(chain: &impl Funds, sources: impl IntoIterator<Item = (Own, Address)>, amount: u64) -> Result<u64, String> {
    choose(chain, &Mempool::default(), sources, Key::Everyday, amount).map(|c| c.fee)
}

impl Wallet {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let seed = Zeroizing::new(*seed);
        let backup = KeyPair::slh_dsa(&derive(&seed, "marbles/wallet-backup-key", 0));
        Wallet { seed, backup }
    }

    pub(crate) fn slot(&self, own: Own) -> Slot {
        // Je Form eigene Schlüssel und ein eigenes Salz: Sonst verriete die eine Adresse beim Ausgeben die andere.
        let (key, backup_salt, salt) = match own.form {
            Form::Short => ("marbles/wallet-key", "marbles/wallet-backup-salt", None),
            Form::Long => ("marbles/box-wallet-key", "marbles/box-backup-salt", Some(self.mailbox(own.index).salt())),
        };
        let everyday = KeyPair::ml_dsa(&derive(&self.seed, key, own.index));
        let mut conditions = [&everyday, &self.backup].map(|k| Condition::keys(1, vec![k.id()]));
        conditions[0].salt = salt;
        // Der Ersatzweg ist bei jeder Zahlung als Hash sichtbar. Das Salz verhindert,
        // dass man daran mehrere Adressen einer Wallet erkennt.
        conditions[1].salt = Some(Hash(*derive(&self.seed, backup_salt, own.index)));
        Slot { everyday, conditions }
    }

    pub fn address_at(&self, own: Own) -> Address {
        address_of(&self.slot(own).conditions).expect("gültige Bedingungen")
    }

    /// Adresse für Belohnungen.
    pub fn address(&self) -> Address {
        self.address_at(MINING)
    }

    /// Postfach der langen Adresse Nummer `index`.
    pub(crate) fn mailbox(&self, index: u32) -> Mailbox {
        Mailbox::new(&derive(&self.seed, "marbles/box-root", 0), index)
    }

    /// Damit weist sich der Besitzer dieses Postfachs beim Vermittler `host` aus.
    pub(crate) fn box_owner(&self, index: u32, host: &Host) -> [u8; 32] {
        mailbox::owner(&derive(&self.seed, "marbles/box-root", 0), index, host)
    }

    /// Beweist, dass dieses Postfach zur langen Adresse Nummer `index` gehört.
    pub fn card(&self, index: u32) -> Card {
        let slot = self.slot(Own::long(index));
        Card::new(&self.mailbox(index), slot.everyday.id(), fingerprint(&slot.conditions[1]))
    }

    /// Beide Adressen zu jeder dieser Nummern.
    pub fn rows(&self, numbers: Range<u32>) -> Vec<Row> {
        let row = |i| Row { short: self.address_at(Own::short(i)), long: self.address_at(Own::long(i)), secret: self.mailbox(i).secret };
        numbers.map(row).collect()
    }

    /// Siegel über den ganzen Adressvorrat. Nur mit dem Geheimnis zu erzeugen.
    pub fn seal_rows(&self, rows: &[Row]) -> Hash {
        self.seal_list("marbles/address-rows", rows.iter().flat_map(Row::to_bytes).collect())
    }

    /// Dasselbe für die Datei, die 0.7.3 liest.
    pub fn seal_short(&self, addresses: &[Address]) -> Hash {
        self.seal_list("marbles/address-list", addresses.iter().flat_map(Address::to_bytes).collect())
    }

    pub fn seal_old(&self, rows: &[Row]) -> Hash {
        self.seal_short(&rows.iter().map(|r| r.short).collect::<Vec<_>>())
    }

    fn seal_list(&self, kind: &str, list: Vec<u8>) -> Hash {
        let key = derive(&self.seed, "marbles/wallet-seal-key", 0);
        tagged_hash("marbles/wallet-seal", &[&key[..], &tagged_hash(kind, &[&list]).0])
    }

    /// Siegel über einen Kontakt, siehe `contacts::Known`. Bei einer langen Adresse über den ganzen Text samt Vermittler.
    pub fn seal_contact(&self, name: &str, to: &Recipient) -> Hash {
        let key = derive(&self.seed, "marbles/wallet-contact-key", 0);
        let name = tagged_hash("marbles/contact-name", &[name.to_lowercase().as_bytes()]);
        let kind = if to.mailbox.is_some() { "marbles/contact-seal-long" } else { "marbles/contact-seal" };
        tagged_hash(kind, &[&key[..], &name.0, &to.to_bytes()])
    }

    /// Geheimnis eines Kanals. `nonce` ist für jeden neu und zufällig.
    pub(crate) fn channel_seed(&self, nonce: &[u8; 32]) -> Seed {
        let key = derive(&self.seed, "marbles/wallet-channel-key", 0);
        Zeroizing::new(tagged_hash("marbles/channel-seed", &[&key[..], nonce]).0)
    }

    /// Daraus entsteht der Ersatzschlüssel, den ein Vermittler für alle seine Kanäle nimmt. Kunden haben je Kanal
    /// einen eigenen, sonst erkennten zwei Vermittler daran dieselbe Wallet.
    pub(crate) fn channel_spare(&self) -> [u8; 32] {
        *derive(&self.seed, "marbles/wallet-channel-backup-key", 0)
    }

    /// Daraus entstehen die Nummern unserer Päckchen, siehe `instant::safe`.
    pub(crate) fn safe_key(&self) -> Seed {
        derive(&self.seed, "marbles/wallet-safe-key", 0)
    }

    /// Verschlüsselt die Dateien der Kanäle. Öffentlich nur für Tests, die einen bösen Vermittler spielen.
    pub fn channel_file_key(&self) -> Seed {
        derive(&self.seed, "marbles/wallet-channel-file-key", 0)
    }

    /// Daran erkennen Fremde uns als Vermittler, siehe `instant::link::HostKey`.
    pub(crate) fn host_seeds(&self) -> [Seed; 2] {
        [0, 1].map(|n| derive(&self.seed, "marbles/wallet-host-key", n))
    }

    /// Daraus entsteht unsere Nummer als Vermittler, siehe `instant::atlas`.
    pub(crate) fn host_key(&self) -> KeyPair {
        KeyPair::ml_dsa(&derive(&self.seed, "marbles/wallet-host-number", 0))
    }

    /// Schlüssel für gemeinsame Konten, getrennt von den eigenen Adressen.
    pub fn shared_key(&self) -> KeyPair {
        KeyPair::ml_dsa(&derive(&self.seed, "marbles/wallet-shared-key", 0))
    }

    /// Ersatz dafür, falls ML-DSA fällt.
    pub fn shared_backup_key(&self) -> KeyPair {
        KeyPair::slh_dsa(&derive(&self.seed, "marbles/wallet-shared-backup-key", 0))
    }

    pub fn member(&self) -> Member {
        Member { everyday: self.shared_key().id(), backup: self.shared_backup_key().id() }
    }

    /// Zahlung aus den Adressen in `sources`, Wechselgeld geht an Adresse `change`.
    #[expect(clippy::too_many_arguments)]
    pub fn pay_from(
        &self,
        key: Key,
        chain: &impl Funds,
        pool: &Mempool,
        sources: impl IntoIterator<Item = (Own, Address)>,
        change: Own,
        to: Address,
        amount: u64,
    ) -> Result<Transaction, String> {
        let Choice { coins, change: rest, .. } = choose(chain, pool, sources, key, amount)?;
        let mut outputs = vec![TxOutput { amount, to }];
        if rest > 0 {
            let own = TxOutput { amount: rest, to: self.address_at(change) };
            // Zufällige Stelle, damit man Wechselgeld nicht an der Position erkennt.
            outputs.insert(usize::from(own.to.hash[0] & 1), own);
        }
        self.spend(key, chain, &coins, outputs)
    }

    /// Dieselbe Zahlung mit höherer Gebühr, abgezogen vom Wechselgeld in Ausgang `change`.
    pub fn speed_up(
        &self,
        chain: &impl Funds,
        tx: &Transaction,
        owners: &[Own],
        change: usize,
        old_fee: u64,
    ) -> Result<Transaction, String> {
        let coins: Vec<_> = tx
            .inputs
            .iter()
            .zip(owners)
            .map(|(at, i)| Some((*i, (*at, chain.utxo(at)?.output))))
            .collect::<Option<_>>()
            .ok_or("Guthaben fehlt")?;
        let (size, inputs) = (tx.encode().len(), tx.inputs.len());
        let count = tx.outputs.len();
        let least = old_fee.max(min_fee(size, inputs, count));
        let usual = fee_at(chain.rate(), size, inputs, count).saturating_sub(old_fee);
        let mut outputs = tx.outputs.clone();
        // Reicht das Wechselgeld nicht für das übliche Gebot, dann eben, so weit es reicht.
        let extra = usual.min(outputs[change].amount).max(least);
        let rest = outputs[change].amount.checked_sub(extra);
        match rest.ok_or("zu wenig Wechselgeld für eine höhere Gebühr")? {
            0 => drop(outputs.remove(change)),
            rest => outputs[change].amount = rest,
        }
        if outputs.is_empty() {
            return Err("zu wenig Wechselgeld für eine höhere Gebühr".into());
        }
        self.spend(Key::Everyday, chain, &coins, outputs)
    }

    /// Unterschreibt, je Adresse einmal.
    fn spend(
        &self,
        key: Key,
        chain: &impl Funds,
        coins: &[(Own, Coin)],
        outputs: Vec<TxOutput>,
    ) -> Result<Transaction, String> {
        let inputs = coins.iter().map(|(_, (at, _))| *at).collect();
        let spent: Vec<_> = coins.iter().map(|(_, (_, output))| *output).collect();
        let mut tx = Transaction { version: TX_VERSION, height: 0, inputs, outputs, unlocks: vec![] };
        let what = tx.spend(chain.params(), &spent);
        let mut done = vec![];
        for (i, (_, output)) in coins {
            if done.contains(i) {
                continue;
            }
            done.push(*i);
            let slot = self.slot(*i);
            if address_of(&slot.conditions) != Some(output.to) {
                return Err("Adressbuch passt nicht zur Wallet".into());
            }
            let signer = [&slot.everyday, &self.backup][key as usize];
            tx.unlocks.push(unlock(&slot.conditions, key as usize, &[], &[signer], &what)?);
        }
        Ok(tx)
    }

    /// Nur mit der Adresse für Belohnungen, für Tests.
    #[doc(hidden)]
    pub fn pay(&self, chain: &Chain, pool: &Mempool, to: Address, amount: u64) -> Result<Transaction, String> {
        self.pay_from(Key::Everyday, chain, pool, [(MINING, self.address())], MINING, to, amount)
    }

    /// Gibt genau das Guthaben Nummer `coin` aus, der Rest geht zurück. Für Tests.
    #[doc(hidden)]
    pub fn pay_many(&self, chain: &Chain, coin: usize, to: &[TxOutput]) -> Result<Transaction, String> {
        let (at, utxo) = *chain.utxos_of(self.address()).get(coin).ok_or("Guthaben fehlt")?;
        let mut outputs = to.to_vec();
        let count = to.len() + 1;
        let unlock = unlock_size(&self.slot(MINING).conditions, 0);
        let fee = min_fee(unlock + TX_OVERHEAD + INPUT_SIZE + count * OUTPUT_SIZE, 1, count);
        let sent: u64 = to.iter().map(|o| o.amount).sum();
        let change = utxo.output.amount.checked_sub(sent + fee).ok_or("nicht genug Guthaben")?;
        outputs.push(TxOutput { amount: change, to: self.address() });
        self.spend(Key::Everyday, chain, &[(MINING, (at, utxo.output))], outputs)
    }
}

fn derive(seed: &Seed, tag: &str, index: u32) -> Seed {
    Zeroizing::new(tagged_hash(tag, &[&seed[..], &index.to_le_bytes()]).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eine Wallet, auf deren Adressen Fremde Kleinstbeträge geschüttet haben.
    fn dusted(wallet: &Wallet, real: &[(Own, u64)], dust: &[(Own, usize, u64)]) -> crate::signer::Purse {
        let mut coins = vec![];
        let mut add = |i: Own, amount: u64| {
            let n = coins.len() as u32;
            let at = OutPoint { txid: tagged_hash("test", &[&n.to_le_bytes()]), index: 0 };
            coins.push((at, Utxo { output: TxOutput { amount, to: wallet.address_at(i) }, height: 1, clock: 1, coinbase: false }));
        };
        real.iter().for_each(|(i, amount)| add(*i, *amount));
        dust.iter().for_each(|(i, n, amount)| (0..*n).for_each(|_| add(*i, *amount)));
        crate::signer::Purse { params: Params::regtest(), height: 1000, clock: 1000, time: 0, rate: CALM, coins, unclear: vec![], must: None, avoid: Default::default() }
    }

    #[test]
    fn dust_from_strangers_does_not_lock_the_money() {
        const COIN: u64 = 100_000_000;
        let wallet = Wallet::from_seed(&[7; 32]);
        let (to, change) = (wallet.address_at(Own::short(9)), Own::short(8));
        let [a, b, c] = [Own::short(1), Own::long(1), Own::long(3)];
        let own = [a, b, c].map(|own| (own, wallet.address_at(own)));
        let pay = |purse: &crate::signer::Purse, amount| wallet.pay_from(Key::Everyday, purse, &Mempool::default(), own, change, to, amount);
        let clean = dusted(&wallet, &[(a, 100 * COIN), (b, 50 * COIN)], &[]);
        let attacked = dusted(&wallet, &[(a, 100 * COIN), (b, 50 * COIN)], &[(a, 3000, 40), (b, 3000, 40), (c, 3000, 40)]);
        for amount in [COIN, 120 * COIN] {
            let usual = pay(&clean, amount).unwrap().encode().len();
            let tx = pay(&attacked, amount).unwrap_or_else(|e| panic!("{amount}: {e}")).encode().len();
            assert!(tx < usual * 5 / 4, "{amount}: {tx} statt {usual} Bytes");
        }
    }

    /// Zwei Zahlungen mit derselben Pflichtmünze können nicht beide gelten. Also darf sie nie fehlen, auch nicht, wenn
    /// andere Guthaben bequemer wären.
    #[test]
    fn a_pledged_coin_is_always_in_and_others_leave_it_alone() {
        const COIN: u64 = 100_000_000;
        let wallet = Wallet::from_seed(&[7; 32]);
        let [a, b, c] = [Own::short(1), Own::long(1), Own::long(3)];
        let own = [a, b, c].map(|own| (own, wallet.address_at(own)));
        let mut purse = dusted(&wallet, &[(a, 50 * COIN), (b, 2 * COIN), (c, 30 * COIN)], &[]);
        let pay = |purse: &crate::signer::Purse, amount| {
            wallet.pay_from(Key::Everyday, purse, &Mempool::default(), own, Own::short(8), wallet.address_at(Own::short(9)), amount)
        };
        for at in purse.coins.iter().map(|(at, _)| *at).collect::<Vec<_>>() {
            purse.must = Some(at);
            for amount in [COIN, 40 * COIN, 75 * COIN] {
                assert!(pay(&purse, amount).unwrap().inputs.contains(&at), "{amount}");
            }
        }
        purse.must = Some(OutPoint { txid: Hash([9; 32]), index: 0 });
        assert_eq!(pay(&purse, COIN).unwrap_err(), NO_PLEDGE, "kein Ersatz");

        // Andere Zahlungen meiden sie, solange es ohne geht.
        let big = purse.coins[0].0;
        (purse.must, purse.avoid) = (None, [big].into());
        assert!(!pay(&purse, 31 * COIN).unwrap().inputs.contains(&big));
        assert!(pay(&purse, 40 * COIN).unwrap().inputs.contains(&big));
        purse.must = Some(big);
        assert!(pay(&purse, COIN).unwrap().inputs.contains(&big), "der Auftrag selbst darf");
    }

    /// Was der Nutzer vor dem Senden sieht, zahlt er auch, bei jedem Andrang. Und mehr als die
    /// Obergrenze zahlt er nie, egal was die Node behauptet.
    #[test]
    fn the_shown_fee_is_the_paid_fee() {
        const COIN: u64 = 100_000_000;
        let wallet = Wallet::from_seed(&[7; 32]);
        let [a, b, c] = [Own::short(1), Own::long(1), Own::long(3)];
        let own = [a, b, c].map(|own| (own, wallet.address_at(own)));
        let mut purse = dusted(&wallet, &[(a, 3 * COIN), (b, 2 * COIN), (c, 2 * COIN)], &[(a, 5, 200_000)]);
        let mut usual = 0;
        for (rate, times) in [(CALM, 1), (5 * CALM, 5), (64 * CALM, 64), (u64::MAX, 64), (0, 1)] {
            purse.rate = rate;
            for (n, amount) in [COIN, 4 * COIN, 6 * COIN].into_iter().enumerate() {
                let tx = wallet.pay_from(Key::Everyday, &purse, &Mempool::default(), own, Own::short(8), wallet.address_at(Own::short(9)), amount).unwrap();
                let brought: u64 = tx.inputs.iter().map(|at| purse.utxo(at).unwrap().output.amount).sum();
                let fee = brought - tx.outputs.iter().map(|o| o.amount).sum::<u64>();
                assert_eq!(fee_for(&purse, own, amount).unwrap(), fee, "{rate} {amount}");
                let least = min_fee(tx.encode().len(), tx.inputs.len(), tx.outputs.len());
                assert!((least * times..least * times + 5 * times).contains(&fee), "{rate} {amount}: {fee} statt {}", least * times);
                if (rate, n) == (CALM, 0) {
                    usual = fee;
                }
            }
        }
        assert!((5_000..8_000).contains(&usual), "{usual}");
        assert_eq!(fee_for(&purse, own, 8 * COIN), Err(NOT_ENOUGH.into()));
    }

    /// Nichts an der einen Adresse verrät die andere derselben Nummer. Und die kurze ist noch genau die von 0.7.3.
    #[test]
    fn both_forms_of_a_number_share_nothing() {
        let wallet = Wallet::from_seed(&[7; 32]);
        for i in [0, 1, 700] {
            let [short, long] = [Own::short(i), Own::long(i)].map(|own| wallet.slot(own));
            assert_ne!(short.everyday.public, long.everyday.public);
            assert!(short.conditions[0].salt.is_none() && long.conditions[0].salt.is_some());
            assert_ne!(short.conditions[1].salt, long.conditions[1].salt);
            for way in [0, 1] {
                assert_ne!(fingerprint(&short.conditions[way]), fingerprint(&long.conditions[way]));
            }
            assert_eq!(unlock_sizes(Key::Everyday), [&short, &long].map(|s| unlock_size(&s.conditions, 0)));
            assert_eq!(unlock_sizes(Key::Backup), [&short, &long].map(|s| unlock_size(&s.conditions, 1)));
        }
        let hex = |own| hex::encode(wallet.address_at(own).hash);
        // Die ersten vier Werte stammen aus 0.7.3. Ändert sich hier etwas, findet niemand mehr sein Geld.
        assert_eq!(hex(Own::short(0)), "99c1e147bb57eca3a20e181676e3d54f5ad213b96c9173890d44919068b2d548");
        assert_eq!(hex(Own::short(1)), "03ff182d30248ec5844180538735337baa5bbb79b744c7126a34e1f257bcd98c");
        let own = [0, 1].map(|i| wallet.address_at(Own::short(i)));
        assert_eq!(wallet.seal_short(&own).to_string(), "5bc77e0cb8af5aaddc1853ea0566445e20c341b5653d34cbe5bdb156347659be");
        assert_eq!(wallet.seal_contact("Max", &own[1].into()).to_string(), "5ace582c6dd8c6e1f150f3a716247c22e7861e371b07927253d5f0f8e2fa57e9");
        assert_eq!(hex(Own::long(1)), "bb20713ac025788460024d7eb5778875acca02a79630f15229365ac02af202cd");
    }

    #[test]
    fn encrypted_file_and_backup_words() {
        let dir = std::env::temp_dir().join(format!("marbles-wallet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        assert!(WalletFile::create(&a, "kurz").is_err());
        assert!(!a.exists());

        let (file, words) = WalletFile::create(&a, "richtig lang").unwrap();
        assert_eq!(words.split(' ').count(), 24);
        assert!(WalletFile::create(&a, "richtig lang").is_err(), "darf nie überschreiben");
        let opened = WalletFile::open(&a).unwrap();
        assert_eq!(opened.address, file.address);
        assert_eq!(opened.unlock("richtig lang").unwrap().address(), file.address);
        assert_eq!(opened.unlock("falsch falsch").err().unwrap().to_string(), "Passwort falsch");

        // Weder Seed noch Wörter dürfen in der Datei stehen.
        let text = std::fs::read_to_string(&a).unwrap();
        assert!(!text.contains(&hex::encode(&seed_of(&words).unwrap()[..])));

        // Wiederherstellen mit anderem Passwort, Großschreibung und Umbrüchen.
        let messy = words.to_uppercase().replace(' ', "\n ");
        let restored = WalletFile::restore(&b, &messy, "ganz anders lang").unwrap();
        assert_eq!(restored.address, file.address);
        assert!(file.matches(&words).unwrap());

        let mut list: Vec<_> = words.split(' ').collect();
        list.pop();
        assert!(seed_of(&list.join(" ")).is_err());
        assert!(!file.matches(&words_of(&Zeroizing::new([7; 32]))).unwrap());

        // Untergeschobene Adresse fällt beim Entsperren auf.
        let other = Wallet::from_seed(&[9; 32]).address();
        let swapped = text.replace(&hex::encode(file.address.to_bytes()), &hex::encode(other.to_bytes()));
        std::fs::write(&a, swapped).unwrap();
        assert!(WalletFile::open(&a).unwrap().unlock("richtig lang").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
