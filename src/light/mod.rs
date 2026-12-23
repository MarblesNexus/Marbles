//! Leichte Wallet: ohne eigene Kette, nur mit Beweisen von fremden Nodes.
//!
//! Zuerst klärt `check`, welche Kette gilt. Ihr Kopf enthält einen Fingerabdruck aller
//! Guthaben, dagegen prüfen wir, was uns eine Node über unsere Adressen sagt. Sie kann
//! weder etwas erfinden noch etwas verschweigen, solange der Kopf echt ist. Der Fingerabdruck
//! gilt für den Stand vor dem neuesten Block, den lesen wir deshalb selbst. Wer einen Block
//! mint, kann einen falschen hineinschreiben. Darum fragt `compare` auch die anderen.
//!
//! Zahlungen, die noch in keinem Block stehen, sind nur Ankündigungen: `listen` zeigt sie,
//! aber sie zählen nie zum Guthaben.
//!
//! Was die gefragten Nodes erfahren: welche Adressen zusammengehören. Wer das nicht
//! will, braucht eine eigene Node.

pub mod check;
mod incoming;
mod memory;
mod spots;
mod trail;

use crate::book::{Book, MINING};
use crate::chain::{PACE_BLOCKS, Utxo, When, check_tx, pace};
use crate::contacts;
use crate::coins::CoinsProof;
use crate::crypto::{Address, Hash};
use crate::dial::{Links, Target, shuffle};
use crate::instant::payout::LIST;
use crate::ledger::{advice, enough, format_amount, now};
use crate::mempool::{CALM, rate_after};
use crate::net::*;
use crate::params::Params;
use crate::pow::Pow;
use crate::release::{News, Release, Version};
use crate::signer;
use crate::tor::Tor;
use crate::types::{Block, Header, OutPoint, Transaction};
use crate::wallet::{Funds, WalletFile, is_mature};
use crate::words::{self, Hint, Level};
use check::{Checker, Claim, Fault, Source};
use incoming::Incoming;
use memory::Memory;
use trail::Trail;
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// So viele Nodes fragen wir.
const WANTED: usize = 8;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(20);
/// So viele noch nie benutzte Adressen fragen wir mit ab.
const AHEAD: u32 = 20;
/// Ist der letzte Block älter (Sekunden), stimmt vermutlich etwas nicht.
const STALE: u64 = 3600;
/// So lange (Sekunden) genügt der letzte Abgleich, um etwas zu bezahlen.
const FRESH: u64 = 60;
/// Nach so vielen Sekunden suchen wir wieder neue Nodes.
const SEARCH: u64 = 600;
/// Ein ganzer Block darf auf schlechten Leitungen länger dauern.
const BLOCK_TIMEOUT: Duration = Duration::from_secs(60);
/// So viele Ankündigungen merken wir uns je Node.
const MAX_HEARD: usize = 5000;
/// Mehr Zahlungen schickt eine Node je Frage nicht.
const MAX_TXS: usize = 32;
/// Mehr verstopfte Adressen glauben wir keiner Node.
const MAX_CROWDED: usize = 20;
/// So oft fragen wir eine Node je Abgleich höchstens nach fremden Adressen. Sie beantwortet nur zwei Fragen je Sekunde.
const MAX_FOREIGN: usize = 5;
/// Hier steht, was wir über Kanäle auf überfüllten Adressen wissen.
const SPOTS: &str = "light-spots.dat";
const UNPROVEN: &str = "Die gefragten Nodes zeigen das Guthaben auf einer deiner Adressen nicht vollständig. Was davon schon bekannt war, ließ sich nicht nachprüfen. Verlass dich noch nicht darauf";
const CROWDED: &str = "Jemand hat dir sehr viele Kleinstbeträge auf eine Adresse geschickt. Dein bisheriges Geld ist sicher. Gib für neue Zahlungen eine neue Adresse weiter";
/// So viele fehlende Uhrzeiten fragen wir je Abgleich nach.
const TIMES: usize = 40;

// -- Verbindung ----------------------------------------------------------

/// Liest höchstens bis zu einem Zeitpunkt, auch wenn die Bytes einzeln eintröpfeln.
struct Limited {
    stream: TcpStream,
    until: Instant,
}

impl Read for Limited {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buffer)
    }
}

/// Eine Node, der wir Fragen stellen.
pub struct Remote {
    pub addr: Target,
    reader: BufReader<Limited>,
    network: u32,
    /// Angekündigte Zahlungen, nach denen wir noch nicht gefragt haben.
    heard: Vec<Hash>,
    /// Hat seit dem letzten Abgleich einen neuen Block angekündigt.
    moved: bool,
    /// Hat neuere Versionen gemeldet, als wir kannten.
    releases: Vec<Release>,
}

impl Remote {
    fn connect(addr: Target, links: &Links, params: &Params, known: [Version; 2]) -> io::Result<Self> {
        let stream = links.dial(&addr)?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(ANSWER_TIMEOUT))?;
        let reader = BufReader::new(Limited { stream, until: Instant::now() });
        let mut remote = Remote { addr, reader, network: params.network_id, heard: vec![], moved: false, releases: vec![] };
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;
        let genesis = Block::genesis(params).header.id();
        let hello = Hello {
            protocol: PROTOCOL,
            genesis,
            height: 0,
            work: 0,
            nonce: u64::from_le_bytes(nonce),
            port: 0,
            complete_from: u64::MAX,
        };
        let answer = remote.exchange(&Message::Hello(hello), |m| matches!(m, Message::Hello(_)))?;
        match answer {
            Message::Hello(h) if h.protocol == PROTOCOL && h.genesis == genesis => {}
            _ => return Err(io::Error::other("anderes Netz oder andere Version")),
        }
        // Beide Fragen auf einmal, das spart über Tor einen langen Weg.
        remote.send(&known[1].ask(true))?;
        let mut answers = 0;
        let mut releases = vec![];
        remote.exchange(&known[0].ask(false), |m| {
            answers += u8::from(matches!(m, Message::Leaf(None) | Message::Release(_)));
            if let Message::Release(release) = m {
                releases.push((**release).clone());
            }
            answers == 2
        })?;
        remote.releases = releases;
        Ok(remote)
    }

    fn send(&mut self, message: &Message) -> io::Result<()> {
        self.reader.get_mut().stream.write_all(&message.frame(self.network))
    }

    /// Schickt eine Frage und wartet auf die passende Antwort. Was die Node sonst ankündigt,
    /// merken wir uns.
    fn exchange(&mut self, question: &Message, mut fits: impl FnMut(&Message) -> bool) -> io::Result<Message> {
        self.send(question)?;
        let patience = if matches!(question, Message::GetBlocks(_)) { BLOCK_TIMEOUT } else { ANSWER_TIMEOUT };
        self.reader.get_mut().until = Instant::now() + patience;
        loop {
            let message = Message::read(&mut self.reader, self.network)?;
            if fits(&message) {
                return Ok(message);
            }
            match message {
                Message::TxIds(ids) => self.heard.extend(ids.into_iter().take(MAX_HEARD - self.heard.len())),
                Message::Headers(_) => self.moved = true,
                _ => {}
            }
        }
    }

    /// Welche dieser wartenden Zahlungen hat die Node? Höchstens `MAX_TXS` auf einmal.
    fn txs(&mut self, ids: &[Hash]) -> io::Result<HashMap<Hash, Transaction>> {
        if !ids.is_empty() {
            self.send(&Message::GetTxs(ids.to_vec()))?;
        }
        // Was sie nicht hat, beantwortet eine Node nicht. Die zweite Frage zeigt, dass sie
        // schon weiter ist.
        let done = Message::GetLeaf { tip: Hash::default(), index: 0 };
        let mut found = HashMap::new();
        self.exchange(&done, |m| {
            if let Message::Tx(tx) = m
                && let id = tx.txid()
                && ids.contains(&id)
            {
                found.insert(id, (**tx).clone());
            }
            matches!(m, Message::Leaf(_))
        })?;
        Ok(found)
    }
}

