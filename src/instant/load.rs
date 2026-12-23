//! Wie viele Kunden schafft ein Vermittler? Echte Leitungen und echte Kanäle, nur die Kette
//! ist nachgestellt. Andere Mengen mit MARBLES_CUSTOMERS=1000.
#![cfg(test)]

use super::link::{HostKey, Pass};
use super::team::tests::{alone, change, seat_channel};
use super::*;
use crate::channel::{hop, last_call};
use crate::crypto::sha256;
use crate::coins::Utxo;
use crate::params::COIN;
use crate::mempool::CALM;
use crate::signer::{Tip, write_coins};
use crate::wallet::WalletFile;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::mpsc::channel;

const PASSWORD: &str = "nur zum Testen";
const HEIGHT: u64 = 200;

fn bytes(kind: &str, n: usize) -> Bytes32 {
    tagged_hash("test-load", &[kind.as_bytes(), &n.to_le_bytes()]).0
}

/// Ein offener Kanal zwischen Kunde `n` und Vermittler, von wem auch immer eröffnet. Zuletzt die
/// Seite des Kunden.
fn open_channel(params: &Params, wallet: &Wallet, entry: &mut Entry, n: usize, opened_by_host: bool, room: usize) -> (OutPoint, TxOutput, Channel) {
    let deal = Deal { room: room as u16, ..params.channel_delay.into() };
    let theirs = Opening::new(&bytes("seed", 2 * n + usize::from(opened_by_host)), entry.payout);
    let ours = entry.opening(wallet);
    let cards = if opened_by_host { [ours.card(), theirs.card()] } else { [theirs.card(), ours.card()] };
    let output = funding(&cards, 5 * COIN, deal).unwrap();
    let at = OutPoint { txid: Hash(bytes("deposit", 2 * n + usize::from(opened_by_host))), index: 0 };
    let me = usize::from(!opened_by_host);
    let (mut host, for_customer) = Channel::new(params, deal, ours, me, cards, 5 * COIN, at).unwrap();
    let (mut customer, for_host) = Channel::new(params, deal, theirs, 1 - me, cards, 5 * COIN, at).unwrap();
    host.start(for_host).unwrap();
    customer.start(for_customer).unwrap();
    entry.channel = Some(host);
    (at, output, customer)
}

/// Was in der Ablage liegt, während der Vermittler sie benutzt.
fn peek(dir: &Path) -> Vec<String> {
    let copy = dir.join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    loop {
        std::fs::copy(dir.join(vault::FILE), copy.join(vault::FILE)).unwrap();
        // Schreibt er gerade, ist die Kopie vielleicht halb alt und halb neu.
        if let Ok(names) = Vault::open(&copy).and_then(|v| v.list()) {
            return names;
        }
    }
}

/// Ein laufender Vermittler mit vielen offenen Kanälen.
struct Host {
    dir: PathBuf,
    listen: Target,
    print: Bytes32,
    quit: std::sync::mpsc::Sender<String>,
    thread: std::thread::JoinHandle<u64>,
    /// Fragen an die Node.
    asked: Arc<AtomicU64>,
    /// So viele Sekunden hinkt sie der Uhr hinterher.
    late: Arc<AtomicU64>,
    /// Je Kunde sein eigener Kanal und der vom Vermittler eröffnete.
    channels: Vec<[Option<Channel>; 2]>,
}

impl Host {
    fn new(name: &str, customers: usize) -> Self {
        Self::open(name, customers, false)
    }

    fn open(name: &str, customers: usize, seats: bool) -> Self {
        Self::with_friends(name, customers, seats, 0)
    }

    /// `seats`: Der Vermittler hat in Gruppen eingezahlt. Jedem Kunden gehören darin 2 Marbles, und
    /// 3 hat jeder schon aus dem eigenen Kanal ausgegeben. `friends`: So viele der ersten sind keine
    /// Fremden, der Betreiber hat sie selbst eingeladen.
    fn with_friends(name: &str, customers: usize, seats: bool, friends: usize) -> Self {
        Self::with(name, customers, seats, |_| MAX_LOCKED, |n, by_host, e| e.met = !by_host && n >= friends)
    }

