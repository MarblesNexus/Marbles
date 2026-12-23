//! Die laufende Node: verbindet sich mit anderen, gleicht die Kette ab, mint.
//!
//! Ein einziger Thread besitzt die Kette. Netzwerk-, Miner- und Steuerungs-Threads
//! schicken ihm nur Ereignisse. Der Kanal ist begrenzt: Wer uns überflutet, bremst
//! sich selbst aus. Der Haupt-Thread wartet nie auf einen Peer.

use crate::chain::{Accepted, Error};
use crate::crypto::{Address, Hash};
use crate::dial::{Links, Target, Way, shuffle};
use crate::former;
use crate::ledger::{Ledger, now};
use crate::miner::{Miner, Mode};
use crate::net::*;
use crate::params::Params;
use crate::pow::Pow;
use crate::release::{News, Release, Version, newer};
use crate::tor::{Engine, Tor};
use crate::types::{Block, Header, Transaction};
use crate::words::{Level, say};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// So viele Verbindungen nimmt eine gewöhnliche Node an.
pub const PEERS: usize = 64;
/// Und eine, die im Internet bekannt ist. Die meisten Wallets nehmen selbst niemanden an, sie
/// alle brauchen hier einen Platz. Gemessen: rund 30 kB Speicher je ruhigem Peer.
pub const PUBLIC_PEERS: usize = 1000;
/// Sind alle Plätze belegt, dürfen so viele noch kurz nach Adressen fragen.
const MAX_GUESTS: usize = 16;
const GUEST_TIME: Duration = Duration::from_secs(10);
/// Mit weniger selbst gewählten Verbindungen fragen wir die Einstiegs-Nodes. Mit
/// `ENOUGH` geben wir deren Plätze wieder frei.
const LONELY: usize = 2;
const ENOUGH: usize = 4;
const LONELY_TIME: Duration = Duration::from_secs(15);
/// Wer uns so schnell wieder trennt, hat keinen Platz. Nicht gleich noch einmal anklopfen.
const SHORT_VISIT: Duration = Duration::from_secs(30);
const PAUSE_AFTER_SHORT_VISIT: Duration = Duration::from_secs(300);
const MAX_OUTBOUND: usize = 8;
const MAX_INBOUND_PER_IP: usize = 8;
const MAX_KNOWN_ADDRS: usize = 2000;
const MAX_KNOWN_PER_GROUP: usize = 16;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const IO_TIMEOUT: Duration = Duration::from_secs(90);
const BLOCK_TIMEOUT: Duration = Duration::from_secs(120);
/// So lange hat jemand für einen Block Zeit, bevor wir ihn bei anderen bestellen.
const PATIENCE: Duration = Duration::from_secs(20);
/// Beim neuesten Block weniger: Er ist klein, und alle warten auf ihn.
const PATIENCE_FOR_TIP: Duration = Duration::from_secs(3);
/// Strafpunkte für einen Kopf, dessen Vorgänger wir nicht kennen.
const ORPHAN: u32 = 2;
/// So viele Bytes liegen höchstens für einen Peer zum Abholen bereit.
const MAX_QUEUED: usize = 12_000_000;
/// Und für alle zusammen. Darüber geht, wer am meisten liegen lässt.
const MAX_QUEUED_TOTAL: usize = 150_000_000;
/// Nach jeder Frage muss ein Peer so viel mal länger pausieren, wie sie uns beschäftigt
/// hat. So kann niemand die Node für sich allein haben.
const PAUSE_FACTOR: u32 = 20;
const MAX_PAUSE: Duration = Duration::from_secs(10);
/// So viele Adressen merken wir uns, unter denen wirklich eine Node war.
const MAX_PROVEN: usize = 200;
const BAN_TIME: Duration = Duration::from_secs(3600);
const TICK: Duration = Duration::from_millis(500);
/// Fragen nach Guthaben dürfen höchstens ein Fünftel der Zeit kosten.
const ANSWER_PAUSE: u32 = 4;
/// So lange nimmt die Node höchstens niemanden Neues über Tor an, siehe `onion_rest`.
const MAX_ONION_REST: Duration = Duration::from_secs(30);
const MAINTENANCE: Duration = Duration::from_secs(30);
/// So viele Fragen nach Guthaben werden auf einmal beantwortet.
const MAX_QUESTIONS: usize = 4;
/// So viele schwache Köpfe darf ein Peer über die Länge seiner Kette hinaus schicken. Jeder
/// kostet uns eine Prüfung, ihn aber nur einmal Arbeit, denn wir vergessen sie wieder.
const WEAK_HEADERS: u64 = 2000;
/// Kommen so viele Blöcke in mehr als `SLOW_FACTOR` mal ihrer Zeit, sind wir vielleicht
/// abgeschnitten. Aus Zufall passiert das im ganzen Netz seltener als einmal im Jahr.
const SLOW_BLOCKS: u64 = 20;
const SLOW_FACTOR: u64 = 3;
/// So lange nach dem Start warten wir mit diesem Urteil.
const SETTLING_IN: Duration = Duration::from_secs(600);
/// So oft suchen wir dann nach neuen Verbindungen, und so viele zusätzlich.
const PROBE_EVERY: Duration = Duration::from_secs(600);
const PROBES: usize = 2;
/// So oft besuchen wir kurz eine zufällige andere Node und vergleichen die Ketten. Wer uns mit
/// eigenen Nodes umzingelt, müsste sonst nur einmal Glück haben.
const VISIT_EVERY: Duration = Duration::from_secs(300);
const VISIT_TIME: Duration = Duration::from_secs(60);
/// So viele Blöcke mehr muss jemand haben, damit wir ihn nach dem Besuch behalten.
const VISIT_LEAD: u128 = 3;
/// So viele fremde Adressen glauben wir einer selbst gewählten Verbindung, und so viele allen,
/// die sich bei uns melden, zusammen. Sonst verdrängte jemand mit erfundenen die echten.
const MAX_TAUGHT: usize = 200;
const MAX_HEARSAY: usize = 50;
/// So viele davon kommen mit jeder `MAINTENANCE` wieder hinzu.
const TAUGHT_AGAIN: usize = 2;
/// Meldet sich beim Besuch niemand, versuchen wir es bald woanders.
const VISIT_AGAIN: Duration = Duration::from_secs(10);
/// So lange nach dem Start warten wir ohne Verbindung mit dem Mining.
const ALONE: Duration = Duration::from_secs(60);
/// Unsere Kette ist kürzer, als sie sein müsste, siehe `Params::min_work`.
const TOO_SHORT: &str = "Marbles lädt noch die Kette. Bis das fertig ist, nimm noch keine Zahlung an";
const CUT_OFF: &str = "Es kommen kaum neue Blöcke. Vielleicht ist deine Node vom Netz abgeschnitten. Nimm vorerst keine größeren Beträge an";
const CLOCK_SLOW: &str = "Die Uhr deines Computers geht nach. Stell sie richtig, sonst nimmt Marbles neue Blöcke nicht an";
const CLOCK_FAST: &str = "Die Uhr deines Computers geht vor. Stell sie richtig, sonst nimmt niemand deine Blöcke an";
/// Aus so vielen frisch eingetroffenen Blöcken schließen wir auf die eigene Uhr.
const CLOCK_BLOCKS: usize = 5;
/// Ein Kopf ist beim Eintreffen selten älter als eine Minute und nie aus der Zukunft. Bei
/// `MAX_FUTURE_SECS` Unterschied passt die Uhr nicht mehr zum Netz, gewarnt wird vorher.
const CLOCK_OFF: i64 = 120;
const NO_ARCHIVE: &str = "Kein verbundener Peer hat die alten Blöcke vollständig";
/// Zwei Wochen. Muss länger sein als jede Umschreibung, die ohne Neuaufbau geht.
const KEEP_SIGNATURES: u64 = 20_160;
const _: () = assert!(KEEP_SIGNATURES > crate::params::KEEP_UNDO as u64);
/// Ab so vielen Fehlerpunkten wird ein Peer gesperrt.
const BAN_SCORE: u32 = 100;

pub struct Config {
    pub params: Params,
    pub dir: PathBuf,
    /// `None`: nur ausgehende Verbindungen.
    pub listen: Option<SocketAddr>,
    /// Hier liefert Tor Verbindungen an unsere Onion-Adresse ab. Alle kommen scheinbar
    /// vom selben Rechner, deshalb gelten dort weder Sperren noch Grenzen je IP-Adresse.
    pub onion: Option<SocketAddr>,
    /// Zu `links.peers` wird immer eine Verbindung gehalten.
    pub links: Links,
    /// So viele Verbindungen höchstens, siehe `PEERS`.
    pub max_peers: usize,
    /// Darf jeder im Internet erfahren, dass hier eine Node erreichbar ist?
    pub public: bool,
    pub mine: Option<(Mode, usize)>,
    /// Alte Signaturen löschen, um Platz zu sparen.
    pub prune: bool,
    pub make_pow: fn() -> Box<dyn Pow>,
    /// Unser eigenes Tor für alles, was den Nutzer verriete. `None`: gibt es hier nicht.
    pub tor: Option<Engine>,
    pub verbose: bool,
}

enum Event {
    Connected { stream: TcpStream, from: Origin },
    DialFailed(Target, io::Error),
    Message(u64, Message),
    /// `true`, wenn der Peer gegen das Protokoll verstoßen hat.
    Closed(u64, bool),
    /// Hat eine Node die verborgene Zahlung über Tor angenommen?
    Delivered(Hash, bool),
    Mined(Box<Block>),
    Trouble(String),
    Control(String, Sender<Result<String, String>>),
    Stop,
}

/// So lange nach einem vergeblichen Versuch, mit jedem weiteren länger, und nach einem geglückten.
const DELIVER_SOON: Duration = Duration::from_secs(5);
const DELIVER_AGAIN: Duration = Duration::from_secs(120);
/// Danach fragen wir den Nutzer, ob es auch direkt sein darf.
const LATE: Duration = Duration::from_secs(90);

const NO_PROXY: &str = "Tor antwortet nicht. Ohne Tor verbindet sich Marbles nicht mit dem Internet";

/// Wie eine Verbindung zustande kam.
enum Origin {
    Dialed(Target),
    Listener,
    Onion,
}

/// Verbindung zur laufenden Node im selben Prozess.
pub struct Handle {
    events: SyncSender<Event>,
    pub listen: Option<SocketAddr>,
    pub onion: Option<SocketAddr>,
    main: Option<JoinHandle<Result<(), String>>>,
}

impl Handle {
    pub fn command(&self, line: &str) -> Result<String, String> {
        ask(&self.events, line)
    }

    /// Wartet, bis die Node von sich aus endet. Ein Fehler heißt: Sie wollte nicht. Dann soll auch das Programm mit
    /// einem Fehler enden, sonst startet der Dienst eines Servers sie nicht wieder.
    pub fn join(mut self) -> io::Result<()> {
        let end = self.main.take().map_or(Ok(Ok(())), JoinHandle::join);
        end.unwrap_or(Err("Die Node ist abgestürzt".into())).map_err(io::Error::other)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(main) = self.main.take() {
            let _ = self.events.send(Event::Stop);
            let _ = main.join();
        }
    }
}

/// Unter welchem Port wir `peer` sagen, dass er uns erreichen kann. 0: gar nicht.
/// Fremde merken sich unsere Adresse und geben sie weiter, das lässt sich nicht
/// zurückholen. Deshalb nur auf Wunsch, oder wenn wir ausdrücklich auf einer öffentlichen
/// Adresse lauschen.
fn port_for(listen: Option<SocketAddr>, public: bool, peer: &Target) -> u16 {
    let open = |l: &SocketAddr| public || is_public(l.ip().to_canonical()) || peer.is_home();
    listen.filter(open).map_or(0, |l| l.port())
}

fn ask(events: &SyncSender<Event>, line: &str) -> Result<String, String> {
    let (tx, rx) = channel();
    let gone = |_| "Node läuft nicht mehr".to_string();
    events.send(Event::Control(line.into(), tx)).map_err(|_| gone(()))?;
    rx.recv().map_err(|_| gone(()))?
}

pub fn spawn(config: Config) -> io::Result<Handle> {
    config.links.check().map_err(io::Error::other)?;
    if config.links.proxy.is_some() && (config.public || config.listen.is_some_and(|l| is_public(l.ip().to_canonical()))) {
        return Err(io::Error::other("Über Tor verbinden und zugleich öffentlich erreichbar sein passt nicht zusammen"));
    }
    if config.onion.is_some_and(|a| a.ip().is_unspecified() || is_public(a.ip().to_canonical())) {
        return Err(io::Error::other("Der Eingang für Tor darf nicht von außen erreichbar sein"));
    }
    let bind = |addr: Option<SocketAddr>| addr.map(TcpListener::bind).transpose();
    let listeners = [bind(config.listen)?, bind(config.onion)?];
    let address = |l: &Option<TcpListener>| l.as_ref().map(TcpListener::local_addr).transpose();
    let (listen, onion) = (address(&listeners[0])?, address(&listeners[1])?);
    let (events, inbox) = sync_channel(64);
    let (ready_tx, ready_rx) = channel();
    let sender = events.clone();
    let main = std::thread::spawn(move || {
        // Die Kette entsteht hier, weil RandomX an seinen Thread gebunden ist.
        match Node::new(config, listen, onion, sender) {
            Ok(mut node) => {
                // Erst melden, wenn auch ein zweites Fenster die Node schon findet.
                node.start(listeners);
                let _ = ready_tx.send(Ok(()));
                node.run(inbox)
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                Ok(())
            }
        }
    });
    ready_rx.recv().map_err(|_| io::Error::other("Node-Start abgebrochen"))??;
    Ok(Handle { events, listen, onion, main: Some(main) })
}

