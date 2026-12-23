//! Zufallstests für alles, was über eine Leitung kommt. Erst einzelne Nachrichten: Beschädigte dürfen nichts zum Absturz
//! bringen. Dann ein ganzer Teilnehmer, der sich nicht an die Regeln hält: Er schickt Nachrichten doppelt, gar nicht,
//! verändert oder zur falschen Zeit. Die anderen müssen weiterarbeiten und ihr Geld behalten.
//!
//! Länger laufen lassen mit MARBLES_ROUNDS=20.
#![cfg(test)]

use super::*;
use crate::node::{Config, Handle, control, spawn};
use crate::pow::TestPow;
use crate::wallet::WalletFile;
use common::{Dice, rounds};
use std::cell::RefCell;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender as Lines, channel};
use std::thread::JoinHandle;

#[path = "../../tests/common/mod.rs"]
mod common;
#[path = "bait.rs"]
pub(super) mod bait;
#[path = "sly.rs"]
mod sly;

const PASSWORD: &str = "nur ein test";
/// Blöcke kommen hier auf Zuruf.
const PATIENCE: Duration = Duration::from_secs(60);

struct Odd {
    dice: Dice,
    /// Nachrichten von früher, zum Wiederholen.
    old: VecDeque<Packet>,
    /// Erst dann geht es los. Wer von Anfang an nur Unsinn redet, kommt nicht weit.
    armed: Arc<AtomicBool>,
}

thread_local! {
    /// Wer hier einen Würfel hat, verhält sich falsch.
    static ODD: RefCell<Option<Odd>> = const { RefCell::new(None) };
}
/// So viele falsche Nachrichten gingen insgesamt hinaus.
static SENT: AtomicUsize = AtomicUsize::new(0);

/// Was statt dieser Nachricht hinausgeht. `None`: Dieser Teilnehmer ist ehrlich.
pub(super) fn bend(packet: &Packet) -> Option<Vec<Packet>> {
    if let Some(changed) = sly::change(packet) {
        return Some(vec![changed]);
    }
    ODD.with_borrow_mut(|odd| {
        let Odd { dice, old, armed } = odd.as_mut()?;
        old.push_back(packet.clone());
        if old.len() > 200 {
            old.pop_front();
        }
        if !armed.load(Ordering::Relaxed) || dice.roll(4) > 0 {
            return Some(vec![packet.clone()]);
        }
        SENT.fetch_add(1, Ordering::Relaxed);
        Some(match dice.roll(5) {
            0 => vec![],
            1 => vec![packet.clone(), packet.clone()],
            2 => vec![old[dice.roll(old.len())].clone(), packet.clone()],
            // Vertauscht: das Alte zuerst, das Neue fehlt.
            3 => vec![old[dice.roll(old.len())].clone()],
            // Lesbar, aber verändert.
            _ => (0..50).find_map(|_| Packet::decode(&dice.damage(&packet.encode())).ok()).into_iter().collect(),
        })
    })
}

fn sample(dice: &mut Dice, kind: u8) -> Vec<u8> {
    let len = [0, 1, 4, 32, 33, 64, 200, 2_000][dice.roll(8)];
    let mut data = vec![kind];
    while data.len() < len {
        // Kleine Zahlen sind als Längen gefährlicher als Zufall.
        if dice.roll(3) == 0 { data.extend((dice.roll(5) as u32).to_le_bytes()) } else { data.push(dice.roll(256) as u8) }
    }
    data
}

