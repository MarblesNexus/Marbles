//! Sofort bezahlen von Ende zu Ende: zwei Nodes, zwei Wallets, echte Verbindungen und
//! Dateien, mit Abstürzen und einem Betrugsversuch.

use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit};
use marbles::channel::Guard;
use marbles::codec::Reader;
use marbles::crypto::tagged_hash;
use marbles::dial::Links;
use marbles::light::Light;
use marbles::instant::{Desk, Service, Setup, Wallets, run};
use marbles::node::{Config, Handle, control, spawn};
use marbles::params::Params;
use marbles::pow::TestPow;
use marbles::types::{OutPoint, Transaction};
use marbles::wallet::WalletFile;
use std::collections::{BTreeSet, HashMap};
use std::net::{SocketAddr, TcpListener};
use redb::{ReadableDatabase, ReadableTable};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const PASSWORD: &str = "nur zum Testen";
const PATIENCE: Duration = Duration::from_secs(30);
const RECORDS: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("records");

/// Unterhalb der Nummern, die das System für ausgehende Verbindungen vergibt. Sonst ist sie weg, bis der Teilnehmer sie
/// braucht, denn hier laufen viele Tests zugleich.
fn free_port() -> SocketAddr {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let port = 12_000 + (std::process::id() * 101 + NEXT.fetch_add(1, Ordering::Relaxed)) % 20_000;
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port as u16)) {
            return listener.local_addr().unwrap();
        }
    }
}

/// Ordner, Node und Adresse eines Teilnehmers.
struct Home {
    dir: PathBuf,
    node: Option<Handle>,
    /// Ein Handy hat keine eigene Node.
    light: Option<Arc<Mutex<Light>>>,
    listen: SocketAddr,
    /// Volle Blöcke: welche Fassungen einer Zahlung es schon gab, je erstem Guthaben.
    full: Option<Arc<Mutex<Versions>>>,
    /// Ein Guthaben, das die Blockchain gerade nicht kennt.
    gap: Option<Arc<Mutex<Gap>>>,
}

/// Verschwindet, sobald eine Zahlung es ausgeben will, und zwar eines, das kein Auftrag festhält.
#[derive(Default)]
struct Gap {
    coin: Option<String>,
    /// Die Zahlung, die es brauchte.
    tx: String,
}

impl Gap {
    fn point(at: &OutPoint) -> String {
        hex::encode(at.txid.0) + &hex::encode(at.index.to_le_bytes())
    }

    fn blocks(&mut self, dir: &Path, raw: &str) -> bool {
        let tx = Transaction::read(&mut Reader::new(&hex::decode(raw).unwrap())).unwrap();
        if self.coin.is_none() {
            let held = std::fs::read_to_string(dir.join("instant/pledged")).unwrap_or_default();
            let free = |at: &String| !held.contains(at.as_str());
            (self.coin, self.tx) = (tx.inputs.iter().map(Self::point).find(free), raw.into());
        }
        tx.inputs.iter().map(Self::point).any(|at| Some(at) == self.coin)
    }
}

type Versions = HashMap<OutPoint, BTreeSet<u64>>;

/// Die erste Fassung zahlt für volle Blöcke zu wenig, jede spätere genug.
const ENOUGH: usize = 2;

impl Home {
    fn new(name: &str, peers: &[SocketAddr]) -> Self {
        Self::from_words(name, &WalletFile::new_words().unwrap(), peers)
    }