struct Peer {
    addr: Target,
    dialed: Option<Target>,
    /// Über unsere Onion-Adresse hereingekommen.
    anonymous: bool,
    /// Nur kurz hier, weil alle Plätze belegt sind.
    guest: bool,
    /// Unter dieser Adresse nimmt der Peer selbst Verbindungen an.
    listen: Option<SocketAddr>,
    stream: Arc<TcpStream>,
    out: SyncSender<Arc<Vec<u8>>>,
    /// Bytes in `out`.
    queued: Arc<AtomicUsize>,
    /// So viele Nachrichten mit Blockinhalt haben wir bei ihm bestellt.
    ordered: Arc<AtomicUsize>,
    /// Gibt den Leser frei, wenn eine Nachricht bearbeitet ist, nach einer Pause.
    handled: Sender<Duration>,
    since: Instant,
    /// Unsere Spitze, als wir ihn begrüßten.
    told: Hash,
    ready: bool,
    score: u32,
    /// Ab dieser Höhe liefert der Peer vollständige Blöcke.
    complete_from: u64,
    /// Höhe bei der Begrüßung und Köpfe schwächerer Zweige, die er geschickt hat.
    height: u64,
    weak: u64,
    /// Noch anzufragende Blöcke.
    want: VecDeque<Hash>,
    /// Nur ein kurzer Besuch, siehe `VISIT_EVERY`.
    visit: bool,
    /// So viel Arbeit behauptet er, falls es deutlich mehr ist als unsere.
    better: Option<u128>,
    /// So viele neue Adressen haben wir von ihm.
    taught: usize,
    /// Kennt Hinweise auf neue Versionen, gewöhnliche und dringende: Er hat selbst danach gefragt.
    curious: [bool; 2],
    /// Auf welche unserer beiden Fragen danach fehlt noch die Antwort?
    asked: [bool; 2],
    /// Schickte einen Hinweis mit falscher Unterschrift. Weitere prüfen wir nicht.
    wrong: bool,
    /// So stellen wir uns einem Anrufer vor, sobald er es getan hat.
    greeting: Option<Hello>,
}

impl Peer {
    /// Selbst gewählt und auf Dauer.
    fn chosen(&self) -> bool {
        self.dialed.is_some() && !self.visit
    }
}

/// Bestellter Block: bei wem, seit wann und wie lange wir warten.
struct Order {
    owner: u64,
    since: Instant,
    patience: Duration,
}

/// Ein Block, der aus bekannten Zahlungen zusammengesetzt wird.
struct Partial {
    header: Header,
    txs: Vec<Option<Transaction>>,
}

/// Verborgene Zahlung unterwegs zu einer Node, siehe `deliver`.
struct Errand {
    since: Instant,
    next: Instant,
    tries: u32,
    busy: bool,
    /// Eine Node hat sie. Jetzt muss sie nur noch zurückkommen.
    delivered: bool,
}

/// Aufgabe für den Miner. Eine neue Nummer bricht die laufende Suche ab.
#[derive(Default)]
struct Work {
    number: AtomicU64,
    job: Mutex<Option<(u64, Hash, Block)>>,
    changed: Condvar,
    /// Hashes pro Sekunde, zuletzt gemessen.
    rate: AtomicU64,
    /// Mit so vielen Threads soll der Miner rechnen.
    threads: AtomicUsize,
}

struct Node {
    config: Config,
    ledger: Ledger,
    tor: Option<Arc<Tor>>,
    errands: HashMap<Hash, Errand>,
    events: SyncSender<Event>,
    listen: Option<SocketAddr>,
    onion: Option<SocketAddr>,
    /// Für jede Verbindung eine eigene Zahl, sonst könnten zwei Peers vergleichen, ob sie
    /// mit derselben Node sprechen.
    nonces: VecDeque<u64>,
    next_peer: u64,
    peers: HashMap<u64, Peer>,
    in_flight: HashMap<Hash, Order>,
    /// Bestellungen, die inzwischen ein anderer übernommen hat.
    replaced: HashSet<(u64, Hash)>,
    /// Angefragte Blöcke, von denen noch einzelne Zahlungen fehlen.
    partial: HashMap<Hash, Partial>,
    /// Empfangene Bytes an Blöcken, zum Messen.
    received: u64,
    /// Fragen leichter Wallets nach Guthaben, je Peer höchstens eine.
    questions: VecDeque<(u64, Vec<Address>)>,
    answered: Instant,
    /// So lange ruhen die Fragen danach, je nachdem, wie teuer die letzten waren.
    answer_pause: Duration,
    /// Wer über Tor kommt, lässt sich nicht sperren. Fliegt dort jemand hinaus, warten neue
    /// Verbindungen von dort zwanzigmal so lange, wie er uns beschäftigt hat.
    onion_rest: Instant,
    /// Vorher prüfen wir für Fremde keinen Zweig mit einem anderen RandomX-Schlüssel.
    seed_rest: Instant,
    known: HashSet<SocketAddr>,
    /// Unter diesen Adressen war schon eine Node, die neuesten zuletzt. Erfundene
    /// Adressen können sie nicht verdrängen.
    proven: Vec<SocketAddr>,
    dialing: HashSet<Target>,
    /// Fehlversuche und Zeitpunkt des nächsten Versuchs.
    retry: HashMap<Target, (u32, Instant)>,
    own: HashSet<Target>,
    banned: HashMap<Target, Instant>,
    /// Seit wann wir zu wenige selbst gewählte Verbindungen haben.
    lonely: Option<Instant>,
    started: Instant,
    /// Letzte Suche nach neuen Verbindungen, weil kaum Blöcke kommen.
    probed: Option<Instant>,
    /// Letzter Besuch, ihre Zahl und wen wir gerade dafür anwählen.
    visited: Instant,
    visits: u64,
    visiting: Option<Target>,
    /// So viele neue Adressen haben wir von denen, die sich bei uns gemeldet haben.
    hearsay: usize,
    /// Ab hier geht die nächste Ankündigung wartender Zahlungen weiter.
    told_until: usize,
    /// Unsere Spitze ist neu, und noch weiß es niemand, auch der eigene Miner nicht. Siehe `tick`.
    unsaid: bool,
    news: News,
    work: Arc<Work>,
    stopping: Arc<AtomicBool>,
    /// Hält den laufenden Miner an.
    miner_stop: Arc<AtomicBool>,
    miner: Option<JoinHandle<()>>,
    /// Letzte Störung, für die Oberfläche.
    trouble: String,
    /// Um so viele Sekunden waren die letzten neuen Blöcke beim Eintreffen voraus.
    ahead: VecDeque<i64>,
    /// Hört die Node auf, und war das gewollt?
    end: Option<Result<(), String>>,
}

impl Node {
    fn new(
        config: Config,
        listen: Option<SocketAddr>,
        onion: Option<SocketAddr>,
        events: SyncSender<Event>,
    ) -> io::Result<Self> {
        let ledger = Ledger::open(config.params.clone(), &config.dir, (config.make_pow)())?;
        if config.mine.is_some() {
            ledger.wallet().map_err(io::Error::other)?;
        }
        let read = |name| {
            if config.links.only_peers {
                return vec![];
            }
            let text = std::fs::read_to_string(config.dir.join(name)).unwrap_or_default();
            text.lines().filter_map(|l| l.parse().ok()).take(MAX_KNOWN_ADDRS).collect::<Vec<_>>()
        };
        let (known, mut proven) = (read("peers.txt").into_iter().collect(), read("peers-proven.txt"));
        proven.truncate(MAX_PROVEN);
        let news = News::open(&config.params, &config.dir);
        // Wer alles durch einen eigenen Proxy schickt oder öffentlich bekannt ist, braucht es nicht.
        let needed = config.links.proxy.is_none() && !config.public;
        let tor = config.tor.clone().filter(|_| needed).map(|engine| Tor::new(&config.dir, engine));
        Ok(Node {
            tor,
            errands: HashMap::new(),
            news,
            config,
            ledger,
            events,
            listen,
            onion,
            nonces: VecDeque::new(),
            next_peer: 0,
            peers: HashMap::new(),
            in_flight: HashMap::new(),
            replaced: HashSet::new(),
            partial: HashMap::new(),
            received: 0,
            questions: VecDeque::new(),
            answered: Instant::now(),
            answer_pause: TICK,
            onion_rest: Instant::now(),
            seed_rest: Instant::now(),
            known,
            proven,
            dialing: HashSet::new(),
            retry: HashMap::new(),
            own: HashSet::new(),
            banned: HashMap::new(),
            lonely: None,
            started: Instant::now(),
            probed: None,
            visited: Instant::now(),
            visits: 0,
            visiting: None,
            hearsay: 0,
            told_until: 0,
            unsaid: false,
            work: Arc::default(),
            stopping: Arc::default(),
            miner_stop: Arc::default(),
            miner: None,
            trouble: String::new(),
            ahead: VecDeque::new(),
            end: None,
        })
    }

    fn log(&self, text: impl std::fmt::Display) {
        if self.config.verbose {
            println!("{}", say(&text.to_string()));
        }
    }