/// Nichts darf abstürzen, und was sich lesen lässt, hat genau eine Schreibweise.
#[test]
fn damaged_packets_are_harmless() {
    let mut read = 0;
    let mut dice = Dice::new("packet", 0);
    let opening = Opening::new(&[3; 32], Address { version: 1, hash: [4; 32] });
    let card = [opening.card(), opening.backed(None).card()];
    let mut good: Vec<Vec<u8>> = card.iter().map(|c| Packet::Card(*c).encode()).collect();
    let at = OutPoint { txid: Hash([5; 32]), index: 1 };
    let deal = Deal { delay: 10, room: 3, code: None };
    good.extend(card.iter().map(|c| Packet::Fund(Box::new(*c), 7, deal, at, (1, vec![9; 80])).encode()));
    good.extend(card.iter().map(|c| Packet::Member(*c, Hash([1; 32]), (0, vec![9; 80])).encode()));
    good.extend([Packet::Reach(vec![([1; 32], 2); 3]), Packet::Watch([2; 16], vec![1; 90]), Packet::Keep([3; 32], vec![4; 60]), Packet::Role(true), Packet::Backs].map(|p| p.encode()));
    for data in &good {
        assert_eq!(Packet::decode(data).unwrap().encode(), *data);
    }
    for n in 0..rounds(60_000) {
        let data = if n.is_multiple_of(2) { sample(&mut dice, (n / 2 % 26) as u8) } else { dice.damage(&good[n / 2 % good.len()]) };
        if let Ok(packet) = Packet::decode(&data) {
            read += 1;
            let again = packet.encode();
            // Nur bei der Rolle gibt es Spielraum: Alles außer 1 und 2 heißt nein.
            assert!(again == data || data[0] == 21, "zwei Schreibweisen: {}", hex::encode(&data));
        }
    }
    assert!(read > 1_000, "{read} lesbare sind zu wenig, der Test prüft nichts");
}

/// Auch Rechnungen, Einladungen und Adressen von Vermittlern kommen von Fremden.
#[test]
fn damaged_codes_are_harmless() {
    let params = Params::regtest();
    let mut dice = Dice::new("code", 0);
    let good = invite(&params, "192.0.2.7:17557", &[7; 32]);
    assert!(read_invite(&params, &good).is_some());
    for _ in 0..rounds(20_000) {
        let bad = String::from_utf8_lossy(&dice.damage(good.as_bytes())).into_owned();
        let (at, _) = good.split_once('#').unwrap();
        // Ein anderer Rechner mit gültiger Prüfsumme wäre eine gefälschte Einladung.
        assert!(bad == good || read_invite(&params, &bad).is_none_or(|(to, secret)| to.to_string() == at && secret == [7; 32]), "{bad}");
        let _ = (Invoice::decode(&params, &bad), split_hosts(&bad), crate::words::typed_amount(&bad), Target::parse(&bad, 1), Address::decode(&bad, params.address_prefix));
    }
}

// -- Ein ganzer Teilnehmer ------------------------------------------------

struct Home {
    dir: PathBuf,
    node: Option<Handle>,
}

