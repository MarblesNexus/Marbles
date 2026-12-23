//! Wallet: 32 Byte Zufall, daraus alle Schlüssel. Als Backup 24 Wörter.
//!
//! Jede Adresse lässt zwei Wege zu: den ML-DSA-Schlüssel für den Alltag und einen
//! verborgenen Ersatzschlüssel, der nur auf Hashes beruht. Wird ML-DSA je gebrochen
//! und vom Netz gesperrt, sind die Coins darüber noch zu retten.
//!
//! ML-DSA merkt sich anders als XMSS keinen Zustand. Ein altes Backup ist daher
//! genauso sicher wie ein neues. Adressen stehen offen auf der Platte: Zum Minen
//! und für das Guthaben ist kein Passwort nötig, nur zum Bezahlen.

use crate::book::{Book, MINING};
use crate::chain::{Chain, Utxo};
use crate::conditions::{Condition, KeyId, address_of, unlock, unlock_size};
use crate::crypto::{Address, Hash, KeyPair, SCHEME_ML_DSA_65, SCHEME_SLH_DSA_128S, tagged_hash};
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
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use zeroize::Zeroizing;

const FILE_HEADER: &str = "marbles-wallet-v3";

type Seed = Zeroizing<[u8; 32]>;

/// Liegt diese Datei bei den Kanälen, hat die Wallet noch nicht alle Vermittler gefragt, ob
/// sie Kanäle von früher kennen. Siehe `instant::safe`.
pub(crate) const SEARCH: &str = "search";

pub(crate) const NOT_ENOUGH: &str = "nicht genug verfügbares Guthaben (inklusive Gebühr)";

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
    coins: Vec<(u32, Coin)>,
    /// Wechselgeld, 0 für keins.
    change: u64,
    fee: u64,
}

/// Sucht Guthaben aus `sources` für `amount`. `unlock`: Größe einer Freigabe.
fn choose(chain: &impl Funds, pool: &Mempool, sources: impl IntoIterator<Item = (u32, Address)>, unlock: usize, amount: u64) -> Result<Choice, String> {
    if amount == 0 || amount > MAX_MONEY {
        return Err("ungültiger Betrag".into());
    }
    let rate = chain.rate();
    let sum = |coins: &[Coin]| coins.iter().map(|(_, o)| o.amount).sum::<u64>();
    let mut groups: Vec<(u32, Vec<Coin>)> = vec![];
    for (i, address) in sources {
        let usable = |(at, u): (OutPoint, Utxo)| {
            (is_mature(chain, &u) && !pool.is_spent(&at)).then_some((at, u.output))
        };
        let mut coins: Vec<Coin> = chain.utxos_of(address).into_iter().filter_map(usable).collect();
        // Was weniger wert ist als seine eigene Gebühr, hilft nicht.
        coins.retain(|(_, o)| o.amount > fee_at(rate, INPUT_SIZE, 0, 0));
        if sum(&coins) > fee_at(rate, unlock + INPUT_SIZE, 0, 0) {
            coins.sort_by_key(|(_, o)| Reverse(o.amount));
            groups.push((i, coins));
        }
    }
    // Volle Adressen zuerst: Jede weitere kostet eine Freigabe und verrät, dass
    // sie zur selben Wallet gehört.
    groups.sort_by_key(|(_, coins)| Reverse(sum(coins)));

    let size = |inputs: usize, unlocks: usize| {
        TX_OVERHEAD + unlocks * unlock + inputs * INPUT_SIZE + 2 * OUTPUT_SIZE
    };
    let cost = |inputs, unlocks| amount + fee_at(rate, size(inputs, unlocks), inputs, 2);
    // Nimmt der Reihe nach, bis es reicht. `Err(true)`: Es reichte, passt aber nicht hinein.
    let gather = |order: &mut dyn Iterator<Item = (u32, Coin)>| {
        let (mut total, mut coins, mut open) = (0u64, vec![], BTreeSet::new());
        for (i, coin) in order {
            let more = usize::from(!open.contains(&i));
            if size(coins.len() + 1, open.len() + more) > MAX_TX_SIZE {
                return Err(true);
            }
            open.insert(i);
            total += coin.1.amount;
            coins.push((i, coin));
            if total >= cost(coins.len(), open.len()) {
                return Ok((total, coins, open));
            }
        }
        Err(false)
    };
    // Zwei Reihenfolgen, die kleinere Zahlung gewinnt: Adresse für Adresse, oder die größten
    // Beträge zuerst. Sonst könnte jeder eine Adresse mit Kleinstbeträgen verstopfen.
    let each = || groups.iter().flat_map(|(i, coins)| coins.iter().map(|c| (*i, *c)));
    let mut largest: Vec<_> = each().collect();
    largest.sort_by_key(|(_, (_, o))| Reverse(o.amount));
    let found = [gather(&mut each()), gather(&mut largest.into_iter())];
    let is_full = found.contains(&Err(true));
    let best = found.into_iter().flatten().min_by_key(|(_, coins, open)| size(coins.len(), open.len()));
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
        if size(coins.len() + 1, open.len()) <= MAX_TX_SIZE {
            total += coin.1.amount;
            coins.push((i, coin));
        }
    }
    let rest = total - cost(coins.len(), open.len());
    // Kleinstbeträge wären beim Ausgeben teurer als ihr Wert.
    let change = if rest > fee_at(rate, unlock + INPUT_SIZE, 0, 0) { rest } else { 0 };
    Ok(Choice { coins, change, fee: total - amount - change })
}