    fn start(&mut self, listeners: [Option<TcpListener>; 2]) {
        for (listener, anonymous) in listeners.into_iter().zip([false, true]) {
            let Some(listener) = listener else { continue };
            let (events, stopping) = (self.events.clone(), self.stopping.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::Relaxed) {
                        break;
                    }
                    match stream {
                        Ok(stream) => {
                            let from = if anonymous { Origin::Onion } else { Origin::Listener };
                            if events.send(Event::Connected { stream, from }).is_err() {
                                break;
                            }
                        }
                        // Etwa zu viele offene Dateien: nicht im Kreis drehen.
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            });
        }
        if let Err(e) = control::serve(&self.config.dir, self.events.clone()) {
            self.warn(format!("Steuerung über die Kommandozeile nicht verfügbar: {e}"));
        }
        self.start_miner();
    }

    fn start_miner(&mut self) {
        let Some((mode, threads)) = self.config.mine else { return };
        self.miner_stop = Arc::default();
        self.work.threads.store(threads, Ordering::Relaxed);
        let (events, work) = (self.events.clone(), self.work.clone());
        let (stopping, verbose) = (self.miner_stop.clone(), self.config.verbose);
        let previous = self.miner.take();
        self.miner = Some(std::thread::spawn(move || {
            // Der alte Miner gibt erst seine zwei Gigabyte frei.
            if let Some(previous) = previous {
                let _ = previous.join();
            }
            if stopping.load(Ordering::Relaxed) {
                return;
            }
            if let Err(e) = mine_loop(Miner::new(mode, threads), &work, &stopping, &events, verbose) {
                let _ = events.send(Event::Trouble(format!("Miner angehalten: {e}")));
            }
        }));
        self.new_job();
    }

    fn stop_miner(&mut self) {
        self.miner_stop.store(true, Ordering::Relaxed);
        self.work.number.fetch_add(1, Ordering::Relaxed);
        self.work.rate.store(0, Ordering::Relaxed);
        self.work.changed.notify_all();
    }

    fn warn(&mut self, text: String) {
        if self.config.verbose {
            eprintln!("{}", say(&text));
        }
        self.trouble = text;
    }

    fn run(&mut self, inbox: Receiver<Event>) -> Result<(), String> {
        self.announce();
        let (mut tick, mut maintenance) = (Instant::now(), Instant::now());
        self.dial_more();
        while self.end.is_none() {
            match inbox.recv_timeout(TICK) {
                Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(event) => self.handle(event),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.answer_questions();
            if tick.elapsed() >= TICK {
                tick = Instant::now();
                self.tick();
            }
            if maintenance.elapsed() >= MAINTENANCE {
                maintenance = Instant::now();
                self.maintain();
            }
        }
        self.shut_down();
        self.end.take().unwrap_or(Ok(()))
    }

    fn shut_down(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.stop_miner();
        self.save_known();
        for id in self.peers.keys().copied().collect::<Vec<_>>() {
            self.disconnect(id);
        }
        // Weckt den wartenden Listener, damit er sich beendet.
        for addr in self.listen.into_iter().chain(self.onion) {
            let ip = if addr.is_ipv4() { IpAddr::from([127, 0, 0, 1]) } else { IpAddr::from([0u16, 0, 0, 0, 0, 0, 0, 1]) };
            let _ = TcpStream::connect_timeout(&SocketAddr::new(ip, addr.port()), Duration::from_secs(1));
        }
        let _ = control::clean_up(&self.config.dir);
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Connected { stream, from } => self.connected(stream, from),
            Event::DialFailed(target, error) => {
                self.dialing.remove(&target);
                if self.visiting.take_if(|v| *v == target).is_some() {
                    self.visited = Instant::now().checked_sub(VISIT_EVERY - VISIT_AGAIN).unwrap_or(self.visited);
                }
                let no_proxy = self.config.links.is_proxied(&target) && error.kind() == io::ErrorKind::NotConnected;
                if no_proxy && self.trouble != NO_PROXY {
                    self.warn(NO_PROXY.into());
                }
                // Beim ersten Mal und dann ab und zu, sonst füllt sich das Protokoll.
                let fails = self.retry.get(&target).map_or(0, |r| r.0);
                if self.config.links.peers.contains(&target) && fails.is_multiple_of(20) {
                    self.log(format!("keine Verbindung zu {target}: {error}"));
                }
                self.dial_later(target, Duration::ZERO);
            }
            Event::Delivered(id, taken) => {
                if let Some(errand) = self.errands.get_mut(&id) {
                    errand.busy = false;
                    errand.delivered |= taken;
                    // Kommt sie nie zurück, hat die Node sie vielleicht verschwiegen: später noch einmal.
                    let wait = if taken { DELIVER_AGAIN } else { DELIVER_SOON * errand.tries.min(12) };
                    errand.next = Instant::now() + wait;
                }
            }
            Event::Closed(id, true) => self.ban(id, "Protokollverstoß"),
            Event::Closed(id, false) => self.disconnect(id),
            Event::Message(id, message) => {
                let start = Instant::now();
                // Was wir selbst bestellt haben, kostet den anderen nichts, und neue Köpfe kosten ihn Arbeit.
                let ordered = match &message {
                    Message::Headers(headers) => headers.iter().any(|h| self.ledger.chain.header(&h.id()).is_none()),
                    Message::Hello(_) | Message::Block(_) | Message::Compact(_) | Message::BlockTxs(..) => true,
                    _ => false,
                };
                let anonymous = self.peers.get(&id).is_some_and(|p| p.anonymous);
                self.message(id, message);
                if anonymous && !self.peers.contains_key(&id) {
                    let rest = self.onion_rest.max(Instant::now()) + start.elapsed() * PAUSE_FACTOR;
                    self.onion_rest = rest.min(Instant::now() + MAX_ONION_REST);
                }
                let pause = if ordered { Duration::ZERO } else { (start.elapsed() * PAUSE_FACTOR).min(MAX_PAUSE) };
                if let Some(peer) = self.peers.get(&id) {
                    let _ = peer.handled.send(pause);
                }
            }
            Event::Mined(block) => {
                let id = block.header.id();
                match self.ledger.accept(*block) {
                    Ok(_) => {
                        self.log(format!("Block selbst gefunden: {id}"));
                        if self.peers.values().any(|p| p.ready) {
                            self.ledger.chain.watch(now());
                        }
                        self.tip_changed(None);
                    }
                    Err(Error::Internal(e)) => self.fail(&e),
                    // Etwa weil gleichzeitig ein fremder Block kam.
                    Err(_) => self.new_job(),
                }
            }
            Event::Trouble(text) => {
                self.config.mine = None;
                self.warn(text);
            }
            Event::Control(line, reply) => {
                let _ = reply.send(self.control(&line));
            }
            Event::Stop => {}
        }
    }

    /// Eigene Störung, etwa volle Festplatte: lieber anhalten als falsch weiterlaufen.
    fn fail(&mut self, why: &str) {
        let why = format!("Node hält an: {why}");
        self.warn(why.clone());
        self.end = Some(Err(why));
    }

    // -- Verbindungen ----------------------------------------------------

    fn connected(&mut self, stream: TcpStream, from: Origin) {
        let actual = stream.peer_addr().map(|a| SocketAddr::new(a.ip().to_canonical(), a.port()));
        let Ok(actual) = actual else { return };
        let (dialed, anonymous) = match from {
            Origin::Dialed(target) => (Some(target), false),
            Origin::Listener => (None, false),
            Origin::Onion => (None, true),
        };
        let addr = match &dialed {
            _ if anonymous => Target::Name("über-tor".into(), 0),
            // Am anderen Ende der Leitung sitzt hier nur der Proxy.
            Some(target) if self.config.links.is_proxied(target) => target.clone(),
            _ => Target::Ip(actual),
        };
        let visit = dialed.is_some() && self.visiting.take_if(|v| Some(&*v) == dialed.as_ref()).is_some();
        if let Some(target) = &dialed {
            self.dialing.remove(target);
            if self.config.links.is_proxied(target) && self.trouble == NO_PROXY {
                self.trouble.clear();
            }
        }
        if self.is_banned(&addr) || anonymous && Instant::now() < self.onion_rest {
            return;
        }
        if dialed.is_none() {
            let same = |p: &&Peer| p.dialed.is_none() && p.anonymous == anonymous && who(&p.addr) == who(&addr);
            // Wer über Tor hereinkommt, ist nicht zu unterscheiden. Alle zusammen bekommen
            // höchstens die Hälfte der Plätze.
            let most = if anonymous { self.config.max_peers / 2 } else { MAX_INBOUND_PER_IP };
            if self.peers.values().filter(same).count() >= most {
                return;
            }
        }
        let mut guest = false;
        if dialed.is_none() && self.regular() >= self.config.max_peers {
            let inbound = self.peers.iter().filter(|(_, p)| p.dialed.is_none() && !p.guest);
            let inbound: Vec<_> = inbound.map(|(id, p)| (*id, p.addr.group())).collect();
            match crowded_out(&inbound, &addr.group()) {
                Some(id) => self.disconnect(id),
                None if self.peers.values().filter(|p| p.guest).count() < MAX_GUESTS => guest = true,
                None => return,
            }
        }
        let mut nonce = [0; 8];
        if getrandom::fill(&mut nonce).is_err() {
            return;
        }
        let nonce = u64::from_le_bytes(nonce);
        self.nonces.push_back(nonce);
        // Mindestens so viele, wie Begrüßungen gleichzeitig offen sein können.
        if self.nonces.len() > 3 * self.config.max_peers + 100 {
            self.nonces.pop_front();
        }
        let port = port_for(self.listen, self.config.public, &addr);
        // Unter dieser IP-Adresse erreichen wir ihn wieder.
        let listen = match (&dialed, &addr) {
            (Some(_), Target::Ip(addr)) => Some(*addr),
            _ => None,
        };
        let setup = || -> io::Result<()> {
            stream.set_nodelay(true)?;
            stream.set_read_timeout(Some(IO_TIMEOUT))?;
            stream.set_write_timeout(Some(IO_TIMEOUT))
        };
        if setup().is_err() {
            return;
        }
        // Ein gemeinsamer Zugang statt dreier Kopien: Offene Dateien sind knapp.
        let stream = Arc::new(stream);
        let (reader, writer, to_former) = (stream.clone(), stream.clone(), stream.clone());

        let id = self.next_peer;
        self.next_peer += 1;
        let (out, frames) = sync_channel::<Arc<Vec<u8>>>(64);
        let queued = Arc::new(AtomicUsize::new(0));
        let waiting = queued.clone();
        let ordered = Arc::new(AtomicUsize::new(0));
        let open = ordered.clone();
        std::thread::spawn(move || {
            for frame in frames {
                if (&*writer).write_all(&frame).is_err() {
                    break;
                }
                waiting.fetch_sub(frame.len(), Ordering::Relaxed);
            }
            let _ = writer.shutdown(Shutdown::Both);
        });
        let (events, network, former) = (self.events.clone(), self.config.params.network_id, self.config.params.former);
        let newest = self.news.newest().clone();
        let is_calling = dialed.is_none();
        let (handled, pauses) = channel();
        std::thread::spawn(move || {
            let mut reader = io::BufReader::new(&*reader);
            if is_calling && let Some(network) = former::network(&mut reader, former) {
                // Geht dabei etwas schief, fragt er später noch einmal.
                let _ = former::answer(&mut reader, &*to_former, network, &newest);
                let _ = events.send(Event::Closed(id, false));
                return;
            }
            loop {
                // Nur hier wird abgezogen, also kann die Zahl dazwischen höchstens wachsen.
                let take = || open.load(Ordering::Relaxed) > 0 && open.fetch_sub(1, Ordering::Relaxed) > 0;
                let event = match Message::read_ordered(&mut reader, network, take) {
                    Ok(message) => Event::Message(id, message),
                    Err(e) => Event::Closed(id, e.kind() == io::ErrorKind::InvalidData),
                };
                let last = matches!(event, Event::Closed(..));
                if events.send(event).is_err() || last {
                    break;
                }
                // Je Peer ist höchstens eine Nachricht in Arbeit.
                let Ok(pause) = pauses.recv() else { break };
                std::thread::sleep(pause);
            }
        });
        self.peers.insert(
            id,
            Peer {
                addr,
                dialed,
                anonymous,
                guest,
                listen,
                stream,
                out,
                queued,
                ordered,
                handled,
                since: Instant::now(),
                told: self.ledger.chain.tip(),
                ready: false,
                score: 0,
                complete_from: 0,
                height: 0,
                weak: 0,
                want: VecDeque::new(),
                visit,
                better: None,
                taught: 0,
                curious: [false; 2],
                asked: [false; 2],
                wrong: false,
                greeting: None,
            },
        );
        let hello = Hello {
            protocol: PROTOCOL,
            genesis: self.ledger.chain.id_at(0).expect("Genesis"),
            height: self.ledger.chain.height(),
            work: self.ledger.chain.work(),
            nonce,
            port,
            // Im Zweifel nichts versprechen.
            complete_from: self.ledger.chain.complete_from().unwrap_or(u64::MAX),
        };
        // Wer anruft, stellt sich zuerst vor. Vielleicht kommt er aus einem früheren Netz und verstünde uns nicht.
        if is_calling {
            self.peers.get_mut(&id).expect("eben angelegt").greeting = Some(hello);
        } else {
            self.send(id, &Message::Hello(hello));
        }
    }

    fn send(&mut self, id: u64, message: &Message) {
        if let Some(peer) = self.peers.get(&id) {
            peer.ordered.fetch_add(message.orders(), Ordering::Relaxed);
        }
        let frame = Arc::new(message.frame(self.config.params.network_id));
        self.send_frame(id, frame);
    }

    /// Wartet nie: Wer seine Daten nicht abholt, wird getrennt.
    fn send_frame(&mut self, id: u64, frame: Arc<Vec<u8>>) {
        let Some(peer) = self.peers.get(&id) else { return };
        let before = peer.queued.fetch_add(frame.len(), Ordering::Relaxed);
        if before + frame.len() > MAX_QUEUED || peer.out.try_send(frame).is_err() {
            return self.disconnect(id);
        }
        let queued = |p: &Peer| p.queued.load(Ordering::Relaxed);
        if self.peers.values().map(queued).sum::<usize>() > MAX_QUEUED_TOTAL
            && let Some(id) = self.peers.iter().max_by_key(|(_, p)| queued(p)).map(|(id, _)| *id)
        {
            self.disconnect(id);
        }
    }

    /// Verbindungen auf festen Plätzen.
    fn regular(&self) -> usize {
        self.peers.values().filter(|p| !p.guest).count()
    }

    /// Haben wir uns mit einer Einstiegs-Node verbunden, nur um Adressen zu bekommen?
    fn is_entry(&self, target: &Target) -> bool {
        self.config.links.entries.contains(target) && !self.config.links.peers.contains(target)
    }

    fn broadcast(&mut self, message: &Message, except: Option<u64>) {
        let frame = Arc::new(message.frame(self.config.params.network_id));
        let ids: Vec<_> = self.peers.iter().filter(|(_, p)| p.ready).map(|(id, _)| *id).collect();
        for id in ids {
            if Some(id) != except {
                self.send_frame(id, frame.clone());
            }
        }
    }

    fn disconnect(&mut self, id: u64) {
        let Some(peer) = self.peers.remove(&id) else { return };
        let _ = peer.stream.shutdown(Shutdown::Both);
        self.in_flight.retain(|_, order| order.owner != id);
        self.replaced.retain(|(owner, _)| *owner != id);
        self.partial.retain(|id, _| self.in_flight.contains_key(id));
        self.questions.retain(|(owner, _)| *owner != id);
        if let Some(addr) = peer.dialed.clone() {
            let least = if peer.since.elapsed() < SHORT_VISIT && !self.config.links.peers.contains(&addr) {
                PAUSE_AFTER_SHORT_VISIT
            } else {
                Duration::ZERO
            };
            self.dial_later(addr, least);
        }
        if peer.ready {
            self.log(format!("getrennt: {}", name_in_log(id, &peer.addr, peer.dialed.is_some())));
        }
    }

    fn ban(&mut self, id: u64, why: &str) {
        if let Some(peer) = self.peers.get(&id) {
            self.log(format!("gesperrt: {}: {why}", name_in_log(id, &peer.addr, peer.dialed.is_some())));
            // Sonst sperrte ein einziger Störer alle aus, die über Tor kommen.
            if !peer.anonymous {
                self.banned.insert(who(&peer.addr), Instant::now());
            }
        }
        self.disconnect(id);
    }

    fn is_banned(&self, target: &Target) -> bool {
        self.banned.get(&who(target)).is_some_and(|since| since.elapsed() < BAN_TIME)
    }

    fn penalize(&mut self, id: u64, points: u32, why: &str) {
        if let Some(peer) = self.peers.get_mut(&id) {
            peer.score += points;
            if peer.score >= BAN_SCORE {
                self.ban(id, why);
            }
        }
    }

    fn dial_later(&mut self, target: Target, least: Duration) {
        let fixed = self.config.links.peers.contains(&target);
        let fails = self.retry.get(&target).map_or(0, |r| r.0) + 1;
        let forget = |known: &mut HashSet<SocketAddr>| matches!(&target, Target::Ip(a) if known.remove(a));
        if fails > 5 && !fixed && forget(&mut self.known) {
            self.retry.remove(&target);
            return;
        }
        // Fest eingetragene Peers bald wieder versuchen: War nur das Netz weg, soll
        // niemand minutenlang warten.
        let most = if fixed { 4 } else if self.is_entry(&target) { 6 } else { 9 };
        let wait = Duration::from_secs(1 << fails.min(most)).max(least);
        self.retry.insert(target, (fails, Instant::now() + wait));
    }

    fn dial_more(&mut self) {
        let outbound = self.peers.values().filter(|p| p.chosen()).count();
        let probing = self.looks_cut_off() && self.probed.is_none_or(|t| t.elapsed() > PROBE_EVERY);
        if probing {
            self.probed = Some(Instant::now());
        }
        let most = MAX_OUTBOUND + if probing { PROBES } else { 0 };
        let free = most.saturating_sub(outbound + self.dialing.len());
        let known = self.peers.values().filter_map(|p| p.listen).map(Target::Ip);
        let connected: HashSet<_> = known.chain(self.peers.values().filter_map(|p| p.dialed.clone())).collect();
        // Höchstens eine selbst gewählte Verbindung je Netzbereich.
        let dialed = self.peers.values().filter(|p| p.chosen()).map(|p| p.addr.group());
        let mut groups: HashSet<_> = dialed.chain(self.dialing.iter().map(Target::group)).collect();
        let links = &self.config.links;
        let found = self.proven.iter().rev().chain(&self.known).filter(|_| !links.only_peers);
        let targets: Vec<_> = links
            .peers
            .iter()
            .cloned()
            .chain(found.copied().map(Target::Ip))
            .filter(|t| {
                !connected.contains(t)
                    && !self.dialing.contains(t)
                    && !self.own.contains(t)
                    && !self.is_banned(t)
                    && self.retry.get(t).is_none_or(|r| r.1 <= Instant::now())
                    && (links.peers.contains(t) || t.is_home() || groups.insert(t.group()))
            })
            .take(free)
            .collect();
        let targets = self.or_entries(targets, probing);
        targets.into_iter().for_each(|t| self.dial(t));
    }

    fn dial(&mut self, target: Target) {
        if !self.dialing.insert(target.clone()) {
            return;
        }
        let (events, links) = (self.events.clone(), self.config.links.clone());
        std::thread::spawn(move || {
            let event = match links.dial(&target) {
                Ok(stream) => Event::Connected { stream, from: Origin::Dialed(target) },
                Err(e) => Event::DialFailed(target, e),
            };
            let _ = events.send(event);
        });
    }

    /// Beendet und beginnt Besuche. Wer uns wirklich eine bessere Kette gebracht hat, bleibt,
    /// dafür geht eine andere selbst gewählte Verbindung.
    fn visit(&mut self) {
        let local = self.config.params.fixed_difficulty;
        let (every, time) = if local { (VISIT_EVERY / 100, VISIT_TIME / 100) } else { (VISIT_EVERY, VISIT_TIME) };
        let busy = |id: &u64, p: &Peer| !p.want.is_empty() || self.in_flight.values().any(|o| o.owner == *id);
        let over = self.peers.iter().filter(|(id, p)| p.visit && p.since.elapsed() > time && !busy(id, p));
        for id in over.map(|(id, _)| *id).collect::<Vec<_>>() {
            let chain = &self.ledger.chain;
            let waiting = chain.rival().and_then(|r| chain.work_of(&r.tip)).unwrap_or(0);
            let best = chain.work().max(waiting);
            if self.peers[&id].better.is_none_or(|claimed| claimed > best) {
                self.disconnect(id);
                continue;
            }
            let fixed = |t: &Target| self.config.links.peers.contains(t);
            let others = self.peers.iter().filter(|(_, p)| p.chosen() && p.dialed.as_ref().is_some_and(|t| !fixed(t)));
            let others: Vec<_> = others.map(|(id, _)| *id).collect();
            if others.len() >= MAX_OUTBOUND {
                self.disconnect(others[id as usize % others.len()]);
            }
            self.peers.get_mut(&id).expect("eben gelesen").visit = false;
        }
        let under_way = self.visiting.is_some() || self.peers.values().any(|p| p.visit);
        if self.config.links.only_peers || under_way || self.visited.elapsed() < every {
            return;
        }
        self.visited = Instant::now();
        self.visits += 1;
        // Reihum aus drei Quellen: Wer eine davon mit eigenen Adressen füllt, hat noch nicht
        // die anderen.
        let entries = self.config.links.usable_entries();
        let mut targets: Vec<_> = match self.visits % 3 {
            0 if !entries.is_empty() => entries,
            1 => self.proven.iter().copied().map(Target::Ip).collect(),
            _ => self.known.iter().copied().map(Target::Ip).collect(),
        };
        targets.retain(|t| {
            let connected = |p: &Peer| p.dialed.as_ref() == Some(t) || p.listen.map(Target::Ip).as_ref() == Some(t);
            !self.peers.values().any(connected)
                && !self.dialing.contains(t)
                && !self.own.contains(t)
                && !self.is_banned(t)
                && self.retry.get(t).is_none_or(|r| r.1 <= Instant::now())
        });
        // Erst den Netzbereich auslosen: Viele Adressen im selben erhöhen die Chance nicht.
        shuffle(&mut targets);
        let mut groups = HashSet::new();
        targets.retain(|t| t.is_home() || groups.insert(t.group()));
        shuffle(&mut targets);
        if let Some(target) = targets.pop() {
            self.visiting = Some(target.clone());
            self.dial(target);
        }
    }

    /// Ergänzt Einstiegs-Nodes, wenn wir auf anderem Weg nicht genug finden, und trennt
    /// uns von ihnen, sobald es ohne sie geht: Ihre Plätze brauchen andere.
    fn or_entries(&mut self, mut targets: Vec<Target>, probing: bool) -> Vec<Target> {
        let chosen = self.peers.iter().filter(|(_, p)| !p.visit);
        let chosen: Vec<_> = chosen.filter_map(|(id, p)| Some((*id, p, p.dialed.as_ref()?))).collect();
        let entries: Vec<_> = chosen.iter().filter(|(_, _, t)| self.is_entry(t)).map(|(id, p, _)| (*id, p.since)).collect();
        let steady = chosen.iter().filter(|(_, p, t)| p.ready && !self.is_entry(t)).count();
        if steady >= LONELY && !probing {
            self.lonely = None;
            let done = entries.into_iter().filter(|(_, since)| steady >= ENOUGH && since.elapsed() > SHORT_VISIT);
            done.for_each(|(id, _)| self.disconnect(id));
            return targets;
        }
        let lonely = self.lonely.get_or_insert_with(Instant::now).elapsed();
        let (asking, trying): (Vec<_>, Vec<_>) = self.dialing.iter().partition(|t| self.is_entry(t));
        if !probing && lonely < LONELY_TIME && !(targets.is_empty() && trying.is_empty()) {
            return targets;
        }
        let ready = |t: &Target| {
            chosen.iter().all(|(_, _, dialed)| *dialed != t)
                && !self.dialing.contains(t)
                && !self.own.contains(t)
                && !self.is_banned(t)
                && !targets.contains(t)
                && self.retry.get(t).is_none_or(|r| r.1 <= Instant::now())
        };
        let free = LONELY.saturating_sub(entries.len() + asking.len());
        let more: Vec<_> = self.config.links.usable_entries().into_iter().filter(ready).take(free).collect();
        targets.extend(more);
        targets
    }

    /// Wer uns abschneidet, muss uns mit wenig Rechenleistung etwas vorspielen: Dann
    /// kommen Blöcke viel zu selten.
    fn looks_cut_off(&self) -> bool {
        let chain = &self.ledger.chain;
        if chain.params.fixed_difficulty || self.started.elapsed() < SETTLING_IN || self.is_loading() {
            return false;
        }
        let first = chain.height().checked_sub(SLOW_BLOCKS).and_then(|h| chain.header(&chain.id_at(h)?));
        first.is_some_and(|h| is_slow(h.time, now(), chain.params.target_secs))
    }

    /// Ein frischer Block verrät, ob unsere Uhr zum Netz passt.
    fn compare_clocks(&mut self, time: u64) {
        self.ahead.push_back(ahead_of(time, now()));
        if self.ahead.len() > CLOCK_BLOCKS {
            self.ahead.pop_front();
        }
    }

    fn is_loading(&self) -> bool {
        !self.in_flight.is_empty() || self.peers.values().any(|p| !p.want.is_empty())
    }

    /// Laden wir von diesem Peer noch etwas nach, das über unsere Spitze hinausführt? Anderes zählt nicht: Einen Kopf noch
    /// einmal zu schicken oder den eines alten Nebenblocks kostet nichts, und wir verschwiegen dafür den neuesten Block.
    fn is_behind(&self, peer: &Peer) -> bool {
        let chain = &self.ledger.chain;
        peer.want.back().is_some_and(|id| !chain.has_body(id) && chain.work_of(id) > Some(chain.work()))
    }

    fn learn(&mut self, addr: SocketAddr) {
        // Im lokalen Testnetz laufen alle Nodes auf privaten Adressen.
        let allowed = is_public(addr.ip()) || self.config.params.name == "regtest";
        if !allowed || addr.port() == 0 || self.config.links.only_peers {
            return;
        }
        // Ist die Liste voll, weicht irgendeine. Sonst könnte jemand sie einmal mit
        // erfundenen Adressen füllen, und wir lernten nie wieder echte.
        if self.known.len() >= MAX_KNOWN_ADDRS
            && let Some(old) = self.known.iter().nth(self.next_peer as usize % MAX_KNOWN_ADDRS).copied()
        {
            self.known.remove(&old);
        }
        let group = network_group(addr.ip());
        let same = self.known.iter().filter(|a| network_group(a.ip()) == group).count();
        if same < MAX_KNOWN_PER_GROUP || !is_public(addr.ip()) {
            self.known.insert(addr);
        }
    }

    fn save_known(&mut self) {
        if self.config.links.only_peers {
            return;
        }
        let text: String = self.known.iter().map(|a| format!("{a}\n")).collect();
        if let Err(e) = std::fs::write(self.config.dir.join("peers.txt"), text) {
            self.warn(format!("Peer-Liste nicht gespeichert: {e}"));
        }
        let text: String = self.proven.iter().map(|a| format!("{a}\n")).collect();
        let _ = std::fs::write(self.config.dir.join("peers-proven.txt"), text);
    }

    fn tick(&mut self) {
        let slow: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, p)| !p.ready && p.since.elapsed() > HANDSHAKE_TIMEOUT)
            .map(|(id, _)| *id)
            .chain(self.in_flight.values().filter(|o| o.since.elapsed() > BLOCK_TIMEOUT).map(|o| o.owner))
            .collect();
        for id in slow {
            self.disconnect(id);
        }
        let room = self.config.max_peers.saturating_sub(self.regular());
        let stayed: Vec<_> =
            self.peers.iter().filter(|(_, p)| p.guest && p.since.elapsed() > GUEST_TIME).map(|(id, _)| *id).collect();
        for (i, id) in stayed.into_iter().enumerate() {
            match self.peers.get_mut(&id) {
                Some(peer) if i < room => peer.guest = false,
                _ => self.disconnect(id),
            }
        }
        self.dial_more();
        self.visit();
        self.deliver();
        // Selbst gewählte zuerst, die kann sich ein Angreifer nicht aussuchen.
        let mut waiting: Vec<_> =
            self.peers.iter().filter(|(_, p)| !p.want.is_empty()).map(|(id, p)| (p.dialed.is_none(), *id)).collect();
        waiting.sort_unstable();
        for (_, id) in waiting {
            self.request_blocks(id);
        }
        // Brach das Nachladen ab, meldet sonst niemand, wie weit wir kamen.
        if self.unsaid && !self.peers.values().any(|p| self.is_behind(p)) {
            self.tip_changed(None);
        }
        match self.ledger.settle() {
            Ok(true) => {
                self.log(format!("stärkere Kette übernommen, Höhe {}", self.ledger.chain.height()));
                self.tip_changed(None);
            }
            Ok(false) => {}
            Err(e) => self.fail(&e.to_string()),
        }
    }

    fn maintain(&mut self) {
        if self.config.prune
            && let Err(e) = self.ledger.chain.forget_signatures(KEEP_SIGNATURES)
        {
            self.warn(format!("Alte Signaturen nicht gelöscht: {e}"));
        }
        self.broadcast(&Message::Ping, None);
        self.banned.retain(|_, since| since.elapsed() < BAN_TIME);
        self.peers.values_mut().for_each(|p| p.score = p.score.saturating_sub(5));
        self.save_known();
        // Falls ein Peer eine Zahlung verpasst oder damals abgelehnt hat.
        let waiting = self.some_waiting();
        if !waiting.is_empty() {
            self.broadcast(&Message::TxIds(waiting), None);
        }
        if self.in_flight.is_empty() {
            // Fängt verpasste Ankündigungen auf, reihum bei allen.
            for id in self.peers.iter().filter(|(_, p)| p.ready).map(|(id, _)| *id).collect::<Vec<_>>() {
                self.locate(id, None);
            }
        }
        // Wer früh da war, erfährt nur so von denen, die später kamen.
        self.peers.values_mut().for_each(|p| p.weak = p.weak.saturating_sub(5));
        self.peers.values_mut().for_each(|p| p.taught = p.taught.saturating_sub(TAUGHT_AGAIN));
        self.hearsay = self.hearsay.saturating_sub(TAUGHT_AGAIN);
        let steady = |p: &Peer| p.ready && p.chosen() && p.dialed.as_ref().is_some_and(|t| !self.is_entry(t));
        if !self.config.links.only_peers && self.peers.values().filter(|p| steady(p)).count() < ENOUGH {
            self.broadcast(&Message::GetAddrs, None);
        }
        self.new_job();
    }

    // -- Protokoll -------------------------------------------------------

    fn message(&mut self, id: u64, message: Message) {
        // Nachzügler einer schon getrennten Verbindung.
        let Some(peer) = self.peers.get(&id) else { return };
        if !peer.ready {
            return match message {
                Message::Hello(hello) => self.hello(id, hello),
                _ => self.ban(id, "keine Begrüßung"),
            };
        }
        match message {
            Message::Hello(_) => self.ban(id, "doppelte Begrüßung"),
            Message::Ping => {}
            Message::GetAddrs => {
                // Jedem einen anderen Ausschnitt.
                let from = (id as usize * MAX_ADDRS) % self.known.len().max(1);
                let addrs = self.known.iter().cycle().skip(from).take(MAX_ADDRS.min(self.known.len())).copied().collect();
                self.send(id, &Message::Addrs(addrs));
            }
            Message::Addrs(addrs) => {
                let before = if peer.dialed.is_some() { (peer.taught, MAX_TAUGHT) } else { (self.hearsay, MAX_HEARSAY) };
                let (mut taught, most) = before;
                for addr in addrs {
                    if taught < most && !self.known.contains(&addr) {
                        self.learn(addr);
                        taught += usize::from(self.known.contains(&addr));
                    }
                }
                match self.peers.get_mut(&id) {
                    Some(peer) if peer.dialed.is_some() => peer.taught = taught,
                    _ => self.hearsay = taught,
                }
            }
            Message::Locate(locator) => {
                let headers = self.ledger.chain.headers_after(&locator, MAX_HEADERS);
                if !headers.is_empty() {
                    self.send(id, &Message::Headers(headers));
                }
            }
            Message::Headers(headers) => self.headers(id, headers),
            Message::GetBlocks(ids) => {
                for wanted in ids {
                    match self.ledger.chain.block(&wanted) {
                        Ok(Some(block)) => self.send(id, &Message::Block(Box::new(block))),
                        Ok(None) => {}
                        Err(e) => return self.fail(&e.to_string()),
                    }
                }
            }
            Message::Block(block) => {
                self.received += block.encode().len() as u64;
                self.block(id, *block);
            }
            Message::GetCompact(wanted) => match self.ledger.chain.block(&wanted) {
                Ok(Some(block)) => {
                    let message = match Compact::new(&block) {
                        Some(compact) => Message::Compact(Box::new(compact)),
                        None => Message::Block(Box::new(block)),
                    };
                    self.send(id, &message);
                }
                Ok(None) => {}
                Err(e) => self.fail(&e.to_string()),
            },
            Message::Compact(compact) => self.compact(id, *compact),
            Message::GetBlockTxs(wanted, positions) => match self.ledger.chain.block(&wanted) {
                Ok(Some(block)) => {
                    // Streng aufsteigend, sonst ließe sich eine Zahlung vielfach anfordern. Erst
                    // prüfen, dann kopieren: Ein Megabyte Anfrage ergäbe sonst viele Gigabyte.
                    let sound = positions.is_sorted_by(|a, b| a < b) && positions.last().is_none_or(|p| (*p as usize) < block.txs.len());
                    if !sound {
                        return self.ban(id, "unsinnige Anfrage");
                    }
                    let txs = positions.iter().map(|p| block.txs[*p as usize].clone()).collect();
                    self.send(id, &Message::BlockTxs(wanted, txs));
                }
                Ok(None) => {}
                Err(e) => self.fail(&e.to_string()),
            },
            Message::BlockTxs(block_id, txs) => self.block_txs(id, block_id, txs),
            Message::TxIds(ids) => {
                let new: Vec<_> = ids.into_iter().filter(|i| self.ledger.pool.offer(i).is_none()).collect();
                if !new.is_empty() {
                    self.send(id, &Message::GetTxs(new));
                }
            }
            Message::GetTxs(ids) => {
                // Begrenzt, damit eine kleine Anfrage nicht den Sendepuffer sprengt.
                let txs: Vec<_> = ids.iter().filter_map(|i| self.ledger.pool.offer(i)).take(32).cloned().collect();
                for tx in txs {
                    self.send(id, &Message::Tx(Box::new(tx)));
                }
            }
            Message::Tx(tx) => self.tx(id, *tx),
            Message::GetRange { from, count } => {
                let headers = self.ledger.chain.headers_from(from, MAX_HEADERS.min(count as usize));
                self.send(id, &Message::Headers(headers));
            }
            Message::GetLeaf { tip, index } if let Some((known, urgent)) = Version::asked(&tip, index) => {
                let peer = self.peers.get_mut(&id).expect("eben gelesen");
                if std::mem::replace(&mut peer.curious[usize::from(urgent)], true) {
                    return self.penalize(id, 20, "drängelt");
                }
                let answer = newer(self.news.newest(), known, urgent).cloned();
                self.send(id, &answer.map_or(Message::Leaf(None), |r| Message::Release(Box::new(r))));
            }
            Message::GetLeaf { tip, index } => {
                let proof = self.ledger.chain.prove_block(&tip, index);
                self.send(id, &Message::Leaf(proof.map(Box::new)));
            }
            Message::GetLeafAtWork { tip, work } => {
                let proof = self.ledger.chain.prove_block_at_work(&tip, work);
                self.send(id, &Message::Leaf(proof.map(Box::new)));
            }
            Message::GetCoins(addresses) => {
                if self.questions.iter().any(|(owner, _)| *owner == id) {
                    return self.penalize(id, 20, "drängelt");
                }
                self.questions.push_back((id, addresses));
            }
            Message::Release(release) => {
                if let Some(peer) = self.peers.get_mut(&id) {
                    peer.asked[usize::from(release.urgent)] = false;
                }
                if self.peers.get(&id).is_some_and(|p| !p.wrong) && self.hear(*release, Some(id)).is_err() {
                    // Kein Grund zum Trennen: Eine andere Version kann einen anderen Schlüssel haben.
                    self.peers.get_mut(&id).expect("eben gelesen").wrong = true;
                }
            }
            Message::Leaf(None) if self.answers(id) => {}
            Message::Leaf(_) | Message::Coins { .. } => self.penalize(id, 20, "ungefragte Antwort"),
        }
    }

    /// Warten wir noch auf eine Antwort, ob es eine neue Version gibt? Danach auf eine weniger. Sie kommen in der
    /// Reihenfolge der Fragen.
    fn answers(&mut self, id: u64) -> bool {
        let open = self.peers.get_mut(&id).and_then(|p| p.asked.iter_mut().find(|a| **a));
        open.map(|a| *a = false).is_some()
    }

    /// Ein Hinweis auf eine neue Version. Ist er echt und uns neu, reichen wir ihn weiter.
    fn hear(&mut self, release: Release, from: Option<u64>) -> Result<Version, String> {
        let (version, urgent) = (release.version, release.urgent);
        if self.news.learn(release.clone()).ok_or("Die Unterschrift stimmt nicht")? {
            if version > Version::own() {
                self.log(format!("Neue Version {version} auf marbles.nexus"));
            }
            let message = Message::Release(Box::new(release));
            let curious: Vec<_> = self.peers.iter().filter(|(i, p)| p.curious[usize::from(urgent)] && Some(**i) != from).map(|(i, _)| *i).collect();
            for id in curious {
                self.send(id, &message);
            }
        }
        Ok(version)
    }

    /// Beantwortet Fragen nach Guthaben gesammelt und mit Pausen, damit sie die Node nie
    /// lahmlegen.
    fn answer_questions(&mut self) {
        if self.questions.is_empty() || self.answered.elapsed() < self.answer_pause {
            return;
        }
        let start = Instant::now();
        let batch: Vec<_> = self.questions.drain(..self.questions.len().min(MAX_QUESTIONS)).collect();
        let (ids, questions): (Vec<_>, Vec<_>) = batch.into_iter().unzip();
        match self.ledger.chain.prove_coins(&questions) {
            Ok(answers) => {
                let tip = self.ledger.chain.tip();
                for (id, proofs) in ids.into_iter().zip(answers) {
                    self.send(id, &Message::Coins { tip, proofs });
                }
            }
            Err(e) => self.fail(&e.to_string()),
        }
        self.answer_pause = (start.elapsed() * ANSWER_PAUSE).clamp(TICK, MAX_PAUSE);
        self.answered = Instant::now();
    }

    fn hello(&mut self, id: u64, hello: Hello) {
        let dialed = self.peers[&id].dialed.clone();
        if let Some(own) = self.peers.get_mut(&id).and_then(|p| p.greeting.take()) {
            self.send(id, &Message::Hello(own));
            // Vielleicht ist er inzwischen weg.
            if !self.peers.contains_key(&id) {
                return;
            }
        }
        if self.nonces.contains(&hello.nonce) {
            self.own.extend(dialed);
            return self.disconnect(id);
        }
        if hello.protocol != PROTOCOL || Some(hello.genesis) != self.ledger.chain.id_at(0) {
            return self.disconnect(id);
        }
        let peer = self.peers.get_mut(&id).expect("eben gelesen");
        peer.ready = true;
        peer.complete_from = hello.complete_from;
        peer.height = hello.height;
        let (work, chain) = (self.ledger.chain.work(), &self.ledger.chain);
        let lead = VISIT_LEAD * u128::from(chain.next_difficulty(chain.tip()));
        peer.better = Some(hello.work).filter(|w| *w > work + lead);
        if let (None, Target::Ip(addr), 1..) = (peer.listen, &peer.addr, hello.port) {
            peer.listen = Some(SocketAddr::new(addr.ip(), hello.port));
        }
        let (name, listen, missed) = (name_in_log(id, &peer.addr, dialed.is_some()), peer.listen, peer.told);
        if let Some(dialed) = &dialed {
            self.retry.remove(dialed);
        }
        // Eine Einstiegs-Node soll nicht zur ständigen Gewohnheit werden.
        let entry = dialed.as_ref().is_some_and(|d| self.is_entry(d));
        if let Some(listen) = listen.filter(|_| !entry) {
            self.retry.remove(&Target::Ip(listen));
            self.learn(listen);
        }
        if let Some(Target::Ip(dialed)) = dialed.filter(|_| !entry) {
            self.proven.retain(|a| *a != dialed);
            self.proven.push(dialed);
            let surplus = self.proven.len().saturating_sub(MAX_PROVEN);
            self.proven.drain(..surplus);
        }
        self.log(format!("verbunden: {name} (Höhe {})", hello.height));
        if hello.work > self.ledger.chain.work() {
            self.locate(id, None);
        }
        // Blöcke während der Begrüßung hat ihm noch niemand gemeldet.
        let tip = self.ledger.chain.tip();
        if missed != tip {
            let header = self.ledger.chain.header(&tip).expect("Spitze ist bekannt").clone();
            self.send(id, &Message::Headers(vec![header]));
        }
        if !self.config.links.only_peers {
            self.send(id, &Message::GetAddrs);
        }
        if let Some(peer) = self.peers.get_mut(&id) {
            peer.asked = [true; 2];
            for urgent in [false, true] {
                self.send(id, &self.news.known(urgent).ask(urgent));
            }
        }
        let waiting = self.some_waiting();
        if !waiting.is_empty() {
            self.send(id, &Message::TxIds(waiting));
        }
    }

    /// Fragt nach den nächsten Block-Köpfen, wenn bekannt ab `from`.
    fn locate(&mut self, id: u64, from: Option<Hash>) {
        let locator = from.into_iter().chain(self.ledger.chain.locator()).collect();
        self.send(id, &Message::Locate(locator));
    }

    /// Zählt Köpfe, die zu keiner stärkeren Kette führen. Wer eine längere hat, darf sie
    /// ganz schicken, auch wenn sie erst mit dem letzten Kopf stärker wird.
    fn is_flooding(&mut self, id: u64, fresh: u64, last: &Hash) -> bool {
        let stronger = self.ledger.chain.work_of(last).is_some_and(|w| w > self.ledger.chain.work());
        let chain = &self.ledger.chain;
        // Behaupten kann er jede Höhe. Länger, als die Zeit seit dem Start hergibt, ist
        // aber keine Kette, dafür sorgt die Schwierigkeit.
        let planned = now().saturating_sub(chain.params.genesis_time) / chain.params.target_secs;
        let longest = planned.max(chain.height());
        let Some(peer) = self.peers.get_mut(&id) else { return false };
        peer.weak = if stronger { 0 } else { peer.weak + fresh };
        peer.weak > peer.height.min(longest) + WEAK_HEADERS
    }

    /// Erst die Köpfe prüfen, dann nur für lohnende Zweige die Inhalte laden.
    fn headers(&mut self, id: u64, headers: Vec<Header>) {
        let Some(last) = headers.last().map(Header::id) else { return };
        let full = headers.len() == MAX_HEADERS;
        let fresh = headers.iter().filter(|h| self.ledger.chain.header(&h.id()).is_none()).count() as u64;
        // Ein Zweig aus einer früheren Zeit braucht einen anderen RandomX-Schlüssel, und dessen
        // Aufbau kostet mehr als hundert Prüfungen, noch bevor sich erfundene Arbeit zeigt. Wer
        // zu uns kommt, bekommt dafür zusammen nur einen kleinen Teil der Zeit. Ehrliche fragen
        // wir ohnehin bald wieder, und selbst gewählte Peers lassen sich nicht beliebig oft ersetzen.
        let costly = self.peers.get(&id).is_some_and(|p| !p.chosen()) && self.ledger.chain.needs_other_seed(&headers);
        let start = Instant::now();
        if costly && start < self.seed_rest {
            return;
        }
        let result = self.ledger.chain.accept_headers(&headers, now());
        if costly {
            self.seed_rest = Instant::now() + start.elapsed() * PAUSE_FACTOR;
        }
        if self.is_flooding(id, fresh, &last) {
            return self.ban(id, "zu viele Köpfe schwacher Zweige");
        }
        match result {
            // Kommen Blöcke dicht hintereinander, fehlt öfter ein Vorgänger. Wer ihn dann liefert, ist ehrlich, und
            // Köpfe mit Arbeit kann niemand beliebig viele erfinden.
            Ok(()) if fresh > 0 => {
                self.peers.entry(id).and_modify(|p| p.score = p.score.saturating_sub(ORPHAN));
            }
            Ok(()) => {}
            Err(Error::Orphan) => {
                self.penalize(id, ORPHAN, "Köpfe ohne Vorgänger");
                return self.locate(id, None);
            }
            // Vielleicht geht nur eine der Uhren falsch, kein Grund zu sperren. Selbst gewählten
            // Peers glauben wir das für den Hinweis, andere könnten ihn erfinden.
            Err(Error::TooEarly) => {
                if let [head] = &headers[..] && self.peers.get(&id).is_some_and(|p| p.chosen()) {
                    self.compare_clocks(head.time);
                }
                return;
            }
            Err(Error::Duplicate | Error::Unknown | Error::Conflict | Error::Full | Error::Refused(_)) => return,
            Err(Error::Invalid(why)) => return self.ban(id, why),
            Err(Error::Internal(e)) => return self.fail(&e),
        }
        if full {
            self.locate(id, Some(last));
        }
        let Some(peer) = self.peers.get_mut(&id) else { return };
        // Schon Vorgemerktes nicht doppelt anhängen.
        let missing = self.ledger.chain.missing_bodies(last);
        let known = peer.want.back().and_then(|b| missing.iter().position(|m| m == b)).map_or(0, |i| i + 1);
        if known == 0 {
            peer.want.clear();
        }
        peer.want.extend(&missing[known..]);
        self.request_blocks(id);
    }

    fn request_blocks(&mut self, id: u64) {
        if self.in_flight.values().any(|o| o.owner == id) {
            return;
        }
        let Some(peer) = self.peers.get_mut(&id) else { return };
        let (mut batch, mut lacking) = (Vec::new(), false);
        while batch.len() < MAX_BLOCK_REQUEST {
            let Some(want) = peer.want.front().copied() else { break };
            if self.ledger.chain.header(&want).is_some_and(|h| h.height < peer.complete_from) {
                // Er hat die Signaturen gelöscht, dafür brauchen wir jemand anderen.
                peer.want.clear();
                lacking = true;
                break;
            }
            if !self.ledger.chain.has_body(&want) {
                // Kommt gerade von einem anderen Peer: warten, die Reihenfolge zählt. Aber
                // nicht ewig, sonst könnte jemand Blöcke einfach zurückhalten.
                if let Some(order) = self.in_flight.get(&want) {
                    if order.since.elapsed() < order.patience {
                        break;
                    }
                    self.replaced.insert((order.owner, want));
                    self.partial.remove(&want);
                }
                self.in_flight.insert(want, Order { owner: id, since: Instant::now(), patience: PATIENCE });
                batch.push(want);
            }
            peer.want.pop_front();
        }
        if lacking && self.peers.values().filter(|p| p.ready).all(|p| p.complete_from > 0) {
            self.warn(NO_ARCHIVE.into());
        }
        match batch[..] {
            [] => {}
            // Nächster Block nach unserer Spitze: Seine Zahlungen haben wir meist schon.
            [next] if self.ledger.chain.header(&next).is_some_and(|h| h.prev == self.ledger.chain.tip()) => {
                self.in_flight.entry(next).and_modify(|o| o.patience = PATIENCE_FOR_TIP);
                self.send(id, &Message::GetCompact(next));
            }
            _ => self.send(id, &Message::GetBlocks(batch)),
        }
    }

    fn is_ordered(&self, id: u64, block: &Hash) -> bool {
        self.in_flight.get(block).is_some_and(|o| o.owner == id)
    }

    /// Ein Block, den wir von diesem Peer nicht erwarten. War er nur zu langsam, ist das
    /// kein Vergehen.
    fn unexpected(&mut self, id: u64, block: Hash) {
        if !self.replaced.remove(&(id, block)) {
            self.penalize(id, 20, "ungefragter Block");
        }
    }

    /// Setzt einen Block aus bekannten Zahlungen zusammen und fragt nur nach dem Rest.
    fn compact(&mut self, id: u64, compact: Compact) {
        let block_id = compact.header.id();
        self.received += (Header::LEN + compact.coinbase.encode().len() + 32 * compact.txids.len()) as u64;
        if !self.is_ordered(id, &block_id) || self.partial.contains_key(&block_id) {
            return self.unexpected(id, block_id);
        }
        let known = compact.txids.iter().map(|t| self.ledger.pool.offer(t).cloned());
        let txs: Vec<_> = std::iter::once(Some(compact.coinbase)).chain(known).collect();
        let missing: Vec<_> = (0u32..).zip(&txs).filter(|(_, tx)| tx.is_none()).map(|(i, _)| i).collect();
        self.partial.insert(block_id, Partial { header: compact.header, txs });
        if missing.is_empty() {
            self.complete(id, block_id);
        } else {
            self.send(id, &Message::GetBlockTxs(block_id, missing));
        }
    }

    fn block_txs(&mut self, id: u64, block_id: Hash, txs: Vec<Transaction>) {
        self.received += txs.iter().map(|tx| tx.encode().len() as u64).sum::<u64>();
        let ours = self.is_ordered(id, &block_id);
        let Some(partial) = self.partial.get_mut(&block_id).filter(|_| ours) else {
            return self.unexpected(id, block_id);
        };
        let gaps: Vec<_> = partial.txs.iter_mut().filter(|tx| tx.is_none()).collect();
        if gaps.is_empty() || gaps.len() != txs.len() {
            return self.ban(id, "falsche Zahl an Zahlungen");
        }
        gaps.into_iter().zip(txs).for_each(|(gap, tx)| *gap = Some(tx));
        self.complete(id, block_id);
    }

    fn complete(&mut self, id: u64, block_id: Hash) {
        let Some(partial) = self.partial.remove(&block_id) else { return };
        let txs: Vec<_> = partial.txs.into_iter().flatten().collect();
        if Block::merkle_of(&txs) == partial.header.merkle {
            return self.block(id, Block { header: partial.header, txs });
        }
        // Eine Zahlung kann im Block anders unterschrieben sein als bei uns. Dann
        // hilft nur der ganze Block.
        self.send(id, &Message::GetBlocks(vec![block_id]));
    }

    fn block(&mut self, id: u64, block: Block) {
        let block_id = block.header.id();
        if !self.is_ordered(id, &block_id) {
            return self.unexpected(id, block_id);
        }
        // Beim Nachladen kommen viele auf einmal, und die sind alt.
        let single = self.in_flight.remove(&block_id).is_some_and(|o| o.patience == PATIENCE_FOR_TIP);
        match self.ledger.accept(block) {
            Ok(accepted) => {
                let busy = self.is_behind(&self.peers[&id]);
                if accepted == Accepted::Waiting && !busy {
                    self.log("ACHTUNG: stärkere Kette mit tiefer Umschreibung, Wartezeit läuft");
                }
                if accepted == Accepted::NewTip {
                    self.unsaid = true;
                    if self.trouble == NO_ARCHIVE {
                        self.trouble.clear();
                    }
                    let height = self.ledger.chain.height();
                    if !busy || height.is_multiple_of(100) {
                        self.log(format!("Höhe {height}: {block_id}"));
                    }
                    if !busy {
                        if single {
                            let time = self.ledger.chain.header(&block_id).map_or(0, |h| h.time);
                            self.compare_clocks(time);
                        }
                        self.ledger.chain.watch(now());
                        self.tip_changed(Some(id));
                    }
                }
            }
            Err(Error::Orphan) => {
                // Uns fehlen Blöcke davor. Wer damit nie aufhört, fliegt raus.
                self.penalize(id, 5, "Blöcke ohne Vorgänger");
                if let Some(peer) = self.peers.get_mut(&id) {
                    peer.want.clear();
                }
                return;
            }
            // Vielleicht geht nur eine der Uhren falsch, kein Grund zu sperren.
            Err(Error::Duplicate | Error::TooEarly | Error::Unknown | Error::Conflict | Error::Full | Error::Refused(_)) => {}
            Err(Error::Invalid(why)) => return self.ban(id, why),
            Err(Error::Internal(e)) => return self.fail(&e),
        }
        self.request_blocks(id);
    }

    fn tx(&mut self, id: u64, tx: Transaction) {
        match self.ledger.add_tx(tx) {
            Ok(txid) => self.tx_added(txid, Some(id)),
            Err(Error::Internal(e)) => self.fail(&e),
            // Falsche Unterschriften und Ähnliches gelten nirgends, das prüft jeder vor dem
            // Weiterreichen. Alles andere passiert auch ehrlichen Nodes: Bestraften wir es,
            // könnte ein Fremder sie mit eigenen Zahlungen gegeneinander aufbringen.
            Err(e @ Error::Invalid(_)) => self.penalize(id, 5, &e.to_string()),
            Err(_) => {}
        }
    }

    /// Wartende Zahlungen zum Ankündigen, jedes Mal andere, wenn nicht alle hineinpassen.
    fn some_waiting(&mut self) -> Vec<Hash> {
        let mut waiting = self.ledger.pool.ids();
        if waiting.len() > MAX_IDS {
            waiting.sort_unstable();
            self.told_until %= waiting.len();
            waiting.rotate_left(self.told_until);
            waiting.truncate(MAX_IDS);
            self.told_until += MAX_IDS;
        }
        waiting
    }

    fn tx_added(&mut self, txid: Hash, from: Option<u64>) {
        self.broadcast(&Message::TxIds(vec![txid]), from);
    }

    fn tip_changed(&mut self, from: Option<u64>) {
        self.unsaid = false;
        let tip = self.ledger.chain.header(&self.ledger.chain.tip()).expect("Spitze ist bekannt").clone();
        self.broadcast(&Message::Headers(vec![tip]), from);
        // Erst der Block, dann die Zahlungen, die er verdrängt hat.
        self.announce();
        self.new_job();
    }

    /// Gehen eigene Zahlungen verborgen hinaus? Mit `only_peers` bekommen sie nur die Nodes, die
    /// der Nutzer selbst genannt hat.
    fn is_covered(&self) -> bool {
        let links = &self.config.links;
        !links.only_peers && !links.entries.is_empty() && self.tor.as_ref().is_some_and(|t| t.hides())
    }

    /// Bringt eigene Zahlungen über Tor zu einer Einstiegs-Node, für jede Zahlung über einen
    /// neuen Weg. Von dort verteilen sie sich wie jede andere, auch zu uns zurück. Bis dahin
    /// erfährt kein Peer, dass wir sie kennen, und wer uns danach aushorcht, bekommt dieselbe
    /// Antwort wie bei jeder fremden. An gelernte Adressen geht sie nicht: Wer jeder Node eine
    /// eigene Adresse nennt, erkennte uns daran.
    fn deliver(&mut self) {
        let secret: HashSet<Hash> = self.ledger.pool.secret().map(|(id, _)| id).collect();
        self.errands.retain(|id, _| secret.contains(id));
        let Some(tor) = self.tor.as_ref().filter(|_| self.is_covered()) else { return };
        for (id, tx) in self.ledger.pool.secret() {
            let now = Instant::now();
            let errand = self.errands.entry(id).or_insert(Errand { since: now, next: now, tries: 0, busy: false, delivered: false });
            if errand.busy || errand.next > now {
                continue;
            }
            let links = Links { cover: Some(tor.cover()), entries: self.config.links.entries.clone(), ..Links::default() };
            // Startet Tor, falls es noch niemand brauchte.
            let targets = links.usable_entries();
            let Some(target) = targets.get(errand.tries as usize % targets.len().max(1)).cloned() else { continue };
            (errand.busy, errand.tries) = (true, errand.tries + 1);
            let (events, params, tx) = (self.events.clone(), self.config.params.clone(), tx.clone());
            std::thread::spawn(move || {
                let taken = crate::light::hand_over(target, &links, &params, &tx);
                let _ = events.send(Event::Delivered(id, taken));
            });
        }
    }

    fn announce(&mut self) {
        if !self.is_covered() {
            self.ledger.returned.extend(self.ledger.pool.show_all(&self.ledger.chain));
        }
        for ids in std::mem::take(&mut self.ledger.returned).chunks(MAX_IDS) {
            self.broadcast(&Message::TxIds(ids.to_vec()), None);
        }
    }

    // -- Mining und Steuerung --------------------------------------------

    /// Fehlt noch etwas, oder zeigt man uns eine billige Fälschung?
    fn is_too_short(&self) -> bool {
        self.ledger.chain.work() < self.config.params.min_work
    }

    fn new_job(&mut self) {
        if self.config.mine.is_none() {
            return;
        }
        // Erst Anschluss finden und abgleichen: Was wir vorher minen, ist fast immer umsonst.
        // Nur kurz nach dem Start, sonst könnte uns jemand mit falschen Versprechen aufhalten.
        let begun = self.started.elapsed();
        let alone = begun < ALONE && !self.peers.values().any(|p| p.ready);
        let too_soon = !self.config.params.fixed_difficulty && begun < SETTLING_IN && (alone || self.is_loading());
        if too_soon || self.is_too_short() {
            *self.work.job.lock().expect("Miner-Lock") = None;
            self.work.number.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match self.ledger.wallet() {
            Ok(wallet) => {
                let (seed, block) = self.ledger.template(wallet.address);
                let mut job = self.work.job.lock().expect("Miner-Lock");
                let number = self.work.number.fetch_add(1, Ordering::Relaxed) + 1;
                *job = Some((number, seed, block));
                self.work.changed.notify_all();
            }
            Err(e) => self.warn(format!("Mining pausiert: {e}")),
        }
    }

    fn control(&mut self, line: &str) -> Result<String, String> {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["status"] => {
                let ready = self.peers.values().filter(|p| p.ready).count();
                let hint = match () {
                    () if self.is_too_short() => format!("\n\nACHTUNG: {TOO_SHORT}."),
                    () if self.looks_cut_off() => format!("\n\nACHTUNG: {CUT_OFF}."),
                    () => String::new(),
                };
                let update = self.news.hint().map(|h| format!("\n\n{}\nEinsetzen mit: marbles update", h.text)).unwrap_or_default();
                Ok(format!("{}\nPeers:          {ready}\nBlockdaten:     {} Bytes empfangen{hint}{update}", self.ledger.status(), self.received))
            }
            ["view"] => {
                let view = self.ledger.command(&["view"]).expect("bekannter Befehl")?;
                let ready = self.peers.values().filter(|p| p.ready).count();
                let threads = self.config.mine.map_or(0, |(_, threads)| threads);
                let rate = self.work.rate.load(Ordering::Relaxed);
                let clock = clock_trouble(&self.ahead).filter(|_| !self.ledger.chain.params.fixed_difficulty);
                let trouble = match clock {
                    // Geht die Uhr falsch, kommt der Rest vielleicht nur davon.
                    Some(clock) => clock,
                    None if self.is_too_short() => TOO_SHORT,
                    None if self.trouble.is_empty() && self.looks_cut_off() => CUT_OFF,
                    None => &self.trouble,
                };
                let hint = if trouble.is_empty() { String::new() } else { format!("\n{}", crate::words::Hint::trouble(trouble).line()) };
                // Dringendes steht ganz oben.
                let update = |urgent| self.news.hint().filter(|h| (h.level == Level::Bad) == urgent).map(|h| format!("\n{}", h.line())).unwrap_or_default();
                let (urgent, update) = (update(true), update(false));
                // Ohne Netz liegt es nicht an Tor.
                let late = |e: &Errand| !e.delivered && e.since.elapsed() > LATE;
                let tor = self.tor.as_ref().map(|t| t.view(self.errands.values().any(late))).unwrap_or_default();
                let tor = if ready == 0 { tor.lines().take(2).collect::<Vec<_>>().join("\n") } else { tor };
                Ok(format!("{view}\npeers {ready}\nmining {threads} {rate}{urgent}{hint}{tor}{update}"))
            }
            // Im lokalen Testnetz fände der Miner tausende Blöcke pro Sekunde.
            ["mine", mode @ ("fast" | "light"), threads] if !self.config.params.fixed_difficulty => {
                let threads: usize = threads.parse().ok().filter(|n| *n <= 1024).ok_or("ungültige Anzahl")?;
                self.ledger.wallet()?;
                let mode = if mode == "fast" { Mode::Fast } else { Mode::Light };
                if threads > 0 && self.config.mine.is_some_and(|(now, _)| now == mode) {
                    // Nur die Leistung ändern: Der gefüllte Speicher bleibt.
                    self.config.mine = Some((mode, threads));
                    self.work.threads.store(threads, Ordering::Relaxed);
                    self.new_job();
                    return Ok(String::new());
                }
                self.stop_miner();
                self.config.mine = (threads > 0).then_some((mode, threads));
                self.start_miner();
                Ok(String::new())
            }
            ["peers"] => {
                let mut lines: Vec<_> = self
                    .peers
                    .values()
                    .filter(|p| p.ready)
                    .map(|p| format!("{} {}", p.addr, if p.dialed.is_some() { "ausgehend" } else { "eingehend" }))
                    .collect();
                lines.sort();
                Ok(lines.join("\n"))
            }
            // Wer eine neue Version herausgibt, sagt es irgendeiner Node, siehe `examples/release.rs`.
            ["release", code] => {
                let release = Release::from_code(code).ok_or("Meldung nicht lesbar")?;
                let urgent = release.urgent;
                let version = self.hear(release, None)?.max(self.news.known(urgent));
                Ok(if urgent { format!("Dringend für alle unter Version {version}") } else { format!("Neueste bekannte Version: {version}") })
            }
            // Nur im lokalen Testnetz, dort ist jeder Nonce gültig.
            ["generate", count] if self.config.params.fixed_difficulty => {
                let to = self.ledger.wallet()?.address;
                for _ in 0..count.parse::<u32>().map_err(|e| e.to_string())? {
                    let (_, block) = self.ledger.template(to);
                    self.ledger.accept(block).map_err(|e| e.to_string())?;
                }
                self.tip_changed(None);
                Ok(format!("Höhe {}", self.ledger.chain.height()))
            }
            ["stop"] => {
                self.end = Some(Ok(()));
                Ok(control::STOPPED.into())
            }
            // Ohne eigenes Tor gibt es nichts zu verbergen, was nicht schon so gewollt ist.
            ["tor"] if self.tor.is_none() => Ok(Way::Direct.to_string()),
            ref words if let Some(reply) = self.tor.as_ref().and_then(|t| t.command(words)) => {
                self.announce();
                reply
            }
            ref words => {
                self.ledger.covered = self.is_covered();
                let reply = self.ledger.command(words).unwrap_or(Err("unbekannter Befehl, oder er geht nicht bei laufender Node".into()));
                self.announce();
                reply
            }
        }
    }
}