    /// `room`: So viele Zahlungen passen zugleich in die Kanäle eines Kunden. `edit` ändert Kanäle, bevor
    /// der Vermittler startet: Kunde, zweiter Kanal?, Eintrag.
    fn with(name: &str, customers: usize, seats: bool, room: impl Fn(usize) -> usize, edit: impl Fn(usize, bool, &mut Entry)) -> Self {
        let params = Params::regtest();
        // Im Arbeitsspeicher kostet Speichern nichts. Mit MARBLES_LOAD_DIR auf eine echte Platte.
        let place = std::env::var_os("MARBLES_LOAD_DIR").map_or(std::env::temp_dir(), PathBuf::from);
        let dir = place.join(format!("marbles-load-{}-{name}", std::process::id()));
        std::fs::create_dir_all(dir.join("instant")).unwrap();
        WalletFile::create(&dir.join("wallet.txt"), PASSWORD).unwrap();
        let wallet = WalletFile::open(&dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap();
        let (mut coins, mut channels) = (HashMap::new(), vec![]);
        let mut vault = Vault::open(&dir.join("instant")).unwrap();
        for n in 0..customers {
            let mut sides = [None, None];
            let secret = bytes("secret", n);
            for (secret, by_host) in [(secret, false), (host::counter(&secret), true)] {
                let mut entry = Entry::new(secret, bytes("nonce", 2 * n + usize::from(by_host)), wallet.address_at(0), None, HEIGHT);
                let (at, output, mut customer) = open_channel(&params, &wallet, &mut entry, n, by_host, room(n));
                if seats && !by_host {
                    change(&mut customer, entry.channel.as_mut().unwrap(), Change::Pay(3 * COIN));
                }
                let output = if seats && by_host {
                    let theirs = Opening::new(&bytes("seed", 2 * n + 1), entry.payout);
                    let (mut ours, seat) = seat_channel(&params, entry.opening(&wallet), theirs, 5 * COIN, 2 * COIN);
                    let (place, output) = alone(&mut vault, &wallet, secret, &mut ours, at, HEIGHT);
                    customer = seat;
                    (entry.channel, entry.seat) = (Some(ours), Some(place));
                    output
                } else {
                    output
                };
                sides[usize::from(by_host)] = Some(customer);
                coins.insert(at, Utxo { output, height: 10, clock: 10, coinbase: false });
                edit(n, by_host, &mut entry);
                save(&mut vault, &wallet, &entry).unwrap();
            }
            channels.push(sides);
        }
        vault.commit().unwrap();
        drop(vault);
        let print = HostKey::new(&wallet).print();
        let addr = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (quit, typed) = channel::<String>();
        let (said, heard) = channel::<String>();
        let asked = Arc::new(AtomicU64::new(0));
        let late = Arc::new(AtomicU64::new(0));
        let (home, count, behind) = (dir.clone(), asked.clone(), late.clone());
        let thread = std::thread::spawn(move || {
            let own = wallet.address_at(0).encode(Params::regtest().address_prefix);
            let tip = || Tip { height: HEIGHT, clock: HEIGHT, time: crate::ledger::now() - behind.load(Ordering::Relaxed), rate: CALM };
            let mut node = |line: &str| {
                count.fetch_add(1, Ordering::Relaxed);
                let words: Vec<_> = line.split(' ').collect();
                Ok(match words[0] {
                    "utxos" => {
                        let places = crate::signer::read_places(&words[1..])?;
                        write_coins(tip(), places.iter().filter_map(|(at, _)| Some((*at, *coins.get(at)?))))
                    }
                    "funds" => write_coins(tip(), []),
                    "updates" | "spends" => (HEIGHT + 1).to_string(),
                    "address" => own.clone(),
                    _ => return Err(format!("unerwartet: {line}")),
                })
            };
            let mut tell = |text| drop(said.send(text));
            let wallets = Wallets { dir: &home, params: &Params::regtest(), node: &mut node, tell: &mut tell, links: Links::default(), hosting: true, holding: false };
            run(wallets, PASSWORD, Some(addr), move || typed.recv().ok()).unwrap();
            roster::tests::WHOLE.get()
        });
        while !heard.recv_timeout(Duration::from_secs(60)).unwrap().starts_with("Bereit") {}
        // Einmal muss er die Kette gesehen haben, sonst nimmt er niemanden an.
        std::thread::sleep(Duration::from_millis(500));
        Host { dir, listen: Target::parse(&addr.to_string(), 0).unwrap(), print, quit, thread, asked, late, channels }
    }

    fn call(&self, pass: Pass) -> Caller {
        let (events, inbox) = post(1);
        link::dial(Links::default(), self.listen.clone(), pass, events);
        loop {
            match inbox.recv_timeout(Duration::from_secs(30)).unwrap() {
                Event::Linked(link) => return Caller { link, inbox },
                Event::Unreached(_) => panic!("kommt nicht durch"),
                _ => {}
            }
        }
    }

    fn customer(&self, n: usize) -> Caller {
        self.call(Pass::Known(bytes("secret", n)))
    }

    /// Liefert, wie oft der Vermittler alle Kanäle zugleich in der Hand hatte.
    fn stop(self) -> u64 {
        self.quit.send("quit".into()).unwrap();
        let whole = self.thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&self.dir);
        whole
    }
}

struct Caller {
    link: Link,
    inbox: Receiver,
}

impl Caller {
    /// Fragt und wartet auf die Antwort. `None`: Der Vermittler hat aufgelegt.
    fn ask(&mut self, question: &Packet, fits: impl Fn(&Packet) -> bool) -> Option<Duration> {
        let start = Instant::now();
        let _ = self.link.send(question);
        loop {
            match self.inbox.recv_timeout(Duration::from_secs(60)).ok()? {
                Event::Packet(_, p) if fits(&p) => return Some(start.elapsed()),
                Event::Lost(_) => return None,
                _ => {}
            }
        }
    }