impl Home {
    fn new(name: &str, peers: &[SocketAddr]) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-noise-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        WalletFile::create(&dir.join("wallet.txt"), PASSWORD).unwrap();
        let config = Config {
            params: Params::regtest(), dir: dir.clone(), listen: Some("127.0.0.1:0".parse().unwrap()), onion: None, links: Links::to(peers), max_peers: 64,
            public: false, mine: None, prune: false, tor: None, make_pow: || Box::new(TestPow), verbose: false,
        };
        Home { dir, node: Some(spawn(config).unwrap()) }
    }

    fn ask(&self, line: &str) -> String {
        control::send(&self.dir, line).unwrap().unwrap()
    }

    /// Der Weg zur Node. Beim ersten Aufruf bekommt der Teilnehmer dahinter seinen Würfel.
    fn way(&self, odd: Option<(usize, Arc<AtomicBool>)>) -> impl FnMut(&str) -> Result<String, String> + Send + 'static {
        let (dir, mut odd) = (self.dir.clone(), odd);
        move |line: &str| {
            if let Some((seed, armed)) = odd.take() {
                ODD.set(Some(Odd { dice: Dice::new("odd", seed), old: VecDeque::new(), armed }));
            }
            control::send(&dir, line).unwrap_or(Err("Node fehlt".into()))
        }
    }

    fn serve(&self, odd: Option<(usize, Arc<AtomicBool>)>) -> Service {
        Service::start(Setup { dir: self.dir.clone(), params: Params::regtest(), links: Links::default(), node: Box::new(self.way(odd)) }, PASSWORD).unwrap()
    }

    /// Geld in der Wallet, auch das noch nicht bestätigte.
    fn has(&self) -> u64 {
        let view = self.ask("view");
        view.lines().find_map(|l| l.strip_prefix("balance ")).unwrap().split(' ').map(|n| n.parse::<u64>().unwrap()).sum()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Some(node) = self.node.take() {
            let _ = control::send(&self.dir, "stop");
            node.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Ein laufender Vermittler, oder ein Kunde im Terminal.
struct Host {
    lines: Option<Lines<String>>,
    thread: Option<JoinHandle<Result<(), String>>>,
    said: std::sync::mpsc::Receiver<String>,
}

impl Host {
    fn start(home: &Home, odd: Option<(usize, Arc<AtomicBool>)>) -> Self {
        Self::start_with(home, home.way(odd), [true, false])
    }

    /// `how`: ist es ein Vermittler, und verschweigt er Geheimcodes, die er kennt?
    fn start_with(home: &Home, mut way: impl FnMut(&str) -> Result<String, String> + Send + 'static, how: [bool; 2]) -> Self {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (lines, typed) = channel::<String>();
        let (say, said) = channel();
        let dir = home.dir.clone();
        let thread = std::thread::spawn(move || {
            let mut tell = |text| drop(say.send(text));
            let wallets = Wallets { dir: &dir, params: &Params::regtest(), node: &mut way, tell: &mut tell, links: Links::default(), hosting: how[0], holding: how[1] };
            super::run(wallets, PASSWORD, Some(port), move || typed.recv().ok())
        });
        Host { lines: Some(lines), thread: Some(thread), said }
    }

    fn ask(&self, line: &str, answer: &str) -> String {
        self.lines.as_ref().unwrap().send(line.into()).unwrap();
        let (start, mut all) = (Instant::now(), vec![]);
        while let Ok(text) = self.said.recv_timeout(Duration::from_secs(15).saturating_sub(start.elapsed())) {
            if text.contains(answer) {
                return text.lines().last().unwrap().into();
            }
            all.push(text);
        }
        panic!("„{answer}“ kam nicht, sondern {all:#?}");
    }

    /// Läuft er noch? Sonst sagt er, warum nicht.
    fn check(&mut self) {
        if self.thread.as_ref().unwrap().is_finished() {
            panic!("Der Vermittler hörte auf: {:?}", self.thread.take().unwrap().join());
        }
    }

    fn quit(mut self) {
        drop(self.lines.take());
        self.thread.take().unwrap().join().expect("abgestürzt").unwrap();
    }
}

fn number(service: &Service, name: &str) -> u64 {
    let state = service.state().unwrap();
    state.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')).and_then(|n| n.parse().ok()).unwrap_or(0)
}

fn wait(what: &str, miner: &Home, mut fits: impl FnMut() -> bool) {
    let start = Instant::now();
    while !fits() {
        assert!(start.elapsed() < PATIENCE, "{what} kam nicht");
        miner.ask("generate 1");
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Der Reihe nach alles, was ein Kunde tun kann. Was davon klappt, ist gleich.
fn pester(service: &Service, bill: &str, step: usize) {
    let _ = match step % 5 {
        0..=2 => service.pay(bill, 1_000_000, true),
        3 => service.bill(5_000_000),
        _ if step.is_multiple_of(3) => service.unload(100_000_000),
        _ => service.load(150_000_000),
    };
}

/// Ein Vermittler und zwei Kunden, alle mit Geld und auf derselben Höhe.
fn village(name: &str) -> Vec<Home> {
    let host = Home::new(&format!("{name}-host"), &[]);
    let peer = host.node.as_ref().unwrap().listen.unwrap();
    let mut open = vec![host];
    open.extend(["one", "two"].map(|n| Home::new(&format!("{name}-{n}"), &[peer])));
    for home in &open {
        home.ask("generate 8");
        level(&open, home);
    }
    open
}

/// Wartet, bis alle so weit sind wie `first`.
fn level(open: &[Home], first: &Home) {
    let height = first.ask("view").lines().next().unwrap().to_string();
    let start = Instant::now();
    while open.iter().any(|h| h.ask("view").lines().next() != Some(&height)) {
        assert!(start.elapsed() < PATIENCE, "die Nodes finden nicht zusammen");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn odd_customer(seed: usize) {
    let open = village(&format!("a{seed}"));
    let [host_home, odd_home, good_home] = &open[..] else { unreachable!() };
    good_home.ask("generate 4");
    let had = host_home.has();
    let mut host = Host::start(host_home, None);
    let code = host.ask("host", "Vermittler");
    let good = good_home.serve(None);
    good.keep(std::slice::from_ref(&code)).unwrap();
    good.load(200_000_000).unwrap();
    wait("der ehrliche Kunde", good_home, || number(&good, "receive") > 0);

    // Ein zweites Leben dauert eine Minute länger, siehe `Service::pay`.
    for life in 0..rounds(1).min(3) {
        // Verrennt er sich in seinen eigenen Fehlern, fängt er mit demselben Ordner neu an.
        let armed = Arc::new(AtomicBool::new(false));
        let odd = Arc::new(odd_home.serve(Some((seed * 10 + life, armed.clone()))));
        let _ = odd.keep(std::slice::from_ref(&code));
        if life == 0 {
            odd.load(300_000_000).unwrap();
            wait("der andere Kunde", good_home, || number(&odd, "receive") > 0);
        }
        armed.store(true, Ordering::Relaxed);
        for step in 0..20 {
            let bill = host.ask("request 0.01", "marbles-pay-");
            // Bezahlen wartet auf eine Antwort, die hier oft nie kommt.
            let own = odd.clone();
            std::thread::spawn(move || pester(&own, &bill, step));
            std::thread::sleep(Duration::from_millis(250));
            if step.is_multiple_of(2) {
                good_home.ask("generate 1");
            }
            host.check();
            if odd.is_broken() {
                break;
            }
        }
        // Erst wenn niemand mehr auf eine Zahlung wartet, sind die Dateien frei.
        let start = Instant::now();
        while Arc::strong_count(&odd) > 1 {
            assert!(start.elapsed() < 2 * PATIENCE, "Bezahlen wartet ewig");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let bill = host.ask("request 0.1", "marbles-pay-");
    assert_eq!(good.pay(&bill, 10_000_000, true).unwrap(), "paid", "der ehrliche Kunde merkt davon nichts");
    // Alles auszahlen: Der Vermittler darf dabei nur Gebühren verlieren.
    host.ask("close-all", "");
    let start = Instant::now();
    loop {
        host.check();
        let report = std::fs::read_to_string(host_home.dir.join("instant/host.txt")).unwrap_or_default();
        if report.starts_with("closed") && host_home.has() + 5_000_000 > had {
            break;
        }
        // Ein Kunde, der weg ist: Erst nach einer Weile geht es ohne ihn.
        let said = || host.said.try_iter().collect::<Vec<_>>();
        assert!(start.elapsed() < 3 * PATIENCE, "Vermittler {seed}: {report:?}, hat {} von {had}: {:#?}", host_home.has(), (said(), host.ask("status", "")));
        good_home.ask("generate 1");
        std::thread::sleep(Duration::from_millis(300));
    }
    drop(good);
    host.quit();
}

/// Ein Kunde schickt Unsinn: Der Vermittler läuft weiter, bedient andere und verliert nichts.
#[test]
fn an_odd_customer_harms_nobody() {
    std::thread::scope(|s| {
        for seed in 0..rounds(3) {
            s.spawn(move || odd_customer(seed));
        }
    });
    assert!(SENT.load(Ordering::Relaxed) > 40, "zu wenig falsche Nachrichten: {}", SENT.load(Ordering::Relaxed));
}

fn odd_host(seed: usize) {
    let open = village(&format!("b{seed}"));
    let [host_home, a_home, b_home] = &open[..] else { unreachable!() };
    // Sein Guthaben ist reif, bevor es losgeht.
    a_home.ask("generate 4");
    let armed = Arc::new(AtomicBool::new(false));
    let host = Host::start(host_home, Some((1_000 + seed, armed.clone())));
    let code = host.ask("host", "Vermittler");
    let customers = [a_home, b_home].map(|h| Arc::new(h.serve(None)));
    for c in &customers {
        c.keep(std::slice::from_ref(&code)).unwrap();
        c.load(300_000_000).unwrap();
    }
    wait("beide Kunden", host_home, || customers.iter().all(|c| number(c, "receive") > 0));
    let sum = || a_home.has() + b_home.has() + customers.iter().map(|c| ["balance", "opening", "closing"].map(|n| number(c, n)).iter().sum::<u64>()).sum::<u64>();
    let had = sum();
    armed.store(true, Ordering::Relaxed);
    for step in 0..16 {
        let (from, to) = (customers[step % 2].clone(), &customers[1 - step % 2]);
        if let Ok(bill) = to.bill(2_000_000) {
            std::thread::spawn(move || drop(from.pay(&bill, 2_000_000, true)));
        }
        std::thread::sleep(Duration::from_millis(250));
        if step.is_multiple_of(3) {
            host_home.ask("generate 1");
        }
        assert!(customers.iter().all(|c| !c.is_broken()), "ein Kunde hörte auf");
    }
    // Jetzt wollen sie ihr Geld, mit ihm oder ohne ihn.
    customers.iter().for_each(|c| drop(c.turn_off().unwrap()));
    let start = Instant::now();
    loop {
        let states: Vec<_> = customers.iter().map(|c| c.state().unwrap().lines().find_map(|l| l.strip_prefix("state ").map(String::from))).collect();
        let own = a_home.has() + b_home.has();
        if states.iter().all(|s| s.as_deref() == Some("off")) && own + 10_000_000 > had {
            break;
        }
        assert!(start.elapsed() < 4 * PATIENCE, "Kunden {seed}: {states:?}, haben {own} von {had}");
        host_home.ask("generate 1");
        std::thread::sleep(Duration::from_millis(300));
    }
    // Ob er selbst noch läuft, ist gleich: Er schadet nur sich.
    drop(host);
}

/// Ein Vermittler schickt Unsinn: Seine Kunden laufen weiter und bekommen ihr Geld zurück, notfalls ohne ihn.
#[test]
fn an_odd_host_costs_nobody_money() {
    std::thread::scope(|s| {
        for seed in 0..rounds(3) {
            s.spawn(move || odd_host(seed));
        }
    });
}

fn two_friends(seed: usize) {
    let open = village(&format!("c{seed}"));
    let [host_home, a_home, b_home] = &open[..] else { unreachable!() };
    // Ab jetzt minen nur die beiden, beim Vermittler ändert sich das Guthaben nur durch sie.
    a_home.ask("generate 4");
    let had = host_home.has();
    let mut host = Host::start(host_home, None);
    let code = host.ask("host", "Vermittler");
    let armed = Arc::new(AtomicBool::new(false));
    let friends = [(a_home, 2_000), (b_home, 3_000)].map(|(h, n)| Arc::new(h.serve(Some((n + seed, armed.clone())))));
    for f in &friends {
        f.keep(std::slice::from_ref(&code)).unwrap();
        f.load(300_000_000).unwrap();
    }
    wait("beide", a_home, || friends.iter().all(|f| number(f, "receive") > 0));
    armed.store(true, Ordering::Relaxed);
    for step in 0..30 {
        let (from, to) = (friends[step % 2].clone(), &friends[1 - step % 2]);
        // Der Vermittler legt dabei jedes Mal eigenes Geld aus, bevor er es zurückbekommt.
        let amount = [2_000_000, 40_000_000, 90_000_000][step % 3];
        if let Ok(bill) = to.bill(amount) {
            std::thread::spawn(move || drop(from.pay(&bill, amount, true)));
        }
        if step == 20 {
            // Mitten in allem will einer sein Geld auf der Kette.
            let _ = friends[seed % 2].unload(100_000_000);
        }
        std::thread::sleep(Duration::from_millis(200));
        if step.is_multiple_of(3) {
            a_home.ask("generate 1");
        }
        host.check();
    }
    host.ask("close-all", "");
    let start = Instant::now();
    loop {
        host.check();
        let report = std::fs::read_to_string(host_home.dir.join("instant/host.txt")).unwrap_or_default();
        if report.starts_with("closed") && host_home.has() + 5_000_000 > had {
            break;
        }
        assert!(start.elapsed() < 4 * PATIENCE, "Vermittler {seed}: {report:?}, hat {} von {had}: {}", host_home.has(), host.ask("status", ""));
        a_home.ask("generate 1");
        std::thread::sleep(Duration::from_millis(300));
    }
    host.quit();
}

/// Zwei Kunden sprechen sich ab, bezahlen einander und halten sich beide nicht an die Regeln. Das Geld
/// des Vermittlers dazwischen bleibt seines.
#[test]
fn two_odd_friends_cannot_rob_a_host() {
    std::thread::scope(|s| {
        for seed in 0..rounds(3) {
            s.spawn(move || two_friends(seed));
        }
    });
}