fn is_slow(since: u64, now: u64, target_secs: u64) -> bool {
    now.saturating_sub(since) > SLOW_BLOCKS * target_secs * SLOW_FACTOR
}

/// Wer von sich aus zu uns kommt, steht nur mit einer Nummer im Protokoll. Seine
/// Internetadresse geht dort niemanden etwas an. `peers` zeigt sie, solange er verbunden ist.
fn name_in_log(id: u64, addr: &Target, dialed: bool) -> String {
    match addr {
        Target::Ip(_) if !dialed => format!("#{id}"),
        _ => addr.to_string(),
    }
}

/// Wen wir als einen einzelnen Teilnehmer zählen und sperren.
fn who(target: &Target) -> Target {
    match target {
        Target::Ip(addr) => Target::Ip(SocketAddr::new(host(addr.ip()), 0)),
        name => name.clone(),
    }
}

/// Alle Plätze sind belegt: Wer muss für jemanden aus `newcomer` gehen? Der Jüngste aus
/// dem Netzbereich mit den meisten Verbindungen, damit niemand alle Plätze besetzen kann.
fn crowded_out(inbound: &[(u64, Vec<u8>)], newcomer: &[u8]) -> Option<u64> {
    let mut sizes: HashMap<&[u8], usize> = HashMap::new();
    inbound.iter().for_each(|(_, g)| *sizes.entry(g).or_default() += 1);
    let size = |group: &[u8]| sizes.get(group).copied().unwrap_or(0);
    let (id, group) = inbound.iter().max_by_key(|(id, group)| (size(group), *id))?;
    (size(group) > size(newcomer) + 1).then_some(*id)
}