    /// Sendet, auch wenn die Schlange gerade voll ist.
    fn insist(&mut self, packet: &Packet) {
        let start = Instant::now();
        while self.link.send(packet).is_err() {
            assert!(start.elapsed() < Duration::from_secs(20), "er holt nichts ab");
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    fn ask_safe(&mut self) -> Option<Duration> {
        self.ask(&Packet::AskSafe([7; 32]), |p| matches!(p, Packet::Safe(_)))
    }

    fn ask_card(&mut self) -> bool {
        self.ask(&Packet::AskCard, |p| matches!(p, Packet::Card(_))).is_some()
    }
}

#[test]
fn a_host_stays_quick_with_many_customers() {
    let customers: usize = std::env::var("MARBLES_CUSTOMERS").ok().and_then(|n| n.parse().ok()).unwrap_or(200);
    let host = Host::new("many", customers);
    let mut callers: Vec<_> = (0..customers).map(|n| host.customer(n)).collect();
    let _second: Vec<_> = (0..customers).map(|n| host.call(Pass::Known(host::counter(&bytes("secret", n))))).collect();
    std::thread::sleep(Duration::from_secs(2));
    // Fragen, die er sofort beantwortet. So lange dauert also jede Nachricht.
    let before = host.asked.load(Ordering::Relaxed);
    let times: Vec<_> = (0..200).map(|n| callers[n * 7 % customers].ask_safe().unwrap()).collect();
    let (mean, slowest) = (times.iter().sum::<Duration>() / 200, times.iter().max().unwrap());
    #[cfg(target_os = "linux")]
    println!("{}", std::fs::read_to_string("/proc/self/status").unwrap().lines().filter(|l| l.starts_with("VmRSS") || l.starts_with("Threads")).collect::<Vec<_>>().join(", "));
    println!("{customers} Kunden: je Nachricht {mean:?}, höchstens {slowest:?}, {} Fragen an die Node", host.asked.load(Ordering::Relaxed) - before);
    host.stop();
    assert!(mean < Duration::from_millis(50), "{mean:?} je Nachricht");
}

/// Eine Nachricht betrifft einen Kanal. Fasste der Vermittler dafür alle an, bremste jeder Kunde jeden anderen, und
/// auffallen würde das erst bei Tausenden.
#[test]
fn a_message_does_not_touch_the_other_channels() {
    let host = Host::new("alone", 3);
    let mut customer = host.customer(1);
    let start = Instant::now();
    for _ in 0..200 {
        customer.ask_safe().unwrap();
    }
    // Nur mit dem Blick auf die Kette, einmal je Sekunde, geht er alle durch.
    let most = 10 + 3 * start.elapsed().as_secs();
    let whole = host.stop();
    assert!(whole <= most, "{whole} mal alle, höchstens {most}");
}

/// Sechzig Fremde melden sich an und tun dann nichts. Der nächste kommt trotzdem herein, und
/// wer schon Kunde ist, merkt nichts davon.
#[test]
fn silent_strangers_do_not_lock_the_door() {
    let host = Host::new("silent", 1);
    let mut customer = host.customer(0);
    let start = Instant::now();
    let mut silent: Vec<_> = (0..60).map(|_| host.call(Pass::Newcomer(host.print))).collect();
    assert!(silent[0].ask_card());
    let refused = !silent[59].ask_card();
    // Auf einem überlasteten Rechner sind die ersten bis dahin schon wieder draußen.
    assert!(refused || start.elapsed() > Duration::from_secs(8), "so viele auf einmal nimmt er nicht");
    std::thread::sleep(Duration::from_secs(11));
    for _ in 0..3 {
        assert!(host.call(Pass::Newcomer(host.print)).ask_card(), "die Tür ist zu");
    }
    assert!(customer.ask_safe().is_some());
    drop(silent);
    host.stop();
}

/// Bewacht wird nur, wer einen offenen Kanal hat. Sonst füllte uns jeder umsonst die Platte, und
/// was er ablegt, stünde den echten Ständen im Weg.
#[test]
fn strangers_cannot_leave_anything() {
    let host = Host::new("rubbish", 1);
    let kept = || peek(&host.dir.join("instant")).iter().filter(|name| name.ends_with(".watched")).count();
    let rubbish = |n| Packet::Watch([n; 16], vec![n; 100]);
    let is_offer = |p: &Packet| matches!(p, Packet::Guards);
    let mut stranger = host.call(Pass::Newcomer(host.print));
    assert!(stranger.ask_card());
    let start = Instant::now();
    assert!(stranger.ask(&rubbish(1), is_offer).is_none() && start.elapsed() < Duration::from_secs(30), "er legt auf");
    assert_eq!(kept(), 0);
    let mut customer = host.customer(0);
    assert!(customer.ask(&Packet::Ping, is_offer).is_some());
    for n in 0..watch::MAX_WATCHED as u8 {
        customer.link.send(&rubbish(n)).unwrap();
    }
    assert!(customer.ask_safe().is_some());
    assert_eq!(kept(), watch::MAX_WATCHED);
    assert!(customer.ask(&rubbish(99), |_| false).is_none(), "mehr nimmt er von einem nicht");
    assert_eq!(kept(), watch::MAX_WATCHED);
    host.stop();
}

/// Über Tor kommen alle scheinbar vom selben Rechner. Wer viele Verbindungen öffnet und dann schweigt, darf trotzdem
/// weder Kunden noch Neue aussperren.
#[test]
fn half_finished_greetings_do_not_lock_the_door() {
    let host = Host::new("greetings", 1);
    let silent = |from: usize| -> Vec<_> {
        (0..100).map(|n| {
            let mut stream = std::net::TcpStream::connect(host.listen.to_string()).unwrap();
            // Die einen sagen gar nichts, die anderen klopfen an und verstummen dann.
            if (n + from).is_multiple_of(2) {
                let _ = std::io::Write::write_all(&mut stream, &[link::front_door(&host.print), [n as u8; 32]].concat());
            }
            stream
        }).collect()
    };
    let mut held = vec![];
    for round in 0..3 {
        held.push(silent(round));
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        assert!(host.customer(0).ask_safe().is_some(), "ein Kunde kommt nicht herein");
        assert!(host.call(Pass::Newcomer(host.print)).ask_card(), "ein Neuer kommt nicht herein");
        assert!(start.elapsed() < Duration::from_secs(5), "es dauert zu lange");
    }
    drop(held);
    host.stop();
}

/// Jede Nachricht zur falschen Zeit: von Fremden, von Fremden mit Karte und von einem Kunden. Sie dürfen den
/// Vermittler höchstens zum Auflegen bringen.
#[test]
fn no_message_at_the_wrong_time_stops_a_host() {
    let host = Host::new("wrong-time", 2);
    let payout = crate::crypto::Address { version: 1, hash: [7; 32] };
    let (card, part) = (Opening::new(&[9; 32], payout).card(), || (0, vec![9; 80]));
    let (at, deal) = (OutPoint { txid: Hash([5; 32]), index: 1 }, Deal { room: 3, ..Params::regtest().channel_delay.into() });
    let state = host.channels[0][0].as_ref().unwrap().state().clone();
    let lock = Change::Lock { amount: COIN, hash: Hash([6; 32]), expiry: HEIGHT + 50 };
    let order = Order { hash: Hash([6; 32]), to: route::Hint { host: [0; 32], alias: [1; 32] }, amount: COIN, expiry: HEIGHT + 20 };
    let messages = [
        Message::Propose(vec![], part()),
        Message::Propose(vec![Change::Pay(COIN)], part()),
        Message::Propose(vec![lock], part()),
        Message::Propose(vec![Change::Redeem([3; 32])], part()),
        Message::Propose(vec![Change::Reject(Hash([6; 32]))], part()),
        Message::Accept(part()),
        Message::AskTurn,
        Message::Turn,
        Message::Hello { number: 0, pending: true },
        Message::Hello { number: 99, pending: false },
        Message::Newest(state, part(), part(), true),
        Message::Close(part()),
    ];
    let others = [
        Packet::Ping, Packet::AskCard, Packet::Card(card), Packet::Fund(Box::new(card), COIN, deal, at, part()), Packet::Start(part()),
        Packet::Orders(vec![order]), Packet::Reach(vec![([1; 32], 2)]), Packet::Backs, Packet::Role(true), Packet::Watch([1; 16], vec![1; 50]),
        Packet::Held([1; 16], vec![1; 50]), Packet::Guards, Packet::Unwatch([1; 16]), Packet::AskSafe([1; 32]), Packet::Safe(vec![1; 50]),
        Packet::Keep([1; 32], vec![1; 50]), Packet::Waits(Hash([6; 32])), Packet::AskMember(team::Offer(card, COIN, deal)),
        Packet::Member(card, Hash([1; 32]), part()), Packet::Code([1; 32]), Packet::Room, Packet::Expects([1; 32]),
    ];
    for packet in messages.into_iter().map(Packet::Channel).chain(others) {
        // Mehr als 50 Fremde auf einmal nimmt er nicht an.
        let first = usize::from(!matches!(packet, Packet::Channel(_)));
        for who in first..3 {
            let mut caller = if who < 2 { host.call(Pass::Newcomer(host.print)) } else { host.customer(0) };
            assert!(who != 1 || caller.ask_card(), "keine Karte vor {packet:?}");
            let _ = caller.link.send(&packet);
            // Eine Antwort oder aufgelegt, beides heißt: Er hat es gelesen.
            let _ = caller.ask_safe();
        }
        assert!(!host.thread.is_finished(), "{packet:?}");
    }
    assert!(host.customer(1).ask_safe().is_some(), "ein anderer Kunde merkt nichts");
    host.stop();
}

/// Nach langem Schlaf kennt die Node den neuesten Stand noch nicht. Ein Kanal könnte längst
/// ausgezahlt sein, also spricht der Vermittler erst wieder, wenn sie aufgeholt hat.
#[test]
fn an_outdated_chain_stops_everything() {
    let host = Host::new("stale", 1);
    let greeted = |c: &mut Caller| c.ask(&Packet::Ping, |p| matches!(p, Packet::Channel(Message::Hello { .. }))).is_some();
    let mut customer = host.customer(0);
    assert!(greeted(&mut customer));
    host.late.store(3600, Ordering::Relaxed);
    assert!(customer.ask(&Packet::Ping, |_| false).is_none(), "er legt auf");
    assert!(!greeted(&mut host.customer(0)), "und nimmt niemanden an");
    host.late.store(0, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(greeted(&mut host.customer(0)));
    host.stop();
}

/// Einer fragt ununterbrochen und holt nie etwas ab. Die anderen warten deshalb nicht.
#[test]
fn someone_who_never_reads_does_not_stop_the_others() {
    let host = Host::new("deaf", 2);
    let (mut deaf, mut good) = (host.customer(0), host.customer(1));
    deaf.link.send(&Packet::Keep([7; 32], vec![7; safe::MAX_SAFE])).unwrap();
    let mut slowest = Duration::ZERO;
    for _ in 0..60 {
        for _ in 0..50 {
            // Irgendwann ist die Leitung weg, das darf sein.
            let _ = deaf.link.send(&Packet::AskSafe([7; 32]));
        }
        slowest = slowest.max(good.ask(&Packet::AskSafe([8; 32]), |p| matches!(p, Packet::Safe(_))).unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("höchstens {slowest:?}");
    host.stop();
    // Wer auf den Tauben wartet, hängt `STUCK` lang, also 10 s. Auf einem vollen Rechner
    // dauern schon die anderen Tests nebenher ein paar Sekunden.
    assert!(slowest < Duration::from_secs(6), "{slowest:?}");
}

/// Eine Leitung davor, auf der alles so lange unterwegs ist wie im Internet.
fn far_away(host: &Target, delay: Duration) -> Target {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    let (host, listener) = (host.to_string(), TcpListener::bind("127.0.0.1:0").unwrap());
    let here = Target::Ip(listener.local_addr().unwrap());
    let carry = move |mut from: TcpStream, mut to: TcpStream| {
        let (put, take) = channel::<(Instant, Vec<u8>)>();
        std::thread::spawn(move || {
            for (at, data) in take {
                std::thread::sleep(at.saturating_duration_since(Instant::now()));
                let _ = to.write_all(&data);
            }
            let _ = to.shutdown(Shutdown::Both);
        });
        std::thread::spawn(move || {
            let mut data = [0; 65536];
            while let Ok(n @ 1..) = from.read(&mut data) {
                let _ = put.send((Instant::now() + delay, data[..n].to_vec()));
            }
        });
    };
    std::thread::spawn(move || {
        for near in listener.incoming().flatten() {
            let far = TcpStream::connect(&host).unwrap();
            [&near, &far].iter().for_each(|s| s.set_nodelay(true).unwrap());
            carry(near.try_clone().unwrap(), far.try_clone().unwrap());
            carry(far, near);
        }
    });
    here
}

/// Ein Kunde, der wirklich bezahlt.
struct Customer {
    caller: Caller,
    channel: Channel,
}

impl Customer {
    fn new(host: &Host, secret: Bytes32, channel: Channel) -> Self {
        let mut caller = host.call(Pass::Known(secret));
        caller.link.send(&Packet::Channel(channel.hello())).unwrap();
        let mut customer = Customer { caller, channel };
        // Erst abgleichen: Der Vermittler stellt sich ebenso vor.
        customer.step();
        customer
    }

    /// Beantwortet die nächste Nachricht des Vermittlers.
    fn step(&mut self) {
        loop {
            match self.caller.inbox.recv_timeout(Duration::from_secs(30)).expect("Antwort") {
                Event::Packet(_, Packet::Channel(m)) => {
                    if let Some(reply) = self.channel.handle(m).unwrap() {
                        self.caller.link.send(&Packet::Channel(reply)).unwrap();
                    }
                    return;
                }
                Event::Lost(_) => panic!("aufgelegt"),
                _ => {}
            }
        }
    }

    /// Beantwortet die nächste Nachricht, falls bis dahin eine kommt.
    fn try_step(&mut self, time: Duration) -> bool {
        let Ok(event) = self.caller.inbox.recv_timeout(time) else { return false };
        if let Event::Packet(_, Packet::Channel(m)) = event
            && let Some(reply) = self.channel.handle(m).unwrap()
        {
            self.caller.link.send(&Packet::Channel(reply)).unwrap();
        }
        true
    }

    fn change(&mut self, order: Option<Order>, change: Change) {
        if !self.channel.is_my_turn() {
            self.caller.link.send(&Packet::Channel(Message::AskTurn)).unwrap();
        }
        while !self.channel.is_my_turn() || !self.channel.is_settled() {
            self.step();
        }
        order.iter().for_each(|o| self.caller.link.send(&Packet::Orders(vec![*o])).unwrap());
        let message = self.channel.propose(change).unwrap();
        self.caller.link.send(&Packet::Channel(message)).unwrap();
        while !self.channel.is_settled() {
            self.step();
        }
        if let Some(turn) = self.channel.pass_turn() {
            self.caller.link.send(&Packet::Channel(turn)).unwrap();
        }
    }
}

/// Viele Kunden bezahlen gleichzeitig denselben Empfänger, etwa einen anderen Vermittler. In dessen Kanal
/// kommt alles zusammen, und dort gibt eine Unterschrift viele Zahlungen auf einmal weiter.
#[test]
fn one_channel_carries_many_payments() {
    let number = |name: &str, usual: usize| std::env::var(name).ok().and_then(|n| n.parse().ok()).unwrap_or(usual);
    let (payers, each, idle) = (number("MARBLES_PAIRS", 12), number("MARBLES_PAYMENTS", 5), number("MARBLES_IDLE", 0));
    let mut host = Host::with("lane", payers + 1 + idle, false, |n| if n == 0 { MAX_ROOM } else { MAX_LOCKED }, |_, by_host, e| e.met = !by_host);
    let mut channels = std::mem::take(&mut host.channels);
    let mut shop = Customer::new(&host, host::counter(&bytes("secret", 0)), channels[0][1].take().unwrap());
    let people: Vec<_> = (1..=payers).map(|n| Customer::new(&host, bytes("secret", n), channels[n][0].take().unwrap())).collect();
    std::thread::sleep(Duration::from_millis(500));
    let delay = Params::regtest().channel_delay;
    let amount = COIN / 1000;
    let code = |n: usize, k: usize| bytes("lane", n * 1000 + k);
    let codes: HashMap<Hash, Bytes32> = (1..=payers).flat_map(|n| (0..each).map(move |k| code(n, k))).map(|c| (sha256(&c), c)).collect();
    // Wie mit Rechnungen: Der Empfänger kündigt jede Zahlung an, bevor jemand sie bezahlen kann.
    let told = number("MARBLES_UNTOLD", 0) == 0;
    let mut next: HashMap<Hash, Hash> = HashMap::new();
    for n in 1..=payers {
        let hashes: Vec<_> = (0..each).map(|k| sha256(&code(n, k))).collect();
        next.extend(hashes.windows(2).map(|w| (w[0], w[1])));
        if told {
            shop.caller.insist(&Packet::Expects(route::Hint::alias(&bytes("secret", 0), &hashes[0])));
        }
    }
    let start = Instant::now();
    let mut signed = 0;
    let times: Vec<Duration> = std::thread::scope(|s| {
        let running: Vec<_> = (1..).zip(people).map(|(n, mut payer)| s.spawn(move || {
            let mut times = vec![];
            for k in 0..each {
                let start = Instant::now();
                let hash = sha256(&code(n, k));
                let to = route::Hint { host: [0; 32], alias: route::Hint::alias(&bytes("secret", 0), &hash) };
                let order = Order { hash, to, amount, expiry: HEIGHT + last_call(delay) };
                payer.change(Some(order), Change::Lock { amount: route::cost(amount, 1), hash, expiry: order.expiry + hop(delay) });
                while !payer.channel.state().locked.is_empty() || !payer.channel.is_settled() {
                    payer.step();
                }
                times.push(start.elapsed());
            }
            times
        })).collect();
        // Der Empfänger löst alles ein, was inzwischen da ist.
        while shop.channel.balance() < codes.len() as u64 * amount {
            let changes: Vec<_> = shop.channel.state().locked.iter().map(|l| Change::Redeem(codes[&l.hash])).collect();
            if changes.is_empty() || !shop.channel.is_settled() {
                shop.step();
            } else if shop.channel.is_my_turn() {
                for hash in changes.iter().filter_map(|c| if let Change::Redeem(c) = c { next.get(&sha256(c)) } else { None }).filter(|_| told) {
                    shop.caller.insist(&Packet::Expects(route::Hint::alias(&bytes("secret", 0), hash)));
                }
                let message = shop.channel.propose_all(changes).unwrap();
                shop.caller.link.send(&Packet::Channel(message)).unwrap();
                signed += 1;
            } else {
                shop.caller.link.send(&Packet::Channel(Message::AskTurn)).unwrap();
                shop.step();
            }
            if let Some(turn) = shop.channel.pass_turn() {
                shop.caller.link.send(&Packet::Channel(turn)).unwrap();
            }
        }
        running.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    let (took, all) = (start.elapsed(), codes.len());
    let mean = times.iter().sum::<Duration>() / all as u32;
    println!("{all} Zahlungen an einen, {signed} Unterschriften des Empfängers, {:.0} je Sekunde, im Mittel {mean:?}", all as f64 / took.as_secs_f64());
    host.stop();
}

/// Paare bezahlen sich gleichzeitig über denselben Vermittler, alles mit echten Unterschriften.
#[test]
fn many_pay_at_once() {
    let number = |name: &str, usual: usize| std::env::var(name).ok().and_then(|n| n.parse().ok()).unwrap_or(usual);
    let (pairs, each) = (number("MARBLES_PAIRS", 8), number("MARBLES_PAYMENTS", 5));
    // Dazu Kunden, die gerade nichts tun.
    let mut host = Host::new("pay", 2 * pairs + number("MARBLES_IDLE", 0));
    // Einfacher Weg in Millisekunden.
    if let far @ 1.. = number("MARBLES_DELAY", 0) {
        host.listen = far_away(&host.listen, Duration::from_millis(far as u64));
    }
    let delay = Params::regtest().channel_delay;
    let code = |pair: usize, k: usize| bytes("code", pair * 1000 + k);
    let mut people = vec![];
    for pair in 0..pairs {
        let (from, to) = (2 * pair, 2 * pair + 1);
        let mine = host.channels[from][0].take().unwrap();
        let theirs = host.channels[to][1].take().unwrap();
        let payer = Customer::new(&host, bytes("secret", from), mine);
        people.push((pair, payer, Customer::new(&host, host::counter(&bytes("secret", to)), theirs)));
    }
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    let times: Vec<Duration> = std::thread::scope(|s| {
        let running: Vec<_> = people
            .into_iter()
            .map(|(pair, mut payer, mut payee)| {
                s.spawn(move || {
                    let mut times = vec![];
                    for k in 0..each {
                        let start = Instant::now();
                        let hash = sha256(&code(pair, k));
                        let to = route::Hint { host: [0; 32], alias: route::Hint::alias(&bytes("secret", 2 * pair + 1), &hash) };
                        let order = Order { hash, to, amount: COIN / 100, expiry: HEIGHT + last_call(delay) };
                        let lock = Change::Lock { amount: route::cost(order.amount, 1), hash, expiry: order.expiry + hop(delay) };
                        payer.change(Some(order), lock);
                        while payee.channel.state().locked.is_empty() || !payee.channel.is_settled() {
                            payee.step();
                        }
                        payee.change(None, Change::Redeem(code(pair, k)));
                        while !payer.channel.state().locked.is_empty() || !payer.channel.is_settled() {
                            payer.step();
                        }
                        times.push(start.elapsed());
                    }
                    assert_eq!(payer.channel.balance(), 5 * COIN - each as u64 * route::cost(COIN / 100, 1));
                    assert_eq!(payee.channel.balance(), each as u64 * COIN / 100);
                    times
                })
            })
            .collect();
        running.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    let took = start.elapsed();
    let mean = times.iter().sum::<Duration>() / times.len() as u32;
    println!("{pairs} Paare, {} Zahlungen in {took:?}: {:.0} je Sekunde, je Zahlung {mean:?}, höchstens {:?}", times.len(), times.len() as f64 / took.as_secs_f64(), times.iter().max().unwrap());
    host.stop();
}

/// Ein Kunde will sein Guthaben umziehen und dabei doppelt kassieren. Der Vermittler sperrt drüben
/// nur, was er hier sicher hat, und behält genug Zeit, es sich zu holen.
#[test]
fn a_cheating_customer_never_gets_paid_twice() {
    let mut host = Host::open("cheat", 8, true);
    let delay = Params::regtest().channel_delay;
    let code = |n: usize| sha256(&Opening::new(&bytes("seed", 2 * n + 1), crate::crypto::Address { version: 1, hash: [0; 32] }).code());
    let last = HEIGHT + last_call(delay);
    let amount = 2 * COIN;
    let mut attempt = |n: usize, lock: u64, wanted: u64, hash: Hash, expiry: u64, whose: usize| {
        let [own, seat] = &mut host.channels[n];
        let (own, seat) = (own.take().unwrap(), seat.take().unwrap());
        let mut own = Customer::new(&host, bytes("secret", n), own);
        let mut seat = Customer::new(&host, host::counter(&bytes("secret", n)), seat);
        let to = route::Hint { host: [0; 32], alias: route::Hint::alias(&bytes("secret", whose), &hash) };
        let order = Order { hash, to, amount: wanted, expiry: last };
        seat.change(Some(order), Change::Lock { amount: lock, hash, expiry });
        // Entweder kommt die Sperre im eigenen Kanal an, oder die im Platz geht zurück.
        while !seat.channel.state().locked.is_empty() || !seat.channel.is_settled() {
            if own.try_step(Duration::from_millis(50)) && own.channel.is_settled() && !own.channel.state().locked.is_empty() {
                return Some((own, seat));
            }
            seat.try_step(Duration::from_millis(50));
        }
        assert_eq!((own.channel.state().locked.len(), seat.channel.balance()), (0, amount), "alles wie vorher");
        None
    };
    let time = last + hop(delay);
    assert!(attempt(0, amount - 1, amount, code(0), time, 0).is_none(), "weniger gesperrt als verlangt");
    assert!(attempt(1, amount, amount, code(1), time - hop(delay), 1).is_none(), "zu kurz gesperrt");
    assert!(attempt(2, amount, amount, bytes_hash("other"), time, 2).is_none(), "umsonst nur mit dem Räumungscode");
    assert!(attempt(3, amount, amount, code(3), time, 7).is_none(), "umsonst nur zu sich selbst");
    // So ist es richtig: derselbe Betrag, und unsere Sperre läuft viel früher ab als die des Kunden.
    let (mut own, seat) = attempt(4, amount, amount, code(4), time, 4).expect("ehrlich");
    let (there, here) = (own.channel.state().locked[0], seat.channel.state().locked[0]);
    assert_eq!((there.amount, there.hash, here.amount), (amount, code(4), amount));
    assert!(here.expiry >= there.expiry + own.channel.way_out() + seat.channel.way_out(), "Zeit für beide Wege");
    // Solange er packt, landet nichts Fremdes mehr im Platz.
    let mine = host.channels[5][0].take().unwrap();
    let mut payer = Customer::new(&host, bytes("secret", 5), mine);
    let hash = bytes_hash("payment");
    let order = Order { hash, to: route::Hint { host: [0; 32], alias: route::Hint::alias(&bytes("secret", 4), &hash) }, amount: 3 * COIN / 2, expiry: last };
    payer.change(Some(order), Change::Lock { amount: route::cost(order.amount, 1), hash, expiry: time });
    while !payer.channel.state().locked.is_empty() || !payer.channel.is_settled() {
        payer.step();
    }
    assert_eq!(payer.channel.balance(), amount, "kommt zurück");
    // Der Kunde löst ein. Damit gehört der Platz dem Vermittler, auch nach einem Neustart.
    let secret = Opening::new(&bytes("seed", 9), crate::crypto::Address { version: 1, hash: [0; 32] }).code();
    own.change(None, Change::Redeem(secret));
    assert_eq!(own.channel.balance(), 4 * COIN);
    drop(seat);
    let mut again = host.call(Pass::Known(host::counter(&bytes("secret", 4))));
    assert!(again.ask(&Packet::Ping, |p| matches!(p, Packet::Code(c) if *c == secret)).is_some(), "er kennt den Code");
    drop((again, own, payer));
    host.stop();
}

fn bytes_hash(name: &str) -> Hash {
    sha256(&bytes(name, 0))
}

/// Jemand an seinem zweiten Kanal: Darin liegt das Geld des Vermittlers.
fn seat_of(host: &mut Host, n: usize) -> Customer {
    let channel = host.channels[n][1].take().unwrap();
    Customer::new(host, host::counter(&bytes("secret", n)), channel)
}

/// Ein Vermittler, der sich beim `Host` ausweist.
fn atlas(n: u8) -> Atlas {
    Atlas::new(crate::crypto::KeyPair::ml_dsa(&[n; 32]))
}

impl Customer {
    fn show_badge(&mut self, atlas: &Atlas) -> Badge {
        let badge = atlas.badge(&Params::regtest(), &self.channel.address(), self.channel.me()).unwrap();
        self.caller.link.send(&Packet::Badge(badge.clone())).unwrap();
        badge
    }

    /// Zeigt eine Seite des Atlas: Dieser Vermittler hat Kanäle mit `near`.
    fn show_page(&mut self, atlas: &mut Atlas, near: &[Bytes32]) {
        atlas.update(&Params::regtest(), near, crate::ledger::now());
        let (_, page) = atlas.pages().next().unwrap();
        self.caller.link.send(&Packet::Page(page.clone())).unwrap();
    }

    fn is_thrown_out(&mut self) -> bool {
        self.caller.ask(&Packet::Ping, |_| false).is_none()
    }
}

/// Sperrt eine Zahlung zum Vermittler `to`, die dieser weiterreichen soll.
fn pay_towards(payer: &mut Customer, to: Bytes32, name: &str) -> Hash {
    pay_over(payer, to, name, 2)
}

/// Ebenso, wenn insgesamt `hosts` Vermittler auf dem Weg liegen.
fn pay_over(payer: &mut Customer, to: Bytes32, name: &str, hosts: u8) -> Hash {
    let (hash, delay) = (bytes_hash(name), Params::regtest().channel_delay);
    let order = Order { hash, to: route::Hint { host: to, alias: [5; 32] }, amount: COIN / 100, expiry: HEIGHT + last_call(delay) };
    payer.change(Some(order), Change::Lock { amount: route::cost(order.amount, hosts), hash, expiry: order.expiry + u64::from(hosts) * hop(delay) });
    hash
}

/// Kommt diese Zahlung hier an, bevor sie beim Zahlenden zurückgeht?
fn arrives(payer: &mut Customer, there: &mut Customer, hash: Hash) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        there.try_step(Duration::from_millis(20));
        if there.channel.state().locked.iter().any(|l| l.hash == hash) {
            return true;
        }
        payer.try_step(Duration::from_millis(20));
        if payer.channel.state().locked.iter().all(|l| l.hash != hash) {
            return false;
        }
    }
    panic!("weder angekommen noch zurück");
}

/// Ein Kunde gibt sich als ein anderer Vermittler aus. Bekäme er dessen Zahlungen, lägen sie tagelang
/// bei ihm fest.
#[test]
fn a_customer_cannot_pose_as_another_host() {
    let mut host = Host::with_friends("pose", 6, false, 1);
    let [mut far, mut own, mut beyond] = [1, 2, 3].map(atlas);
    let mut thief = seat_of(&mut host, 2);
    let mut real = seat_of(&mut host, 0);
    let badge = real.show_badge(&far);
    let mine = host.channels[1][0].take().unwrap();
    let mut payer = Customer::new(&host, bytes("secret", 1), mine);
    std::thread::sleep(Duration::from_millis(500));
    let hash = pay_towards(&mut payer, far.id, "far");
    assert!(arrives(&mut payer, &mut real, hash), "beim echten kam sie nie an");

    // Den Ausweis eines anderen Kanals vorzuzeigen nützt nichts, auch wenn der echte gerade weg ist.
    thief.caller.link.send(&Packet::Badge(badge)).unwrap();
    assert!(thief.is_thrown_out());
    // Ein Fremder mit eigener Nummer darf Vermittler sein, ganz ohne Erlaubnis. Aber zu wem er einen Weg hat,
    // zählt nur, wenn der andere es auch sagt.
    let mut stranger = seat_of(&mut host, 3);
    stranger.show_badge(&own);
    real.show_page(&mut far, &[[9; 32]]);
    assert!(real.caller.ask_safe().is_some());
    drop(real);
    std::thread::sleep(Duration::from_millis(500));
    stranger.show_page(&mut own, &[far.id, beyond.id]);
    beyond.update(&Params::regtest(), &[own.id], crate::ledger::now());
    stranger.caller.link.send(&Packet::Page(beyond.pages().next().unwrap().1.clone())).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let hash = pay_towards(&mut payer, own.id, "stranger");
    assert!(arrives(&mut payer, &mut stranger, hash), "Fremde kommen nicht mehr ins Netz");
    let hash = pay_over(&mut payer, beyond.id, "beyond", 3);
    assert!(arrives(&mut payer, &mut stranger, hash), "ein echter Weg über ihn");
    let hash = pay_over(&mut payer, far.id, "gone", 3);
    assert!(!arrives(&mut payer, &mut stranger, hash), "ein Lügner bekam sie");
    host.stop();
}

/// Wer eine Seite des Atlas fälscht, fliegt hinaus.
#[test]
fn a_forged_page_ends_the_connection() {
    let mut host = Host::new("forge", 1);
    let mut liar = seat_of(&mut host, 0);
    let mut own = atlas(1);
    liar.show_badge(&own);
    own.update(&Params::testnet(), &[[5; 32]], crate::ledger::now());
    let wrong_net = own.pages().next().unwrap().1.clone();
    liar.caller.link.send(&Packet::Page(wrong_net)).unwrap();
    assert!(liar.is_thrown_out());
    host.stop();
}

/// Was längst ausgezahlt ist, verschwindet mit der Zeit, sonst wird ein Vermittler jeden Tag langsamer.
/// Alles andere bleibt.
#[test]
fn only_old_closed_channels_are_forgotten() {
    let (old, young) = (HEIGHT - 150, HEIGHT - 20);
    let host = Host::with("forget", 5, false, |_| MAX_LOCKED, |n, by_host, e| {
        e.met = !by_host && n != 3;
        (e.closed, e.ended) = match (n, by_host) {
            // Ganz erledigt, gerade erst erledigt, zweiter Kanal noch offen, ein Bekannter, alles offen.
            (0 | 3, _) | (1 | 2, false) => (true, old),
            (1, true) => (true, young),
            _ => (false, 0),
        };
    });
    std::thread::sleep(Duration::from_millis(1_500));
    let names = peek(&host.dir.join("instant"));
    let there = |secret: Bytes32| names.contains(&Entry::new(secret, [0; 32], Address { version: 0, hash: [0; 32] }, None, 0).record());
    let left: Vec<_> = (0..5).map(|n| bytes("secret", n)).map(|s| [there(s), there(host::counter(&s))]).collect();
    assert_eq!(left, [[false; 2], [true; 2], [true; 2], [true; 2], [true; 2]]);
    host.stop();
}

/// Ein Nachbar betreibt hunderte Vermittler. Die echten der anderen Nachbarn bleiben trotzdem bekannt.
#[test]
fn invented_hosts_do_not_push_out_real_ones() {
    let mut host = Host::with_friends("invent", 3, false, 2);
    let (mut liar, mut real) = (seat_of(&mut host, 0), seat_of(&mut host, 1));
    let [mut lying, mut good, mut far] = [1, 2, 3].map(atlas);
    liar.show_badge(&lying);
    real.show_badge(&good);
    let mut invented: Vec<_> = (0..atlas::MAX_NEAR as u32).map(|n| Atlas::new(crate::crypto::KeyPair::ml_dsa(&sha256(&n.to_le_bytes()).0))).collect();
    let mut names: Vec<_> = invented.iter().map(|a| a.id).collect();
    names.sort_unstable();
    std::thread::sleep(Duration::from_millis(500));
    liar.show_page(&mut lying, &names);
    for some in invented.chunks_mut(32) {
        some.iter_mut().for_each(|a| liar.show_page(a, &[lying.id]));
        // Auch der Ehrliche holt ab, was für ihn ankommt.
        assert!(liar.caller.ask_safe().is_some() && real.caller.ask_safe().is_some());
    }
    real.show_page(&mut good, &[far.id]);
    real.show_page(&mut far, &[good.id]);
    std::thread::sleep(Duration::from_millis(500));
    let channel = host.channels[2][0].take().unwrap();
    let mut customer = Customer::new(&host, bytes("secret", 2), channel);
    let known = std::cell::RefCell::new(HashSet::new());
    let knows = |p: &Packet| {
        if let Packet::Reach(list) = p {
            known.borrow_mut().extend(list.iter().map(|(h, _)| *h));
        }
        [good.id, far.id, lying.id].iter().all(|id| known.borrow().contains(id))
    };
    // Beide holen weiter ab, was der Vermittler schickt. Sonst legte er auf, und ihre Freunde wären wieder unbekannt.
    let links = [liar, real].map(|c| {
        let Caller { link, inbox } = c.caller;
        std::thread::spawn(move || while inbox.recv_timeout(Duration::from_secs(60)).is_ok() {});
        link
    });
    assert!(customer.caller.ask(&Packet::Ping, knows).is_some());
    let count = known.borrow().iter().filter(|h| names.contains(h)).count();
    assert!(count > 200, "auch viele eines Nachbarn sind willkommen, solange Platz ist: {count}");
    drop(links);
    host.stop();
}

/// Einer lässt absichtlich so viele Zahlungen zu einem anderen Vermittler hängen, wie er kann. Alle anderen
/// kommen dort trotzdem noch durch.
#[test]
fn one_customer_cannot_block_the_way_to_another_host() {
    let mut host = Host::with_friends("jam", 3, false, 1);
    let mut far = seat_of(&mut host, 0);
    let id = atlas(1).id;
    far.show_badge(&atlas(1));
    let [bad, good] = [1, 2].map(|n| host.channels[n][0].take().unwrap());
    let mut bad = Customer::new(&host, bytes("secret", 1), bad);
    let mut good = Customer::new(&host, bytes("secret", 2), good);
    std::thread::sleep(Duration::from_millis(500));
    let mut stuck = 0;
    for n in 0..crate::channel::MAX_LOCKED {
        let hash = pay_towards(&mut bad, id, &format!("stuck-{n}"));
        stuck += usize::from(arrives(&mut bad, &mut far, hash));
    }
    let hash = pay_towards(&mut good, id, "honest");
    assert!(arrives(&mut good, &mut far, hash), "{stuck} hängende Zahlungen versperren den Weg");
    assert!(stuck > 0);
    host.stop();
}