impl Source for Remote {
    fn ask(&mut self, question: &Message) -> Result<Message, Fault> {
        let fits = |answer: &Message| match (question, answer) {
            // Eine Ankündigung sieht genauso aus, passt aber selten zur gefragten Höhe.
            (Message::GetRange { from, count }, Message::Headers(h)) => {
                h.len() <= *count as usize && h.first().is_some_and(|h| h.height == *from || *from == u64::MAX)
            }
            (Message::GetLeaf { .. } | Message::GetLeafAtWork { .. }, Message::Leaf(_)) => true,
            (Message::GetCoins(_), Message::Coins { .. }) => true,
            (Message::GetBlocks(ids), Message::Block(block)) => ids.contains(&block.header.id()),
            (Message::GetAddrs, Message::Addrs(_)) => true,
            _ => false,
        };
        self.exchange(question, fits).map_err(|e| Fault::Gone(e.to_string()))
    }
}

/// Alle Nodes außer denen, deren Nummer `gone` nennt.
fn without(nodes: Vec<Remote>, gone: impl Fn(usize) -> bool) -> Vec<Remote> {
    nodes.into_iter().enumerate().filter(|(i, _)| !gone(*i)).map(|(_, n)| n).collect()
}

/// Verbindet sich mit allen `wanted`, soweit sie antworten.
fn connect(wanted: Vec<Target>, links: &Links, params: &Params, known: [Version; 2]) -> Vec<Remote> {
    std::thread::scope(|scope| {
        let tries: Vec<_> = wanted.into_iter().map(|a| scope.spawn(move || Remote::connect(a, links, params, known).ok())).collect();
        tries.into_iter().filter_map(|t| t.join().ok()?).collect()
    })
}

/// Bringt eine einzelne Zahlung zu dieser Node und legt wieder auf. Stellt sich vor wie eine
/// leichte Wallet, verrät also nichts über eine eigene Kette. `true`: Sie hat sie.
pub(crate) fn hand_over(to: Target, links: &Links, params: &Params, tx: &Transaction) -> bool {
    let node = Remote::connect(to, links, params, Default::default());
    node.is_ok_and(|node| Light::publish(&mut [node], tx) == 1)
}

// -- Gemerkte Guthaben ----------------------------------------------------

/// Die gemerkten Guthaben mit den Regeln des Netzes.
struct Purse<'a>(&'a Params, &'a Memory);

impl Purse<'_> {
    fn coins(&self) -> impl Iterator<Item = (OutPoint, Utxo)> {
        self.1.coins.iter().filter(|c| !c.spent).map(|c| (c.at, c.utxo))
    }
}

impl Funds for Purse<'_> {
    fn params(&self) -> &Params {
        self.0
    }
    fn height(&self) -> u64 {
        self.1.height
    }
    fn clock(&self) -> u64 {
        self.1.clock
    }
    fn utxos_of(&self, address: Address) -> Vec<(OutPoint, Utxo)> {
        self.coins().filter(|(_, u)| u.output.to == address).collect()
    }
    fn utxo(&self, at: &OutPoint) -> Option<Utxo> {
        self.coins().find(|(p, _)| p == at).map(|(_, u)| u)
    }
}

// -- Wallet --------------------------------------------------------------

pub struct Config {
    pub params: Params,
    pub dir: PathBuf,
    pub links: Links,
    /// Unser eigenes Tor. Damit läuft hier alles darüber, denn jede Frage nennt eigene Adressen.
    pub tor: Option<Arc<Tor>>,
    /// Der Speicher dafür (256 MB) wird nur belegt, solange es etwas zu prüfen gibt.
    pub make_pow: fn() -> Box<dyn Pow>,
}

pub struct Light {
    config: Config,
    genesis: Hash,
    book: Book,
    memory: Memory,
    /// Hinweise für den Benutzer zum letzten Abgleich.
    notes: Vec<String>,
    /// Zeitpunkt des letzten Abgleichs in diesem Lauf und wie viele Nodes geantwortet haben.
    synced: Option<(u64, usize)>,
    /// Offene Verbindungen, wann wir sie gesucht und zuletzt benutzt haben.
    nodes: Vec<Remote>,
    /// Gingen sie verborgen hinaus?
    covered: bool,
    searched: u64,
    used: u64,
    /// Der neueste Block, damit ihn nicht jeder Abgleich neu lädt.
    latest: Option<Block>,
    /// Was man nach ihm bieten sollte.
    rate: u64,
    incoming: Incoming,
    /// Kanäle für Sofortzahlungen.
    trail: Trail,
    news: News,
    /// Hält eine eigene Node aus demselben Ordner fern, beide führen das Adressbuch.
    /// Eine eigene Zahlung ist unterwegs, ohne auf der Platte zu stehen.
    unsaved: bool,
    /// Wann der Block `PACE_BLOCKS` vor der Spitze kam.
    earlier: Option<u64>,
    /// Zahlungen, die wir im Zweifel schon nachgelesen haben, und der gemeinsame Block, gegen den.
    proven: HashMap<OutPoint, (Utxo, (u64, Hash))>,
    _lock: File,
}

/// So viele Blöcke lesen wir je Abgleich höchstens nach, die mit den größten Beträgen zuerst.
const MAX_DOUBTS: usize = 10;
/// So viele Nodes bitten wir dafür höchstens um einen Block.
const MAX_LENDERS: usize = 4;

/// Was herauskam, als wir mehrere Nodes nach denselben Guthaben fragten.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    Same,
    /// Eine hat inzwischen eine andere Spitze und ließ sich nicht vergleichen.
    Moved,
    /// Zwei Zweige, einer davon lügt, und niemand belegt, welcher.
    Unclear,
    /// Die beste Kette endet mit einem Block, der Guthaben erfindet.
    Lie,
}

/// Was die anderen zu den Guthaben der besten Kette sagen.
struct Opinion {
    verdict: Verdict,
    /// So viele Nodes stehen dahinter, die gefragte eingeschlossen. Wer schweigt, zählt nicht.
    sure: usize,
    /// Wer auf die Frage nicht geantwortet hat. Käme die Antwort noch, passte sie zur nächsten Frage nicht.
    silent: Vec<usize>,
    /// Es blieb etwas offen, das niemand bestätigt hat.
    open: bool,
}