fn mine_loop(
    mut miner: Miner,
    work: &Work,
    stopping: &AtomicBool,
    events: &SyncSender<Event>,
    verbose: bool,
) -> Result<(), String> {
    let mut done = 0;
    let mut report = Instant::now();
    loop {
        let (number, seed, mut block) = {
            let mut job = work.job.lock().expect("Miner-Lock");
            loop {
                if stopping.load(Ordering::Relaxed) {
                    return Ok(());
                }
                match &*job {
                    Some(j) if j.0 > done => break j.clone(),
                    _ => {
                        let wait = Duration::from_millis(500);
                        job = work.changed.wait_timeout(job, wait).expect("Miner-Lock").0;
                    }
                }
            }
        };
        let stale = || work.number.load(Ordering::Relaxed) != number;
        miner.threads = work.threads.load(Ordering::Relaxed).max(1);
        let found = miner.search(seed, &block.header, Duration::from_secs(10), &stale)?;
        // Sehr kurze Suchen messen vor allem den Start der Threads.
        if found.elapsed > Duration::from_secs(1) && !stopping.load(Ordering::Relaxed) {
            work.rate.store((found.hashes as f64 / found.elapsed.as_secs_f64()) as u64, Ordering::Relaxed);
        }
        if verbose && report.elapsed() > Duration::from_secs(60) {
            report = Instant::now();
            let rate = found.hashes as f64 / found.elapsed.as_secs_f64();
            println!("{}", say(&format!("Miner: {rate:.0} H/s, Schwierigkeit {}", block.header.difficulty)));
        }
        if let Some(nonce) = found.nonce {
            block.header.nonce = nonce;
            done = number;
            if events.send(Event::Mined(Box::new(block))).is_err() {
                return Ok(());
            }
        }
    }
}