/// Gebühr, die `Wallet::pay_from` mit dem Alltagsschlüssel zahlen würde. Braucht keine Geheimnisse.
pub(crate) fn fee_for(chain: &impl Funds, sources: impl IntoIterator<Item = (u32, Address)>, amount: u64) -> Result<u64, String> {
    // Nur die Größe zählt, und die ist bei jeder Wallet gleich.
    let any = |scheme| Condition::keys(1, vec![KeyId { scheme, hash: Hash::default() }]);
    let mut conditions = [any(SCHEME_ML_DSA_65), any(SCHEME_SLH_DSA_128S)];
    conditions[1].salt = Some(Hash::default());
    choose(chain, &Mempool::default(), sources, unlock_size(&conditions, 0), amount).map(|c| c.fee)
}

impl Wallet {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let seed = Zeroizing::new(*seed);
        let backup = KeyPair::slh_dsa(&derive(&seed, "marbles/wallet-backup-key", 0));
        Wallet { seed, backup }
    }

    pub(crate) fn slot(&self, index: u32) -> Slot {
        let everyday = KeyPair::ml_dsa(&derive(&self.seed, "marbles/wallet-key", index));
        let mut conditions = [&everyday, &self.backup].map(|k| Condition::keys(1, vec![k.id()]));
        // Der Ersatzweg ist bei jeder Zahlung als Hash sichtbar. Das Salz verhindert,
        // dass man daran mehrere Adressen einer Wallet erkennt.
        conditions[1].salt = Some(Hash(*derive(&self.seed, "marbles/wallet-backup-salt", index)));
        Slot { everyday, conditions }
    }

    pub fn address_at(&self, index: u32) -> Address {
        address_of(&self.slot(index).conditions).expect("gültige Bedingungen")
    }

    /// Adresse für Belohnungen.
    pub fn address(&self) -> Address {
        self.address_at(MINING)
    }

    /// Siegel über eine Adressliste. Nur mit dem Geheimnis zu erzeugen.
    pub fn seal(&self, addresses: &[Address]) -> Hash {
        let list: Vec<u8> = addresses.iter().flat_map(Address::to_bytes).collect();
        let key = derive(&self.seed, "marbles/wallet-seal-key", 0);
        tagged_hash("marbles/wallet-seal", &[&key[..], &tagged_hash("marbles/address-list", &[&list]).0])
    }

    /// Siegel über einen Kontakt, siehe `contacts::Known`.
    pub fn seal_contact(&self, name: &str, address: &Address) -> Hash {
        let key = derive(&self.seed, "marbles/wallet-contact-key", 0);
        let name = tagged_hash("marbles/contact-name", &[name.to_lowercase().as_bytes()]);
        tagged_hash("marbles/contact-seal", &[&key[..], &name.0, &address.to_bytes()])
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
        sources: impl IntoIterator<Item = (u32, Address)>,
        change: u32,
        to: Address,
        amount: u64,
    ) -> Result<Transaction, String> {
        let unlock = unlock_size(&self.slot(MINING).conditions, key as usize);
        let Choice { coins, change: rest, .. } = choose(chain, pool, sources, unlock, amount)?;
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
        owners: &[u32],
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
        coins: &[(u32, Coin)],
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
    fn dusted(wallet: &Wallet, real: &[(u32, u64)], dust: &[(u32, usize, u64)]) -> crate::signer::Purse {
        let mut coins = vec![];
        let mut add = |i: u32, amount: u64| {
            let n = coins.len() as u32;
            let at = OutPoint { txid: tagged_hash("test", &[&n.to_le_bytes()]), index: 0 };
            coins.push((at, Utxo { output: TxOutput { amount, to: wallet.address_at(i) }, height: 1, clock: 1, coinbase: false }));
        };
        real.iter().for_each(|(i, amount)| add(*i, *amount));
        dust.iter().for_each(|(i, n, amount)| (0..*n).for_each(|_| add(*i, *amount)));
        crate::signer::Purse { params: Params::regtest(), height: 1000, clock: 1000, time: 0, rate: CALM, coins, unclear: vec![] }
    }

    #[test]
    fn dust_from_strangers_does_not_lock_the_money() {
        const COIN: u64 = 100_000_000;
        let wallet = Wallet::from_seed(&[7; 32]);
        let to = wallet.address_at(9);
        let own: Vec<_> = (1..5).map(|i| (i, wallet.address_at(i))).collect();
        let pay = |purse: &crate::signer::Purse, amount| wallet.pay_from(Key::Everyday, purse, &Mempool::default(), own.clone(), 8, to, amount);
        let clean = dusted(&wallet, &[(1, 100 * COIN), (2, 50 * COIN)], &[]);
        let attacked = dusted(&wallet, &[(1, 100 * COIN), (2, 50 * COIN)], &[(1, 3000, 40), (2, 3000, 40), (3, 3000, 40)]);
        for amount in [COIN, 120 * COIN] {
            let usual = pay(&clean, amount).unwrap().encode().len();
            let tx = pay(&attacked, amount).unwrap_or_else(|e| panic!("{amount}: {e}")).encode().len();
            assert!(tx < usual * 5 / 4, "{amount}: {tx} statt {usual} Bytes");
        }
    }

    /// Was der Nutzer vor dem Senden sieht, zahlt er auch, bei jedem Andrang. Und mehr als die
    /// Obergrenze zahlt er nie, egal was die Node behauptet.
    #[test]
    fn the_shown_fee_is_the_paid_fee() {
        const COIN: u64 = 100_000_000;
        let wallet = Wallet::from_seed(&[7; 32]);
        let own: Vec<_> = (1..5).map(|i| (i, wallet.address_at(i))).collect();
        let mut purse = dusted(&wallet, &[(1, 3 * COIN), (2, 2 * COIN), (3, 2 * COIN)], &[(1, 5, 200_000)]);
        let mut usual = 0;
        for (rate, times) in [(CALM, 1), (5 * CALM, 5), (64 * CALM, 64), (u64::MAX, 64), (0, 1)] {
            purse.rate = rate;
            for (n, amount) in [COIN, 4 * COIN, 6 * COIN].into_iter().enumerate() {
                let tx = wallet.pay_from(Key::Everyday, &purse, &Mempool::default(), own.clone(), 8, wallet.address_at(9), amount).unwrap();
                let brought: u64 = tx.inputs.iter().map(|at| purse.utxo(at).unwrap().output.amount).sum();
                let fee = brought - tx.outputs.iter().map(|o| o.amount).sum::<u64>();
                assert_eq!(fee_for(&purse, own.clone(), amount).unwrap(), fee, "{rate} {amount}");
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