    fn from_words(name: &str, words: &str, peers: &[SocketAddr]) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-instant-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        WalletFile::restore(&dir.join("wallet.txt"), words, PASSWORD).unwrap();
        let node = spawn(Config {
            params: Params::regtest(),
            dir: dir.clone(),
            listen: Some("127.0.0.1:0".parse().unwrap()),
            onion: None,
            links: Links::to(peers),
            max_peers: 64,
            public: false,
            mine: None,
            prune: false,
            tor: None, make_pow: || Box::new(TestPow),
            verbose: std::env::var_os("MARBLES_LAUT").is_some(),
        })
        .unwrap();
        Home { dir, node: Some(node), light: None, listen: free_port(), full: None, gap: None }
    }

    fn phone(name: &str, peers: &[SocketAddr]) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-instant-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        WalletFile::create(&dir.join("wallet.txt"), PASSWORD).unwrap();
        let config = marbles::light::Config { params: Params::regtest(), dir: dir.clone(), links: Links::to(peers), tor: None, make_pow: || Box::new(TestPow) };
        let light = Light::open(config).unwrap();
        Home { dir, node: None, light: Some(Arc::new(Mutex::new(light))), listen: free_port(), full: None, gap: None }
    }

    /// Der Weg zur Node, wie ihn die Apps einrichten.
    fn way(&self) -> impl Fn(&str) -> Result<String, String> + Send + use<> {
        let (dir, light, full, gap) = (self.dir.clone(), self.light.clone(), self.full.clone(), self.gap.clone());
        move |line: &str| match &light {
            _ if let Some(gap) = &gap => {
                let mut gap = gap.lock().unwrap();
                if line.strip_prefix("submit ").or(line.strip_prefix("insist ")).is_some_and(|raw| gap.blocks(&dir, raw)) {
                    return Err("unbekanntes Guthaben".into());
                }
                let is_there = |l: &&str| gap.coin.as_ref().is_none_or(|coin| !l.starts_with(coin.as_str()));
                let text = control::send(&dir, line).unwrap_or(Err("Node fehlt".into()))?;
                Ok(text.lines().filter(is_there).collect::<Vec<_>>().join("\n"))
            }
            _ if let (Some(full), Some(raw)) = (&full, line.strip_prefix("submit ").or(line.strip_prefix("insist "))) => {
                let tx = Transaction::read(&mut Reader::new(&hex::decode(raw).unwrap())).unwrap();
                let mut full = full.lock().unwrap();
                let seen = full.entry(tx.inputs[0]).or_default();
                // Eigenes Geld ändert die Summe, also zählt jede Fassung nur einmal.
                seen.insert(tx.outputs.iter().map(|o| o.amount).sum());
                if seen.len() < ENOUGH { Ok("wartet".into()) } else { control::send(&dir, line).unwrap() }
            }
            Some(light) => light.lock().unwrap().command(&line.split(' ').collect::<Vec<_>>()).unwrap(),
            None => control::send(&dir, line).unwrap_or(Err("Node fehlt".into())),
        }
    }

    fn addr(&self) -> SocketAddr {
        self.node.as_ref().unwrap().listen.unwrap()
    }

    fn ask(&self, line: &str) -> String {
        if self.light.is_some() {
            self.way()("listen").unwrap();
        }
        self.way()(line).unwrap()
    }

    fn height(&self) -> u64 {
        self.ask("view").split(' ').nth(1).unwrap().parse().unwrap()
    }

    /// Verfügbares Guthaben in kleinsten Einheiten.
    fn has(&self) -> u64 {
        let view = self.ask("view");
        view.lines().find_map(|l| l.strip_prefix("balance ")).unwrap().split(' ').next().unwrap().parse().unwrap()
    }

    /// Hier liegen alle Kanäle.
    fn file(&self) -> PathBuf {
        self.dir.join("instant/channels.db")
    }

    /// Alles in der Ablage mit dieser Endung, auch während das Programm sie benutzt.
    fn records(&self, kind: &str) -> Vec<(String, Vec<u8>)> {
        static COPIES: AtomicUsize = AtomicUsize::new(0);
        let copy = self.dir.join(format!("copy-{}.db", COPIES.fetch_add(1, Ordering::Relaxed)));
        let read = || {
            let db = redb::Database::create(&copy).ok()?;
            let tx = db.begin_read().ok()?;
            let Ok(table) = tx.open_table(RECORDS) else { return Some(vec![]) };
            let rows = table.iter().ok()?.map(|r| r.map(|(k, v)| (k.value().to_string(), v.value().to_vec())));
            Some(rows.collect::<Result<Vec<_>, _>>().ok()?.into_iter().filter(|(name, _)| name.ends_with(&format!(".{kind}"))).collect())
        };
        // Schreibt es gerade, ist die Kopie vielleicht halb alt und halb neu.
        for _ in 0..50 {
            std::fs::copy(self.file(), &copy).unwrap();
            let is_whole = std::fs::read(self.file()).unwrap() == std::fs::read(&copy).unwrap();
            if let (true, Ok(Some(found))) = (is_whole, std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))) {
                let _ = std::fs::remove_file(&copy);
                return found;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("Ablage nicht lesbar");
    }

    /// Ändert die Ablage, wenn gerade kein Programm läuft.
    fn put(&self, records: &[(String, Vec<u8>)]) {
        let db = redb::Database::create(self.file()).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut table = tx.open_table(RECORDS).unwrap();
            for (name, data) in records {
                table.insert(name.as_str(), data.as_slice()).unwrap();
            }
        }
        tx.commit().unwrap();
    }

    fn start(&self) -> Side {
        self.start_with(false, false)
    }

    fn start_as(&self, hosting: bool) -> Side {
        self.start_with(hosting, false)
    }

    fn start_with(&self, hosting: bool, holding: bool) -> Side {
        let (lines, typed) = channel::<String>();
        let (said, heard) = channel();
        let (dir, listen) = (self.dir.clone(), self.listen);
        let way = self.way();
        let thread = std::thread::spawn(move || open_with(&dir, way, listen, typed, &said, [hosting, holding]).inspect_err(|why| println!("beendet: {why}")));
        let side = Side { lines: Some(lines), heard, thread: Some(thread) };
        side.wait("Bereit");
        side
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Some(node) = self.node.take() {
            let _ = control::send(&self.dir, "stop");
            let end = node.join();
            assert!(end.is_ok() || std::thread::panicking(), "{end:?}");
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn open(dir: &Path, listen: SocketAddr, typed: Receiver<String>, said: &Sender<String>, how: [bool; 2]) -> Result<(), String> {
    open_with(dir, |line: &str| control::send(dir, line).unwrap_or(Err("Node fehlt".into())), listen, typed, said, how)
}

fn open_with(
    dir: &Path,
    way: impl Fn(&str) -> Result<String, String>,
    listen: SocketAddr,
    typed: Receiver<String>,
    said: &Sender<String>,
    [hosting, holding]: [bool; 2],
) -> Result<(), String> {
    let mut node = |line: &str| way(line);
    let mut tell = |text| drop(said.send(text));
    let wallets = Wallets { dir, params: &Params::regtest(), node: &mut node, tell: &mut tell, links: Links::default(), hosting, holding };
    run(wallets, PASSWORD, Some(listen), move || typed.recv().ok())
}

/// Laufendes Programm eines Teilnehmers.
struct Side {
    lines: Option<Sender<String>>,
    heard: Receiver<String>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Side {
    fn type_in(&self, line: &str) {
        self.lines.as_ref().unwrap().send(line.into()).unwrap();
    }

    /// Wartet auf eine Meldung mit diesem Text.
    fn wait(&self, part: &str) -> String {
        let start = Instant::now();
        let mut all = vec![];
        while let Ok(text) = self.heard.recv_timeout(PATIENCE.saturating_sub(start.elapsed())) {
            if text.contains(part) {
                return text;
            }
            all.push(text);
        }
        panic!("„{part}“ kam nicht, sondern: {all:#?}");
    }

    fn wait_any(&self, parts: &[&str]) -> String {
        let start = Instant::now();
        let mut all = vec![];
        while let Ok(text) = self.heard.recv_timeout(PATIENCE.saturating_sub(start.elapsed())) {
            if parts.iter().any(|p| text.contains(p)) {
                return text;
            }
            all.push(text);
        }
        panic!("nichts von {parts:?} kam, sondern: {all:#?}");
    }

    fn quit(mut self) {
        drop(self.lines.take());
        self.thread.take().unwrap().join().unwrap().unwrap();
    }
}

/// Zwei Leute mit offenem Kanal, `a` hat 10 Marbles eingezahlt.
struct World {
    a: Home,
    b: Home,
}

impl World {
    fn new(name: &str) -> (Self, Side, Side) {
        Self::with(name, Home::new)
    }

    fn with(name: &str, other: fn(&str, &[SocketAddr]) -> Home) -> (Self, Side, Side) {
        let a = Home::new(&format!("{name}-a"), &[]);
        let b = other(&format!("{name}-b"), &[a.addr()]);
        let w = World { a, b };
        w.a.ask("generate 12");
        w.wait_for_blocks();
        let (a, b) = (w.a.start(), w.b.start());
        b.type_in("invite");
        let invite = b.wait("Einladung");
        a.type_in(&format!("open {} 10", invite.lines().last().unwrap()));
        a.wait("Einzahlung verschickt");
        w.a.ask("generate 12");
        w.wait_for_blocks();
        a.wait("offen");
        b.wait("offen");
        (w, a, b)
    }

    fn wait_for_blocks(&self) {
        let start = Instant::now();
        while self.a.height() != self.b.height() {
            assert!(start.elapsed() < PATIENCE, "Nodes finden nicht zusammen");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Einen Block nach dem anderen, damit beide Seiten dazwischen handeln können.
    fn blocks(&self, count: usize) {
        for _ in 0..count {
            std::thread::sleep(Duration::from_millis(1_300));
            self.a.ask("generate 1");
            self.wait_for_blocks();
        }
    }
}

/// Mehrere Leute hintereinander: a, h, g, b. Jeder hat mit dem nächsten einen Kanal, in den
/// er selbst 10 Marbles eingezahlt hat.
fn line(name: &str) -> (Vec<Home>, Vec<Side>) {
    line_of(name, 2)
}

/// Ebenso mit so vielen Gastgebern in der Mitte.
fn line_of(name: &str, hosts: usize) -> (Vec<Home>, Vec<Side>) {
    line_through(name, hosts, |_, invite| invite)
}

/// Ebenso, aber die Einladungen gehen vorher durch `reroute`.
fn line_through(name: &str, hosts: usize, reroute: impl Fn(usize, String) -> String) -> (Vec<Home>, Vec<Side>) {
    let mut homes = vec![Home::new(&format!("{name}-0"), &[])];
    for n in 1..hosts + 2 {
        homes.push(Home::new(&format!("{name}-{n}"), &[homes[0].addr()]));
    }
    for home in &homes {
        home.ask("generate 4");
        same_height(&homes);
    }
    homes[0].ask("generate 12");
    same_height(&homes);
    let sides: Vec<_> = homes.iter().enumerate().map(|(n, h)| h.start_as((1..=hosts).contains(&n))).collect();
    for n in 0..=hosts {
        sides[n + 1].type_in("invite");
        let invite = reroute(n, sides[n + 1].wait("Einladung").lines().last().unwrap().into());
        sides[n].type_in(&format!("open {invite} 10"));
        sides[n].wait("Einzahlung verschickt");
    }
    homes[0].ask("generate 1");
    same_height(&homes);
    homes[0].ask("generate 11");
    for (n, side) in sides.iter().enumerate() {
        (0..if (1..=hosts).contains(&n) { 2 } else { 1 }).for_each(|_| drop(side.wait("offen")));
    }
    // Bis alle voneinander gehört haben.
    std::thread::sleep(Duration::from_millis(700));
    (homes, sides)
}

fn same_height(homes: &[Home]) {
    let start = Instant::now();
    while homes.iter().any(|h| h.height() != homes[0].height()) {
        assert!(start.elapsed() < PATIENCE, "Nodes finden nicht zusammen: {:?}", homes.iter().map(|h| (h.height(), h.ask("peers").lines().count())).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn request(side: &Side, amount: &str) -> String {
    side.type_in(&format!("request {amount}"));
    side.wait("Rechnung").lines().last().unwrap().to_string()
}

/// Was dieser Teilnehmer in allen Kanälen zusammen hat.
fn total(side: &Side, channels: usize) -> u64 {
    side.type_in("status");
    let text = side.wait("  du ");
    let mine = |l: &str| l.trim().strip_prefix("du ")?.split(' ').next()?.replace('.', "").parse::<u64>().ok();
    let all: Vec<_> = text.lines().filter_map(mine).collect();
    assert_eq!(all.len(), channels, "{text}");
    all.iter().sum()
}

/// Vier Gastgeber liegen dazwischen. Jeder kennt nur seine Nachbarn, von den anderen erfährt er aus dem Atlas.
#[test]
fn pay_a_stranger_over_four_hosts() {
    let (homes, sides) = line_of("far", 4);
    let start = Instant::now();
    loop {
        let bill = request(&sides[5], "1");
        sides[0].type_in(&format!("pay {bill}"));
        let answer = sides[0].wait_any(&["Bezahlt: 1.0", "keinen Weg"]);
        if answer.contains("Bezahlt") {
            break;
        }
        // Bis die Seiten aller Gastgeber herum sind.
        assert!(start.elapsed() < Duration::from_secs(20), "{answer}");
        std::thread::sleep(Duration::from_millis(300));
    }
    // Jeder Gastgeber bekommt 0,05 % dessen, was er weiterreicht.
    assert_eq!(total(&sides[5], 1), 100_000_000);
    assert_eq!(total(&sides[4], 2), 1_000_050_000);
    assert_eq!(total(&sides[0], 1), 1_000_000_000 - 100_200_152);
    sides.into_iter().for_each(Side::quit);
    drop(homes);
}

/// Zwei Gastgeber liegen dazwischen, und niemand kennt Zahlenden und Empfänger zugleich.
#[test]
fn pay_a_stranger_over_two_hosts() {
    let (homes, mut sides) = line("line");
    let bill = request(&sides[3], "2");
    sides[0].type_in(&format!("pay {bill}"));
    sides[0].wait("Bezahlt: 2.0");
    sides[3].wait("Erhalten: 2.0");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(total(&sides[3], 1), 200_000_000);
    let fees = [total(&sides[1], 2), total(&sides[2], 2)].map(|t| t - 1_000_000_000);
    assert_eq!(fees[1], 100_000, "0,05 Prozent");
    assert!(fees[0] > fees[1]);
    assert_eq!(total(&sides[0], 1), 800_000_000 - fees[0] - fees[1]);

    // Dieselbe Rechnung geht kein zweites Mal hinaus.
    sides[0].type_in(&format!("pay {bill}"));
    sides[0].wait("schon bezahlt");
    let before = total(&sides[0], 1);
    // Zu viel, die eigene Rechnung, eine vertippte.
    let big = request(&sides[3], "9");
    sides[0].type_in(&format!("pay {big}"));
    sides[0].wait("keinen Weg");
    sides[3].type_in(&format!("pay {big}"));
    sides[3].wait("eigene Rechnung");
    sides[0].type_in(&format!("pay {}", &big[..big.len() - 1]));
    sides[0].wait("nicht vollständig");

    // Der Empfänger ist weg: Das Geld kommt zurück. Danach geht es wieder.
    let bill = request(&sides[3], "1");
    sides.pop().unwrap().quit();
    sides[2].wait("getrennt");
    sides[0].type_in(&format!("pay {bill}"));
    sides[0].wait("Nicht angekommen");
    assert_eq!(total(&sides[0], 1), before);
    sides.push(homes[3].start());
    sides[2].wait("verbunden");
    std::thread::sleep(Duration::from_millis(500));
    // Kam das Geld zurück, ist die Rechnung wieder frei.
    sides[0].type_in(&format!("pay {bill}"));
    sides[0].wait("Bezahlt: 1.0");
    sides[3].wait("Erhalten: 1.0");

    // Gastgeber stürzen mitten im Bezahlen ab. Nichts verschwindet, nichts zählt doppelt.
    for round in 0..4 {
        let had = total(&sides[3], 1);
        let bill = request(&sides[3], "0,5");
        sides[0].type_in(&format!("pay {bill}"));
        std::thread::sleep(Duration::from_millis(20 * round));
        let host = 1 + (round % 2) as usize;
        sides.remove(host).quit();
        sides.insert(host, homes[host].start_as(true));
        let end = sides[0].wait_any(&["Bezahlt: 0.5", "Nicht angekommen", "keinen Weg"]);
        std::thread::sleep(Duration::from_millis(4_000));
        let got = total(&sides[3], 1) - had;
        assert_eq!(got, if end.contains("Bezahlt") { 50_000_000 } else { 0 }, "{end}");
        let sum: u64 = (0..4).map(|n| total(&sides[n], if n == 0 || n == 3 { 1 } else { 2 })).sum();
        assert_eq!(sum, 3_000_000_000, "nichts hängt fest");
    }
    sides.into_iter().for_each(Side::quit);
}

/// Der Empfänger bekommt den Code nicht mehr bestätigt, weil sein Gastgeber verstummt. Er
/// holt sich das Geld aus der Kette, und der Gastgeber findet den Code dort.
#[test]
fn a_silent_host_cannot_keep_the_money() {
    silent_host("silent", false);
}

/// Dasselbe, während die Blöcke mit besser zahlenden Zahlungen voll sind: Bleibt etwas
/// liegen, muss es mit höherer Gebühr noch einmal hinaus, bevor die Frist abläuft.
#[test]
fn full_blocks_do_not_cost_the_money() {
    silent_host("full", true);
}

fn silent_host(name: &str, full: bool) {
    let (mut homes, mut sides) = line(name);
    sides.pop().unwrap().quit();
    let b = homes[3].start_with(false, true);
    sides[2].wait("verbunden");
    std::thread::sleep(Duration::from_millis(500));
    let bill = request(&b, "3");
    sides[0].type_in(&format!("pay {bill}"));
    // Angenommen und den Code schon benutzt, aber der Gastgeber hört ihn nicht mehr.
    while total(&sides[2], 2) > 1_700_100_000 {
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(500));
    b.quit();
    sides.pop().unwrap().quit();
    if full {
        homes[2..].iter_mut().for_each(|h| h.full = Some(Arc::default()));
    }
    // Drängt die Zeit, darf jeder Schritt auf der Kette bis zu einem Zehntel der laufenden Zahlung kosten, siehe `Bid`. Ist der
    // Rechner ausgelastet, kommen die Blöcke hier schneller als das Programm, und es drängt bei zweien.
    let lost = if full { 60_000_000 } else { 0 };
    let claimed = |home: &Home, far: u64| {
        let had = home.has();
        let side = home.start();
        // Die Frist liegt noch weit weg.
        std::thread::sleep(Duration::from_millis(1_100));
        homes[0].ask(&format!("generate {far}"));
        for round in 0.. {
            assert!(round < 40, "das Geld kam nicht an");
            // Lieber wenige große Schritte: `generate` kündigt nur den letzten Block an, das
            // kostet jedes Mal Strafpunkte. Über 50 kurz nacheinander, und die anderen sperren
            // uns. Bei echten Blöcken im Minutentakt verfallen die Punkte schneller.
            homes[0].ask("generate 5");
            same_height(&homes);
            if home.has() > had + 100_000_000 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1_100));
        }
        side.quit();
        home.has() - had
    };
    let got = claimed(&homes[3], 30);
    assert!((299_900_000 - lost..=300_000_000).contains(&got), "{got}");
    // Der Gastgeber kommt zurück und liest den Code in der Kette. Weil jetzt auch sein
    // Vorgänger schweigt, muss er ebenfalls über die Kette einlösen.
    sides.pop().unwrap().quit();
    let got = claimed(&homes[2], if full { 30 } else { 80 });
    assert!((300_100_000 - 100_000 - lost..=300_400_000).contains(&got), "{got}");
    // Der erste Gastgeber löst beim Zahlenden wieder ganz normal ein.
    let h = homes[1].start_as(true);
    sides[0].wait("Bezahlt: 3.0");
    h.quit();
    sides.into_iter().for_each(Side::quit);
}

/// Die Dateien des mittleren Gastgebers stammen aus einer alten Sicherung. Vorn liegt eine
/// Zahlung, von der er nichts mehr weiß, und hinten hat er sie schon weitergereicht. Gäbe er sie
/// vorn zurück, zahlte er sie am Ende selbst.
#[test]
fn an_old_backup_does_not_make_a_host_pay() {
    let (homes, mut sides) = line("backup");
    sides.pop().unwrap().quit();
    sides.pop().unwrap().quit();
    let old = homes[2].records("channel");
    assert_eq!(old.len(), 2);
    let (host, b) = (homes[2].start_as(true), homes[3].start_with(false, true));
    host.wait("verbunden");
    host.wait("verbunden");
    let before = total(&host, 2);
    std::thread::sleep(Duration::from_millis(700));
    let bill = request(&b, "3");
    sides[0].type_in(&format!("pay {bill}"));
    // Beim Empfänger angekommen, aber noch nicht eingelöst.
    while total(&host, 2) == before {
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(500));
    b.quit();
    host.quit();
    homes[2].put(&old);
    let host = homes[2].start_as(true);
    host.wait("wiederhergestellt");
    std::thread::sleep(Duration::from_millis(1_500));
    let b = homes[3].start();
    let end = sides[0].wait_any(&["Bezahlt: 3.0", "Nicht angekommen"]);
    assert!(end.contains("Bezahlt"), "{end}");
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(total(&host, 2), before + 150_000, "nur die Gebühr");
    [host, b].into_iter().chain(sides).for_each(Side::quit);
}

/// Wer sich nie wieder meldet, dessen geschlossenen Kanal bewacht niemand ewig.
#[test]
fn a_watcher_stops_when_nothing_is_left_to_do() {
    let (w, a, b) = World::new("retire");
    let guard = Home::new("retire-c", &[w.a.addr()]);
    let c = guard.start_as(true);
    c.type_in("invite");
    let invite = c.wait("Einladung");
    b.type_in(&format!("friend {}", invite.lines().last().unwrap()));
    b.wait("passt jetzt");
    std::thread::sleep(Duration::from_millis(500));
    b.quit();
    let watched = || guard.records("watched").len();
    assert_eq!(watched(), 1);
    a.type_in("close-alone");
    a.wait("Eingereicht");
    w.a.ask("generate 1");
    // Erst muss er die Schließung gesehen haben, vielleicht schon mit ihrem Block. Dann ist 120 Blöcke lang nichts.
    for blocks in [2, 117, 5] {
        assert_eq!(watched(), 1);
        w.a.ask(&format!("generate {blocks}"));
        while guard.height() != w.a.height() {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(2_500));
    }
    assert_eq!(watched(), 0);
    a.quit();
    c.quit();
}

/// a reicht einen alten Stand ein, während b schläft. Ein Bekannter von b passt auf.
/// Legt neben den echten bewachten Stand einen mit höherer Nummer und falscher Unterschrift.
fn forge_guard(node: &Home, watcher: &Home) {
    let list = node.ask("updates 0");
    let tx = Transaction::read(&mut Reader::new(&hex::decode(list.lines().nth(1).unwrap()).unwrap())).unwrap();
    let funding = [&tx.inputs[0].txid.0[..], &tx.inputs[0].index.to_le_bytes()].concat();
    let key = tagged_hash("marbles/watch-key", &[&funding]);
    let cipher = XChaCha20Poly1305::new_from_slice(&key.0).unwrap();
    let (name, data) = watcher.records("watched").remove(0);
    let nonce: [u8; 24] = data[8..32].try_into().unwrap();
    let mut raw = cipher.decrypt(&nonce.into(), &data[32..]).unwrap();
    let number = Guard::read(&mut Reader::new(&raw)).unwrap().number();
    let at = raw.windows(8).position(|w| w == number.to_le_bytes()).unwrap();
    raw[at..at + 8].copy_from_slice(&(number + 1000).to_le_bytes());
    assert_eq!(Guard::read(&mut Reader::new(&raw)).unwrap().number(), number + 1000);
    let sealed = cipher.encrypt(&nonce.into(), &raw[..]).unwrap();
    let place = name.split_once('-').unwrap().1;
    watcher.put(&[(format!("feind-{place}"), [&data[..32], &sealed].concat())]);
}

#[test]
fn a_watcher_replaces_an_old_state() {
    let (w, a, b) = World::new("watch");
    let guard = Home::new("watch-c", &[w.a.addr()]);
    while guard.height() != w.a.height() {
        std::thread::sleep(Duration::from_millis(20));
    }
    guard.ask("generate 1");
    // Sonst mint a daneben, und der Wächter verliert sein Guthaben wieder.
    while w.a.height() != guard.height() {
        std::thread::sleep(Duration::from_millis(20));
    }
    w.wait_for_blocks();
    w.a.ask("generate 6");
    let c = guard.start_as(true);
    c.type_in("invite");
    let invite = c.wait("Einladung");
    b.type_in(&format!("friend {}", invite.lines().last().unwrap()));
    b.wait("passt jetzt");

    a.type_in("pay 1");
    a.wait("Bezahlt: ");
    a.quit();
    let old = std::fs::read(w.a.file()).unwrap();
    let a = w.a.start();
    a.wait("verbunden");
    a.type_in("pay 4");
    b.wait("Erhalten: 4");
    std::thread::sleep(Duration::from_millis(1_500));
    a.quit();
    b.quit();
    // Auch b verliert seinen Stand. Der Wächter weiß es besser, a würde schweigen.
    std::fs::write(w.a.file(), old).unwrap();
    let a = w.a.start();
    a.type_in("close-alone");
    a.wait("Eingereicht");
    // Ein Betrüger hat dem Wächter zum selben Kanal einen angeblich neueren Stand gegeben.
    c.quit();
    w.a.ask("generate 1");
    forge_guard(&w.a, &guard);
    let c = guard.start_as(true);
    c.wait("ersetzt");
    w.a.ask("generate 1");
    let b = w.b.start();
    w.blocks(24);
    b.wait("ausgezahlt und geschlossen");
    let got = w.b.has();
    assert!((499_900_000..=500_000_000).contains(&got), "{got}");
    a.quit();
    b.quit();
    c.quit();
}

/// Die eigene Datei ist alt und die Gegenseite nicht da: Der Wächter hat den neuesten Stand.
#[test]
fn a_watcher_brings_back_a_lost_state() {
    let (w, a, b) = World::new("lost");
    let guard = Home::new("lost-c", &[w.a.addr()]);
    let c = guard.start_as(true);
    c.type_in("invite");
    let invite = c.wait("Einladung");
    a.type_in(&format!("friend {}", invite.lines().last().unwrap()));
    a.wait("passt jetzt");
    let old = w.a.records("channel");
    a.type_in("pay 4");
    a.wait("Bezahlt: ");
    std::thread::sleep(Duration::from_millis(1_500));
    a.quit();
    b.quit();
    w.a.put(&old);
    let a = w.a.start();
    a.wait("vom Wächter wiederhergestellt");
    a.quit();
    c.quit();
}

#[test]
fn pay_restart_and_close_together() {
    let (w, a, b) = World::new("friendly");
    for amount in ["1", "0,5", "0,25"] {
        a.type_in(&format!("pay {amount}"));
        a.wait("Bezahlt: ");
        b.wait("Erhalten");
    }
    b.type_in("pay 0,75");
    b.wait("Bezahlt: ");
    a.wait("Erhalten: 0.75000000");
    a.type_in("pay 99");
    a.wait("genug Guthaben");

    // Der Bäcker ist kurz weg: Bezahlt wird, sobald er wieder da ist.
    b.quit();
    a.wait("getrennt");
    a.type_in("pay 1");
    a.wait("nicht verbunden");
    let b = w.b.start();
    a.wait("Bezahlt: 1.0");
    b.wait("Erhalten: 1.0");
    // Und beide auf einmal.
    a.quit();
    b.quit();
    let (a, b) = (w.a.start(), w.b.start());
    b.type_in("status");
    let text = b.wait("Gegenseite");
    assert!(text.contains("du 2.00000000 MRBLS, Gegenseite 8.00000000 MRBLS, Zahlungen 5"), "{text}");

    a.wait("verbunden");
    a.type_in("close");
    a.wait("gemeinsam geschlossen");
    b.wait("gemeinsam geschlossen");
    w.blocks(1);
    assert_eq!(w.b.has(), 200_000_000);
    w.a.ask("generate 11");
    a.wait("ausgezahlt und geschlossen");
    b.wait("ausgezahlt und geschlossen");
    a.type_in("pay 1");
    a.wait("Fehler");
    a.quit();
    b.quit();
}

/// Alle Auszahlungen und Stände auf der Kette: Kam diese ohne ML-DSA aus? Zwei Unterschriften mit SLH-DSA, und für eine
/// mit ML-DSA wäre daneben kein Platz mehr.
fn paid_with_backup_keys(home: &Home) -> Vec<bool> {
    let ([key, signature], (_, ml_dsa)) = (<[usize; 2]>::from(marbles::crypto::key_sizes(2).unwrap()), marbles::crypto::key_sizes(1).unwrap());
    let both = 2 * (key + signature);
    let text = home.ask("updates 0");
    let sizes = text.lines().skip(1).map(|l| Transaction::read(&mut Reader::new(&hex::decode(l).unwrap())).unwrap().unlocks[0].len());
    sizes.map(|n| (both..both + ml_dsa).contains(&n)).collect()
}

/// ML-DSA ist gefallen: Beide schließen mit den Ersatzschlüsseln. Auch wenn einer schon gewöhnlich schließen wollte
/// und der andere erst später dazukommt.
#[test]
fn close_with_backup_keys() {
    let (w, a, b) = World::new("rescue");
    a.type_in("pay 2");
    b.wait("Erhalten: 2.0");
    b.quit();
    a.wait("getrennt");
    a.type_in("close");
    a.type_in("close-rescue");
    assert!(a.wait("Ersatzschlüssel").ends_with(": 1"));
    let b = w.b.start();
    a.wait("gemeinsam geschlossen");
    b.wait("gemeinsam geschlossen");
    w.blocks(1);
    assert_eq!(w.b.has(), 200_000_000);
    assert_eq!(paid_with_backup_keys(&w.a), [true]);
    w.a.ask("generate 11");
    a.wait("ausgezahlt und geschlossen");
    b.wait("ausgezahlt und geschlossen");
    a.type_in("close-rescue");
    a.wait("Kein offener Kanal");
    a.quit();
    b.quit();
}

/// Wer eine alte Datei zurückspielt, bekommt den neuesten Stand vom anderen. Reicht er
/// den alten ein, bevor der andere wach ist, ersetzt der ihn.
#[test]
fn an_old_file_is_repaired_and_an_old_state_replaced() {
    let (w, a, b) = World::new("old");
    a.type_in("pay 1");
    a.wait("Bezahlt: ");
    a.quit();
    let old = std::fs::read(w.a.file()).unwrap();
    let a = w.a.start();
    a.type_in("pay 3");
    a.wait("Bezahlt: ");
    a.quit();
    std::fs::write(w.a.file(), &old).unwrap();
    let a = w.a.start();
    a.wait("wiederhergestellt");
    a.type_in("pay 1");
    a.wait("Bezahlt: ");
    b.type_in("status");
    assert!(b.wait("Gegenseite").contains("du 5.00000000 MRBLS, Gegenseite 5.00000000 MRBLS"));

    // Für die Gebühr beim Ersetzen braucht b ein wenig eigenes Geld.
    let to = w.b.ask("address");
    a.quit();
    b.quit();
    let mut node = |line: &str| control::send(&w.a.dir, line).unwrap();
    marbles::signer::Signer { dir: &w.a.dir, params: &Params::regtest(), node: &mut node }.run(&["send", &to, "1"], PASSWORD).unwrap();
    w.blocks(1);
    assert_eq!(w.b.has(), 100_000_000);

    std::fs::write(w.a.file(), old).unwrap();
    let a = w.a.start();
    a.type_in("close-alone");
    a.wait("Eingereicht");
    w.blocks(1);
    let b = w.b.start();
    b.wait("wird auf der Kette ausgezahlt");
    b.wait("nächster Schritt");
    w.blocks(24);
    b.wait("ausgezahlt und geschlossen");
    let got = w.b.has();
    assert!((599_800_000..=600_000_000).contains(&got), "{got}");
    a.quit();
    b.quit();
}

/// Lässt sich ein Stand nicht speichern, darf der andere nie davon erfahren. Unter Windows lässt sich eine offene Datei
/// nicht löschen, der Test liefe ewig.
#[cfg(not(windows))]
#[test]
fn nothing_leaves_before_it_is_saved() {
    let (w, a, b) = World::new("full");
    // Das Programm schreibt vielleicht gerade noch eine Datei hinein, dann noch einmal.
    let files = w.a.dir.join("instant");
    while files.exists() {
        let _ = std::fs::remove_dir_all(&files);
    }
    a.type_in("pay 1");
    let mut a = a;
    let why = a.thread.take().unwrap().join().unwrap().unwrap_err();
    assert!(why.contains("nicht speichern"), "{why}");
    b.wait("getrennt");
    b.type_in("status");
    let text = b.wait("Gegenseite");
    assert!(text.contains("Gegenseite 10.00000000 MRBLS, Zahlungen 0"), "{text}");
    b.quit();
}

#[test]
fn a_damaged_or_open_file_stops_the_program() {
    let (w, a, b) = World::new("broken");
    let (_keep, typed) = channel();
    let (said, _heard) = channel();
    let why = open(&w.a.dir, free_port(), typed, &said, [false; 2]).unwrap_err();
    assert!(why.contains("anderen Programm"), "{why}");
    a.quit();
    b.quit();
    // Einmal die Datei selbst, einmal nur der Kanal darin.
    let good = std::fs::read(w.a.file()).unwrap();
    let mut bad = good.clone();
    bad.iter_mut().skip(6_000).step_by(4_096).for_each(|b| *b ^= 1);
    std::fs::write(w.a.file(), bad).unwrap();
    let broken = || {
        let (_keep, typed) = channel();
        let why = open(&w.a.dir, free_port(), typed, &said, [false; 2]).unwrap_err();
        assert!(why.contains("beschädigt"), "{why}");
    };
    broken();
    std::fs::write(w.a.file(), good).unwrap();
    let mut old = w.a.records("channel");
    *old[0].1.last_mut().unwrap() ^= 1;
    w.a.put(&old);
    broken();
}

impl Home {
    /// So benutzt ihn eine App.
    fn serve(&self) -> Service {
        let node = Box::new(self.way());
        Service::start(Setup { dir: self.dir.clone(), params: Params::regtest(), links: Links::default(), node }, PASSWORD).unwrap()
    }
}

/// Wert einer Zeile aus dem Stand.
fn value(service: &Service, name: &str) -> String {
    let state = service.state().unwrap();
    state.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')).unwrap_or_else(|| panic!("{name} fehlt: {state}")).into()
}

fn number(service: &Service, name: &str) -> u64 {
    value(service, name).parse().unwrap()
}

/// Minet, bis es stimmt.
fn mine_until(homes: &[Home], what: &str, fits: impl Fn() -> bool) {
    for _ in 0..40 {
        if fits() {
            return;
        }
        homes[0].ask("generate 2");
        same_height(homes);
        std::thread::sleep(Duration::from_millis(1_100));
    }
    panic!("{what} kam nicht");
}

/// Zwei Fremde kennen nur die öffentliche Adresse des Vermittlers. Sie schalten ein,
/// bezahlen sich gegenseitig, und alles steht am Ende beim Richtigen.
#[test]
fn strangers_pay_each_other_over_a_public_host() {
    let host = Home::new("public-host", &[]);
    let a = Home::new("public-a", &[host.addr()]);
    let b = Home::new("public-b", &[host.addr()]);
    let homes = [host, a, b];
    for (home, blocks) in homes.iter().zip([20, 4, 4]) {
        home.ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    homes[0].ask("generate 6");
    same_height(&homes);
    let mut desk = homes[0].start_as(true);
    desk.type_in("host");
    let code = desk.wait("Vermittler").lines().last().unwrap().to_string();
    let (a, b) = (homes[1].serve(), homes[2].serve());
    assert_eq!(value(&a, "state"), "empty");
    // Ohne Kanal bleibt der Weg über die Kette.
    let bill = b.bill(50_000_000).unwrap();
    assert_eq!(a.quote(&bill).unwrap(), "chain");
    for _ in 0..2 {
        assert_eq!(a.pay(&bill, 50_000_000, true).unwrap(), "chain", "nichts bezahlt, also wieder frei");
    }

    // Ein Viertel laden sie auf.
    let put_in = homes[1].has() / 4;
    for side in [&a, &b] {
        side.keep(std::slice::from_ref(&code)).unwrap();
        side.load(put_in).unwrap();
    }
    wait_until("die Einzahlung", || number(&a, "opening") == put_in && number(&b, "opening") == put_in);
    assert_eq!(value(&a, "state"), "opening");
    mine_until(&homes, "Kanal", || value(&a, "state") == "ready" && value(&b, "state") == "ready");
    assert_eq!(number(&a, "balance"), put_in);
    // Dann zahlt auch der Vermittler ein, und beide können empfangen.
    mine_until(&homes, "zweiter Kanal", || number(&a, "receive") > 100_000_000 && number(&b, "receive") > 100_000_000);

    let bill = b.bill(50_000_000).unwrap();
    assert_eq!(a.quote(&bill).unwrap(), "instant 25000");
    let start = Instant::now();
    assert_eq!(a.pay(&bill, 50_000_000, false).unwrap(), "paid");
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    for again in [a.pay(&bill, 50_000_000, true), a.quote(&bill)] {
        assert!(again.unwrap_err().contains("schon bezahlt"), "zweimal bezahlen geht nicht");
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(number(&a, "balance"), put_in - 50_025_000);
    assert_eq!(number(&b, "balance"), put_in + 50_000_000);
    assert!(a.state().unwrap().contains(" out 50000000 25000"));
    assert!(b.state().unwrap().contains(" in 50000000 0"));

    // Und zurück.
    let bill = a.bill(30_000_000).unwrap();
    assert_eq!(b.pay(&bill, 30_000_000, false).unwrap(), "paid");

    // Ohne Passwort ist bald Schluss, gescheiterte Versuche zählen nicht mit.
    let big = b.bill(100_000_001).unwrap();
    assert!(a.pay(&big, 100_000_001, false).unwrap_err().contains("Passwort"));
    // Die Passworteingabe oben hat die Grenze wieder auf 5 Marbles gesetzt.
    let mut left = 500_000_000;
    while left > 0 {
        let amount = left.min(90_000_000);
        let bill = b.bill(amount).unwrap();
        assert_eq!(a.pay(&bill, amount, false).unwrap(), "paid");
        left -= amount;
    }
    assert_eq!(number(&a, "free"), 0);
    let bill = b.bill(1_000_000).unwrap();
    assert!(a.pay(&bill, 1_000_000, false).unwrap_err().contains("Passwort"));
    assert_eq!(a.pay(&bill, 1_000_000, true).unwrap(), "paid");

    // Neustart: Alles ist noch da. Fällt der Vermittler aus, geht es über die Kette.
    let had = number(&a, "balance");
    drop(a);
    let a = homes[1].serve();
    let start = Instant::now();
    while value(&a, "state") != "ready" {
        assert!(start.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(number(&a, "balance"), had);
    assert!(a.state().unwrap().lines().filter(|l| l.starts_with("payment ")).count() >= 8);
    let bill = b.bill(1_000_000).unwrap();
    desk.lines.take();
    desk.quit();
    let start = Instant::now();
    while value(&a, "state") != "offline" {
        assert!(start.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(a.pay(&bill, 1_000_000, false).unwrap(), "chain");
}

/// Gegen viele Betrüger zugleich braucht ein Vermittler viele einzelne Beträge. Kunden nicht.
#[test]
fn a_host_splits_its_money_by_itself() {
    for (name, hosting) in [("split-host", true), ("split-guest", false)] {
        let host = Home::new(name, &[]);
        let miner = Home::new(&format!("{name}-miner"), &[host.addr()]);
        let homes = [host, miner];
        homes[0].ask("generate 1");
        same_height(&homes);
        homes[1].ask("generate 6");
        same_height(&homes);
        let coins = || homes[0].ask("funds").lines().count() - 1;
        let had = homes[0].has();
        assert_eq!(coins(), 1);
        let _side = homes[0].start_as(hosting);
        for _ in 0..6 {
            // Erst wenn er den Block gesehen hat, teilt er wieder.
            std::thread::sleep(Duration::from_millis(1500));
            homes[1].ask("generate 1");
            same_height(&homes);
        }
        if hosting {
            assert!(coins() >= 5, "{}", coins());
            // Je Block kostet das Teilen rund 0,0001 Marbles Gebühr, und wie viele Blöcke es bis hierher mitnimmt, hängt vom
            // Rechner ab. Das Wechselgeld vom letzten Mal kommt erst mit dem nächsten Block zurück, zählt hier also mit.
            let view = homes[0].ask("view");
            let balance = view.lines().find_map(|l| l.strip_prefix("balance ")).unwrap();
            let all: u64 = balance.split(' ').map(|n| n.parse::<u64>().unwrap()).sum();
            assert!(all + 200_000 > had, "{balance}, vorher {had}");
        } else {
            assert_eq!((coins(), homes[0].has()), (1, had));
        }
    }
}

/// Erst eine Probe, dann einmal am Tag der Rest. Ein Neustart zahlt nichts doppelt.
#[test]
fn a_host_pays_its_owner_only_after_the_probe() {
    use marbles::instant::payout;
    let params = Params::regtest();
    let homes = [Home::new("payout-host", &[])];
    let owner = Home::new("payout-owner", &[homes[0].addr()]);
    homes[0].ask("generate 12");
    let list = owner.ask("address list");
    assert_eq!(list.split(' ').count(), payout::LIST);
    let keep = 10 * marbles::params::COIN;
    let own = homes[0].ask("address");
    assert!(payout::set(&homes[0].dir, &params, keep, &own, |a| a.encode(params.address_prefix) == own).is_err());
    payout::set(&homes[0].dir, &params, keep, &list, |_| false).unwrap();

    let side = homes[0].start_as(true);
    let arrives = |more: u64| {
        for _ in 0..30 {
            homes[0].ask("generate 1");
            std::thread::sleep(Duration::from_millis(400));
            if owner.has() > more {
                break;
            }
        }
        owner.has()
    };
    let probe = arrives(0);
    assert!((111_000_000..200_000_000).contains(&probe), "{probe}");
    assert!(payout::asks(&homes[0].dir, &params));
    // Ohne die Antwort des Betreibers kommt nichts mehr.
    for _ in 0..6 {
        homes[0].ask("generate 1");
        std::thread::sleep(Duration::from_millis(400));
    }
    assert_eq!(owner.has(), probe);
    assert!(payout::check(&homes[0].dir, &params, probe + 1).is_err());
    payout::check(&homes[0].dir, &params, probe).unwrap();
    let all = arrives(probe);
    assert!(all > probe + 5 * marbles::params::COIN, "{all}");
    side.quit();
    let left = homes[0].has();
    assert!(left >= keep, "{left}");
    // Der nächste Block nach dem Neustart ist noch derselbe Tag.
    let side = homes[0].start_as(true);
    homes[0].ask("generate 1");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(owner.has(), all);
    side.quit();
}

/// Wer nur anklopft oder eine Einzahlung verspricht, die nie kommt, hinterlässt nichts.
#[test]
fn empty_promises_leave_nothing_behind() {
    let homes = [Home::new("promise-host", &[])];
    homes[0].ask("generate 12");
    let mut stranger = Home::new("promise-a", &[]);
    stranger.ask("generate 12");
    let desk = homes[0].start_as(true);
    desk.type_in("host");
    let code = desk.wait("Vermittler").lines().last().unwrap().to_string();
    // Seine Node steht in einem anderen Netz: Die Einzahlung erreicht den Vermittler nie.
    let a = stranger.serve();
    a.keep(&[code]).unwrap();
    a.load(200_000_000).unwrap();
    desk.wait("Gegenseite zahlt");
    drop(a);
    assert_eq!(homes[0].records("channel").len(), 1);
    homes[0].ask("generate 101");
    let start = Instant::now();
    let left = || homes[0].records("channel").len();
    while left() > 0 {
        assert!(start.elapsed() < PATIENCE, "der Kanal blieb liegen");
        std::thread::sleep(Duration::from_millis(100));
    }
    stranger.listen = free_port();
    desk.quit();
}

/// Ein Handy ohne eigene Kette richtet sich ein, bezahlt und empfängt sofort.
#[test]
fn a_phone_pays_and_receives() {
    let host = Home::new("phone-host", &[]);
    let phone = Home::phone("phone-a", &[host.addr()]);
    host.ask("generate 20");
    let to = phone.ask("address");
    let mut node = |line: &str| host.way()(line);
    marbles::signer::Signer { dir: &host.dir, params: &Params::regtest(), node: &mut node }.run(&["send", &to, "8"], PASSWORD).unwrap();
    host.ask("generate 1");
    let homes = [host, phone];
    same_height(&homes);
    let mut desk = homes[0].start_as(true);
    desk.type_in("host");
    let code = desk.wait("Vermittler").lines().last().unwrap().to_string();
    let a = homes[1].serve();
    let put_in = 200_000_000;
    a.keep(&[code]).unwrap();
    a.load(put_in).unwrap();
    mine_until(&homes, "Kanal", || value(&a, "state") == "ready" && number(&a, "receive") > 100_000_000);
    assert_eq!(number(&a, "balance"), put_in);
    // Die Einzahlung ist kein eigenes Guthaben auf der Kette mehr.
    assert!(homes[1].has() + put_in < 800_000_000, "{}", homes[1].has());

    desk.type_in("request 0.5");
    let bill = desk.wait("marbles-pay-").lines().find(|l| l.starts_with("marbles-pay-")).unwrap().to_string();
    assert_eq!(a.pay(&bill, 50_000_000, false).unwrap(), "paid");
    let bill = a.bill(20_000_000).unwrap();
    desk.type_in(&format!("pay {bill}"));
    desk.wait("Bezahlt");
    std::thread::sleep(Duration::from_millis(300));
    assert!(a.state().unwrap().contains(" in 20000000 0"));
    desk.lines.take();
    desk.quit();
}

/// Reicht jemand einen alten Stand ein, bemerkt und ersetzt ihn auch ein Handy, das nur
/// Beweise sieht.
#[test]
fn a_phone_replaces_an_old_state() {
    let (w, a, b) = World::with("phone-old", Home::phone);
    a.type_in("pay 1");
    a.wait("Bezahlt: ");
    a.quit();
    let old = std::fs::read(w.a.file()).unwrap();
    let a = w.a.start();
    a.type_in("pay 4");
    a.wait("Bezahlt: ");
    let to = w.b.ask("address");
    a.quit();
    b.quit();
    let mut node = |line: &str| w.a.way()(line);
    marbles::signer::Signer { dir: &w.a.dir, params: &Params::regtest(), node: &mut node }.run(&["send", &to, "1"], PASSWORD).unwrap();
    w.blocks(1);
    assert_eq!(w.b.has(), 100_000_000);
    std::fs::write(w.a.file(), old).unwrap();
    let a = w.a.start();
    a.type_in("close-alone");
    a.wait("Eingereicht");
    w.blocks(1);
    let b = w.b.start();
    b.wait("wird auf der Kette ausgezahlt");
    b.wait("nächster Schritt");
    w.blocks(24);
    b.wait("ausgezahlt und geschlossen");
    let got = w.b.has();
    assert!((599_800_000..=600_000_000).contains(&got), "{got}");
    a.quit();
    b.quit();
}

/// Eine neue Wallet, deren Wörter wir kennen.
fn with_words(name: &str, peers: &[SocketAddr]) -> (Home, String) {
    let words = WalletFile::new_words().unwrap().to_string();
    (Home::from_words(name, &words, peers), words)
}

/// So sieht es die App: Zustand und Guthaben.
fn quick(desk: &Desk) -> (String, u64) {
    let view = desk.line("view").unwrap().unwrap();
    let line = view.lines().find_map(|l| l.strip_prefix("instant ")).unwrap().to_string();
    let words: Vec<_> = line.split(' ').collect();
    (words[0].into(), words[1].parse().unwrap())
}

fn desk_of(home: &Home, code: &str) -> Desk {
    Desk::new(home.dir.clone(), Params::regtest(), Links::default(), vec![code.into()], true, Arc::new(home.way()))
}

fn wait_until(what: &str, fits: impl Fn() -> bool) {
    let start = Instant::now();
    while !fits() {
        assert!(start.elapsed() < PATIENCE, "{what} kam nicht");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn host_code(side: &Side) -> String {
    side.type_in("host");
    side.wait("Vermittler").lines().last().unwrap().to_string()
}

/// Gerät weg, nur die 24 Wörter sind noch da: Das Guthaben der Sofortzahlungen kommt
/// zurück, auf den letzten Krümel, und bezahlen geht weiter.
#[test]
fn words_alone_bring_the_channels_back() {
    let host = Home::new("words-host", &[]);
    let (a, words) = with_words("words-a", &[host.addr()]);
    let mut homes = vec![host, a];
    for (n, blocks) in [(0, 20), (1, 6), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let side = homes[0].start_as(true);
    let code = host_code(&side);
    let on = format!("unlock {}", hex::encode(PASSWORD));
    let desk = desk_of(&homes[1], &code);
    fill(&desk);
    mine_until(&homes, "Kanal", || quick(&desk).0 == "ready");
    mine_until(&homes, "zweiter Kanal", || can_receive(&desk));
    for amount in ["0.5", "0.25"] {
        let bill = request(&side, amount);
        assert_eq!(desk.line(&format!("pay {bill}")).unwrap().unwrap(), "paid");
    }
    // Auch der Kanal zurück trägt etwas.
    let bill = desk.line("bill 0.1").unwrap().unwrap();
    side.type_in(&format!("pay {bill}"));
    side.wait("Bezahlt");
    std::thread::sleep(Duration::from_millis(500));
    let (_, had) = quick(&desk);
    assert!(had > 0);
    drop(desk);

    homes.truncate(1);
    homes.push(Home::from_words("words-new", &words, &[homes[0].addr()]));
    same_height(&homes);
    let desk = desk_of(&homes[1], &code);
    assert_eq!(quick(&desk).0, "locked", "die App fragt nach dem Passwort");
    desk.line(&on).unwrap().unwrap();
    // Je nach Tempo sucht er noch, öffnet die gefundenen Kanäle gerade oder ist schon fertig.
    assert!(["searching", "opening", "offline", "ready"].contains(&&*quick(&desk).0));
    wait_until("das alte Guthaben", || quick(&desk) == ("ready".into(), had));
    wait_until("das Ende der Suche", || !homes[1].dir.join("instant/search").exists());
    let bill = request(&side, "0.5");
    assert_eq!(desk.line(&format!("pay {bill}")).unwrap().unwrap(), "paid");
    let bill = desk.line("bill 0.2").unwrap().unwrap();
    side.type_in(&format!("pay {bill}"));
    side.wait("Bezahlt");
    std::thread::sleep(Duration::from_millis(500));
    let (_, had) = quick(&desk);
    drop(desk);

    // Noch ein Umzug: Das Päckchen wurde vom neuen Gerät nicht verdorben.
    homes.truncate(1);
    homes.push(Home::from_words("words-third", &words, &[homes[0].addr()]));
    same_height(&homes);
    let desk = desk_of(&homes[1], &code);
    desk.line(&on).unwrap().unwrap();
    wait_until("das Guthaben beim zweiten Mal", || quick(&desk) == ("ready".into(), had));
    drop(desk);
    side.quit();
}

/// Das Gerät geht verloren, kaum dass die Einzahlung unterwegs ist. Und der Vermittler dieses
/// Kanals ist auch weg: Ein zweiter kennt den Kanal und den neuesten Stand, das Geld kommt
/// ohne den ersten zurück.
#[test]
fn a_second_host_is_enough() {
    let first = Home::new("two-first", &[]);
    let second = Home::new("two-second", &[first.addr()]);
    let (a, words) = with_words("two-a", &[second.addr(), first.addr()]);
    let mut homes = vec![second, first, a];
    for n in [2, 2, 0] {
        homes[n].ask("generate 6");
        same_height(&homes);
    }
    let (one, two) = (homes[1].start_as(true), homes[0].start_as(true));
    let codes = [host_code(&one), host_code(&two)];
    let side = homes[2].start();
    for code in &codes {
        side.type_in(&format!("open {code} 3"));
        side.wait("Einzahlung verschickt");
        homes[2].ask("generate 1");
        same_height(&homes);
    }
    side.quit();

    // Neues Gerät, noch bevor die Kanäle offen sind.
    let old = homes.pop().unwrap();
    drop(old);
    homes.push(Home::from_words("two-b", &words, &[homes[0].addr()]));
    homes[0].ask("generate 12");
    same_height(&homes);
    let side = homes[2].start();
    side.type_in(&format!("find {}", codes[1]));
    side.wait("zurückgeholt: ");
    for _ in 0..2 {
        side.wait("wiederhergestellt");
    }
    std::thread::sleep(Duration::from_millis(1_500));
    let bill = request(&one, "1");
    side.type_in(&format!("pay {bill}"));
    side.wait("Bezahlt: 1.0");
    // Der zweite Vermittler bekommt den neuen Stand zum Bewachen.
    std::thread::sleep(Duration::from_millis(2_500));
    side.quit();
    one.quit();

    // Der erste kommt nie wieder, und das Gerät ist schon wieder weg.
    homes.pop();
    homes.pop();
    homes.push(Home::from_words("two-c", &words, &[homes[0].addr()]));
    same_height(&homes);
    let side = homes[1].start();
    side.type_in(&format!("find {}", codes[1]));
    side.wait("zurückgeholt: ");
    side.wait("Stand vom Wächter wiederhergestellt");
    std::thread::sleep(Duration::from_millis(1_500));
    side.type_in("status");
    let text = side.wait("Gegenseite 1.00000000 MRBLS");
    assert!(text.contains("du 2.00000000 MRBLS, Gegenseite 1.00000000 MRBLS"), "{text}");
    let had = homes[1].has();
    // Alles allein schließen, das Geld liegt danach auf der Kette.
    // Eine Einzahlung ohne Block lässt sich noch nicht auszahlen, das geschieht danach.
    let mut closed = 0;
    for _ in 0..12 {
        side.type_in("close-alone");
        let said = side.wait_any(&["Eingereicht", "Fehler"]);
        if said.contains("Kein offener Kanal") {
            break;
        }
        assert!(said.contains("Eingereicht") || said.contains("Input fehlt"), "{said}");
        std::thread::sleep(Duration::from_millis(700));
        homes[0].ask("generate 1");
        same_height(&homes);
        if said.contains("Eingereicht") {
            closed += 1;
            side.wait("wird auf der Kette ausgezahlt");
        }
    }
    assert!(closed >= 2);
    for _ in 0..26 {
        std::thread::sleep(Duration::from_millis(1_200));
        homes[0].ask("generate 1");
        same_height(&homes);
    }
    for _ in 0..closed {
        side.wait("ausgezahlt und geschlossen");
    }
    assert_eq!(homes[1].has() - had, 500_000_000);
    side.quit();
    two.quit();
}

/// Schließt der Vermittler den Kanal, solange das Gerät weg ist, liegt das Geld schon auf
/// der Kette. Dann bleibt vom alten Kanal nichts zurück.
#[test]
fn a_channel_closed_meanwhile_is_paid_out() {
    let host = Home::new("gone-host", &[]);
    let (a, words) = with_words("gone-a", &[host.addr()]);
    let mut homes = vec![host, a];
    for n in [1, 0] {
        homes[n].ask("generate 6");
        same_height(&homes);
    }
    homes[0].ask("generate 6");
    same_height(&homes);
    let host = homes[0].start_as(true);
    let code = host_code(&host);
    let side = homes[1].start();
    side.type_in(&format!("open {code} 3"));
    side.wait("Einzahlung verschickt");
    // Die Einzahlung muss erst bei der anderen Node ankommen.
    std::thread::sleep(Duration::from_millis(700));
    homes[0].ask("generate 11");
    same_height(&homes);
    side.wait("offen");
    side.quit();
    let kept = homes[0].records("safe");
    assert_eq!(kept.len(), 1);
    let had = homes[1].has();
    homes.pop();
    host.type_in("close-alone");
    host.wait("Eingereicht");
    homes.push(Home::from_words("gone-b", &words, &[homes[0].addr()]));
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(1_200));
        homes[0].ask("generate 1");
        same_height(&homes);
    }
    host.wait("wird auf der Kette ausgezahlt");
    // Selbst mit dem alten Päckchen bleibt alles richtig.
    host.quit();
    homes[0].put(&kept);
    let host = homes[0].start_as(true);
    let side = homes[1].start();
    side.type_in(&format!("find {code}"));
    side.wait("zurückgeholt: 1");
    side.wait("wird auf der Kette ausgezahlt");
    for _ in 0..16 {
        std::thread::sleep(Duration::from_millis(1_200));
        homes[0].ask("generate 1");
        same_height(&homes);
    }
    side.wait("ausgezahlt und geschlossen");
    assert_eq!(homes[1].has() - had, 300_000_000);
    side.quit();
    host.quit();
}

/// Vermittler und Kunde mit etwas Guthaben, und die Oberfläche des Kunden.
fn customer(name: &str, blocks: u64) -> (Vec<Home>, Side, String, Desk) {
    let host = Home::new(&format!("{name}-host"), &[]);
    let a = Home::new(&format!("{name}-a"), &[host.addr()]);
    let homes = vec![host, a];
    for (n, blocks) in [(0, 20), (1, blocks), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let side = homes[0].start_as(true);
    let code = host_code(&side);
    let desk = desk_of(&homes[1], &code);
    (homes, side, code, desk)
}

/// Eine Zeile aus dem Stand der App: `balance` oder `instant`, als Zahlen.
fn numbers(desk: &Desk, name: &str) -> Vec<u64> {
    let view = desk.line("view").unwrap().unwrap();
    let line = view.lines().find_map(|l| l.strip_prefix(name)).unwrap().to_string();
    line.split(' ').filter_map(|w| w.parse().ok()).collect()
}

/// Alles, was dem Kunden gehört, wo immer es gerade liegt.
fn owned(desk: &Desk) -> u64 {
    numbers(desk, "balance").iter().sum::<u64>() + numbers(desk, "instant")[..3].iter().sum::<u64>()
}

fn can_receive(desk: &Desk) -> bool {
    quick(desk).0 == "ready" && numbers(desk, "instant")[3] > 0
}

/// Lädt ein Viertel von allem auf und liefert, wie viel das ist.
fn fill(desk: &Desk) -> u64 {
    let units = (numbers(desk, "balance")[0] / 4).min(2_000_000_000);
    desk.line(&load(units)).unwrap().unwrap();
    units
}

fn load(units: u64) -> String {
    format!("instant-load {}.{:08} off {}", units / 100_000_000, units % 100_000_000, hex::encode(PASSWORD))
}

/// Zeile `run` aus dem Stand der App.
fn run_line(desk: &Desk) -> Vec<String> {
    let view = desk.line("view").unwrap().unwrap();
    view.lines().find_map(|l| l.strip_prefix("run ")).unwrap().split(' ').map(Into::into).collect()
}

/// Was die App zeigt: Tresor, Marble Run und was dazwischen unterwegs ist.
fn shown(desk: &Desk) -> [u64; 3] {
    let run = run_line(desk);
    [0, 1, 2].map(|n| run[n].parse().unwrap())
}

fn mine(homes: &[Home], blocks: usize) {
    for _ in 0..blocks {
        homes[0].ask("generate 1");
        same_height(homes);
        std::thread::sleep(Duration::from_millis(1_100));
    }
}

/// Geld wandert nur, wenn der Mensch es sagt, und genau so viel. Die App zeigt währenddessen nie einen Umweg:
/// weder den großen neuen Kanal noch den alten, der gleich schließt.
#[test]
fn money_moves_only_when_told() {
    const M: u64 = 100_000_000;
    let (homes, side, _, desk) = customer("told", 4);
    let password = hex::encode(PASSWORD);
    let line = |l: &str| desk.line(l).unwrap();
    assert_eq!(quick(&desk).0, "off", "eine unbenutzte Wallet fragt nicht nach dem Passwort");
    line(&format!("unlock {password}")).unwrap();
    mine(&homes, 4);
    let all = shown(&desk)[0];
    assert_eq!((quick(&desk).0.as_str(), shown(&desk)), ("empty", [all, 0, 0]), "von selbst geschieht nichts");
    for (units, why) in [(M / 2, "mindestens 1 Marble"), (26 * M, "vorerst nicht"), (all, "nicht verfügbar")] {
        assert!(line(&load(units)).unwrap_err().contains(why), "{units}");
    }

    // Aufladen, und noch einmal dazu. Während des zweiten Mals geht das Bezahlen weiter.
    let near = |[vault, inside, moving]: [u64; 3], want: [u64; 3]| vault.abs_diff(want[0]) < 200_000 && inside.abs_diff(want[1]) < 100_000 && moving == want[2];
    line(&load(3 * M)).unwrap();
    // Ein zweiter Auftrag wartet, und bis er beginnt, lässt er sich zurücknehmen.
    line(&load(M)).unwrap();
    line("instant-undo").unwrap();
    let calm = |desk: &Desk| shown(desk)[2] == 0;
    mine_until(&homes, "die erste Ladung", || calm(&desk) || { assert!(near(shown(&desk), [all - 3 * M, 0, 3 * M]), "{:?}", run_line(&desk)); false });
    assert!(near(shown(&desk), [all - 3 * M, 3 * M, 0]), "{:?}", run_line(&desk));
    line(&load(2 * M)).unwrap();
    mine_until(&homes, "die zweite Ladung", || calm(&desk) || {
        assert_eq!(quick(&desk).0, "ready", "ohne Pause");
        let [vault, inside, moving] = shown(&desk);
        // Zum Schluss ist der neue Kanal schon da, nur der alte schließt noch.
        assert!(near([vault, inside, moving], [all - 5 * M, 3 * M, 2 * M]) || near([vault + moving, inside, 0], [all - 5 * M, 5 * M, 0]) || near([vault, inside, 0], [all - 5 * M, 5 * M, 0]), "{:?}", run_line(&desk));
        false
    });
    assert!(near(shown(&desk), [all - 5 * M, 5 * M, 0]), "{:?}", run_line(&desk));

    // Fast alles ausgeben: Niemand lädt nach.
    let bill = request(&side, "3.9");
    assert_eq!(line(&format!("pay {bill} {password}")).unwrap(), "paid");
    mine(&homes, 35);
    assert!(near(shown(&desk), [all - 5 * M, 110_000_000, 0]), "{:?}", run_line(&desk));

    // Im Tresor liegt weniger als der neue Kanal braucht: Dann schließt der alte zuerst.
    let to = homes[0].ask("address");
    let rest = shown(&desk)[0] - 250_000_000;
    line(&format!("send {to} {}.{:08} {password}", rest / M, rest % M)).unwrap();
    mine(&homes, 2);
    line(&load(2 * M)).unwrap();
    mine_until(&homes, "die dritte Ladung", || calm(&desk));
    assert!(near(shown(&desk), [50_000_000, 310_000_000, 0]), "{:?}", run_line(&desk));

    // Einen Teil auszahlen, dann bliebe zu wenig, also alles.
    line(&format!("instant-unload 1.5 {password}")).unwrap();
    assert_eq!(run_line(&desk)[3], "down");
    mine_until(&homes, "der eine Teil", || calm(&desk));
    assert!(near(shown(&desk), [2 * M, 160_000_000, 0]), "{:?}", run_line(&desk));
    line(&format!("instant-unload 1 {password}")).unwrap();
    mine_until(&homes, "der Rest", || quick(&desk).0 == "off");
    assert!(near(shown(&desk), [360_000_000, 0, 0]), "{:?}", run_line(&desk));

    drop(desk);
    side.quit();
}

/// Neu gestartet mitten im Auftrag geht er weiter, egal an welcher Stelle, und niemand lädt doppelt auf.
#[test]
fn an_order_survives_a_restart() {
    const M: u64 = 100_000_000;
    let (homes, side, code, mut desk) = customer("again", 4);
    let password = hex::encode(PASSWORD);
    desk.line(&format!("unlock {password}")).unwrap().unwrap();
    mine(&homes, 4);
    let all = shown(&desk)[0];
    // Dazwischen liegen: noch kein Anruf, Vertrag angefragt, zugesagt, Einzahlung verschickt.
    for pause in [20, 200, 350, 500, 700] {
        desk.line(&load(M)).unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(pause));
        drop(desk);
        desk = desk_of(&homes[1], &code);
        desk.line(&format!("unlock {password}")).unwrap().unwrap();
        assert_eq!(shown(&desk)[2], M);
        mine_until(&homes, "der Auftrag nach dem Neustart", || shown(&desk)[2] == 0);
        let [vault, inside, _] = shown(&desk);
        assert!(inside == M && (vault + inside).abs_diff(all) < 200_000, "nach {pause} ms: {:?}", run_line(&desk));
        desk.line(&format!("instant-unload all {password}")).unwrap().unwrap();
        mine_until(&homes, "der leere Marble Run", || quick(&desk).0 == "off");
    }
    drop(desk);
    side.quit();
}

/// Meldet sich niemand, bleibt das Geld, wo es ist, und die App sagt es.
#[test]
fn loading_without_a_host_gives_up() {
    let (homes, side, _, desk) = customer("nobody", 4);
    side.quit();
    let all = numbers(&desk, "balance")[0];
    fill(&desk);
    mine_until(&homes, "die Absage", || run_line(&desk)[7] == "failed");
    assert_eq!(shown(&desk)[1..], [0, 0]);
    assert_eq!(numbers(&desk, "balance")[0], all);
    // Ist er wieder da, geht es mit dem nächsten Versuch.
    let side = homes[0].start_as(true);
    fill(&desk);
    mine_until(&homes, "der zweite Versuch", || quick(&desk).0 == "ready");
    assert_eq!(run_line(&desk)[7], "-");
    drop(desk);
    side.quit();
}

/// Wer dreißig Tage nicht kommt, dessen Geld liegt danach auf seiner Adresse, ganz ohne ihn. Wer nur kurz weg war,
/// merkt nichts.
#[test]
fn a_host_pays_out_who_never_returns() {
    let (homes, side, code, mut all) = crowd("quiet", 2, 30);
    let own = |n: usize, s: &Service| homes[n + 1].has() + number(s, "balance") + number(s, "opening") + number(s, "closing");
    let bill = all[1].bill(50_000_000).unwrap();
    assert_eq!(all[0].pay(&bill, 50_000_000, true).unwrap(), "paid");
    std::thread::sleep(Duration::from_millis(1_500));
    let had = own(0, &all[0]);
    let quiet = all.remove(0);
    drop(quiet);
    for _ in 0..12 {
        homes[0].ask("generate 6");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(400));
    }
    // Dazwischen einmal kurz da: Die Zeit beginnt von vorn.
    let back = homes[1].serve();
    back.keep(std::slice::from_ref(&code)).unwrap();
    wait_until("den Kunden", || value(&back, "state") == "ready");
    mine(&homes, 1);
    drop(back);
    for _ in 0..12 {
        homes[0].ask("generate 6");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(400));
    }
    assert!(homes[1].has() + 100_000_000 < had, "noch nicht");
    mine_until(&homes, "die Auszahlung", || homes[1].has().abs_diff(had) < 500_000);
    side.wait("meldet sich lange nicht mehr");
    assert_eq!(value(&all[0], "state"), "ready");
    drop(all);
    side.quit();
}

/// Mit dem Schalter lädt Marble Run von selbst nach, und bezahlen geht dabei ohne Pause weiter.
#[test]
fn the_pocket_fills_itself() {
    let (homes, side, _, desk) = customer("pocket", 4);
    let line = |l: &str| desk.line(l).unwrap();
    let all = owned(&desk);
    fill(&desk);
    line("instant-auto on").unwrap();
    mine_until(&homes, "zwei Kanäle", || can_receive(&desk));
    let put_in = quick(&desk).1;
    assert!(put_in.abs_diff(all / 4) < 10, "{put_in} von {all}");
    assert!(all.abs_diff(owned(&desk)) < 60_000, "nur Netzgebühr und Reserve fehlen: {all} {}", desk.line("view").unwrap().unwrap());

    // Fast alles ausgeben. Die Zeile im Verlauf sagt nichts von Kanälen.
    let bill = request(&side, "5.5");
    assert!(line(&format!("check-pay {bill}")).unwrap().ends_with(" 0"), "direkt an den Vermittler kostet nichts");
    assert_eq!(line(&format!("pay {bill} {}", hex::encode(PASSWORD))).unwrap(), "paid");
    let view = line("view").unwrap();
    assert!(view.contains("\nmove self ") && !view.contains("\nentry self ") && view.matches("\nentry out ").count() == 1, "keine Zahlung: {view}");
    let left = quick(&desk).1;
    assert!(left < put_in / 4);
    let before = owned(&desk);
    mine_until(&homes, "der Tausch", || {
        assert_eq!(quick(&desk).0, "ready", "ohne Pause");
        quick(&desk).1 > put_in / 2
    });
    mine_until(&homes, "das Ende des alten", || can_receive(&desk) && numbers(&desk, "instant")[1..3] == [0, 0]);
    assert!(before.abs_diff(owned(&desk)) < 120_000, "{before} {}", owned(&desk));
    // Danach ist Ruhe.
    let calm = homes[1].has();
    for _ in 0..4 {
        homes[0].ask("generate 1");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_100));
    }
    assert_eq!(homes[1].has(), calm);
    let bill = request(&side, "0.5");
    assert_eq!(line(&format!("pay {bill}")).unwrap(), "paid");
    drop(desk);
    side.quit();
}

/// Zwei Vermittler: Der größte Teil liegt bei einem, eine Reserve beim anderen, und jeder bewacht
/// den Kanal beim anderen. Verschwindet der große für immer, geht das Bezahlen ohne Pause
/// weiter, der andere wird aufgefüllt, und das Geld kommt ohne den verschwundenen zurück.
#[test]
fn one_host_may_vanish() {
    let mut homes = vec![Home::new("pair-0", &[])];
    homes.push(Home::new("pair-1", &[homes[0].addr()]));
    homes.push(Home::new("pair-a", &[homes[0].addr(), homes[1].addr()]));
    for (n, blocks) in [(0, 20), (1, 20), (2, 6), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let mut sides: Vec<_> = homes[..2].iter().map(|h| h.start_as(true)).collect();
    let codes: Vec<_> = sides.iter().map(host_code).collect();
    let desk = Desk::new(homes[2].dir.clone(), Params::regtest(), Links::default(), codes, true, Arc::new(homes[2].way()));
    let all = owned(&desk);
    fill(&desk);
    desk.line("instant-auto on").unwrap().unwrap();
    mine_until(&homes, "beide", || quick(&desk).1.abs_diff(all / 4) < 20_000 && can_receive(&desk));
    let put_in = |side: &Side| side.wait("Gegenseite zahlt").split(' ').nth(4).unwrap().replace('.', "").parse::<u64>().unwrap();
    let amounts: Vec<_> = sides.iter().map(put_in).collect();
    let big = usize::from(amounts[1] > amounts[0]);
    assert!(amounts[big].abs_diff(4 * amounts[1 - big]) < 20_000, "{amounts:?}");
    let watched = |home: &Home| !home.records("watched").is_empty();
    wait_until("beide Wächter", || homes[..2].iter().all(watched));

    let gone = sides.remove(big);
    let left = &sides[0];
    gone.quit();
    std::thread::sleep(Duration::from_millis(500));
    let bill = request(left, "0.1");
    assert_eq!(desk.line(&format!("pay {bill}")).unwrap().unwrap(), "paid", "ohne Pause");
    // Nach drei vergeblichen Anrufen zählen die Blöcke.
    std::thread::sleep(Duration::from_secs(12));
    let before = owned(&desk);
    mine_until(&homes, "der Ersatz", || {
        assert_eq!(quick(&desk).0, "ready", "ohne Pause");
        numbers(&desk, "instant")[1] > amounts[big] / 2
    });
    assert!(put_in(left) > amounts[big] / 2);
    mine_until(&homes, "das Geld vom verschwundenen", || homes[2].has() > all * 7 / 10 && numbers(&desk, "instant")[1..3] == [0, 0]);
    assert!(before.abs_diff(owned(&desk)) < 250_000, "{before} {}", owned(&desk));
    let bill = request(left, "0.9");
    assert_eq!(desk.line(&format!("pay {bill}")).unwrap().unwrap(), "paid");
    drop(desk);
    sides.remove(0).quit();
}

/// Wer viel empfängt, bei dem passt irgendwann nichts mehr hinein. Dann schafft das
/// Portemonnaie von selbst neuen Platz, auch wenn der Vermittler weniger beilegt als er.
#[test]
fn a_full_pocket_makes_room_again() {
    let (homes, side, _, desk) = customer("room", 16);
    fill(&desk);
    desk.line("instant-auto on").unwrap().unwrap();
    mine_until(&homes, "zwei Kanäle", || can_receive(&desk));
    let (before, room, ready) = (owned(&desk), numbers(&desk, "instant")[3], quick(&desk).1);
    assert!(room < ready * 4 / 5, "der Vermittler legt nur einen Teil bei: {room} von {ready}");
    let paid = room * 96 / 100;
    let bill = desk.line(&format!("bill {}.{:08}", paid / 100_000_000, paid % 100_000_000)).unwrap().unwrap();
    side.type_in(&format!("pay {bill}"));
    side.wait("Bezahlt");
    wait_until("das Geld", || quick(&desk).1 > ready + paid / 2);
    assert!(numbers(&desk, "instant")[3] < room / 10);
    // Der neue Platz ist um mindestens ein Viertel größer als das, was dorthin umzieht.
    mine_until(&homes, "neuen Platz", || {
        assert_eq!(quick(&desk).0, "ready", "ohne Pause");
        numbers(&desk, "instant")[3] > paid / 5
    });
    mine_until(&homes, "das Ende des alten", || can_receive(&desk) && numbers(&desk, "instant")[1..3] == [0, 0]);
    assert!((before + paid).abs_diff(owned(&desk)) < 120_000, "{before} {paid} {}", owned(&desk));
    drop(desk);
    side.quit();
}

/// Ein einziges Guthaben: Wer fast alles ausgibt, muss nichts selbst zusammenlegen.
#[test]
fn a_large_payment_takes_everything() {
    let (homes, side, _, desk) = customer("large", 4);
    let password = hex::encode(PASSWORD);
    fill(&desk);
    mine_until(&homes, "zwei Kanäle", || can_receive(&desk));
    let to = homes[0].ask("address");
    let (chain, all) = (homes[1].has(), owned(&desk));
    let check = |units: u64| desk.line(&format!("check-pay {to} {}.{:08}", units / 100_000_000, units % 100_000_000)).unwrap();
    let small = check(100_000_000).unwrap();
    assert!(small.starts_with("address 100000000 chain:") && small.ends_with(" bill"), "{small}");
    // Samt Maut muss es in den Kanal passen.
    let inside = quick(&desk).1;
    assert!(!check(inside).unwrap().ends_with(" bill") && check(inside - inside / 1_000).unwrap().ends_with(" bill"));
    assert_eq!(check(chain).unwrap(), format!("address {chain} collect"), "für die Gebühr bliebe nichts");
    let units = chain + 100_000_000;
    assert_eq!(check(units).unwrap(), format!("address {units} collect"));
    assert!(check(all + 1).unwrap_err().contains("nicht verfügbar"));
    let amount = format!("{}.{:08}", units / 100_000_000, units % 100_000_000);
    std::thread::scope(|s| {
        let sent = s.spawn(|| desk.line(&format!("send {to} {amount} {password}")).unwrap());
        std::thread::sleep(Duration::from_secs(3));
        assert!(!sent.is_finished(), "wartet auf den Block");
        homes[0].ask("generate 1");
        same_height(&homes);
        sent.join().unwrap().unwrap();
    });
    let view = desk.line("view").unwrap().unwrap();
    assert!(view.contains(&format!("wait out {units} ")), "{view}");
    // Wird die App vorher beendet, ist nichts bezahlt.
    desk.stop();
    drop(desk);
    side.quit();
}

/// Ausschalten zahlt alles aus, auch wenn der Vermittler nie wieder antwortet. Danach fragt
/// die App nicht mehr nach dem Passwort, und es entsteht nichts Neues.
#[test]
fn switching_off_works_without_the_host() {
    let (homes, side, code, desk) = customer("off", 4);
    let password = hex::encode(PASSWORD);
    fill(&desk);
    mine_until(&homes, "zwei Kanäle", || can_receive(&desk));
    side.quit();
    wait_until("die Trennung", || quick(&desk).0 == "offline");
    let all = owned(&desk);
    assert!(desk.line("instant-unload all 00").unwrap().is_err());
    desk.line(&format!("instant-unload all {password}")).unwrap().unwrap();
    assert_eq!(quick(&desk).0, "closing");
    // Ein Neustart mittendrin ändert nichts.
    drop(desk);
    let desk = desk_of(&homes[1], &code);
    assert_eq!(quick(&desk).0, "locked");
    desk.line(&format!("unlock {password}")).unwrap().unwrap();
    std::thread::sleep(Duration::from_secs(62));
    mine_until(&homes, "die Auszahlung", || quick(&desk).0 == "off");
    assert_eq!(homes[1].has(), all, "auf den letzten Krümel");
    drop(desk);
    let desk = desk_of(&homes[1], &code);
    assert_eq!(quick(&desk).0, "off");
    fill(&desk);
    wait_until("ein neuer Anlauf", || quick(&desk).0 == "opening");
}

/// Ist der Schalter nicht lesbar, wissen wir nicht, was der Mensch wollte. Dann zahlt Marbles
/// nichts ein, auch nicht nebenbei beim Senden.
#[test]
fn an_unreadable_switch_moves_no_money() {
    let (homes, side, code, desk) = customer("switch", 4);
    let password = hex::encode(PASSWORD);
    let switch = homes[1].dir.join("instant/off");
    std::fs::create_dir_all(&switch).unwrap();
    let to = homes[0].ask("address");
    desk.line(&format!("send {to} 0.1 {password}")).unwrap().unwrap();
    for line in [format!("unlock {password}"), load(200_000_000)] {
        // Wer schon entsperrt hat, merkt es erst beim Aufladen.
        if let Err(why) = desk.line(&line).unwrap() {
            assert!(why.contains("nicht lesbar") || why.contains("nicht aufladen"), "{why}");
        } else {
            assert!(line.starts_with("unlock"));
        }
        for _ in 0..3 {
            homes[1].ask("generate 1");
            same_height(&homes);
            std::thread::sleep(Duration::from_millis(1_200));
            assert_eq!(numbers(&desk, "instant")[..3], [0; 3]);
        }
    }
    assert!(!desk.line("view").unwrap().unwrap().contains("\nown "), "nichts eingezahlt");
    std::fs::remove_dir(&switch).unwrap();
    // Neu gestartet, mit einem lesbaren Schalter.
    drop(desk);
    let desk = desk_of(&homes[1], &code);
    fill(&desk);
    mine_until(&homes, "der Kanal", || quick(&desk).0 == "ready");
    drop(desk);
    side.quit();
}

/// Kann der Vermittler das Päckchen gerade nicht lesen, ist die Suche nicht vorbei, auch nicht
/// nach einem Neustart, und niemand legt etwas darüber. Aber sie dauert nicht ewig.
#[test]
fn an_unreadable_parcel_is_asked_for_again() {
    let host = Home::new("parcel-host", &[]);
    let (a, words) = with_words("parcel-a", &[host.addr()]);
    let mut homes = vec![host, a];
    for (n, blocks) in [(0, 20), (1, 6), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let mut side = homes[0].start_as(true);
    let code = host_code(&side);
    let on = format!("unlock {}", hex::encode(PASSWORD));
    let desk = desk_of(&homes[1], &code);
    fill(&desk);
    mine_until(&homes, "zwei Kanäle", || can_receive(&desk));
    std::thread::sleep(Duration::from_millis(500));
    let (_, had) = quick(&desk);
    drop(desk);
    let (kept, good) = homes[0].records("safe").remove(0);
    // Der Vermittler ist kurz weg, und danach liegt bei ihm etwas anderes.
    let swap = |homes: &[Home], side: Side, data: &[u8]| {
        side.quit();
        homes[0].put(&[(kept.clone(), data.to_vec())]);
        homes[0].start_as(true)
    };

    let restore = |homes: &mut Vec<Home>, name: &str| {
        homes.truncate(1);
        homes.push(Home::from_words(name, &words, &[homes[0].addr()]));
        same_height(homes);
        homes[1].dir.join("instant/search")
    };
    let marker = restore(&mut homes, "parcel-b");
    // Erst kann der Vermittler nicht lesen, dann kommt etwas Verdorbenes an.
    side = swap(&homes, side, &[]);
    let desk = desk_of(&homes[1], &code);
    desk.line(&on).unwrap().unwrap();
    side.wait("Das Päckchen dieses Kunden ist nicht lesbar");
    let mut bad = good.clone();
    *bad.last_mut().unwrap() ^= 1;
    side = swap(&homes, side, &bad);
    // Auch wenn neue Blöcke zum Auffüllen einladen.
    for _ in 0..4 {
        homes[0].ask("generate 1");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_500));
        assert_eq!(quick(&desk), ("searching".into(), 0));
    }
    assert!(marker.exists());
    drop(desk);
    assert_eq!(homes[0].records("safe")[0].1, bad, "nichts darüber gelegt");

    side = swap(&homes, side, &good);
    let desk = desk_of(&homes[1], &code);
    assert_eq!(quick(&desk).0, "locked");
    desk.line(&on).unwrap().unwrap();
    wait_until("das alte Guthaben", || quick(&desk) == ("ready".into(), had));
    wait_until("das Ende der Suche", || !marker.exists());
    drop(desk);

    // Bleibt es verdorben, hört das Warten irgendwann auf.
    let marker = restore(&mut homes, "parcel-c");
    side = swap(&homes, side, &bad);
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
    std::fs::File::options().write(true).open(&marker).unwrap().set_modified(old).unwrap();
    let desk = desk_of(&homes[1], &code);
    desk.line(&on).unwrap().unwrap();
    wait_until("das Ende der Suche", || !marker.exists());
    drop(desk);
    side.quit();
}

fn two_customers(name: &str) -> (Vec<Home>, Side, String, Desk, Service) {
    let host = Home::new(&format!("{name}-host"), &[]);
    let a = Home::new(&format!("{name}-a"), &[host.addr()]);
    let b = Home::new(&format!("{name}-b"), &[host.addr()]);
    let homes = vec![host, a, b];
    for (home, blocks) in homes.iter().zip([20, 4, 4]) {
        home.ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    homes[0].ask("generate 6");
    same_height(&homes);
    let side = homes[0].start_as(true);
    let code = host_code(&side);
    let desk = desk_of(&homes[1], &code);
    fill(&desk);
    let b = homes[2].serve();
    b.keep(std::slice::from_ref(&code)).unwrap();
    b.load(homes[2].has() / 4).unwrap();
    mine_until(&homes, "Kanäle", || can_receive(&desk) && number(&b, "receive") > 100_000_000);
    (homes, side, code, desk, b)
}

/// Vermittler und Kunden, alle verbunden, mit offenen Kanälen in beide Richtungen.
fn crowd(name: &str, count: usize, rich: u64) -> (Vec<Home>, Side, String, Vec<Service>) {
    crowd_with(name, count, rich, 4)
}

/// `own`: So viele Blöcke hat jeder Kunde selbst gefunden.
fn crowd_with(name: &str, count: usize, rich: u64, own: u64) -> (Vec<Home>, Side, String, Vec<Service>) {
    let mut homes = vec![Home::new(&format!("{name}-host"), &[])];
    let host = homes[0].addr();
    homes.extend((0..count).map(|n| Home::new(&format!("{name}-{n}"), &[host])));
    for (n, home) in homes.iter().enumerate() {
        home.ask(&format!("generate {}", if n == 0 { rich } else { own }));
        same_height(&homes);
    }
    homes[0].ask("generate 6");
    same_height(&homes);
    let side = homes[0].start_as(true);
    let code = host_code(&side);
    let all: Vec<_> = homes[1..].iter().map(Home::serve).collect();
    for (home, s) in homes[1..].iter().zip(&all) {
        s.keep(std::slice::from_ref(&code)).unwrap();
        s.load((home.has() / 4).min(2_000_000_000)).unwrap();
    }
    mine_until(&homes, "alle Kanäle", || all.iter().all(|s| value(s, "state") == "ready" && number(s, "receive") > 100_000_000));
    (homes, side, code, all)
}

fn teams(home: &Home) -> usize {
    home.records("team").len()
}

/// Vier Kunden kommen zusammen und teilen sich eine Einzahlung des Vermittlers. Einer kommt mit neuem
/// Programm wieder, einer geht ohne den Vermittler, der Rest zieht um, und alles räumt sich auf.
#[test]
fn customers_share_one_deposit() {
    let (homes, side, code, mut all) = crowd("team", 4, 30);
    // Wer erst ein paar Blöcke später kommt, sitzt in der nächsten Gruppe. Auf einem beschäftigten Rechner sind das mehr.
    let groups = teams(&homes[0]);
    assert!((1..=3).contains(&groups), "{groups} Einzahlungen für vier");
    let had: Vec<_> = all.iter().map(|s| number(s, "balance")).collect();
    for (from, to) in [(0, 1), (1, 2), (2, 3), (3, 0), (1, 3)] {
        let bill = all[to].bill(50_000_000).unwrap();
        assert_eq!(all[from].pay(&bill, 50_000_000, true).unwrap(), "paid", "{from} an {to}");
    }
    // Der Vermittler startet neu, dann ein Kunde. Alles ist noch da.
    std::thread::sleep(Duration::from_millis(500));
    let now = |all: &[Service]| all.iter().map(|s| number(s, "balance")).collect::<Vec<_>>();
    let before = now(&all);
    assert!(before.iter().zip(&had).all(|(now, had)| now.abs_diff(*had) <= 100_050_000));
    side.quit();
    let side = homes[0].start_as(true);
    drop(all.pop());
    all.push(homes[4].serve());
    all[3].keep(std::slice::from_ref(&code)).unwrap();
    wait_until("alle wieder da", || all.iter().all(|s| value(s, "state") == "ready" && number(s, "near") == number(s, "balance")));
    assert_eq!((now(&all), teams(&homes[0])), (before.clone(), groups));
    let bill = all[3].bill(20_000_000).unwrap();
    assert_eq!(all[0].pay(&bill, 20_000_000, true).unwrap(), "paid");
    std::thread::sleep(Duration::from_millis(500));

    // Drei schalten aus. Ihre Plätze ziehen in den eigenen Kanal um oder werden geräumt.
    let own = |n: usize| homes[n + 1].has() + number(&all[n], "balance") + number(&all[n], "opening") + number(&all[n], "closing");
    let rich: Vec<_> = (0..4).map(own).collect();
    all[..3].iter().for_each(|s| drop(s.turn_off().unwrap()));
    mine_until(&homes, "drei Auszahlungen", || all[..3].iter().all(|s| value(s, "state") == "off"));
    for n in 0..3 {
        assert!(homes[n + 1].has().abs_diff(rich[n]) < 200_000, "{n}: {} statt {}", homes[n + 1].has(), rich[n]);
    }
    // Der Vierte merkt davon nichts, auch wenn ein anderer den Baum aufgeklappt hat.
    assert_eq!((value(&all[3], "state"), own(3)), ("ready".into(), rich[3]));
    all[3].turn_off().unwrap();
    mine_until(&homes, "die letzte Auszahlung", || value(&all[3], "state") == "off");
    mine_until(&homes, "das Ende der Gruppe", || teams(&homes[0]) == 0);
    drop(all);
    side.quit();
}

/// Ein Vermittler hört auf: Er schließt alles, auch bei Kunden, die gerade nicht da sind, bekommt
/// seinen Teil zurück und nimmt niemanden mehr an. Für seinen Betreiber steht da, wie weit er ist.
#[test]
fn a_host_can_stop_for_good() {
    let (homes, side, _, mut all) = crowd("stop", 3, 30);
    for (from, to) in [(0, 1), (2, 1), (1, 0)] {
        let bill = all[to].bill(60_000_000).unwrap();
        assert_eq!(all[from].pay(&bill, 60_000_000, true).unwrap(), "paid", "{from} an {to}");
    }
    // Seine letzten Belohnungen sollen vorher reif sein, sonst zählten sie als Gewinn.
    for _ in 0..6 {
        homes[3].ask("generate 1");
        same_height(&homes);
    }
    std::thread::sleep(Duration::from_millis(1_500));
    let report = || std::fs::read_to_string(homes[0].dir.join("instant/host.txt")).unwrap();
    let words = report();
    let words: Vec<_> = words.trim().split(' ').collect();
    assert_eq!((words[0], words[2]), ("open", "6"), "{words:?}");
    let inside: u64 = words[3].parse().unwrap();
    assert!(inside > 300_000_000, "{inside}");
    let (had, own) = (homes[0].has(), |n: usize| homes[n + 1].has() + number(&all[n], "balance"));
    let rich = [own(0), own(1), own(2)];
    // Einer ist gerade nicht da.
    drop(all.pop());
    side.type_in("close-all");
    side.wait("Alle Kanäle schließen");
    // So lange wartet er auf den Abwesenden, dann schließt er allein.
    let start = Instant::now();
    while !report().starts_with("closed 0 0 0") {
        assert!(start.elapsed() < Duration::from_secs(150), "{}", report());
        // Nicht beim Vermittler, sonst zählten seine Belohnungen mit.
        homes[3].ask("generate 1");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_100));
    }
    let got = homes[0].has() - had;
    assert!((inside - 500_000..=inside + 500_000).contains(&got), "{got} statt {inside}");
    assert_eq!(teams(&homes[0]), 0);
    all.push(homes[3].serve());
    mine_until(&homes, "das Geld der Kunden", || (0..3).all(|n| homes[n + 1].has() + 500_000 > rich[n]));
    (0..2).for_each(|n| assert!(homes[n + 1].has() <= rich[n] + 500_000, "{n}"));
    drop(all);
    side.quit();
}

/// Im Notfall schließt ein Vermittler alles mit den Ersatzschlüsseln, eigene Kanäle und Plätze in Gruppen. Keine
/// einzige Auszahlung braucht dafür ML-DSA, und jeder bekommt, was ihm gehört.
#[test]
fn a_host_closes_everything_with_backup_keys() {
    let (homes, side, _, all) = crowd("backup", 3, 30);
    for (from, to) in [(0, 1), (2, 1), (1, 0)] {
        let bill = all[to].bill(60_000_000).unwrap();
        assert_eq!(all[from].pay(&bill, 60_000_000, true).unwrap(), "paid", "{from} an {to}");
    }
    std::thread::sleep(Duration::from_millis(1_500));
    let own = |n: usize| homes[n + 1].has() + number(&all[n], "balance") + number(&all[n], "opening") + number(&all[n], "closing");
    let rich = [own(0), own(1), own(2)];
    let before = paid_with_backup_keys(&homes[0]).len();
    side.type_in("close-rescue");
    let text = side.wait("Ersatzschlüssel");
    let count: usize = text.rsplit(' ').next().unwrap().parse().unwrap();
    assert!(count >= 6 && !text.contains("Ohne Ersatzweg"), "{text}");
    (0..count).for_each(|_| drop(side.wait("gemeinsam geschlossen")));
    all.iter().for_each(|s| drop(s.turn_off().unwrap()));
    mine_until(&homes, "alle Auszahlungen", || all.iter().all(|s| value(s, "state") == "off"));
    for n in 0..3 {
        assert!(homes[n + 1].has().abs_diff(rich[n]) < 500_000, "{n}: {} statt {}", homes[n + 1].has(), rich[n]);
    }
    mine_until(&homes, "das Ende der Gruppen", || teams(&homes[0]) == 0);
    let paid = paid_with_backup_keys(&homes[0]);
    assert_eq!(paid[before..], vec![true; count]);
    drop(all);
    side.quit();
}

/// Der Vermittler ist weg, und zwar für immer. Ein Mitglied kommt allein aus der Gruppe heraus, mit
/// allem, was ihm gehört. Taucht er doch wieder auf, geht es für die anderen weiter wie vorher.
#[test]
fn a_member_gets_out_alone() {
    let (homes, side, code, all) = crowd("alone", 4, 30);
    for (from, to) in [(0, 1), (2, 1), (1, 3)] {
        let bill = all[to].bill(60_000_000).unwrap();
        assert_eq!(all[from].pay(&bill, 60_000_000, true).unwrap(), "paid", "{from} an {to}");
    }
    std::thread::sleep(Duration::from_millis(1_500));
    side.quit();
    wait_until("die Trennung", || value(&all[1], "state") == "offline");
    let had = homes[2].has() + number(&all[1], "balance");
    let others: Vec<_> = [0, 2, 3].map(|n| number(&all[n], "balance")).to_vec();
    all[1].turn_off().unwrap();
    std::thread::sleep(Duration::from_secs(62));
    mine_until(&homes, "die Auszahlung", || value(&all[1], "state") == "off");
    assert!(homes[2].has().abs_diff(had) < 200_000, "{} statt {had}", homes[2].has());

    let side = homes[0].start_as(true);
    wait_until("alle wieder da", || [0, 2, 3].iter().all(|n| number(&all[*n], "near") == number(&all[*n], "balance") && value(&all[*n], "state") == "ready"));
    assert_eq!([0, 2, 3].map(|n| number(&all[n], "balance")).to_vec(), others);
    let bill = all[2].bill(30_000_000).unwrap();
    assert_eq!(all[3].pay(&bill, 30_000_000, true).unwrap(), "paid");
    drop((all, code));
    side.quit();
}

/// Der Vermittler reicht für einen Platz in seiner Gruppe einen alten Stand ein, während der Kunde
/// weg ist. Der zweite Vermittler bemerkt es, obwohl er den Ort in der Kette nicht vorher kannte.
#[test]
fn a_watcher_guards_a_seat_too() {
    let first = Home::new("seat-first", &[]);
    let second = Home::new("seat-second", &[first.addr()]);
    let a = Home::new("seat-a", &[second.addr(), first.addr()]);
    let homes = [first, second, a];
    for (n, blocks) in [(0, 20), (1, 20), (2, 16), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let (one, two) = (homes[0].start_as(true), homes[1].start_as(true));
    let codes = [host_code(&one), host_code(&two)];
    let a = homes[2].serve();
    a.keep(&codes).unwrap();
    a.load((homes[2].has() / 4).min(2_000_000_000)).unwrap();
    mine_until(&homes, "beide Vermittler", || value(&a, "state") == "ready" && teams(&homes[0]) == 1 && teams(&homes[1]) == 1 && number(&a, "opening") == 0 && number(&a, "receive") > 200_000_000);
    std::thread::sleep(Duration::from_millis(1_500));
    // Beide Dateien des ersten, bevor etwas bezahlt ist.
    one.quit();
    let dir = homes[0].dir.join("instant");
    let old: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).filter(|p| p.is_file()).map(|p| (p.clone(), std::fs::read(&p).unwrap())).collect();
    let one = homes[0].start_as(true);
    wait_until("der erste ist zurück", || number(&a, "near") == number(&a, "balance"));
    let before = number(&a, "balance");
    let bill = a.bill(200_000_000).unwrap();
    one.type_in(&format!("pay {bill}"));
    one.wait("Bezahlt");
    wait_until("das Geld", || number(&a, "balance") == before + 200_000_000);
    // Der zweite bekommt den neuen Stand zum Bewachen.
    std::thread::sleep(Duration::from_millis(2_500));
    let had = homes[2].has() + number(&a, "balance");
    drop(a);
    one.quit();

    old.iter().for_each(|(path, data)| std::fs::write(path, data).unwrap());
    let one = homes[0].start();
    std::thread::sleep(Duration::from_millis(500));
    // Erst muss jemand den Baum aufklappen, das dauert einen Block je Ebene.
    for _ in 0..6 {
        one.type_in("close-alone");
        std::thread::sleep(Duration::from_millis(700));
        homes[1].ask("generate 1");
        same_height(&homes);
    }
    two.wait("ersetzt");
    for _ in 0..24 {
        homes[1].ask("generate 1");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(400));
    }
    let a = homes[2].serve();
    a.turn_off().unwrap();
    std::thread::sleep(Duration::from_secs(2));
    mine_until(&homes, "alles ausgezahlt", || value(&a, "state") == "off");
    assert!(homes[2].has().abs_diff(had) < 300_000, "{} statt {had}", homes[2].has());
    drop(a);
    one.quit();
    two.quit();
}

/// Ein Laden bekommt immer mehr. Sein Platz wächst mit, ohne dass er etwas tut und ohne Umweg über die
/// Kette.
#[test]
fn a_shop_grows_with_its_customers() {
    let (homes, side, _, all) = crowd("shop", 1, 130);
    let shop = &all[0];
    let (put_in, first) = (number(shop, "balance"), number(shop, "receive"));
    let (chain, mut got) = (homes[1].has(), 0);
    for round in 0..2 {
        let room = number(shop, "receive");
        let part = room * 9 / 10;
        let bill = shop.bill(part).unwrap();
        side.type_in(&format!("pay {bill}"));
        got += part;
        wait_until("das Geld", || number(shop, "balance") == put_in + got);
        // Beim Umzug darf es nie so aussehen, als fehlte Geld oder ginge in den Tresor.
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let watcher = s.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let state = shop.state().unwrap();
                    let line = |name: &str| state.lines().find_map(|l| l.strip_prefix(name)).unwrap().to_string();
                    let run = line("run ");
                    if line("balance ") != (put_in + got).to_string() || line("closing ") != "0" || !run.starts_with(&format!("{} 0 ", put_in + got)) {
                        return Some(state);
                    }
                }
                None
            });
            mine_until(&homes, "mehr Platz", || number(shop, "receive") > room / 2);
            std::thread::sleep(Duration::from_secs(2));
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(watcher.join().unwrap(), None);
        });
        assert_eq!((value(shop, "state"), number(shop, "balance")), ("ready".into(), put_in + got), "Runde {round}, erster Platz {first}");
        // Auch der Umzug des alten Guthabens in den neuen Platz ist gleich erledigt.
        std::thread::sleep(Duration::from_secs(4));
        assert_eq!(homes[1].has(), chain, "nichts ging über die Kette");
    }
    // Der alte Platz gehört wieder dem Vermittler, und er hat ihn mit einer Unterschrift geräumt.
    let files = |home: &Home| home.records("channel").len();
    assert!(files(&homes[1]) >= 4, "{}", files(&homes[1]));
    drop(all);
    side.quit();
}

/// Mitten im Umzug bricht die Verbindung ab, mal beim Vermittler, mal beim Laden, jedes Mal in einem
/// anderen Augenblick. Danach geht es weiter, und es fehlt nichts.
#[test]
fn moving_survives_interruptions() {
    let (homes, mut side, code, mut all) = crowd_with("moving", 1, 130, 2);
    let mut shop = all.pop().unwrap();
    let mut had = number(&shop, "balance");
    let own = had;
    for (round, pause) in [0, 8, 20, 45].into_iter().enumerate() {
        let room = number(&shop, "receive");
        // Er soll jedes Mal mitwachsen, und nach vier Runden immer noch unter der Grenze bleiben.
        let part = room * 17 / 20;
        side.type_in(&format!("pay {}", shop.bill(part).unwrap()));
        had += part;
        wait_until("das Geld", || number(&shop, "balance") == had);
        let chain = homes[1].has();
        // Der neue Platz ist da, gleich zieht der alte um.
        for n in 0.. {
            assert!(n < 40, "mehr Platz kam nicht, Runde {round}: {}, Vermittler {}", shop.state().unwrap(), homes[0].has());
            homes[0].ask("generate 1");
            same_height(&homes);
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(900) && number(&shop, "receive") <= room / 5 {
                std::thread::sleep(Duration::from_millis(1));
            }
            if number(&shop, "receive") > room / 5 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(pause));
        if round % 2 == 0 {
            side.quit();
            side = homes[0].start_as(true);
        } else {
            drop(shop);
            shop = homes[1].serve();
            shop.keep(std::slice::from_ref(&code)).unwrap();
        }
        let moved = || value(&shop, "state") == "ready" && (number(&shop, "balance"), number(&shop, "closing"), number(&shop, "near")) == (had, 0, had);
        let start = Instant::now();
        while !moved() {
            assert!(start.elapsed() < PATIENCE, "Umzug kam nicht, Runde {round}, {had}: {}", shop.state().unwrap());
            std::thread::sleep(Duration::from_millis(50));
        }
        let ready = start.elapsed();
        // Der neue Platz ist doppelt so groß wie das, was im alten war. Erst danach stimmt der Rest.
        while number(&shop, "receive") != had - own {
            assert!(start.elapsed() < PATIENCE, "Der alte Platz ist noch voll, Runde {round}, {had}: {}", shop.state().unwrap());
            std::thread::sleep(Duration::from_millis(50));
        }
        println!("Runde {round}: bereit nach {ready:?}, umgezogen nach {:?}", start.elapsed());
        std::thread::sleep(Duration::from_millis(500));
        let now = (number(&shop, "balance"), number(&shop, "receive"), homes[1].has());
        assert_eq!(now, (had, had - own, chain), "Runde {round}: kein Umzug wird zurückgenommen");
    }
    // Es ist wirklich da und nicht nur angezeigt.
    let mut left = had;
    for _ in 0..3 {
        let bill = request(&side, "4");
        assert_eq!(shop.pay(&bill, 400_000_000, true).unwrap(), "paid");
        // Der Empfänger ist der Vermittler selbst, das kostet nichts.
        left -= 400_000_000;
    }
    wait_until("den Rest", || number(&shop, "balance") == left);
    let own = homes[1].has() + left;
    shop.turn_off().unwrap();
    mine_until(&homes, "die Auszahlung", || value(&shop, "state") == "off");
    assert!(homes[1].has().abs_diff(own) < 200_000, "{} statt {own}", homes[1].has());
    drop(shop);
    side.quit();
}

/// Der Empfänger hat seine App zu: Kleines hebt der Vermittler auf, auch über einen Neustart, und
/// auch der Zahlende darf gehen. Kommt der Empfänger nicht, ist das Geld wieder da. Großes geht
/// gleich über die Kette.
#[test]
fn a_payment_waits_for_the_receiver() {
    let (homes, side, code, desk, b) = two_customers("away");
    let unlock = format!("unlock {}", hex::encode(PASSWORD));
    let [small, late] = [50_000_000, 30_000_000].map(|amount| b.bill(amount).unwrap());
    let big = b.bill(110_000_000).unwrap();
    let had = number(&b, "balance");
    drop(b);
    std::thread::sleep(Duration::from_millis(500));
    let answer = desk.line(&format!("pay {big} {}", hex::encode(PASSWORD))).unwrap().unwrap();
    assert_eq!(answer, "sent", "über die Kette");
    let start = Instant::now();
    assert_eq!(desk.line(&format!("pay {small}")).unwrap().unwrap(), "waits");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    let held = "\nwait out 50000000 25000 held-0 info wartet auf den Empfänger ✓";
    let view = || desk.line("view").unwrap().unwrap();
    assert!(view().contains(held), "{}", view());
    assert!(desk.line(&format!("check-pay {small}")).unwrap().unwrap_err().contains("schon bezahlt"));
    desk.stop();
    drop(desk);

    side.quit();
    let side = homes[0].start_as(true);
    let b = homes[2].serve();
    wait_until("das Geld ohne den Zahlenden", || number(&b, "balance") == had + 50_000_000);
    let desk = desk_of(&homes[1], &code);
    desk.line(&unlock).unwrap().unwrap();
    wait_until("der Verlauf", || {
        let view = desk.line("view").unwrap().unwrap();
        !view.contains(" held-") && view.contains("\nentry out ") && view.contains(" 50000000 0 quick-")
    });
    // Die Zahlung über die Kette bestätigen, damit sich danach nur noch die Kanäle bewegen.
    homes[0].ask("generate 1");
    same_height(&homes);
    drop(b);
    std::thread::sleep(Duration::from_millis(500));
    let before = quick(&desk).1;
    assert_eq!(desk.line(&format!("pay {late}")).unwrap().unwrap(), "waits");
    wait_until("die Sperre", || quick(&desk).1 == before - 30_015_000);
    mine_until(&homes, "das Geld zurück", || !desk.line("view").unwrap().unwrap().contains(" held-"));
    assert_eq!(quick(&desk).1, before);
    let b = homes[2].serve();
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(number(&b, "balance"), had + 50_000_000);
    desk.stop();
    drop((desk, b));
    side.quit();
}

/// Ein Vermittler kennt den Geheimcode vom ersten Mal und könnte das zweite behalten. Und über die
/// Kette ginge derselbe Betrag noch einmal hinaus.
#[test]
fn a_bill_is_paid_only_once() {
    let (homes, side, _, desk, b) = two_customers("once");
    let password = hex::encode(PASSWORD);
    let bill = b.bill(50_000_000).unwrap();
    let before = number(&b, "balance");
    assert!(desk.line(&format!("check-pay {bill}")).unwrap().unwrap().starts_with("bill 50000000 "));
    assert_eq!(desk.line(&format!("pay {bill} {password}")).unwrap().unwrap(), "paid");
    wait_until("das Geld", || number(&b, "balance") == before + 50_000_000);
    let left = owned(&desk);
    for line in ["check-pay", "pay"].map(|w| format!("{w} {bill}")).into_iter().chain([format!("pay {bill} {password}")]) {
        assert!(desk.line(&line).unwrap().unwrap_err().contains("schon bezahlt"), "{line}");
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!((number(&b, "balance"), owned(&desk)), (before + 50_000_000, left));
    assert!(!desk.line("view").unwrap().unwrap().lines().any(|l| l.starts_with("wait out ")));
    // Auch ein neu gestartetes Programm weiß es noch. Eine neue Rechnung geht.
    let bill = b.bill(10_000_000).unwrap();
    assert_eq!(desk.line(&format!("pay {bill}")).unwrap().unwrap(), "paid");
    desk.stop();
    drop(desk);
    let desk = desk_of(&homes[1], &host_code(&side));
    assert!(desk.line(&format!("check-pay {bill}")).unwrap().unwrap_err().contains("schon bezahlt"));
    desk.stop();
    drop((desk, b));
    side.quit();
    drop(homes);
}

/// Eine alte Kopie des Ordners weiß nur, dass eine Zahlung unterwegs war. Fehlt sie im neuesten Stand, kam sie vielleicht an:
/// Dann darf dieselbe Rechnung nicht noch einmal über die Kette hinausgehen.
#[test]
fn an_old_copy_does_not_pay_a_bill_again() {
    old_copy("oldcopy", false);
}

/// Dasselbe, wenn der Kanal inzwischen geschlossen und ausgezahlt ist.
#[test]
fn an_old_copy_of_a_closed_channel_pays_nothing_again() {
    old_copy("oldclosed", true);
}

fn old_copy(name: &str, closed: bool) {
    let (homes, side, code, desk, b) = two_customers(name);
    let password = hex::encode(PASSWORD);
    let unlock = |desk: &Desk| desk.line(&format!("unlock {password}")).unwrap().unwrap();
    let bill = b.bill(50_000_000).unwrap();
    let had = number(&b, "balance");
    drop(b);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(desk.line(&format!("pay {bill}")).unwrap().unwrap(), "waits");
    desk.stop();
    drop(desk);
    let files = ["channels.db", "paid"].map(|name| homes[1].dir.join("instant").join(name));
    let old = files.each_ref().map(|f| std::fs::read(f).unwrap());

    // Der Empfänger kommt wieder, und der Zahlende sieht, dass es ankam.
    let b = homes[2].serve();
    wait_until("das Geld", || number(&b, "balance") == had + 50_000_000);
    let desk = desk_of(&homes[1], &code);
    unlock(&desk);
    wait_until("der Verlauf", || desk.line("view").unwrap().unwrap().contains(" 50000000 0 quick-"));
    if closed {
        desk.line(&format!("instant-unload all {password}")).unwrap().unwrap();
        mine_until(&homes, "die Auszahlung", || quick(&desk).0 == "off");
    }
    desk.stop();
    drop(desk);
    let left = homes[1].has();

    files.iter().zip(&old).for_each(|(f, data)| std::fs::write(f, data).unwrap());
    let _ = std::fs::remove_file(homes[1].dir.join("instant/off"));
    let desk = desk_of(&homes[1], &code);
    unlock(&desk);
    let is_settled = || !desk.line("view").unwrap().unwrap().contains(" held-");
    if closed {
        mine_until(&homes, "das Ende des alten Kanals", is_settled);
    } else {
        wait_until("den neuesten Stand", || quick(&desk).0 == "ready" && is_settled());
    }
    std::thread::sleep(Duration::from_secs(1));
    stays_paid(&desk, &bill);
    assert_eq!((number(&b, "balance"), homes[1].has()), (had + 50_000_000, left));
    desk.stop();
    drop((desk, b));
    side.quit();
}

fn stays_paid(desk: &Desk, bill: &str) {
    for line in [format!("check-pay {bill}"), format!("pay {bill}"), format!("pay {bill} {}", hex::encode(PASSWORD))] {
        let answer = desk.line(&line).unwrap();
        assert!(answer.as_ref().is_err_and(|why| why.contains("schon bezahlt")), "{line}: {answer:?}");
    }
}

/// Dasselbe, aber den neuesten Stand bringt der Wächter. Der Vermittler kommt erst danach wieder.
#[test]
fn an_old_copy_does_not_pay_again_when_the_watcher_answers_first() {
    let mut homes = vec![Home::new("oldwatch-host", &[])];
    for name in ["guard", "a", "b"] {
        homes.push(Home::new(&format!("oldwatch-{name}"), &[homes[0].addr()]));
    }
    for (n, blocks) in [(0, 20), (1, 20), (2, 4), (3, 4), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let (host, guard) = (homes[0].start_as(true), homes[1].start_as(true));
    let codes = [host_code(&host), host_code(&guard)];
    let side = homes[2].start();
    for code in &codes {
        side.type_in(&format!("open {code} 3"));
        side.wait("Einzahlung verschickt");
        homes[0].ask("generate 1");
        same_height(&homes);
    }
    let b = homes[3].serve();
    b.keep(&codes[..1]).unwrap();
    b.load(homes[3].has() / 4).unwrap();
    mine_until(&homes, "Kanäle", || number(&b, "receive") > 100_000_000);
    side.wait("passt jetzt auf deine anderen Kanäle auf");
    side.quit();

    let open = || {
        let desk = Desk::new(homes[2].dir.clone(), Params::regtest(), Links::default(), codes.to_vec(), true, Arc::new(homes[2].way()));
        desk.line(&format!("unlock {}", hex::encode(PASSWORD))).unwrap().unwrap();
        desk
    };
    let is_waiting = |desk: &Desk| desk.line("view").unwrap().unwrap().contains(" held-");
    let desk = open();
    wait_until("beide Kanäle", || quick(&desk) == ("ready".into(), 600_000_000));
    let (bill, had) = (b.bill(50_000_000).unwrap(), number(&b, "balance"));
    drop(b);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(desk.line(&format!("pay {bill}")).unwrap().unwrap(), "waits");
    desk.stop();
    drop(desk);
    let files = ["channels.db", "paid"].map(|name| homes[2].dir.join("instant").join(name));
    let old = files.each_ref().map(|f| std::fs::read(f).unwrap());

    let b = homes[3].serve();
    wait_until("das Geld", || number(&b, "balance") == had + 50_000_000);
    let desk = open();
    wait_until("der Verlauf", || desk.line("view").unwrap().unwrap().contains(" 50000000 0 quick-"));
    // Der Wächter bekommt den neuen Stand höchstens jede Sekunde.
    std::thread::sleep(Duration::from_millis(2_500));
    desk.stop();
    drop(desk);
    host.quit();

    files.iter().zip(&old).for_each(|(f, data)| std::fs::write(f, data).unwrap());
    let desk = open();
    wait_until("den Stand vom Wächter", || !is_waiting(&desk));
    std::thread::sleep(Duration::from_secs(1));
    stays_paid(&desk, &bill);

    let host = homes[0].start_as(true);
    host.wait("verbunden");
    wait_until("den Vermittler", || quick(&desk).0 == "ready");
    std::thread::sleep(Duration::from_secs(1));
    stays_paid(&desk, &bill);
    assert_eq!(number(&b, "balance"), had + 50_000_000);
    desk.stop();
    drop((desk, b));
    host.quit();
    guard.quit();
}

/// Der Betrüger legt unter vielen Namen Unsinn zum selben Kanal beim Wächter ab und reicht dann zwei alte
/// Stände nacheinander ein. Der Wächter muss den echten trotzdem sofort finden.
#[test]
fn rubbish_does_not_blind_a_watcher() {
    let (w, a, b) = World::new("blind");
    let guard = Home::new("blind-c", &[w.a.addr()]);
    while guard.height() != w.a.height() {
        std::thread::sleep(Duration::from_millis(20));
    }
    guard.ask("generate 1");
    while w.a.height() != guard.height() {
        std::thread::sleep(Duration::from_millis(20));
    }
    w.wait_for_blocks();
    w.a.ask("generate 6");
    let c = guard.start_as(true);
    c.type_in("invite");
    let invite = c.wait("Einladung");
    b.type_in(&format!("friend {}", invite.lines().last().unwrap()));
    b.wait("passt jetzt");
    // Von diesen Bekannten kommt nachher der Unsinn.
    for _ in 0..30 {
        c.type_in("invite");
        c.wait("Einladung");
    }
    let mut a = a;
    let mut old = vec![];
    for _ in 0..2 {
        a.type_in("pay 1");
        a.wait("Bezahlt: ");
        std::thread::sleep(Duration::from_millis(300));
        a.quit();
        old.push(std::fs::read(w.a.file()).unwrap());
        a = w.a.start();
        a.wait("verbunden");
    }
    a.type_in("pay 3");
    b.wait("Erhalten: 3");
    std::thread::sleep(Duration::from_millis(1_500));
    a.quit();
    b.quit();
    c.quit();
    // a reicht nacheinander alte Stände ein.
    std::fs::write(w.a.file(), &old[0]).unwrap();
    let a = w.a.start();
    a.type_in("close-alone");
    a.wait("Eingereicht");
    a.quit();
    w.a.ask("generate 1");
    std::fs::write(w.a.file(), &old[1]).unwrap();
    let a = w.a.start();
    a.wait("nächster Schritt");
    a.quit();
    w.a.ask("generate 1");
    let count = || w.a.ask("updates 0").lines().count() - 1;
    assert_eq!(count(), 2);
    let (name, data) = guard.records("watched").remove(0);
    let (honest, place) = name.split_once('-').unwrap();
    let others = guard.records("channel").into_iter().map(|(name, _)| name.strip_suffix(".channel").unwrap().to_string()).filter(|o| o != honest);
    let rubbish: Vec<_> = others.map(|o| (format!("{o}-{place}"), [&data[..8], &[7; 60]].concat())).collect();
    assert_eq!(rubbish.len(), 30);
    guard.put(&rubbish);
    let c = guard.start_as(true);
    let mut rescued = None;
    for block in 1..=9 {
        std::thread::sleep(Duration::from_millis(1_500));
        w.a.ask("generate 1");
        w.wait_for_blocks();
        while guard.height() != w.a.height() {
            std::thread::sleep(Duration::from_millis(20));
        }
        if count() > 2 {
            rescued = Some(block);
            break;
        }
    }
    c.quit();
    assert_eq!(rescued, Some(1), "Block, nach dem der Wächter ersetzt hat");
}

#[path = "instant/blind.rs"]
mod blind;
#[path = "instant/direct.rs"]
mod direct;
#[path = "instant/dust.rs"]
mod dust;
#[path = "instant/padded.rs"]
mod padded;
#[path = "instant/while_moving.rs"]
mod while_moving;

/// „Beschleunigen“ gibt einer Zahlung eine neue Kennung. Eine Einzahlung wäre danach für den Kanal verschwunden, und das
/// Geld läge auf einer Adresse, die nur beide gemeinsam leeren können.
#[test]
fn a_deposit_cannot_be_sped_up() {
    let (homes, side, _, desk) = customer("hurry", 4);
    let password = hex::encode(PASSWORD);
    desk.line(&format!("unlock {password}")).unwrap().unwrap();
    mine(&homes, 4);
    let had = owned(&desk);
    fill(&desk);
    let waiting = |home: &Home| {
        let view = home.ask("view");
        let mut all = view.lines().filter_map(|l| l.strip_prefix("wait ")).map(|l| l.split(' ').map(str::to_string).collect::<Vec<_>>());
        all.find(|w| w[0] != "in").map(|w| w[3].clone())
    };
    // Weder die App noch der Signer dahinter lassen es zu.
    let refused = |home: &Home, id: &str| {
        let way = home.way();
        let mut node = |l: &str| way(l);
        let answer = marbles::signer::Signer { dir: &home.dir, params: &Params::regtest(), node: &mut node }.line(&format!("speedup {id} {password}")).unwrap();
        assert!(answer.as_ref().is_err_and(|why| why.contains("gehört zu Marble Run")), "{answer:?}");
        let shown = Desk::new(home.dir.clone(), Params::regtest(), Links::default(), vec![], true, Arc::new(home.way()));
        assert!(!shown.line("view").unwrap().unwrap().lines().any(|l| l.starts_with("wait ") && l.contains(id)), "wird noch angeboten");
    };
    wait_until("die Einzahlung im Verlauf", || waiting(&homes[1]).is_some());
    refused(&homes[1], &waiting(&homes[1]).unwrap());
    // Auch beim Vermittler, dessen Einzahlung für eine ganze Gruppe gilt.
    let mut seen = false;
    for _ in 0..30 {
        if let Some(id) = waiting(&homes[0]) {
            refused(&homes[0], &id);
            seen = true;
            break;
        }
        mine(&homes, 1);
        std::thread::sleep(Duration::from_millis(1_100));
    }
    assert!(seen, "der Vermittler zahlte nichts ein, der Test prüft nichts");
    mine_until(&homes, "Marble Run", || can_receive(&desk));
    assert!(owned(&desk) + 1_000_000 > had);
    drop(desk);
    side.quit();
}

// -- An eine Adresse, ohne Rechnung ------------------------------------------

/// Der lange Text, sobald der Vermittler die Karte bestätigt hat.
fn long_address(side: &Side) -> String {
    let start = Instant::now();
    loop {
        side.type_in("address");
        let text = side.wait_any(&["Adresse, hier", "Hier kommt Geld nur"]);
        if text.starts_with("Adresse, hier") {
            return text.lines().last().unwrap().into();
        }
        assert!(start.elapsed() < PATIENCE, "keine Karte bestätigt");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Blöcke, bis eine Zahlung über die Kette feststeht. Jeder braucht seinen Blick auf die Kette.
fn settle(homes: &[Home], side: &Side, part: &str) -> String {
    let start = Instant::now();
    loop {
        homes[0].ask("generate 1");
        same_height(homes);
        while let Ok(text) = side.heard.recv_timeout(Duration::from_millis(1_200)) {
            if text.contains(part) {
                return text;
            }
        }
        assert!(start.elapsed() < 2 * PATIENCE, "„{part}“ kam nicht");
    }
}

fn sends(side: &Side) -> String {
    side.type_in("sends");
    side.wait_any(&["Noch nichts gesendet", " an rmarble1"])
}

const MARBLE: u64 = 100_000_000;

#[test]
fn an_address_is_paid_at_once() {
    let (homes, sides) = line_of("direkt", 1);
    let (a, b) = (&sides[0], &sides[2]);
    let to = long_address(b);
    assert_eq!(to.len(), 178);
    let before = [total(a, 1), total(b, 1)];
    a.type_in(&format!("send {to} 1"));
    assert!(a.wait("Bezahlt").contains("Bezahlt: 1"));
    b.wait("Erhalten: 1");
    assert_eq!(total(b, 1), before[1] + MARBLE);
    // Einmal Maut, wie bei einer Rechnung.
    assert_eq!(total(a, 1), before[0] - MARBLE - MARBLE / 2_000);
    assert!(sends(a).contains("angekommen"));
    assert!(std::fs::read_to_string(homes[0].dir.join("instant/pledged")).unwrap_or_default().is_empty());
    // Dieselbe Adresse geht noch einmal, die eigene nicht.
    a.type_in(&format!("send {to} 0.5"));
    a.wait("Bezahlt: 0.5");
    b.type_in(&format!("send {to} 1"));
    b.wait("deine eigene Adresse");
    // Zu wenig für den Sofortweg: Niemand soll den Verlauf fast umsonst füllen.
    a.type_in(&format!("send {to} 0.001"));
    a.wait("Über die Kette gesendet: 0.001");
    // Päckchen bleiben keine liegen. Dass der Geheimcode in keiner Datei steht, prüft `sly`.
    assert!(homes[1].records("parcel").is_empty());
    sides.into_iter().for_each(Side::quit);
}

/// Ist der Empfänger nicht da oder will er nichts, kommt das Geld über die Kette an, und zwar einmal.
#[test]
fn who_is_away_gets_paid_on_the_chain() {
    let (homes, mut sides) = line_of("direkt-weg", 1);
    let to = long_address(&sides[2]);
    let had = homes[2].has();
    sides.pop().unwrap().quit();
    let (h, a) = (sides.pop().unwrap(), sides.pop().unwrap());
    h.wait("Verbindung getrennt");
    let before = total(&a, 1);
    a.type_in(&format!("send {to} 1"));
    a.wait("Es geht jetzt aus dem Tresor");
    a.wait("Über die Kette gesendet: 1");
    a.type_in(&format!("send {to} 1"));
    a.wait("läuft schon eine Zahlung");
    settle(&homes, &a, "Über die Kette angekommen: 1");
    assert_eq!((total(&a, 1), homes[2].has()), (before, had + MARBLE));
    assert!(sends(&a).contains("über die Kette angekommen"));

    // Jetzt ist er da, hat es aber abgeschaltet.
    let b = homes[2].start();
    b.type_in("receive off");
    b.wait("nur über die Kette");
    b.wait("verbunden");
    std::thread::sleep(Duration::from_millis(700));
    a.type_in(&format!("send {to} 2"));
    a.wait("Über die Kette gesendet: 2");
    settle(&homes, &a, "Über die Kette angekommen: 2");
    assert_eq!((total(&a, 1), homes[2].has()), (before, had + 3 * MARBLE));
    [a, h, b].into_iter().for_each(Side::quit);
}

/// Setzt den Zustand des einzigen Auftrags zurück, wie es eine alte Kopie täte.
fn turn_back(home: &Home, state: u8) {
    let words = WalletFile::open(&home.dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap();
    let cipher = XChaCha20Poly1305::new_from_slice(&words.channel_file_key()[..]).unwrap();
    let (name, data) = home.records("sending").remove(0);
    let nonce: [u8; 24] = data[..24].try_into().unwrap();
    let aad = b"marbles-sending-v1";
    let mut raw = cipher.decrypt(&nonce.into(), chacha20poly1305::aead::Payload { msg: &data[24..], aad }).unwrap();
    // Hash, Betrag, Maut, Kanal, Stand, Höhe, Zeit, laufende Nummer und „gelesen“ stehen davor.
    assert!(raw[STATE] <= 6 && raw[STATE - 1] == 0, "das Format hat sich geändert");
    raw[STATE] = state;
    let sealed = cipher.encrypt(&nonce.into(), chacha20poly1305::aead::Payload { msg: &raw, aad }).unwrap();
    home.put(&[(name, [&nonce[..], &sealed].concat())]);
}

const STATE: usize = 32 + 8 + 8 + 32 + 8 + 8 + 8 + 8 + 1;
const BACK: u8 = 2;
const PAYING: u8 = 3;

/// Der Auftrag stand auf „zurück“, da wurde der Ordner kopiert. Danach zahlte das Original über die Kette. Die Kopie darf
/// das nicht noch einmal, weder solange die Zahlung wartet noch danach.
#[test]
fn an_old_copy_cannot_pay_twice_on_the_chain() {
    let (homes, mut sides) = line_of("direkt-kopie", 1);
    let to = long_address(&sides[2]);
    let had = homes[2].has();
    sides.pop().unwrap().quit();
    let (h, a) = (sides.pop().unwrap(), sides.pop().unwrap());
    h.wait("Verbindung getrennt");
    a.type_in(&format!("send {to} 1"));
    a.wait("Über die Kette gesendet: 1");
    let id = sends(&a).split(' ').next().unwrap().to_string();
    a.quit();

    // Noch nicht bestätigt: Beide Zahlungen geben dieselbe Münze aus, also gilt höchstens eine.
    turn_back(&homes[0], BACK);
    let a = homes[0].start();
    a.type_in(&format!("send-chain {id}"));
    a.wait_any(&["gesendet", "angenommen"]);
    settle(&homes, &a, "Über die Kette angekommen: 1");
    assert_eq!(homes[2].has(), had + MARBLE);
    a.quit();

    // Tief bestätigt. Wer selbst gesendet hat, erkennt die Zahlung wieder. Wer davon nichts weiß, schickt keine zweite.
    for (state, said) in [(BACK, "ist unklar"), (PAYING, "Über die Kette angekommen: 1")] {
        turn_back(&homes[0], state);
        let a = homes[0].start();
        a.wait(said);
        a.type_in(&format!("send-chain {id}"));
        a.wait("Das geht nur, wenn das Geld sicher zurück ist");
        homes[0].ask("generate 2");
        same_height(&homes);
        assert_eq!(homes[2].has(), had + MARBLE);
        a.quit();
    }
    h.quit();
}

/// Der Zahlende stürzt ab, nachdem die Sperre gesichert ist, und der Vermittler hat noch nichts davon gehört. Danach
/// spielt er die Kopie von eben noch einmal ein: Ihr Kanal ist alt, und ob das Geld ankam, weiß sie nicht.
#[test]
fn a_lost_lock_comes_back_and_an_old_copy_of_it_stays_unclear() {
    let (homes, mut sides) = line_of("direkt-sturz", 1);
    let to = long_address(&sides[2]);
    let had = homes[2].has();
    sides.drain(..).for_each(Side::quit);
    let old: Vec<_> = homes.iter().map(|h| std::fs::read(h.file()).unwrap()).collect();

    // Der Empfänger nimmt an, sagt es aber niemandem.
    let (h, b, a) = (homes[1].start_as(true), homes[2].start_with(false, true), homes[0].start());
    (0..2).for_each(|_| drop(h.wait("verbunden")));
    std::thread::sleep(Duration::from_millis(700));
    a.type_in(&format!("send {to} 1"));
    let start = Instant::now();
    while !sends(&a).contains("unterwegs") {
        assert!(start.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(100));
    }
    // Schweigt alles, geht nichts aus dem Tresor.
    let vault = homes[0].has();
    std::thread::sleep(Duration::from_secs(3));
    assert!(sends(&a).contains(": unterwegs") && homes[0].has() == vault);
    [a, h, b].into_iter().for_each(Side::quit);
    let locked = std::fs::read(homes[0].file()).unwrap();

    // Vermittler und Empfänger wissen nichts davon.
    (1..3).for_each(|n| std::fs::write(homes[n].file(), &old[n]).unwrap());
    let (h, b, a) = (homes[1].start_as(true), homes[2].start(), homes[0].start());
    // Ohne Auftrag bei der Sperre gibt der Vermittler sie zurück. Von selbst geht nach dem Absturz nichts hinaus.
    let text = a.wait("send-chain");
    assert!(text.contains("das Geld ist zurück") && homes[0].has() == vault);
    a.type_in(text.rsplit(". ").next().unwrap().split_once(": ").unwrap().1);
    a.wait("Über die Kette gesendet: 1");
    settle(&homes, &a, "Über die Kette angekommen: 1");
    assert_eq!(homes[2].has(), had + MARBLE);
    a.quit();
    let vault = homes[0].has();

    std::fs::write(homes[0].file(), &locked).unwrap();
    let a = homes[0].start();
    a.wait("Ob 1.00000000 MRBLS ankamen, ist unklar");
    let id = sends(&a).split(' ').next().unwrap().to_string();
    a.type_in(&format!("send-chain {id}"));
    a.wait("Das geht nur, wenn das Geld sicher zurück ist");
    homes[0].ask("generate 3");
    same_height(&homes);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(homes[2].has(), had + MARBLE);
    assert!(homes[0].has() >= vault);
    [a, h, b].into_iter().for_each(Side::quit);
}

/// Der Empfänger schweigt, und der Zahlende verlässt den Kanal allein. Holt er die Sperre dort selbst zurück, ist das ein
/// Beleg. Vorher nicht.
#[test]
fn a_lock_taken_back_on_the_chain_is_proof() {
    let (mut homes, mut sides) = line_of("direkt-kette", 1);
    let to = long_address(&sides[2]);
    sides.pop().unwrap().quit();
    let b = homes[2].start_with(false, true);
    sides[1].wait("Verbindung getrennt");
    sides[1].wait("verbunden");
    std::thread::sleep(Duration::from_millis(700));
    let a = sides.remove(0);
    a.type_in(&format!("send {to} 1"));
    let start = Instant::now();
    while !sends(&a).contains(": unterwegs") {
        assert!(start.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(100));
    }
    b.quit();
    sides.pop().unwrap().quit();
    a.type_in("close-alone");
    a.wait("Eingereicht");
    // Bis die Sperre abläuft, dauert es mehrere hundert Blöcke. Allein hält niemand die Node auf.
    homes.truncate(1);
    let (start, mut step) = (Instant::now(), 2);
    let is_closed = loop {
        homes[0].ask(&format!("generate {step}"));
        if start.elapsed() > Duration::from_secs(20) {
            step = 25;
        }
        let said: Vec<_> = std::iter::from_fn(|| a.heard.recv_timeout(Duration::from_millis(1_100)).ok()).collect();
        assert!(said.iter().all(|t| !t.contains("unklar")), "{said:?}");
        // Dauerte es hier keine 45 Sekunden, weicht die Wallet gleich selbst aus.
        if let Some(at) = said.iter().position(|t| t.contains("das Geld ist zurück") || t.contains("das Geld kam zurück")) {
            break said[..at].iter().any(|t| t.contains("ausgezahlt und geschlossen"));
        }
        assert!(start.elapsed() < 4 * PATIENCE, "nie zurück: {}", sends(&a));
    };
    assert!(is_closed, "zu früh: Das steht erst fest, wenn der Kanal auf der Kette zu Ende ist");
    a.quit();
}

/// Reicht der Tresor nicht, wird nichts gesendet, und kein Kanal schließt deswegen.
#[test]
fn a_small_vault_sends_nothing_and_closes_nothing() {
    let (homes, sides) = line_of("direkt-arm", 1);
    let (a, to) = (&sides[0], long_address(&sides[2]));
    let before = (total(a, 1), homes[0].has());
    a.type_in(&format!("send {to} {}", before.1 / MARBLE + 1));
    a.wait("Nicht gesendet: Im Tresor ist dafür nicht genug");
    assert!(sends(a).contains("Noch nichts gesendet"));
    a.type_in("status");
    assert!(a.wait("Kanal").contains("offen, verbunden"));
    assert_eq!((total(a, 1), homes[0].has()), before);
    sides.into_iter().for_each(Side::quit);
}

/// Leitung zum Vermittler, die seine Antwort auf den nächsten Vorschlag verschluckt.
struct Leak {
    armed: Arc<AtomicUsize>,
}

const OPEN: usize = 0;
const ARMED: usize = 1;
const CUT: usize = 2;

impl Leak {
    /// Dieselbe Einladung, nur mit unserer Adresse darin.
    fn reroute(&self, invite: &str) -> String {
        let (at, code) = invite.split_once('#').unwrap();
        let (host, here) = (at.parse::<SocketAddr>().unwrap(), free_port());
        let (listener, armed) = (TcpListener::bind(here).unwrap(), self.armed.clone());
        std::thread::spawn(move || {
            for near in listener.incoming().flatten() {
                let Ok(far) = std::net::TcpStream::connect(host) else { continue };
                let (near2, far2, armed) = (near.try_clone().unwrap(), far.try_clone().unwrap(), armed.clone());
                std::thread::spawn(move || Self::pass(near, far, None));
                std::thread::spawn(move || Self::pass(far2, near2, Some(armed)));
            }
        });
        let secret = hex::decode(&code[..64]).unwrap();
        let here = here.to_string();
        let check = tagged_hash("marbles/invite", &[&Params::regtest().network_id.to_le_bytes(), here.as_bytes(), &secret]);
        format!("{here}#{}{}", &code[..64], hex::encode(&check.0[..4]))
    }

    fn pass(mut from: std::net::TcpStream, mut to: std::net::TcpStream, armed: Option<Arc<AtomicUsize>>) {
        use std::io::{Read, Write};
        let mut data = [0; 65_536];
        while let Ok(n) = from.read(&mut data) {
            if n == 0 || armed.as_ref().is_some_and(|a| a.load(Ordering::SeqCst) == CUT) {
                break;
            }
            // Eine Karte hat 1,3 kB, eine Zusage mit ihrer Unterschrift über 3 kB.
            if n > 2_500 && armed.as_ref().is_some_and(|a| a.compare_exchange(ARMED, CUT, Ordering::SeqCst, Ordering::SeqCst).is_ok()) {
                break;
            }
            if to.write_all(&data[..n]).is_err() {
                break;
            }
        }
        let _ = (from.shutdown(std::net::Shutdown::Both), to.shutdown(std::net::Shutdown::Both));
    }
}

/// Der Zahlende hat die Sperre vorgeschlagen, die Antwort kam nie an. Der Vermittler schließt allein, entweder mit dem Stand
/// davor oder mit dem, den nur er für gültig hält.
fn ends_without_an_answer(name: &str, before_the_lock: bool, newer: usize) {
    let leak = Leak { armed: Arc::new(AtomicUsize::new(OPEN)) };
    let (mut homes, mut sides) = line_through(name, 1, |n, invite| if n == 0 { leak.reroute(&invite) } else { invite });
    let to = long_address(&sides[2]);
    let (b, h) = (sides.pop().unwrap(), sides.pop().unwrap());
    let a = sides.pop().unwrap();
    b.quit();
    h.quit();
    let old = std::fs::read(homes[1].file()).unwrap();
    let (h, b) = (homes[1].start_as(true), homes[2].start_with(false, true));
    a.wait("verbunden");
    b.wait("verbunden");
    std::thread::sleep(Duration::from_secs(1));
    leak.armed.store(ARMED, Ordering::SeqCst);
    a.type_in(&format!("send {to} 1"));
    let start = Instant::now();
    while leak.armed.load(Ordering::SeqCst) != CUT || !sends(&a).contains(": unterwegs") {
        assert!(start.elapsed() < PATIENCE, "{}", sends(&a));
        std::thread::sleep(Duration::from_millis(50));
    }
    b.quit();
    h.quit();
    if before_the_lock {
        std::fs::write(homes[1].file(), &old).unwrap();
    }
    for _ in 0..newer {
        homes[0].ask("generate 1");
        a.type_in(&format!("send {to} 0.01 again"));
        a.wait("Über die Kette gesendet");
    }
    let vault = homes[0].has();
    let h = homes[1].start_as(true);
    let (start, mut found, mut split, mut h) = (Instant::now(), None, false, Some(h));
    while found.is_none() {
        if let Some(h) = &h {
            // Das nimmt einen Kanal nach dem anderen, und welcher zuerst kommt, ist Zufall.
            h.type_in("close-alone");
        }
        homes[0].ask(if homes.len() > 1 { "generate 2" } else { "generate 25" });
        same_height(&homes);
        while let Ok(text) = a.heard.recv_timeout(Duration::from_millis(1_100)) {
            split |= text.contains("nächster Schritt der Auszahlung");
            if ["das Geld ist zurück", "das Geld kam zurück", "ist unklar"].iter().any(|p| text.contains(p)) {
                found = Some(text);
            }
        }
        // Unter Last dauern die vielen Blöcke lange. Was in der letzten Runde kam, zählt noch.
        assert!(found.is_some() || start.elapsed() < 12 * PATIENCE, "{}", sends(&a));
        // Aufgeteilt ist es. Jetzt fehlt nur noch die Sperre, und die läuft erst nach mehreren hundert Blöcken ab.
        if split && let Some(h) = h.take() {
            h.quit();
            homes.truncate(1);
        }
    }
    let text = found.unwrap();
    assert_eq!(text.contains("unklar"), !before_the_lock, "{text}");
    if !before_the_lock {
        assert!(sends(&a).contains("ungeklärt"));
        homes[0].ask("generate 2");
        std::thread::sleep(Duration::from_millis(1_500));
        assert!(homes[0].has() >= vault, "nichts aus dem Tresor");
        // Solange niemand das weiß, wäre die nächste Zahlung dorthin eine zweite.
        a.type_in(&format!("send {to} 1"));
        a.wait("läuft schon eine Zahlung");
        a.type_in(&format!("send-drop {}", sends(&a).split(' ').next().unwrap()));
        a.wait("Verworfen");
        a.type_in(&format!("send {to} 1"));
        a.wait("Über die Kette gesendet");
    }
    a.quit();
    h.into_iter().for_each(Side::quit);
}

#[test]
fn a_channel_that_ends_before_the_lock_is_proof() {
    ends_without_an_answer("direkt-davor", true, 0);
}

#[test]
fn a_channel_that_ends_later_than_we_know_proves_nothing() {
    ends_without_an_answer("direkt-danach", false, 0);
}

/// Inzwischen sind mehr neuere erledigt, als die Wallet aufhebt. Die alte bleibt trotzdem stehen, sonst warnt niemand mehr.
#[test]
fn an_unclear_payment_is_not_forgotten() {
    ends_without_an_answer("direkt-alt", false, 52);
}

/// Alle drei gehen zu beliebigen Zeiten aus und wieder an. Jede Zahlung kommt höchstens einmal an, und was die Wallet
/// angekommen nennt, ist auch da.
#[test]
fn whatever_happens_nothing_is_paid_twice() {
    let (homes, sides) = line_of("direkt-zufall", 1);
    let to = long_address(&sides[2]);
    let start_one = |n: usize| homes[n].start_as(n == 1);
    let had = homes[2].has() + total(&sides[2], 1);
    let mut sides: Vec<_> = sides.into_iter().map(Some).collect();
    let word = std::env::var("MARBLES_DICE").unwrap_or_else(|_| std::process::id().to_string());
    println!("MARBLES_DICE={word}");
    let mut dice = u32::from_le_bytes(tagged_hash("test", &[word.as_bytes()]).0[..4].try_into().unwrap());
    let mut roll = |most: u32| {
        dice = dice.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (dice >> 16) % most
    };
    for round in 0..12u32 {
        if sides[0].is_none() {
            sides[0] = Some(start_one(0));
            std::thread::sleep(Duration::from_millis(u64::from(roll(900))));
        }
        // Lauter verschiedene Beträge, dann fällt jede doppelte in der Summe auf.
        sides[0].as_ref().unwrap().type_in(&format!("send {to} 0.{:02}{round:02} again", 10 + round));
        std::thread::sleep(Duration::from_millis(u64::from(roll(250))));
        let n = roll(3) as usize;
        match sides[n].take() {
            Some(side) => side.quit(),
            None => sides[n] = Some(start_one(n)),
        }
        if roll(3) == 0 {
            homes[0].ask("generate 1");
            same_height(&homes);
        }
    }
    let sides: Vec<_> = sides.into_iter().enumerate().map(|(n, s)| s.unwrap_or_else(|| start_one(n))).collect();
    let start = Instant::now();
    let list = loop {
        homes[0].ask("generate 1");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_200));
        let list = sends(&sides[0]);
        if !list.contains("unterwegs") {
            break list;
        }
        assert!(start.elapsed() < 3 * PATIENCE, "{list}");
    };
    let units = |l: &str| l.split(' ').nth(1).unwrap().replace('.', "").parse::<u64>().unwrap();
    let arrived: u64 = list.lines().filter(|l| l.contains("angekommen")).map(units).sum();
    assert!(!list.contains("ungeklärt"), "{list}");
    // Der Zahlende weiß es manchmal einen Augenblick früher, als es beim Empfänger verbucht ist. Zu viel darf es nie sein.
    let start = Instant::now();
    loop {
        let has = homes[2].has() + total(&sides[2], 1);
        if has == had + arrived {
            break;
        }
        sides[2].type_in("status");
        let status = sides[2].wait("  du ");
        println!("noch nicht verbucht nach {:?}: {has} statt {}\n{status}", start.elapsed(), had + arrived);
        assert!(has < had + arrived && start.elapsed() < PATIENCE, "{list}");
        std::thread::sleep(Duration::from_millis(200));
    }
    sides.into_iter().for_each(Side::quit);
}

/// Dieselbe alte Kopie, aber den neuesten Stand bringt der Wächter, und der Vermittler kommt erst danach wieder.
#[test]
fn an_address_is_not_paid_again_when_the_watcher_answers_first() {
    let mut homes = vec![Home::new("direkt-wacht-host", &[])];
    for name in ["guard", "a", "b"] {
        homes.push(Home::new(&format!("direkt-wacht-{name}"), &[homes[0].addr()]));
    }
    for (n, blocks) in [(0, 20), (1, 20), (2, 4), (3, 4), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let (host, guard) = (homes[0].start_as(true), homes[1].start_as(true));
    let codes = [host_code(&host), host_code(&guard)];
    let (a, b) = (homes[2].start(), homes[3].start());
    for (side, code) in [(&a, &codes[0]), (&a, &codes[1]), (&b, &codes[0])] {
        side.type_in(&format!("open {code} 3"));
        side.wait("Einzahlung verschickt");
        homes[0].ask("generate 1");
        same_height(&homes);
    }
    // Bis auch der Vermittler seinen Kanal zum Empfänger eröffnet hat.
    let start = Instant::now();
    loop {
        homes[0].ask("generate 2");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_200));
        b.type_in("status");
        let text = b.wait("Kanal");
        if text.matches(": offen, verbunden").count() == 2 {
            break;
        }
        assert!(start.elapsed() < 2 * PATIENCE, "{text}");
    }
    a.wait("passt jetzt auf deine anderen Kanäle auf");
    let (to, had) = (long_address(&b), total(&b, 2));
    b.quit();
    let b = homes[3].start_with(false, true);
    (0..2).for_each(|_| drop(b.wait("verbunden")));
    std::thread::sleep(Duration::from_secs(1));
    a.type_in(&format!("send {to} 0.5"));
    let start = Instant::now();
    while !sends(&a).contains(": unterwegs") {
        assert!(start.elapsed() < PATIENCE, "{}", sends(&a));
        std::thread::sleep(Duration::from_millis(100));
    }
    a.quit();
    let old = std::fs::read(homes[2].file()).unwrap();

    b.quit();
    let (a, b) = (homes[2].start(), homes[3].start());
    a.wait("Bezahlt: 0.5");
    // Der Wächter bekommt den neuen Stand höchstens jede Sekunde.
    std::thread::sleep(Duration::from_millis(2_500));
    a.quit();
    host.quit();

    let vault = homes[2].has();
    std::fs::write(homes[2].file(), &old).unwrap();
    let a = homes[2].start();
    a.wait("ist unklar");
    a.wait("Stand vom Wächter wiederhergestellt");
    let host = homes[0].start_as(true);
    (0..2).for_each(|_| drop(host.wait("verbunden")));
    std::thread::sleep(Duration::from_secs(2));
    assert!(sends(&a).contains("ungeklärt"));
    homes[0].ask("generate 2");
    same_height(&homes);
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!((homes[2].has(), total(&b, 2)), (vault, had + MARBLE / 2));
    [a, b, host, guard].into_iter().for_each(Side::quit);
}

/// Ein Handy zahlt, der Empfänger ist nicht da. Auch das Handy merkt, wann seine Zahlung über die Kette feststeht.
#[test]
fn a_phone_pays_an_address() {
    let host = Home::new("direkt-handy-host", &[]);
    let peers = [host.addr()];
    let homes = [host, Home::phone("direkt-handy-a", &peers), Home::new("direkt-handy-b", &peers)];
    homes[0].ask("generate 20");
    for n in [1, 2] {
        let to = homes[n].ask("address");
        let mut node = |line: &str| homes[0].way()(line);
        marbles::signer::Signer { dir: &homes[0].dir, params: &Params::regtest(), node: &mut node }.run(&["send", &to, "8"], PASSWORD).unwrap();
        homes[0].ask("generate 1");
    }
    same_height(&homes);
    let sides = homes.each_ref().map(|h| h.start_as(std::ptr::eq(h, &homes[0])));
    let [host, a, b] = &sides;
    let code = host_code(host);
    for side in [a, b] {
        side.type_in(&format!("open {code} 2"));
        side.wait("Einzahlung verschickt");
        homes[0].ask("generate 1");
        same_height(&homes);
    }
    let start = Instant::now();
    for side in [a, b] {
        loop {
            homes[0].ask("generate 1");
            same_height(&homes);
            std::thread::sleep(Duration::from_millis(1_200));
            side.type_in("status");
            let text = side.wait("  du ");
            if text.matches(": offen, verbunden").count() == 2 {
                break;
            }
            assert!(start.elapsed() < 4 * PATIENCE, "{text}\n{:#?}", host.heard.try_iter().collect::<Vec<_>>());
        }
    }
    let to = long_address(b);
    a.type_in(&format!("send {to} 0.5"));
    a.wait("Bezahlt: 0.5");
    b.wait("Erhalten: 0.5");
    // Das Handy nimmt auch an.
    let back = long_address(a);
    b.type_in(&format!("send {back} 0.25"));
    b.wait("Bezahlt: 0.25");
    a.wait("Erhalten: 0.25");
    b.type_in("receive off");
    b.wait("nur über die Kette");
    let had = homes[2].has();
    a.type_in(&format!("send {to} 1"));
    a.wait("Über die Kette gesendet: 1");
    settle(&homes, a, "Über die Kette angekommen: 1");
    assert_eq!(homes[2].has(), had + MARBLE);
    sides.into_iter().for_each(Side::quit);
}

/// Das veröffentlichte Programm als Gegenseite. In `MARBLES_ALT` steht, wo es liegt.
fn start_old(home: &Home, hosting: bool) -> Side {
    use std::io::{BufRead, BufReader, Write};
    let program = std::env::var("MARBLES_ALT").expect("MARBLES_ALT nennt das alte Programm");
    let (lines, typed) = channel::<String>();
    let (said, heard) = channel();
    let mut command = std::process::Command::new(program);
    command.args(["--net", "regtest", "--lang", "de", "--listen", &home.listen.to_string(), "--data"]).arg(&home.dir);
    command.args(hosting.then_some("--host")).arg("instant");
    let mut child = command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let (mut to, from) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
    writeln!(to, "{PASSWORD}").unwrap();
    std::thread::spawn(move || from.lines().map_while(Result::ok).for_each(|l| drop(said.send(l))));
    let thread = std::thread::spawn(move || {
        typed.iter().for_each(|l| writeln!(to, "{l}").unwrap());
        drop(to);
        child.wait().map(drop).map_err(|e| e.to_string())
    });
    let side = Side { lines: Some(lines), heard, thread: Some(thread) };
    side.wait("Bereit");
    side
}

/// 0.7.3 in jeder Rolle: Rechnungen gehen wie immer, an eine Adresse geht es über die Kette, und keine Leitung bricht ab.
#[test]
#[ignore = "braucht das alte Programm, siehe start_old"]
fn the_released_version_still_fits() {
    let (homes, sides) = line_of("direkt-alt", 1);
    let to = long_address(&sides[2]);
    let mut sides: Vec<_> = sides.into_iter().map(Some).collect();
    for old in [2, 1, 0] {
        sides[old].take().unwrap().quit();
        sides[old] = Some(start_old(&homes[old], old == 1));
        (0..if old == 1 { 2 } else { 1 }).for_each(|_| drop(sides[old].as_ref().unwrap().wait(": verbunden")));
        std::thread::sleep(Duration::from_secs(1));
        // Bis hierher riss die Leitung, weil wir das Programm tauschten.
        sides.iter().flatten().for_each(|s| s.heard.try_iter().for_each(drop));
        let [a, _, b] = [0, 1, 2].map(|n| sides[n].as_ref().unwrap());
        b.type_in("request 0.5");
        let bill = loop {
            let text = b.wait("marbles-pay-");
            if let Some(line) = text.lines().find(|l| l.starts_with("marbles-pay-")) {
                break line.to_string();
            }
        };
        a.type_in(&format!("pay {bill}"));
        a.wait("Bezahlt: 0.5");
        if old != 0 {
            let had = homes[2].has();
            a.type_in(&format!("send {to} 0.75"));
            a.wait("Über die Kette gesendet: 0.75");
            settle(&homes, a, "Über die Kette angekommen: 0.75");
            assert_eq!(homes[2].has(), had + MARBLE * 3 / 4);
        }
        for (n, side) in sides.iter().flatten().enumerate() {
            let said: Vec<_> = side.heard.try_iter().collect();
            assert!(said.iter().all(|t| !t.contains("beendet") && !t.contains("getrennt")), "{old} alt, {n}: {said:#?}");
        }
        sides[old].take().unwrap().quit();
        sides[old] = Some(homes[old].start_as(old == 1));
        std::thread::sleep(Duration::from_secs(1));
    }
    // Danach geht es wieder sofort.
    let a = sides[0].as_ref().unwrap();
    std::thread::sleep(Duration::from_secs(4));
    a.type_in(&format!("send {to} 0.5"));
    a.wait("Bezahlt: 0.5");
    sides.into_iter().flatten().for_each(Side::quit);
}