/// Steuerung durch die Kommandozeile und weitere Fenster. Nur wer den Datenordner lesen
/// darf, kommt daran, im Netzwerk ist sie nicht erreichbar.
///
/// Linux und macOS nehmen einen Unix-Socket im Datenordner, Windows eine Verbindung
/// innerhalb des Rechners, siehe `local`.
pub mod control {
    #[cfg(windows)]
    use super::local as transport;
    use super::{Event, ask};
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::path::Path;
    use std::sync::mpsc::SyncSender;
    use std::time::Duration;
    #[cfg(unix)]
    use unix as transport;

    #[cfg(unix)]
    mod unix {
        use std::io;
        use std::os::unix::fs::PermissionsExt;
        pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};
        use std::path::Path;

        pub const FILE: &str = "node.sock";
        /// Hier entscheiden die Rechte der Datei.
        pub type Secret = ();

        pub fn listen(path: &Path) -> io::Result<(Listener, Secret)> {
            let listener = Listener::bind(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            Ok((listener, ()))
        }
        pub fn welcome(_: &mut Stream, (): &Secret) -> io::Result<()> {
            Ok(())
        }
        pub fn connect(path: &Path) -> io::Result<Stream> {
            Stream::connect(path)
        }
    }

    const PATIENCE: Option<Duration> = Some(Duration::from_secs(5));
    pub(super) const STOPPED: &str = "Node wird beendet";