/// Kamen Zahlungen wirklich in den Blöcken an, die beide Seiten gemeinsam haben?
#[derive(Default)]
struct Trace {
    /// Diese stehen nicht in ihrem Block.
    invented: HashSet<OutPoint>,
    /// Manche blieben ungeklärt, weil es zu viele Blöcke waren oder niemand sie hergibt.
    open: bool,
    /// Niemand gibt sie her.
    refused: bool,
}

/// Bewiesene Guthaben, dahinter die Adressen, die in keine Antwort passen.
type Found = (Vec<(OutPoint, Utxo)>, Vec<Address>);
/// Guthaben der vordersten Adressen einer Frage und wie viele Adressen das waren.
type Answer = (Vec<(OutPoint, Utxo)>, usize);

impl Light {
    pub fn open(mut config: Config) -> Result<Self, String> {
        config.tor = config.tor.filter(|_| config.links.proxy.is_none());
        config.links.cover = config.tor.as_ref().map(Tor::cover);
        let lock = crate::store::lock(&config.dir.join("blocks.dat"))
            .map_err(|_| "In diesem Ordner läuft schon eine Node, nimm die Befehle ohne „light“")?;
        let wallet = config.dir.join("wallet.txt");
        let address = WalletFile::open(&wallet)
            .map_err(|e| format!("{}: {e} (neue Wallet: marbles wallet-new)", wallet.display()))?
            .address;
        let book = Book::open(&wallet).map_err(|e| e.to_string())?;
        if book.find(&address) != Some(MINING) {
            return Err("Adressbuch gehört zu einer anderen Wallet".into());
        }
        let genesis = Block::genesis(&config.params).header.id();
        let path = config.dir.join("light.dat");
        let mut memory = match std::fs::read(&path) {
            Ok(data) => Memory::read(&data, &genesis).map_err(|_| format!("{} beschädigt", path.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Memory::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        // Fehlt die Datei oder ist sie beschädigt, suchen wir neu.
        let known = std::fs::read(config.dir.join(SPOTS)).ok().and_then(|data| spots::decode(&data, &genesis));
        let trail = Trail::new(known.unwrap_or_default());
        // Fehlt die neue Datei, ist der Zähler der alten vielleicht stehen geblieben.
        memory.searched &= book.has_long();
        Ok(Light {
            news: News::open(&config.params, &config.dir),
            config,
            genesis,
            book,
            memory,
            notes: vec![],
            synced: None,
            nodes: vec![],
            covered: false,
            searched: 0,
            used: 0,
            latest: None,
            rate: CALM,
            incoming: Incoming::default(),
            trail,
            unsaved: false,
            earlier: None,
            proven: HashMap::new(),
            _lock: lock,
        })
    }

    fn save(&self) -> Result<(), String> {
        self.write("light.dat", &self.memory.encode(&self.genesis))
    }

    fn write(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let path = self.config.dir.join(name);
        let tmp = path.with_extension("tmp");
        let write = || {
            let mut file = File::create(&tmp)?;
            file.write_all(data)?;
            file.sync_all()?;
            contacts::move_over(&tmp, &path)
        };
        write().map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Nur eine Abkürzung: Fehlt der Stand nach einem Neustart, lesen wir mehr Blöcke.
    fn save_spots(&mut self) {
        spots::tidy(&mut self.trail.spots, self.memory.height);
        let _ = self.write(SPOTS, &spots::encode(&self.trail.spots, &self.genesis));
    }

    fn show(&self, address: &Address) -> String {
        address.encode(self.config.params.address_prefix)
    }

    /// Sucht Nodes: genannte, früher gesehene und solche, die andere Nodes kennen.
    fn find_nodes(&self) -> Result<Vec<Remote>, String> {
        let (links, params) = (&self.config.links, &self.config.params);
        links.check()?;
        links.ready()?;
        let known_release = [false, true].map(|urgent| self.news.known(urgent));
        let mut nodes = connect(links.peers.clone(), links, params, known_release);
        let nobody = |text: &str| match links.proxy {
            Some(proxy) => Err(format!("{text} Läuft Tor auf {proxy}?")),
            None => Err(text.to_string()),
        };
        if links.only_peers {
            return if nodes.is_empty() { nobody("Keine der genannten Nodes ist erreichbar.") } else { Ok(nodes) };
        }
        let path = self.config.dir.join("peers.txt");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut known: BTreeSet<SocketAddr> = text.lines().filter_map(|l| l.parse().ok()).collect();
        let local = params.name == "regtest";
        let mut tried: HashSet<Target> = links.peers.iter().cloned().collect();
        // Je Netzbereich nur eine, damit niemand mit vielen Rechnern alle Antworten gibt.
        let mut groups: HashSet<_> = nodes.iter().map(|n| n.addr.group()).collect();
        let mut asked = 0;
        for round in 0..6 {
            for node in &mut nodes[asked..] {
                if let Ok(Message::Addrs(new)) = node.ask(&Message::GetAddrs) {
                    known.extend(new.into_iter().filter(|a| a.port() != 0 && (local || is_public(a.ip()))));
                }
            }
            asked = nodes.len();
            let mut fresh: Vec<_> = known.iter().copied().map(Target::Ip).filter(|a| !tried.contains(a)).collect();
            // Zufällige Reihenfolge, sonst fragen alle dieselben Nodes.
            shuffle(&mut fresh);
            fresh.retain(|a| a.is_home() || groups.insert(a.group()));
            fresh.truncate(WANTED.saturating_sub(nodes.len()));
            // Eine Einstiegs-Node ist immer dabei: Sie kann nichts fälschen, aber zeigen, dass
            // alle anderen zusammen lügen.
            if round == 0
                && let Some(entry) = links.usable_entries().into_iter().find(|e| !tried.contains(e))
            {
                fresh.truncate(WANTED - 1);
                fresh.push(entry);
            }
            // Zu wenige gefunden: Die Einstiegs-Nodes kennen weitere.
            if fresh.is_empty() && nodes.len() < WANTED / 2 {
                fresh = links.usable_entries();
                fresh.retain(|e| !tried.contains(e));
                fresh.truncate(2);
            }
            if fresh.is_empty() {
                break;
            }
            tried.extend(fresh.iter().cloned());
            nodes.extend(connect(fresh, links, params, known_release));
        }
        if nodes.is_empty() {
            return nobody("Keine Node erreichbar.");
        }
        known.extend(nodes.iter().filter_map(|n| match n.addr {
            Target::Ip(addr) => Some(addr),
            Target::Name(..) => None,
        }));
        let text: String = known.iter().map(|a| format!("{a}\n")).collect();
        let _ = std::fs::write(path, text); // nur zur Bequemlichkeit
        Ok(nodes)
    }

    /// Fragt eine Node nach allen Guthaben der Adressen. `None`: Die Spitze hat sich
    /// inzwischen geändert. Dahinter die Adressen, deren Guthaben nicht in eine Antwort passen:
    /// Das kann jeder mit Kleinstbeträgen erreichen, es darf den Rest nicht aufhalten.
    fn fetch(node: &mut Remote, tip: Hash, root: &Hash, wanted: &[Address]) -> Result<Option<Found>, Fault> {
        let (mut found, mut crowded, mut done) = (vec![], vec![], 0);
        while done < wanted.len() {
            let Some((coins, answered)) = Self::ask_coins(node, tip, root, &wanted[done..])? else { return Ok(None) };
            if answered == 0 {
                // So viele verstopft niemand, da antwortet nur jemand nicht.
                if crowded.len() == MAX_CROWDED {
                    return Err(Fault::Gone("falsche Antwort".into()));
                }
                crowded.push(wanted[done]);
                done += 1;
            }
            found.extend(coins);
            done += answered;
        }
        Ok(Some((found, crowded)))
    }

    /// Stellt eine einzige Frage. Liefert die Guthaben der vordersten Adressen und wie viele Adressen das waren. Keine
    /// heißt: Schon die erste ist überfüllt.
    fn ask_coins(node: &mut Remote, tip: Hash, root: &Hash, wanted: &[Address]) -> Result<Option<Answer>, Fault> {
        let part = &wanted[..wanted.len().min(MAX_COIN_ADDRESSES)];
        let Message::Coins { tip: at, proofs } = node.ask(&Message::GetCoins(part.to_vec()))? else {
            return Err(Fault::Gone("falsche Antwort".into()));
        };
        if at != tip {
            return Ok(None);
        }
        let mut found = vec![];
        for (address, proof) in part.iter().zip(&proofs) {
            found.extend(CoinsProof::verify(proof, root, *address).ok_or(Fault::Lie("falsche Guthaben"))?);
        }
        Ok(Some((found, proofs.len().min(part.len()))))
    }

    /// Wie `fetch`, für die Adressen von Kanälen. Das eigene Guthaben dürfen sie nicht aufhalten, so viele es auch sind.
    /// Wofür die Fragen nicht reichen, das zählt deshalb als überfüllt: `settle` liest es in den Blöcken nach, und das geht
    /// auch weiter, wenn inzwischen ein neuer Block kommt.
    fn fetch_foreign(node: &mut Remote, best: &Claim, wanted: &[Address]) -> Result<Option<Found>, Fault> {
        let (mut found, mut crowded, mut done) = (vec![], vec![], 0);
        for _ in 0..MAX_FOREIGN {
            if done == wanted.len() {
                break;
            }
            let Some((coins, answered)) = Self::ask_coins(node, best.id, &best.tip.coins, &wanted[done..])? else { return Ok(None) };
            if answered == 0 {
                crowded.push(wanted[done]);
                done += 1;
            }
            found.extend(coins);
            done += answered;
        }
        crowded.extend(&wanted[done..]);
        Ok(Some((found, crowded)))
    }

    /// Fragt alle, die der besten Kette nicht folgen, nach denselben Guthaben. Einen Block mit erfundenem
    /// Fingerabdruck nimmt keine ehrliche Node an, sie bleibt also bei dem davor. Was eine Node nicht beantwortet,
    /// klärt der Block, in dem die Zahlung angekommen sein soll. `last`: Noch einmal von vorn anfangen hilft nicht mehr.
    fn compare(&mut self, checker: &mut Checker<Remote>, best: &Claim, found: &[(OutPoint, Utxo)], last: bool) -> Opinion {
        let mut all = Opinion { verdict: Verdict::Same, sure: 1 + best.twins.len(), silent: vec![], open: false };
        // Der Fingerabdruck gilt für den Stand vor dem neuesten Block, Jüngeres kann darin nicht stehen.
        if found.iter().any(|(_, u)| u.height >= best.tip.height) {
            all.verdict = Verdict::Lie;
            return all;
        }
        // Was eine eigene Zahlung ausgibt, kann in einem anderen Zweig schon weg sein.
        let paid: HashSet<_> = self.memory.payments.iter().flat_map(|p| p.newest().0.inputs.clone()).collect();
        for rival in &best.rivals {
            let shared: Vec<_> = found.iter().filter(|(_, u)| u.height <= rival.fork.0).collect();
            let (old, newest): (Vec<&_>, Vec<&_>) = shared.iter().copied().partition(|(_, u)| u.height <= rival.covers());
            let wanted: Vec<_> = old.iter().map(|(_, u)| u.output.to).collect::<HashSet<_>>().into_iter().collect();
            let answer = Self::fetch(&mut checker.sources[rival.source], rival.id, &rival.tip.coins, &wanted);
            if answer.is_err() {
                all.silent.push(rival.source);
            }
            let (doubts, denied) = match answer {
                Ok(None) if !last => {
                    all.verdict = all.verdict.max(Verdict::Moved);
                    continue;
                }
                Ok(Some((known, crowded))) => {
                    let known: HashMap<_, _> = known.into_iter().collect();
                    let strange = old.into_iter().filter(|(at, u)| known.get(at) != Some(u) && (rival.is_behind() || !paid.contains(at)));
                    let (unsaid, denied): (Vec<&_>, Vec<&_>) = strange.partition(|(_, u)| crowded.contains(&u.output.to));
                    if rival.is_behind() && !denied.is_empty() {
                        all.verdict = Verdict::Lie;
                        return all;
                    }
                    let is_denied = !denied.is_empty();
                    (newest.into_iter().chain(unsaid).chain(denied).collect(), is_denied)
                }
                _ => (shared, false),
            };
            let silent = all.silent.contains(&rival.source);
            let trace = self.trace(checker, Self::lenders(best, Some(rival.source), rival.fork.0), rival.fork, doubts);
            if !trace.invented.is_empty() {
                all.verdict = Verdict::Lie;
                return all;
            }
            if trace.refused && denied {
                all.verdict = Verdict::Unclear;
            } else if trace.open {
                all.open = true;
            } else {
                all.sure += usize::from(!denied && !silent);
            }
        }
        all
    }

    /// Wen wir um Blöcke bis zu diesem gemeinsamen bitten. Jeder kann sie hergeben, ihr Inhalt steht mit der Kennung fest.
    fn lenders(best: &Claim, rival: Option<usize>, height: u64) -> VecDeque<usize> {
        let others = best.rivals.iter().filter(|r| Some(r.source) != rival && r.fork.0 >= height).map(|r| r.source);
        [best.source].into_iter().chain(rival).chain(best.twins.iter().copied()).chain(others).take(MAX_LENDERS).collect()
    }

    /// Stellt diese Frage der Reihe nach, bis jemand sie beantwortet. Wer es nicht kann, wird danach nicht mehr gefragt.
    fn lend<T>(checker: &mut Checker<Remote>, lenders: &mut VecDeque<usize>, question: impl Fn(&mut Checker<Remote>, usize) -> Result<T, Fault>) -> Option<T> {
        while let Some(lender) = lenders.front() {
            match question(checker, *lender) {
                Ok(answer) => return Some(answer),
                Err(_) => drop(lenders.pop_front()),
            }
        }
        None
    }

    /// Liest nach, ob diese Zahlungen in den Blöcken bis `fork` stehen.
    fn trace(&mut self, checker: &mut Checker<Remote>, mut lenders: VecDeque<usize>, fork: (u64, Hash), mut coins: Vec<&(OutPoint, Utxo)>) -> Trace {
        // Was wir schon nachgelesen haben, gilt nur, wenn auch dieser Zweig auf dem Block von damals aufbaut. Sonst
        // könnten zwei Lügner einander einen Verlauf bestätigen, den die ehrliche Node nicht hat.
        let mut below: HashMap<(u64, Hash), bool> = HashMap::from([(fork, true)]);
        for (at, _) in &coins {
            if let Some((_, old)) = self.proven.get(at)
                && !below.contains_key(old)
            {
                let same = old.0 < fork.0 && Self::lend(checker, &mut lenders, |c, lender| c.id_below(lender, fork, old.0)) == Some(old.1);
                below.insert(*old, same);
            }
        }
        coins.retain(|(at, u)| !self.proven.get(at).is_some_and(|(known, old)| known == u && below[old]));
        // Viel erfundenes Geld soll sich nicht hinter vielen kleinen Beträgen verstecken.
        coins.sort_by_key(|(_, u)| Reverse(u.output.amount));
        let mut heights: Vec<u64> = vec![];
        for (_, u) in &coins {
            if !heights.contains(&u.height) {
                heights.push(u.height);
            }
        }
        let mut trace = Trace { open: heights.len() > MAX_DOUBTS, ..Trace::default() };
        for height in heights.into_iter().take(MAX_DOUBTS) {
            let Some(block) = Self::lend(checker, &mut lenders, |c, lender| c.block_below(lender, fork, height)) else {
                (trace.open, trace.refused) = (true, true);
                break;
            };
            for (at, u) in coins.iter().filter(|(_, u)| u.height == height) {
                let paid = block.txs.iter().position(|tx| tx.txid() == at.txid);
                let real = paid.is_some_and(|i| {
                    let output = block.txs[i].outputs.get(at.index as usize).copied();
                    output.is_some_and(|output| *u == Utxo { output, height, clock: block.header.clock, coinbase: i == 0 })
                });
                if real {
                    self.proven.insert(*at, (*u, fork));
                } else {
                    trace.invented.insert(*at);
                }
            }
        }
        trace
    }

    /// Was wir von verstopften Adressen noch wissen, beweist gerade niemand. Vielleicht hat es uns einmal ein Lügner
    /// erzählt. Darum lesen wir es nach, gegen alles, worin sich die Nodes einig sind. Was nicht in seinem Block steht,
    /// fällt weg. `false`: Es blieb etwas offen.
    fn recall(&mut self, checker: &mut Checker<Remote>, best: &Claim, kept: &mut Vec<(OutPoint, Utxo)>) -> bool {
        let mut forks: Vec<_> = best.rivals.iter().map(|r| (r.fork, Some(r.source))).collect();
        // Jüngeres kennt nur die beste Kette selbst.
        let shared = forks.iter().map(|(fork, _)| fork.0).max();
        forks.push(((best.tip.height, best.id), None));
        forks.sort_by_key(|(fork, _)| fork.0);
        let mut clear = true;
        for (fork, rival) in forks {
            let here = |u: &Utxo| u.height <= fork.0 && (rival.is_some() || shared.is_none_or(|shared| u.height > shared));
            let coins = kept.iter().filter(|(_, u)| here(u)).collect();
            let trace = self.trace(checker, Self::lenders(best, rival, fork.0), fork, coins);
            clear &= !trace.open;
            kept.retain(|(at, _)| !trace.invented.contains(at));
        }
        clear
    }

    /// Trägt den Block `tip` in den Stand davor ein. Antwortet die Node nicht, bleibt es beim
    /// älteren Stand: Dann erscheint eine Zahlung nur einen Block später.
    fn apply_latest(&mut self, node: &mut Remote, tip: &Header, followed: &HashMap<Address, Vec<(OutPoint, Utxo)>>, found: &mut Vec<(OutPoint, Utxo)>) -> Result<(), Fault> {
        let id = tip.id();
        if tip.height == 0 {
            return Ok(());
        }
        if self.latest.as_ref().is_none_or(|b| b.header.id() != id) {
            let Ok(Message::Block(block)) = node.ask(&Message::GetBlocks(vec![id])) else { return Ok(()) };
            // Den Kopf hat `check` geprüft, er legt den ganzen Inhalt fest.
            if Block::merkle_of(&block.txs) != tip.merkle {
                return Err(Fault::Lie("falscher Inhalt des neuesten Blocks"));
            }
            self.rate = rate_after(&block);
            self.latest = Some(*block);
        }
        let txs = &self.latest.as_ref().expect("eben geladen").txs;
        for (i, tx) in txs.iter().enumerate() {
            let txid = tx.txid();
            for (index, output) in (0..).zip(&tx.outputs).filter(|(_, o)| self.book.find(&o.to).is_some() || followed.contains_key(&o.to)) {
                found.push((OutPoint { txid, index }, Utxo { output: *output, height: tip.height, clock: tip.clock, coinbase: i == 0 }));
            }
        }
        let spent: HashSet<_> = txs.iter().flat_map(|tx| &tx.inputs).collect();
        found.retain(|(at, _)| !spent.contains(at));
        Ok(())
    }

    /// Gleicht mit dem Netz ab, über die offenen Verbindungen oder neue.
    fn sync(&mut self) -> Result<(), String> {
        let old = self.take_nodes();
        if !old.is_empty() && self.searched + SEARCH > now() && self.sync_with(old).is_ok() {
            return Ok(());
        }
        let mut nodes = self.find_nodes()?;
        // Falsche Unterschriften übergeht `learn`.
        for release in nodes.iter_mut().flat_map(|n| std::mem::take(&mut n.releases)) {
            self.news.learn(release);
        }
        self.searched = now();
        self.sync_with(nodes)
    }

    /// Die offenen Verbindungen. Lange unbenutzte sind vermutlich tot, etwa weil das Handy
    /// geschlafen hat.
    fn take_nodes(&mut self) -> Vec<Remote> {
        let mut nodes = std::mem::take(&mut self.nodes);
        // Hat der Nutzer umgeschaltet, gilt das auch für bestehende Verbindungen.
        let covered = self.config.links.is_covered();
        if std::mem::replace(&mut self.covered, covered) != covered {
            nodes.clear();
        }
        if self.used + FRESH < now() {
            nodes.clear();
        }
        nodes
    }

    fn sync_with(&mut self, mut nodes: Vec<Remote>) -> Result<(), String> {
        let pow = (self.config.make_pow)();
        let params = self.config.params.clone();
        // Wer Guthaben erfunden hat. Wir fangen danach ohne ihn von vorn an, vergessen darf man es nicht.
        let mut caught: Vec<String> = vec![];
        for attempt in 0..5 {
            if nodes.is_empty()
                && let Some(liar) = caught.first()
            {
                return Err(liar.clone());
            }
            self.notes = caught.clone();
            nodes.iter_mut().for_each(|n| n.moved = false);
            let addrs: Vec<_> = nodes.iter().map(|n| n.addr.clone()).collect();
            let mut faults = vec![];
            let known = (self.memory.height > 0).then_some((self.memory.height, self.memory.tip, self.memory.work));
            let mut checker = Checker { params: &params, pow: &*pow, now: now(), known, sources: nodes };
            let best = checker.best(&mut faults);
            for (source, fault) in &faults {
                if let Fault::Lie(why) = fault {
                    self.notes.push(format!("ACHTUNG: {} hat eine gefälschte Kette gezeigt ({why})", addrs[*source]));
                }
            }
            let mut best = best.map_err(|e| match e {
                Fault::Own(why) | Fault::Gone(why) => format!("{why}{}", faults.first().map_or(String::new(), |f| format!(" ({:?})", f.1))),
                Fault::Lie(why) => why.into(),
            })?;
            if best.work < params.min_work {
                return Err("Die gefragten Nodes zeigen eine zu kurze Kette. Vielleicht laden sie noch, vielleicht will \
                            dich jemand täuschen. Versuch es später oder mit anderen Nodes"
                    .into());
            }
            if best.work < self.memory.work {
                return Err("Die gefragten Nodes zeigen einen älteren Stand, als du schon gesehen hast. \
                            Vielleicht sind sie nicht aktuell, vielleicht will dich jemand täuschen. Versuch es \
                            später oder mit anderen Nodes"
                    .into());
            }
            let wanted: Vec<_> = self
                .book
                .addresses()
                .filter(|(own, _)| !self.memory.searched || own.index < self.book.next() + AHEAD)
                .map(|(_, a)| a)
                .collect();
            let followed = self.trail.addresses();
            let source = best.source;
            // Wer dieselbe Spitze zeigt, aber keine brauchbare Antwort gab.
            let mut mute = vec![];
            let found = Self::fetch(&mut checker.sources[source], best.id, &best.tip.coins, &wanted).and_then(|found| {
                let Some((mut found, mut crowded)) = found else { return Ok(None) };
                // „Verstopft“ sagt jeder ohne Beweis. Die anderen mit derselben Spitze können es widerlegen.
                for twin in &best.twins {
                    if crowded.is_empty() {
                        break;
                    }
                    match Self::fetch(&mut checker.sources[*twin], best.id, &best.tip.coins, &crowded) {
                        Ok(Some((more, rest))) => {
                            found.extend(more);
                            crowded = rest;
                        }
                        Ok(None) => {}
                        Err(_) => mute.push(*twin),
                    }
                }
                let node = &mut checker.sources[source];
                let mut kept = self.memory.kept(&crowded, &found);
                // Was im neuesten Block ankam, trägt erst `apply_latest` ein.
                kept.retain(|(_, u)| u.height < best.tip.height);
                // Was hier überfüllt ist, liest `settle` nach.
                let Some((coins, mut full)) = Self::fetch_foreign(node, &best, &followed)? else { return Ok(None) };
                found.extend(coins);
                // Auch das sagt jeder ohne Beweis.
                for twin in &best.twins {
                    if full.is_empty() {
                        break;
                    }
                    if mute.contains(twin) {
                        continue;
                    }
                    match Self::fetch_foreign(&mut checker.sources[*twin], &best, &full) {
                        Ok(Some((more, rest))) => {
                            found.extend(more);
                            full = rest;
                        }
                        Ok(None) => {}
                        Err(_) => mute.push(*twin),
                    }
                }
                let empty = followed.into_iter().filter(|a| !full.contains(a)).map(|a| (a, vec![])).collect::<HashMap<_, _>>();
                Ok(Some((found, kept, empty, full, !crowded.is_empty())))
            });
            let mut opinion = match &found {
                Ok(Some((coins, ..))) => self.compare(&mut checker, &best, coins, attempt >= 2),
                _ => Opinion { verdict: Verdict::Same, sure: mute.len(), silent: vec![], open: false },
            };
            opinion.sure -= mute.len();
            opinion.silent.extend(mute);
            match opinion.verdict {
                // Den neuesten Block dieser Kette nähme keine ehrliche Node an.
                Verdict::Lie => {
                    let mut liars: Vec<_> = best.twins.iter().copied().chain([source]).collect();
                    liars.sort_unstable();
                    caught.extend(liars.iter().map(|liar| format!("ACHTUNG: {} hat erfundenes Guthaben gezeigt", addrs[*liar])));
                    nodes = without(checker.sources, |i| liars.contains(&i) || opinion.silent.contains(&i));
                    continue;
                }
                Verdict::Unclear => {
                    return Err("Die gefragten Nodes widersprechen sich über dein Guthaben. Vielleicht will dich jemand täuschen. \
                                Versuch es nach dem nächsten Block noch einmal"
                        .into());
                }
                // Lieber noch einmal von vorn, aber aufhalten soll uns damit niemand.
                Verdict::Moved => {
                    nodes = without(checker.sources, |i| opinion.silent.contains(&i));
                    continue;
                }
                Verdict::Same => {}
            }
            let found = found.and_then(|found| {
                let Some((mut found, mut kept, empty, full, crowded)) = found else { return Ok(None) };
                // Erst jetzt: Dafür steht unser Gedächtnis gerade und nicht die Node.
                let clear = self.recall(&mut checker, &best, &mut kept);
                found.extend(kept);
                self.apply_latest(&mut checker.sources[source], &best.tip, &empty, &mut found)?;
                Ok(Some((found, empty, full, crowded.then_some(if clear { CROWDED } else { UNPROVEN }))))
            });
            let (found, mut others, full, crowded) = match found {
                Ok(Some(found)) => found,
                // Neuer Block mitten im Abgleich: noch einmal von vorn.
                Ok(None) => {
                    nodes = without(checker.sources, |i| opinion.silent.contains(&i));
                    continue;
                }
                Err(Fault::Own(why)) => return Err(why),
                Err(_) if checker.sources.len() > 1 => {
                    nodes = without(checker.sources, |i| i == source || opinion.silent.contains(&i));
                    continue;
                }
                Err(Fault::Gone(why)) => return Err(why),
                Err(Fault::Lie(why)) => return Err(why.into()),
            };
            let (own, foreign): (Vec<_>, Vec<_>) = found.into_iter().partition(|(_, u)| self.book.find(&u.output.to).is_some());
            for coin in foreign {
                others.entry(coin.1.output.to).or_default().push(coin);
            }
            self.adopt(&mut checker, &mut best, own)?;
            self.trail.adopt(others, full);
            self.notes.extend(crowded.map(String::from));
            nodes = without(checker.sources, |i| opinion.silent.contains(&i) || faults.iter().any(|(source, _)| *source == i));
            if opinion.sure == 1 {
                self.notes.push(
                    "Nur eine Node hat dein Guthaben bestätigt. Sie könnte dir neue Blöcke verschweigen oder Guthaben erfinden. Verlass dich erst darauf, wenn mehrere es bestätigen".into(),
                );
            } else if opinion.open {
                self.notes.push("Nicht alle gefragten Nodes haben dein Guthaben bestätigt. Vielleicht will dich jemand täuschen. Verlass dich noch nicht darauf".into());
            }
            // Vielleicht war die ehrliche nur überlastet. Beim nächsten Mal fragen wir sie wieder.
            if !opinion.silent.is_empty() && (opinion.sure == 1 || opinion.open) {
                self.searched = 0;
            }
            self.synced = Some((now(), opinion.sure));
            // Falls die Nodes wartende Zahlungen vergessen haben. Auf die Antwort kommt es nicht an.
            for p in self.memory.waiting() {
                nodes.iter_mut().for_each(|n| drop(n.send(&Message::Tx(Box::new(p.newest().0.clone())))));
            }
            (self.nodes, self.used) = (nodes, now());
            return Ok(());
        }
        Err("Die Kette ändert sich gerade ständig, versuch es gleich noch einmal".into())
    }

    /// Übernimmt geprüfte Guthaben.
    fn adopt(&mut self, checker: &mut Checker<Remote>, claim: &mut Claim, found: Vec<(OutPoint, Utxo)>) -> Result<(), String> {
        let mut used: Vec<_> = found.iter().filter_map(|(_, u)| self.book.find(&u.output.to)).collect();
        used.sort_unstable();
        used.into_iter().for_each(|own| self.book.seen(own.index));
        self.book.save().map_err(|e| e.to_string())?;
        self.memory.adopt(&claim.tip, claim.work, found, &self.book);
        self.memory.set_time(claim.tip.height, claim.tip.time);
        // Auch das nur für die Anzeige.
        self.earlier = claim.tip.height.checked_sub(PACE_BLOCKS).filter(|h| *h > 0).and_then(|h| checker.time_of(claim, h).ok());
        for height in self.memory.missing_times().into_iter().take(TIMES) {
            // Nur für die Anzeige. Klappt es nicht, bleibt es bei der Schätzung.
            match checker.time_of(claim, height) {
                Ok(time) => self.memory.set_time(height, time),
                Err(_) => break,
            }
        }
        self.save()?;
        self.unsaved = false;
        if !self.config.params.fixed_difficulty && claim.tip.time + STALE < now() {
            let hours = (now() - claim.tip.time) / 3600;
            self.notes.push(format!("Der letzte Block ist über {hours} Stunden alt. Vielleicht verschweigen dir die Nodes neuere"));
        }
        Ok(())
    }

    /// Guthaben, die schon in eigenen wartenden Zahlungen stecken.
    fn bound(&self) -> HashSet<OutPoint> {
        self.memory.waiting().flat_map(|p| &p.newest().0.inputs).copied().collect()
    }

    /// Verschickt eine Zahlung. Liefert, wie viele Nodes sie angenommen haben.
    fn publish(nodes: &mut [Remote], tx: &Transaction) -> usize {
        let id = tx.txid();
        nodes.iter_mut().filter_map(|node| {
            node.send(&Message::Tx(Box::new(tx.clone()))).ok()?;
            node.txs(&[id]).ok()?.contains_key(&id).then_some(())
        }).count()
    }

    /// Hört kurz hin, was es Neues gibt. Gedacht für alle paar Sekunden: Es kostet fast
    /// nichts, solange kein neuer Block da ist.
    fn listen(&mut self) -> Result<(), String> {
        self.nodes = self.take_nodes();
        if self.nodes.is_empty() || self.synced.is_none_or(|(at, _)| at + FRESH < now()) {
            self.sync()?;
        }
        let (book, memory) = (&self.book, &self.memory);
        self.incoming.update(&mut self.nodes, |tx| memory.announced(tx, book) > 0);
        self.used = now();
        // Erst danach: Was gerade in einen Block kam, soll nicht kurz verschwinden.
        if self.nodes.iter().any(|n| n.moved) {
            self.sync()?;
        }
        Ok(())
    }

    /// Angekündigte Zahlungen an uns: Kennung und Betrag.
    fn announced(&self) -> impl Iterator<Item = (Hash, u64)> {
        self.incoming.confirmed().map(|(id, tx)| (*id, self.memory.announced(tx, &self.book))).filter(|(_, sum)| *sum > 0)
    }

    /// Verfügbar, reifend, gebunden.
    fn amounts(&self) -> [u64; 3] {
        let (bound, purse) = (self.bound(), Purse(&self.config.params, &self.memory));
        let mut sums = [0; 3];
        for (at, utxo) in purse.coins() {
            let slot = if bound.contains(&at) { 2 } else { usize::from(!is_mature(&purse, &utxo)) };
            sums[slot] += utxo.output.amount;
        }
        sums
    }

    fn balance(&self) -> String {
        let [free, immature, bound] = self.amounts().map(format_amount);
        format!("verfügbar: {free}\nreifend:   {immature}\ngebunden:  {bound}\n\n{}", self.state())
    }

    fn state(&self) -> String {
        let age = now().saturating_sub(self.memory.tip_time) / 60;
        let nodes = self.synced.map_or(0, |(_, n)| n);
        let mut text = format!("Stand: Block {}, vor {age} Minuten, {nodes} Nodes gefragt", self.memory.height);
        self.notes.iter().for_each(|n| text += &format!("\n{n}"));
        if self.book.is_low() {
            text += "\nAdressvorrat wird knapp, auffüllen mit: marbles light refill";
        }
        text
    }

    fn coins(&self) -> String {
        let mut coins: Vec<_> = Purse(&self.config.params, &self.memory).coins().collect();
        coins.sort_by_key(|(_, u)| Reverse(u.height));
        let lines: String = coins
            .iter()
            .take(50)
            .map(|(_, u)| {
                let confirmations = (self.memory.height + 1).saturating_sub(u.height);
                let kind = if u.coinbase { "gemint " } else { "Zahlung" };
                format!("{kind}  {:>24}  {confirmations:>6} Blöcke  {}\n", format_amount(u.output.amount), advice(confirmations, false))
            })
            .collect();
        format!("{lines}\n{}", self.state())
    }

    /// Wie bei der Node, siehe `Ledger::view`. Fragt niemanden, zeigt den letzten Abgleich.
    fn view(&self) -> Result<String, String> {
        let m = &self.memory;
        let [free, immature, bound] = self.amounts();
        let (synced, nodes) = self.synced.unwrap_or_default();
        let mut lines = vec![
            format!("chain {} {}", m.height, m.tip_time),
            format!("balance {free} {immature} {bound}"),
            format!("receive {}", self.show(&self.book.receive())),
            format!("peers {nodes}"),
            format!("synced {synced}"),
        ];
        // Dringendes steht ganz oben.
        let (urgent, update): (Vec<_>, Vec<_>) = self.news.hint().into_iter().partition(|h| h.level == Level::Bad);
        let mut hints: Vec<_> = urgent.into_iter().chain(self.notes.iter().map(|n| Hint::node(n))).collect();
        if self.book.is_low() {
            hints.push(Hint::low());
        }
        if self.unsaved && self.memory.waiting().next().is_some() {
            hints.push(Hint::unsaved());
        }
        hints.extend(update);
        hints.extend(Hint::amounts(self.announced().map(|(_, sum)| sum).sum(), bound, immature));
        lines.extend(hints.iter().map(Hint::line));
        let params = &self.config.params;
        let pace = self.earlier.filter(|_| !params.fixed_difficulty).and_then(|t| pace(t, m.tip_time, now(), params.target_secs));
        let judge = words::Judge { tip: m.height, safe: enough(false).0, unrest: false, maturity: params.coinbase_maturity, pace, target: params.target_secs };
        lines.extend(self.announced().map(|(id, sum)| format!("wait in {sum} 0 {id} {}", judge.standing("in", 0))));
        let (waiting, done): (Vec<_>, Vec<_>) = m.lines(&self.book, &self.config.params).into_iter().partition(|l| l.height == 0);
        lines.extend(waiting.iter().map(|l| format!("wait {} {} {} {} {}", l.kind, l.amount, l.fee, l.txid, judge.standing(l.kind, 0))));
        lines.extend(crate::activity::tell(&done, &judge));
        lines.extend(contacts::unpaid(&self.config.dir, self.config.params.address_prefix)?.iter().map(|to| format!("unpaid {}", to.encode(self.config.params.address_prefix))));
        let tor = self.config.tor.as_ref().map(|t| t.view(false)).unwrap_or_default();
        Ok(lines.join("\n") + &tor)
    }

    fn waiting(&self) -> String {
        let all = self.memory.lines(&self.book, &self.config.params);
        let sent = all.iter().filter(|l| l.height == 0).map(|l| format!("{}  ausgehend {}", l.txid, format_amount(l.amount)));
        let announced = self.announced().map(|(id, sum)| format!("{id}  eingehend {}, noch unsicher", format_amount(sum)));
        let lines: Vec<_> = sent.chain(announced).collect();
        if lines.is_empty() { "keine wartenden Zahlungen".into() } else { lines.join("\n") }
    }

    // -- Fragen von `signer` ---------------------------------------------

    /// Wie `funds`, aber sofort und ohne das Netz zu fragen.
    fn funds_now(&mut self) -> Result<String, String> {
        // Beim ersten Mal wüssten wir noch nicht, wie viel gerade los ist.
        self.synced.ok_or("noch nicht abgeglichen")?;
        Ok(self.write_funds())
    }

    fn tip(&self) -> signer::Tip {
        signer::Tip { height: self.memory.height, clock: self.memory.clock, time: self.memory.tip_time, rate: self.rate }
    }

    fn funds(&mut self) -> Result<String, String> {
        if self.synced.is_none_or(|(at, _)| at + FRESH < now()) {
            self.sync()?;
        }
        Ok(self.write_funds())
    }

    fn write_funds(&self) -> String {
        let bound = self.bound();
        let purse = Purse(&self.config.params, &self.memory);
        signer::write_funds(self.tip(), purse.coins().filter(|(at, _)| !bound.contains(at)))
    }

    fn own_utxo(&self, at: &OutPoint) -> Option<Utxo> {
        Purse(&self.config.params, &self.memory).utxo(at)
    }

    fn change(&mut self) -> Result<String, String> {
        let change = self.book.fresh()?;
        // Erst merken, dann benutzen: Keine Adresse soll zweimal dienen.
        self.book.save().map_err(|e| e.to_string())?;
        Ok(change.to_string())
    }

    fn pending(&self, id: &str) -> Result<String, String> {
        let found = self.memory.waiting().map(|p| &p.newest().0).find(|tx| tx.txid().to_string() == id);
        Ok(hex::encode(found.ok_or("Diese Zahlung wartet nicht (mehr)")?.encode()))
    }

    fn submit(&mut self, raw: &str) -> Result<String, String> {
        let tx = signer::read_tx(raw)?;
        let coin = |at: &OutPoint| self.any_utxo(at).or_else(|| self.trail.output(at));
        let checked = check_tx(&self.config.params, &tx, When::after(self.memory.height, self.memory.clock), coin).map_err(|e| e.to_string())?;
        // Erst merken, dann verschicken: Sonst wüsste nach einem Abbruch niemand davon. Um
        // Zahlungen aus einem Kanal kümmert sich der Kanal selbst.
        if tx.inputs.iter().all(|at| self.own_utxo(at).is_some()) {
            self.memory.pay(tx.clone(), checked.fee);
            // Auch ungespeichert ginge sie beim nächsten Abgleich hinaus. Also gleich.
            self.unsaved = self.save().is_err();
        }
        let mut nodes = self.take_nodes();
        let mut accepted = Self::publish(&mut nodes, &tx);
        if accepted == 0 {
            nodes = self.find_nodes().unwrap_or_default();
            accepted = Self::publish(&mut nodes, &tx);
        }
        (self.nodes, self.used) = (nodes, now());
        let text = match accepted {
            0 => "Noch keine Node hat die Zahlung bestätigt. Sie bleibt gemerkt und geht beim nächsten Abgleich noch einmal raus".into(),
            n => format!("angenommen von {n} Nodes, sicher ist sie erst in einem Block"),
        };
        let unsaved = if self.unsaved { format!("\n{}", words::UNSAVED) } else { String::new() };
        Ok(format!("{}\n{text}{unsaved}", signer::sent(&tx.txid(), checked.fee)))
    }

    /// Mehr Adressen von `signer`, siehe `Book::fill`.
    fn stock_more(&mut self, seal: &str, rows: &[&str]) -> Result<String, String> {
        let had_long = self.book.has_long();
        self.book.adopt(&signer::read_rows(rows)?, signer::read_seal(seal)?)?;
        // Nach langen Adressen hat noch niemand gesucht.
        self.memory.searched &= had_long;
        Ok(String::new())
    }

    /// Ganz neuer Adressvorrat von `signer`.
    fn stock_new(&mut self, seals: [&str; 2], rows: &[&str]) -> Result<String, String> {
        let ([seal, old_seal], rows) = ([signer::read_seal(seals[0])?, signer::read_seal(seals[1])?], signer::read_rows(rows)?);
        if rows.first().and_then(|r| self.book.find(&r.short)) != Some(MINING) {
            return Err("Die Adressen gehören zu einer anderen Wallet".into());
        }
        let next = self.book.next();
        self.book = Book::with_stock(&self.config.dir.join("wallet.txt"), &rows, seal).ok_or("Adressen unbrauchbar")?;
        self.book.skip_to(next);
        self.book.save_both(old_seal).map_err(|e| e.to_string())?;
        self.memory.searched = false;
        self.sync()?;
        Ok(if self.book.is_low() { "low".into() } else { self.balance() })
    }

    /// `None`: unbekannter Befehl. Was ein Passwort braucht, erledigt `signer`.
    pub fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        Some(match words {
            ["sync"] => self.sync().map(|()| String::new()),
            ["listen"] => self.listen().map(|()| String::new()),
            ["view"] => self.view(),
            ["balance"] => self.sync().map(|()| self.balance()),
            ["coins"] => self.sync().map(|()| self.coins()),
            ["waiting"] => Ok(self.waiting()),
            ["address"] => Ok(self.show(&self.book.receive())),
            ["address", "new"] => self
                .book
                .new_receive()
                .and_then(|a| self.book.save().map(|()| self.show(&a)).map_err(|e| e.to_string())),
            ["address", "list"] => self.book.fresh_list(LIST).map(|list| list.iter().map(|a| self.show(a)).collect::<Vec<_>>().join(" ")),
            ["funds"] => self.funds(),
            ["funds-now"] => self.funds_now(),
            ["utxos", points @ ..] => self.utxos(points),
            ["spends", from, points @ ..] => self.spends(from, points),
            // Was in den Nodes wartet, sieht eine leichte Wallet nicht. Dafür gibt es `PIN`.
            ["rival", _] => Ok(String::new()),
            ["change"] => self.change(),
            ["pending", id] => self.pending(id),
            ["submit" | "insist", raw] => self.submit(raw),
            ["stock-more", seal, rows @ ..] => self.stock_more(seal, rows),
            ["stock-new", seal, old, rows @ ..] => self.stock_new([seal, old], rows),
            words if let Some(reply) = self.config.tor.as_ref().and_then(|t| t.command(words)) => reply,
            _ => return contacts::command(&self.config.dir, self.config.params.address_prefix, words),
        })
    }
}