    pub(super) fn serve(dir: &Path, events: SyncSender<Event>) -> io::Result<()> {
        // Wir halten die Sperre des Datenordners, eine alte Datei ist verwaist.
        clean_up(dir)?;
        let (listener, secret) = transport::listen(&dir.join(transport::FILE))?;
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = answer(stream, &secret, &events);
            }
        });
        Ok(())
    }

    pub(super) fn clean_up(dir: &Path) -> io::Result<()> {
        match crate::contacts::patiently(|| std::fs::remove_file(dir.join(transport::FILE))) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn answer(mut stream: transport::Stream, secret: &transport::Secret, events: &SyncSender<Event>) -> io::Result<()> {
        stream.set_read_timeout(PATIENCE)?;
        stream.set_write_timeout(PATIENCE)?;
        transport::welcome(&mut stream, secret)?;
        let mut line = String::new();
        BufReader::new(stream.try_clone()?.take(1 << 24)).read_line(&mut line)?;
        let (mark, text) = match ask(events, line.trim()) {
            Ok(text) => ('+', text),
            Err(text) => ('-', text),
        };
        write!(stream, "{mark}{text}")
    }

    /// Schickt einen Befehl an die laufende Node. `None`, wenn keine läuft.
    pub fn send(dir: &Path, line: &str) -> Option<Result<String, String>> {
        let mut stream = transport::connect(&dir.join(transport::FILE)).ok()?;
        let mut reply = String::new();
        let result = writeln!(stream, "{line}").and_then(|()| stream.read_to_string(&mut reply));
        Some(match (result, reply.split_at_checked(1)) {
            (Err(e), _) => Err(e.to_string()),
            (_, Some(("+", text))) => Ok(text.into()),
            (_, Some((_, text))) => Err(text.into()),
            // Beim Anhalten ist die Node manchmal schneller weg als ihre Antwort.
            (_, None) if line == "stop" => Ok(STOPPED.into()),
            (_, None) => Err("Node hat nicht geantwortet".into()),
        })
    }
}

/// Verbindung innerhalb des Rechners für Windows. Dort könnte sich jedes Programm melden,
/// deshalb weisen sich beide Seiten aus: Sie zeigen, dass sie das Geheimnis aus dem
/// Datenordner kennen, ohne es zu verschicken. Erst danach fließt ein Befehl. So bekommt
/// auch niemand ein Passwort, der nach einem Absturz den alten Anschluss besetzt.
#[cfg(any(windows, test))]
mod local {
    use sha2::{Digest, Sha256};
    use std::io::{self, Read, Write};
    use std::net::Ipv4Addr;
    pub use std::net::{TcpListener as Listener, TcpStream as Stream};
    use std::path::Path;
    use std::time::Duration;

    #[cfg(windows)]
    pub const FILE: &str = "node.port";
    pub type Secret = [u8; 32];

    fn random() -> io::Result<Secret> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(bytes)
    }

    /// `side` trennt die Antworten: Keine Seite kann die der anderen zurückspielen.
    fn proof(side: &[u8], secret: &Secret, ours: &Secret, theirs: &Secret) -> Secret {
        let mut hash = Sha256::new();
        for part in [b"marbles-control-v1/", side, secret, ours, theirs] {
            hash.update(part);
        }
        hash.finalize().into()
    }

    fn receive(stream: &mut Stream) -> io::Result<Secret> {
        let mut bytes = [0; 32];
        stream.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// Vergleicht ohne Abkürzung, die Dauer verrät also nichts.
    fn check(stream: &mut Stream, expected: Secret) -> io::Result<()> {
        let got = receive(stream)?;
        let wrong = got.iter().zip(expected).fold(0, |all, (a, b)| all | (a ^ b));
        if wrong == 0 { Ok(()) } else { Err(io::ErrorKind::PermissionDenied.into()) }
    }

    pub fn listen(path: &Path) -> io::Result<(Listener, Secret)> {
        let listener = Listener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let secret = random()?;
        let text = format!("{} {}", listener.local_addr()?.port(), hex::encode(secret));
        crate::contacts::patiently(|| std::fs::write(path, &text))?;
        Ok((listener, secret))
    }

    /// Die Node: Sie weist sich zuerst aus.
    pub fn welcome(stream: &mut Stream, secret: &Secret) -> io::Result<()> {
        let theirs = receive(stream)?;
        let ours = random()?;
        stream.write_all(&[ours, proof(b"node", secret, &ours, &theirs)].concat())?;
        check(stream, proof(b"user", secret, &theirs, &ours))
    }

    pub fn connect(path: &Path) -> io::Result<Stream> {
        let text = std::fs::read_to_string(path)?;
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let (port, secret) = text.split_once(' ').ok_or_else(invalid)?;
        let secret: Secret = hex::decode(secret).ok().and_then(|b| b.try_into().ok()).ok_or_else(invalid)?;
        let address = (Ipv4Addr::LOCALHOST, port.parse().map_err(|_| invalid())?);
        let mut stream = Stream::connect_timeout(&address.into(), Duration::from_secs(2))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let ours = random()?;
        stream.write_all(&ours)?;
        let theirs = receive(&mut stream)?;
        check(&mut stream, proof(b"node", &secret, &theirs, &ours))?;
        stream.write_all(&proof(b"user", &secret, &ours, &theirs))?;
        // Ab hier darf die Antwort dauern, etwa beim Entsperren der Wallet.
        stream.set_read_timeout(None)?;
        Ok(stream)
    }
}

/// Die Zeit kann erfunden sein, auch weit jenseits von allem, was sich als Datum schreiben lässt.
fn ahead_of(time: u64, now: u64) -> i64 {
    let signed = |t| i64::try_from(t).unwrap_or(i64::MAX);
    signed(time).saturating_sub(signed(now))
}

/// Zählt der mittlere der letzten Blöcke: Ein einzelner Miner mit falscher Uhr genügt nicht.
fn clock_trouble(ahead: &VecDeque<i64>) -> Option<&'static str> {
    let mut sorted: Vec<_> = ahead.iter().copied().collect();
    sorted.sort_unstable();
    match sorted.get(CLOCK_BLOCKS / 2).filter(|_| sorted.len() == CLOCK_BLOCKS)? {
        n if *n >= CLOCK_OFF => Some(CLOCK_SLOW),
        n if *n <= -CLOCK_OFF => Some(CLOCK_FAST),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visitors_stay_nameless_in_the_log() {
        let [v4, v6, name] = ["8.8.8.8", "2606:4700::1", "seed.example.org"].map(|a| Target::parse(a, 17555).unwrap());
        assert_eq!([&v4, &v6].map(|a| name_in_log(7, a, false)), ["#7", "#7"]);
        assert_eq!(name_in_log(7, &v4, true), "8.8.8.8:17555");
        assert_eq!(name_in_log(7, &name, true), "seed.example.org:17555");
    }

    #[test]
    fn one_wrong_clock_elsewhere_does_not_blame_ours() {
        let hint = |list: &[i64]| clock_trouble(&list.iter().copied().collect());
        assert_eq!(hint(&[-20, -35, -5, -60, 0]), None);
        assert_eq!(hint(&[-20, 900, 900, -60, 0]), None);
        assert_eq!(hint(&[200, 400, 200, 190]), None, "zu wenige");
        assert_eq!(hint(&[200, 400, 200, 190, -9]), Some(CLOCK_SLOW));
        assert_eq!(hint(&[-150, -170, -20, -140, -190]), Some(CLOCK_FAST));
    }

    #[test]
    fn invented_times_do_not_stop_the_clock_check() {
        assert_eq!([ahead_of(5, 7), ahead_of(7, 5), ahead_of(0, 0)], [-2, 2, 0]);
        for time in [i64::MAX as u64, 1 << 63, (1 << 63) + 1, u64::MAX] {
            assert!(ahead_of(time, 1_800_000_000) > 1 << 62);
        }
    }

    #[test]
    fn home_nodes_never_tell_strangers_where_they_are() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let at = |s: &str| Some(SocketAddr::new(ip(s), 17555));
        let mut strangers = ["8.8.8.8", "2606:4700::1", "::ffff:8.8.8.8"].map(|p| Target::Ip(at(p).unwrap())).to_vec();
        strangers.push(Target::parse("seed.example.org", 1).unwrap());
        let home = ["192.168.1.6", "10.1.2.3", "127.0.0.1", "fd00::1", "::ffff:192.168.1.6"].map(|p| Target::Ip(at(p).unwrap()));
        for listen in ["192.168.1.20", "10.0.0.5", "::", "0.0.0.0", "fd00::2", "::ffff:192.168.1.20"] {
            assert!(strangers.iter().all(|p| port_for(at(listen), false, p) == 0), "{listen}");
            assert!(home.iter().all(|p| port_for(at(listen), false, p) == 17555), "{listen}");
            assert!(strangers.iter().all(|p| port_for(at(listen), true, p) == 17555), "{listen}");
        }
        assert_eq!(port_for(at("9.9.9.9"), false, &strangers[0]), 17555);
        assert_eq!(port_for(None, true, &strangers[0]), 0);
    }

    #[test]
    fn slow_blocks_are_noticed_but_bad_luck_is_not() {
        let hour = 3600;
        assert!(!is_slow(0, hour, 60), "20 Blöcke in einer Stunde");
        assert!(is_slow(0, hour + 1, 60));
        assert!(!is_slow(hour, 0, 60), "Uhr geht nach");
    }

    #[test]
    fn nobody_can_occupy_all_places() {
        let group = |n: u8| vec![n, n];
        let mut inbound: Vec<_> = (0..56).map(|id| (id, group(1))).collect();
        inbound.extend([(56, group(2)), (57, group(3))]);
        assert_eq!(crowded_out(&inbound, &group(4)), Some(55), "der Jüngste aus dem größten Bereich");
        assert_eq!(crowded_out(&inbound, &group(1)), None, "aus demselben Bereich kommt keiner mehr hinein");
        let fair: Vec<_> = (0..56).map(|id| (id, group(id as u8))).collect();
        assert_eq!(crowded_out(&fair, &group(99)), None, "sind alle verschieden, bleibt jeder");
        assert_eq!(crowded_out(&[], &group(1)), None);
    }

    /// Nach einem harten Ende liegt die Datei noch da, und beim nächsten Start liest sie gerade ein Virenscanner. Die Node lief
    /// dann, war aber nicht zu erreichen, und die App zeigte kein Guthaben.
    #[cfg(windows)]
    #[test]
    fn a_reader_does_not_make_the_node_deaf() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("marbles-deaf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(local::FILE);
        // Andere dürfen mitlesen, aber weder schreiben noch löschen.
        let hold = || std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        let let_go_later = |file| std::thread::spawn(move || (std::thread::sleep(Duration::from_millis(300)), drop(file)));

        std::fs::write(&path, "1 alt").unwrap();
        let file = hold();
        assert_eq!(std::fs::remove_file(&path).unwrap_err().raw_os_error(), Some(32), "die Datei ist wirklich gesperrt");
        let free = let_go_later(file);
        control::clean_up(&dir).unwrap();
        assert!(!path.exists());
        free.join().unwrap();

        std::fs::write(&path, "1 alt").unwrap();
        let file = hold();
        assert_eq!(std::fs::write(&path, "x").unwrap_err().raw_os_error(), Some(32));
        let free = let_go_later(file);
        let (listener, secret) = local::listen(&path).unwrap();
        free.join().unwrap();
        let node = std::thread::spawn(move || local::welcome(&mut listener.accept().unwrap().0, &secret).is_ok());
        assert!(local::connect(&path).is_ok() && node.join().unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_control_needs_the_secret_on_both_sides() {
        use std::io::{Read, Write};
        let path = std::env::temp_dir().join(format!("marbles-local-{}", std::process::id()));
        let (listener, secret) = local::listen(&path).unwrap();
        let serve = |secret: [u8; 32]| {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let mut stream = listener.accept().unwrap().0;
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                local::welcome(&mut stream, &secret).map(|()| {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    byte[0]
                })
            })
        };
        let node = serve(secret);
        local::connect(&path).unwrap().write_all(b"x").unwrap();
        assert_eq!(node.join().unwrap().unwrap(), b'x');

        // Jemand hat den alten Anschluss besetzt: Er erfährt nichts.
        let thief = serve([7; 32]);
        assert!(local::connect(&path).is_err());
        assert!(thief.join().unwrap().is_err());

        // Jemand ohne Zugang zum Datenordner meldet sich bei der Node.
        let node = serve(secret);
        let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        stream.write_all(&[1; 64]).unwrap();
        assert!(node.join().unwrap().is_err());

        // Die Antwort der Node zurückzuspielen, hilft auch nicht.
        let node = serve(secret);
        let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        stream.write_all(&[1; 32]).unwrap();
        let mut answer = [0; 64];
        stream.read_exact(&mut answer).unwrap();
        stream.write_all(&answer[32..]).unwrap();
        assert!(node.join().unwrap().is_err());

        std::fs::remove_file(&path).unwrap();
        assert!(local::connect(&path).is_err(), "ohne Datei läuft keine Node");
    }
}
