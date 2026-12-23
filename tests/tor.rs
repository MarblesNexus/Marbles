//! Mit Proxy verlässt nichts das Heimnetz an ihm vorbei. Statt Tor läuft hier ein kleiner
//! SOCKS5-Server, der aufschreibt, was er erfährt.

use marbles::codec::Reader;
use marbles::conditions::{Condition, address_of, assemble, part};
use marbles::crypto::{Hash, KeyPair};
use marbles::dial::{Links, Target};
use marbles::light::{Config as LightConfig, Light};
use marbles::net::{Hello, Message, PROTOCOL};
use marbles::node::{Config, Handle, spawn};
use marbles::params::Params;
use marbles::pow::TestPow;
use marbles::signer::Signer;
use marbles::tor::{Engine, News, Tell};
use marbles::types::{Block, OutPoint, Transaction, TxOutput};
use marbles::wallet::WalletFile;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PASSWORD: &str = "nur zum Testen";

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-tor-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        WalletFile::create(&dir.join("wallet.txt"), PASSWORD).unwrap();
        TempDir(dir)
    }
    fn config(&self, links: Links) -> Config {
        Config {
            params: Params::regtest(),
            dir: self.0.clone(),
            listen: None,
            onion: None,
            links,
            max_peers: 64,
            public: false,
            mine: None,
            prune: false,
            tor: None, make_pow: || Box::new(TestPow),
            verbose: false,
        }
    }
    fn node(&self, links: Links) -> Handle {
        spawn(Config { listen: Some(local()), ..self.config(links) }).unwrap()
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn local() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}
fn onion(letter: &str) -> String {
    format!("{}.onion", letter.repeat(56))
}
fn links(names: &[&str], proxy: SocketAddr, only_peers: bool) -> Links {
    Links { peers: names.iter().map(|n| Target::parse(n, 17555).unwrap()).collect(), only_peers, proxy: Some(proxy), ..Links::default() }
}
fn field(h: &Handle, name: &str) -> String {
    let status = h.command("status").unwrap();
    status.lines().find(|l| l.starts_with(name)).unwrap().split_once(':').unwrap().1.trim().into()
}
fn wait(what: &str, ok: impl Fn() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(20), "Zeit abgelaufen: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn hello(nonce: u64) -> Message {
    let genesis = Block::genesis(&Params::regtest()).header.id();
    Message::Hello(Hello { protocol: PROTOCOL, genesis, height: 0, work: 0, nonce, port: 0, complete_from: 0 })
}
fn send(s: &mut TcpStream, m: &Message) {
    let _ = s.write_all(&m.frame(Params::regtest().network_id));
}

#[derive(Default)]
struct Seen {
    targets: Vec<String>,
    logins: Vec<Vec<u8>>,
}

/// Leitet Verbindungen zu bekannten Namen weiter, alle anderen lehnt er ab.
fn proxy(names: HashMap<String, SocketAddr>) -> (SocketAddr, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind(local()).unwrap();
    let (addr, seen) = (listener.local_addr().unwrap(), Arc::new(Mutex::new(Seen::default())));
    let (names, shared) = (Arc::new(names), seen.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (names, seen) = (names.clone(), shared.clone());
            std::thread::spawn(move || relay(stream, &names, &seen));
        }
    });
    (addr, seen)
}

fn take(s: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0; n];
    s.read_exact(&mut data)?;
    Ok(data)
}

fn relay(mut s: TcpStream, names: &HashMap<String, SocketAddr>, seen: &Mutex<Seen>) -> std::io::Result<()> {
    let methods = take(&mut s, 2)?;
    assert_eq!(methods[0], 5);
    assert!(take(&mut s, methods[1].into())?.contains(&2), "ohne Anmeldung teilen sich alle einen Weg durch Tor");
    s.write_all(&[5, 2])?;
    assert_eq!(take(&mut s, 1)?, [1]);
    let mut login = vec![];
    for _ in 0..2 {
        let len = take(&mut s, 1)?[0];
        login.extend(take(&mut s, len.into())?);
    }
    s.write_all(&[1, 0])?;
    let head = take(&mut s, 4)?;
    assert_eq!(head[..3], [5, 1, 0]);
    let host = match head[3] {
        1 => std::net::Ipv4Addr::from(<[u8; 4]>::try_from(take(&mut s, 4)?).unwrap()).to_string(),
        3 => {
            let len = take(&mut s, 1)?[0];
            String::from_utf8(take(&mut s, len.into())?).unwrap()
        }
        4 => std::net::Ipv6Addr::from(<[u8; 16]>::try_from(take(&mut s, 16)?).unwrap()).to_string(),
        other => panic!("unbekannte Art {other}"),
    };
    let port = take(&mut s, 2)?;
    {
        let mut seen = seen.lock().unwrap();
        seen.targets.push(format!("{host}:{}", u16::from_be_bytes([port[0], port[1]])));
        seen.logins.push(login);
    }
    let Some(to) = names.get(&host) else {
        return s.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]);
    };
    // Eine Antwort mit Namen ist erlaubt und verschiebt alles Folgende.
    s.write_all(&[5, 0, 0, 3, 3, b'a', b'b', b'c', 0, 1])?;
    let there = TcpStream::connect(to)?;
    let (mut from_there, mut to_here) = (there.try_clone()?, s.try_clone()?);
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut from_there, &mut to_here);
        let _ = to_here.shutdown(std::net::Shutdown::Both);
    });
    let mut to_there = there;
    let _ = std::io::copy(&mut s, &mut to_there);
    to_there.shutdown(std::net::Shutdown::Both)
}

#[test]
fn nodes_meet_through_the_proxy() {
    let (da, db) = (TempDir::new("meet-a"), TempDir::new("meet-b"));
    let hub = da.node(Links::default());
    hub.command("generate 3").unwrap();
    // Dieses Ende liest mit, was die Node über sich sagt.
    let spy = TcpListener::bind(local()).unwrap();
    let (name, spied) = (onion("a"), "seed.example.org".to_string());
    let names = [(name.clone(), hub.listen.unwrap()), (spied.clone(), spy.local_addr().unwrap())].into();
    let (addr, seen) = proxy(names);
    // Eine öffentliche IP-Adresse geht ebenfalls nur durch den Proxy.
    let home = db.node(links(&[&name, &spied, "9.9.9.9"], addr, true));
    wait("Abgleich", || field(&home, "Höhe") == "3");
    assert!(home.command("peers").unwrap().contains(&format!("{name}:17555 ausgehend")));

    let mut s = spy.accept().unwrap().0;
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let Message::Hello(first) = Message::read(&mut s, Params::regtest().network_id).unwrap() else { panic!() };
    assert_eq!(first.port, 0, "verrät den eigenen Port");
    drop(s);
    let mut s = spy.accept().unwrap().0;
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let Message::Hello(second) = Message::read(&mut s, Params::regtest().network_id).unwrap() else { panic!() };
    assert_ne!(first.nonce, second.nonce, "daran wäre die Node wiederzuerkennen");

    wait("IP-Adresse", || seen.lock().unwrap().targets.iter().any(|t| t == "9.9.9.9:17555"));
    let seen = seen.lock().unwrap();
    assert!(seen.targets.contains(&format!("{name}:17555")), "Namen kommen unaufgelöst an");
    assert_eq!(seen.logins.iter().collect::<HashSet<_>>().len(), seen.logins.len(), "jede Verbindung meldet sich anders an");
}

/// Der wichtigste Fall: Tor ist abgestürzt oder gar nicht installiert.
#[test]
fn without_the_proxy_nothing_goes_out() {
    let d = TempDir::new("dead");
    let target = TcpListener::bind(local()).unwrap();
    target.set_nonblocking(true).unwrap();
    // Ohne Proxy wäre dieses Ziel sofort erreichbar.
    let name = format!("localhost:{}", target.local_addr().unwrap().port());
    let dead = TcpListener::bind(local()).unwrap().local_addr().unwrap();
    let links = links(&[&name], dead, true);
    let trouble = |h: &Handle| h.command("view").unwrap().lines().any(|l| l.starts_with("hint warn trouble Tor antwortet nicht"));
    {
        let node = d.node(links.clone());
        wait("Hinweis", || trouble(&node));
        std::thread::sleep(Duration::from_secs(4));
        assert!(target.accept().is_err(), "heimlich direkt verbunden");
        assert_eq!(field(&node, "Peers"), "0");
    }
    let config = |links| LightConfig { params: Params::regtest(), dir: d.0.clone(), links, tor: None, make_pow: || Box::new(TestPow) };
    let mut light = Light::open(config(links.clone())).unwrap();
    let error = light.command(&["balance"]).unwrap().unwrap_err();
    assert!(error.contains("Läuft Tor"), "{error}");
    assert!(target.accept().is_err(), "leichte Wallet heimlich direkt verbunden");
    // Gegenprobe: Ohne Proxy kommt die Verbindung wirklich an.
    assert!(Links::default().dial(&links.peers[0]).is_ok());
    assert!(target.accept().is_ok());
}

#[test]
fn broken_proxies_are_no_way_around() {
    for answer in [&b"HTTP/1.1 400 Bad Request\r\n\r\n"[..], &[5, 255], &[4, 0], &[5, 0, 5, 1, 0, 1], &[5, 0, 5, 0, 0, 9], &[5]] {
        let listener = TcpListener::bind(local()).unwrap();
        let links = links(&["localhost:1"], listener.local_addr().unwrap(), true);
        std::thread::spawn(move || {
            let mut s = listener.accept().unwrap().0;
            let _ = s.write_all(answer);
            let _ = s.shutdown(std::net::Shutdown::Write);
            let _ = std::io::copy(&mut s, &mut std::io::sink());
        });
        assert!(links.dial(&links.peers[0]).is_err(), "{answer:?}");
    }
}

/// Über Tor kommen alle scheinbar vom selben Rechner. Ein Störer darf nicht alle aussperren.
#[test]
fn one_bad_visitor_does_not_lock_out_the_others() {
    let d = TempDir::new("visitors");
    let node = spawn(Config { onion: Some(local()), ..d.config(Links::default()) }).unwrap();
    let door = node.onion.unwrap();
    for _ in 0..3 {
        let mut bad = TcpStream::connect(door).unwrap();
        bad.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        bad.write_all(&[0x55; 500]).unwrap();
        let _ = std::io::copy(&mut bad, &mut std::io::sink());
    }
    let mut good: Vec<_> = (0..40).map(|_| TcpStream::connect(door).unwrap()).collect();
    good.iter_mut().enumerate().for_each(|(i, s)| send(s, &hello(1000 + i as u64)));
    // Mehr als sonst von einem Rechner, aber nie alle Plätze der Node.
    wait("Besucher", || field(&node, "Peers") == "32");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(field(&node, "Peers"), "32");
    assert!(node.command("peers").unwrap().lines().all(|l| l == "über-tor:0 eingehend"));
}

#[test]
fn light_wallet_works_through_the_proxy() {
    let (da, dl) = (TempDir::new("light-a"), TempDir::new("light-l"));
    let hub = da.node(Links::default());
    hub.command("generate 3").unwrap();
    let name = onion("b");
    let (addr, seen) = proxy([(name.clone(), hub.listen.unwrap())].into());
    let config = LightConfig { params: Params::regtest(), dir: dl.0.clone(), links: links(&[&name], addr, true), tor: None, make_pow: || Box::new(TestPow) };
    Light::open(config).unwrap().command(&["balance"]).unwrap().unwrap();
    assert_eq!(seen.lock().unwrap().targets, [format!("{name}:17555")]);
}

#[test]
fn contradictory_settings_do_not_start() {
    let d = TempDir::new("contra");
    let tor = Links { proxy: Some("127.0.0.1:9050".parse().unwrap()), ..Links::default() };
    let public: SocketAddr = "9.9.9.9:17555".parse().unwrap();
    for config in [
        Config { public: true, ..d.config(tor.clone()) },
        Config { listen: Some(public), ..d.config(tor) },
        Config { onion: Some(public), ..d.config(Links::default()) },
        Config { onion: Some("0.0.0.0:0".parse().unwrap()), ..d.config(Links::default()) },
        d.config(Links { only_peers: true, ..Links::default() }),
    ] {
        assert!(spawn(config).is_err());
    }
}

/// Ein neugieriger Peer: hört alles mit und fragt nach einer Zahlung, von der er nichts wissen darf.
struct Spy {
    addr: SocketAddr,
    heard: Arc<Mutex<Vec<Message>>>,
    line: Arc<Mutex<Option<TcpStream>>>,
}

impl Spy {
    fn new() -> Self {
        let listener = TcpListener::bind(local()).unwrap();
        let spy = Spy { addr: listener.local_addr().unwrap(), heard: Arc::default(), line: Arc::default() };
        let (heard, line) = (spy.heard.clone(), spy.line.clone());
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                send(&mut s, &hello(getrandom_u64()));
                *line.lock().unwrap() = Some(s.try_clone().unwrap());
                while let Ok(message) = Message::read(&mut s, Params::regtest().network_id) {
                    heard.lock().unwrap().push(message);
                }
            }
        });
        spy
    }
    fn say(&self, message: &Message) {
        send(self.line.lock().unwrap().as_mut().unwrap(), message);
    }
    fn count(&self, what: impl Fn(&Message) -> bool) -> usize {
        self.heard.lock().unwrap().iter().filter(|m| what(m)).count()
    }
    fn is_told(&self, id: &Hash) -> bool {
        self.count(|m| matches!(m, Message::TxIds(ids) if ids.contains(id)) || matches!(m, Message::Tx(tx) if tx.txid() == *id)) > 0
    }
    /// Alles vor dieser Frage ist beantwortet, wenn die Antwort da ist.
    fn settle(&self) {
        // Den ersten Block bekommt nur, wer danach fragt. Andere Köpfe kommen auch von selbst, sobald es einen neuen gibt.
        let answers = || self.count(|m| matches!(m, Message::Headers(h) if h.len() == 1 && h[0].height == 0));
        let before = answers();
        self.say(&Message::GetRange { from: 0, count: 1 });
        wait("Antwort an den Lauscher", || answers() > before);
    }
    /// Gibt die Node diese Zahlung heraus? Und fragt sie nach, wenn man sie nur nennt?
    fn probe(&self, id: Hash) -> (bool, bool) {
        let given = || self.count(|m| matches!(m, Message::Tx(tx) if tx.txid() == id));
        let asked = || self.count(|m| matches!(m, Message::GetTxs(ids) if ids.contains(&id)));
        let before = (given(), asked());
        self.say(&Message::GetTxs(vec![id]));
        self.say(&Message::TxIds(vec![id]));
        self.settle();
        (given() > before.0, asked() > before.1)
    }
}
/// Was `probe` bei einer Node sieht, die eine Zahlung kennt, und bei einer, die nichts von ihr weiß.
const KNOWN: (bool, bool) = (true, false);
const STRANGE: (bool, bool) = (false, true);

fn getrandom_u64() -> u64 {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).unwrap();
    u64::from_le_bytes(bytes)
}

/// Tor aus dem Baukasten: Der Test sagt, wann es durchkommt.
fn stand_in(port: u16) -> (Engine, Arc<Mutex<Vec<Tell>>>) {
    let tells = Arc::<Mutex<Vec<Tell>>>::default();
    let kept = tells.clone();
    let engine: Engine = Arc::new(move |_, _, tell| {
        tell(News::Port(port));
        kept.lock().unwrap().push(tell);
        Ok(Box::new(()))
    });
    (engine, tells)
}

fn pay(d: &TempDir, node: &Handle) -> Hash {
    let to = node.command("address new").unwrap();
    let mut ask = |line: &str| node.command(line);
    let sent = Signer { dir: &d.0, params: &Params::regtest(), node: &mut ask }.run(&["send", &to, "1.5"], PASSWORD).unwrap();
    let waiting = node.command("waiting").unwrap();
    let id = waiting.split_whitespace().find(|w| w.len() == 64).unwrap_or_else(|| panic!("{sent}\n{waiting}"));
    Hash(hex::decode(id).unwrap().try_into().unwrap())
}

/// Wer unsere Internetadresse sieht, darf nicht merken, dass eine Zahlung von uns kommt.
#[test]
fn own_payments_show_up_only_after_they_came_back() {
    let (dh, dw) = (TempDir::new("cover-h"), TempDir::new("cover-w"));
    // Die Einstiegs-Node ruft niemanden an, sonst spräche der Lauscher mit ihr statt mit uns.
    let quiet = Links { only_peers: true, ..Links::to(&["127.0.0.1:1".parse().unwrap()]) };
    let (hub, spy, name) = (dh.node(quiet), Spy::new(), onion("c"));
    let (addr, seen) = proxy([(name.clone(), hub.listen.unwrap())].into());
    let (engine, tells) = stand_in(addr.port());
    let entry = vec![Target::parse(&name, 17555).unwrap()];
    let links = |peers: &[SocketAddr]| Links { entries: entry.clone(), ..Links::to(peers) };
    let config = |peers: &[SocketAddr]| Config { tor: Some(engine.clone()), ..dw.config(links(peers)) };
    let id = {
        let wallet = spawn(config(&[hub.listen.unwrap(), spy.addr])).unwrap();
        wallet.command("generate 8").unwrap();
        wait("Abgleich", || field(&hub, "Höhe") == "8" && spy.line.lock().unwrap().is_some());
        assert!(tells.lock().unwrap().is_empty(), "ohne Grund gestartet");
        let id = pay(&dw, &wallet);
        wait("Start von Tor", || !tells.lock().unwrap().is_empty());
        spy.say(&Message::GetTxs(vec![id]));
        spy.settle();
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(field(&hub, "Wartende Txs"), "0");
        // Auch der eigene Block verrät sie nicht.
        wallet.command("generate 1").unwrap();
        assert!(wallet.command("waiting").unwrap().contains(&id.to_string()));
        assert!(!spy.is_told(&id), "der Lauscher weiß davon");
        // Er behauptet, sie zu kennen. Wer nicht nachfragt, hätte sich verraten.
        spy.say(&Message::TxIds(vec![id]));
        spy.settle();
        assert_eq!(spy.count(|m| matches!(m, Message::GetTxs(ids) if ids.contains(&id))), 1);
        id
    };
    // Nach einem Neustart weiß die Node noch, dass niemand davon wissen darf.
    spy.heard.lock().unwrap().clear();
    let wallet = spawn(config(&[hub.listen.unwrap(), spy.addr])).unwrap();
    wait("zweite Begrüßung", || spy.count(|m| matches!(m, Message::Hello(_))) > 0);
    spy.settle();
    assert!(!spy.is_told(&id) && field(&hub, "Wartende Txs") == "0");
    assert!(wallet.command("view").unwrap().contains("\ntor on"));

    // Jetzt kommt Tor durch: erst zur Einstiegs-Node, von dort zurück, dann an alle.
    let wake = || tells.lock().unwrap().iter().for_each(|tell| tell(News::Ready(true)));
    wait("Zahlung über Tor", || {
        wake();
        field(&hub, "Wartende Txs") == "1"
    });
    wait("Rückkehr", || spy.is_told(&id));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.targets.iter().collect::<HashSet<_>>().len(), 1);
    // Unser Tor erkennt uns am Kennwort, jede Verbindung geht trotzdem ihren eigenen Weg.
    assert!(seen.logins.iter().all(|l| l.len() == 64 + 32));
}

#[test]
fn only_the_user_may_send_it_openly() {
    let (dh, dw) = (TempDir::new("open-h"), TempDir::new("open-w"));
    let hub = dh.node(Links::default());
    let dead: Engine = Arc::new(|_, _, _| Err(std::io::Error::other("kaputt")));
    let entries = vec![Target::parse(&onion("d"), 17555).unwrap()];
    let links = Links { entries, ..Links::to(&[hub.listen.unwrap()]) };
    let wallet = spawn(Config { tor: Some(dead), ..dw.config(links.clone()) }).unwrap();
    wallet.command("generate 12").unwrap();
    wait("Abgleich", || field(&hub, "Höhe") == "12");
    pay(&dw, &wallet);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(field(&hub, "Wartende Txs"), "0", "von selbst direkt gesendet");
    assert_eq!(wallet.command("tor").unwrap(), "wait");
    // Der Nutzer erlaubt es für dieses Mal.
    wallet.command("tor-open").unwrap();
    wait("direkt", || field(&hub, "Wartende Txs") == "1");
    assert_eq!(wallet.command("tor").unwrap(), "direct");
    // Wieder an, dann ganz aus: Auch das gibt frei, was wartet.
    wallet.command("tor-on").unwrap();
    pay(&dw, &wallet);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(field(&hub, "Wartende Txs"), "1");
    wallet.command("tor-off").unwrap();
    wait("ausgeschaltet", || field(&hub, "Wartende Txs") == "2");
    drop(wallet);
    // Wer nur mit genannten Nodes spricht, vertraut ihnen auch seine Zahlungen an.
    let dead: Engine = Arc::new(|_, _, _| Err(std::io::Error::other("kaputt")));
    marbles::tor::choose(&dw.0, true).unwrap();
    let wallet = spawn(Config { tor: Some(dead), ..dw.config(Links { only_peers: true, ..links }) }).unwrap();
    pay(&dw, &wallet);
    wait("genannte Node", || field(&hub, "Wartende Txs") == "3");
}

/// Die leichte Wallet nennt in jeder Frage eigene Adressen, also geht alles über Tor.
#[test]
fn light_wallet_hides_everything() {
    let (da, dl) = (TempDir::new("hide-a"), TempDir::new("hide-l"));
    let hub = da.node(Links::default());
    hub.command("generate 3").unwrap();
    let name = onion("e");
    let (addr, seen) = proxy([(name.clone(), hub.listen.unwrap())].into());
    let (engine, tells) = stand_in(addr.port());
    let tor = marbles::tor::Tor::new(&dl.0, engine);
    let links = Links { entries: vec![Target::parse(&name, 17555).unwrap()], ..Links::default() };
    let mut light = Light::open(LightConfig { params: Params::regtest(), dir: dl.0.clone(), links, tor: Some(tor), make_pow: || Box::new(TestPow) }).unwrap();
    std::thread::spawn(move || {
        wait("Start von Tor", || !tells.lock().unwrap().is_empty());
        std::thread::sleep(Duration::from_millis(500));
        tells.lock().unwrap()[0](News::Ready(true));
    });
    light.command(&["balance"]).unwrap().unwrap();
    assert_eq!(seen.lock().unwrap().targets, [format!("{name}:17555")]);
    assert!(light.command(&["view"]).unwrap().unwrap().contains("\ntor on"));
    // Ausgeschaltet ist die Onion-Adresse nicht mehr zu erreichen, und die alte Verbindung ist weg.
    light.command(&["tor-off"]).unwrap().unwrap();
    assert!(light.command(&["balance"]).unwrap().is_err());
    assert_eq!(seen.lock().unwrap().targets.len(), 1);
}

/// Zwei gleiche Nodes hinter Tor, jede mit einem Lauscher. Die erste bekommt einen eigenen Kanalschritt, die andere ist irgendwer.
struct Twins {
    nodes: [Handle; 2],
    spies: [Spy; 2],
    hub: Handle,
    /// Die Einstiegs-Node. Sie kennt nur, was über Tor kommt.
    door: Handle,
    tells: Arc<Mutex<Vec<Tell>>>,
    /// Ein bestätigtes Guthaben, dessen Schlüssel der Angreifer auch hat, wie bei einem Kanal.
    coin: (OutPoint, TxOutput),
    _dirs: [TempDir; 4],
}

fn shared() -> (KeyPair, [Condition; 1]) {
    let key = KeyPair::ml_dsa(&[42; 32]);
    let own = [Condition::keys(1, vec![key.id()])];
    (key, own)
}

impl Twins {
    fn new(name: &str) -> Self {
        let dirs = ["h", "d", "m", "s"].map(|d| TempDir::new(&format!("{name}-{d}")));
        let [dh, dd, dm, ds] = &dirs;
        let quiet = Links { only_peers: true, ..Links::to(&["127.0.0.1:1".parse().unwrap()]) };
        let hub = dh.node(quiet.clone());
        hub.command("generate 12").unwrap();
        let to = address_of(&shared().1).unwrap();
        let mut ask = |line: &str| hub.command(line);
        let line = ["send", &to.encode(Params::regtest().address_prefix), "1"];
        let sent = Signer { dir: &dh.0, params: &Params::regtest(), node: &mut ask }.run(&line, PASSWORD).unwrap();
        let id = sent.split_whitespace().find(|w| w.len() == 64).unwrap();
        let paid = hex::decode(hub.command(&format!("pending {id}")).unwrap()).unwrap();
        let paid = Transaction::read(&mut Reader::new(&paid)).unwrap();
        hub.command("generate 1").unwrap();
        // Die Einstiegs-Node kennt die Kette, danach ist sie allein: Bei ihr liegt nichts im Weg.
        let door = dd.node(Links { only_peers: true, ..Links::to(&[hub.listen.unwrap()]) });
        wait("Kette am Einstieg", || field(&door, "Höhe") == "13");
        drop(door);
        let door = dd.node(quiet);
        let (addr, _) = proxy([(onion("e"), door.listen.unwrap())].into());
        let (engine, tells) = stand_in(addr.port());
        let entries = vec![Target::parse(&onion("e"), 17555).unwrap()];
        let spies = [Spy::new(), Spy::new()];
        let start = |d: &TempDir, spy: &Spy| {
            let links = Links { entries: entries.clone(), ..Links::to(&[hub.listen.unwrap(), spy.addr]) };
            spawn(Config { tor: Some(engine.clone()), ..d.config(links) }).unwrap()
        };
        let nodes = [start(dm, &spies[0]), start(ds, &spies[1])];
        wait("Lauscher", || spies.iter().all(|s| s.line.lock().unwrap().is_some()));
        wait("Abgleich", || nodes.iter().all(|n| field(n, "Höhe") == "13"));
        let index = paid.outputs.iter().position(|o| o.to == to).unwrap();
        let coin = (OutPoint { txid: paid.txid(), index: index as u32 }, paid.outputs[index]);
        Twins { nodes, spies, hub, door, tells, coin, _dirs: dirs }
    }
    /// Gibt das Guthaben mit dieser Gebühr aus.
    fn make(&self, fee: u64) -> Transaction {
        let ((key, own), (at, coin)) = (shared(), self.coin);
        let outputs = vec![TxOutput { amount: coin.amount - fee, to: coin.to }];
        let mut tx = Transaction { version: 1, height: 0, inputs: vec![at], outputs, unlocks: vec![] };
        let spend = tx.spend(&Params::regtest(), &[coin]);
        tx.unlocks = vec![assemble(&own, 0, &[], None, vec![part(&own, 0, &key, &spend).unwrap()])];
        tx
    }
    /// Der Angreifer schickt beiden dasselbe.
    fn show(&self, tx: &Transaction) {
        self.spies.iter().for_each(|s| {
            s.say(&Message::Tx(Box::new(tx.clone())));
            s.settle();
        });
    }
    fn insist(&self, tx: &Transaction) {
        self.nodes[0].command(&format!("insist {}", hex::encode(tx.encode()))).unwrap();
    }
    fn deliver(&self) {
        wait("Schritt über Tor", || {
            self.tells.lock().unwrap().iter().for_each(|tell| tell(News::Ready(true)));
            field(&self.door, "Wartende Txs") == "1"
        });
    }
    fn probe(&self, id: Hash) -> [(bool, bool); 2] {
        self.spies.each_ref().map(|s| s.probe(id))
    }
}

/// Bei beiden liegt dasselbe Fremde im Weg, bei der einen liegt ein eigener Schritt daneben. Wer ihn aus dem Netz kennt und
/// beiden schickt, darf nicht merken, welche es ist. Fund G1 vom 29.12.2026.
#[test]
fn a_step_aside_does_not_tell_whose_it_is() {
    let t = Twins::new("aside");
    let (block, step) = (t.make(5_000_000), t.make(100_000));
    let id = step.txid();
    t.show(&block);
    t.insist(&step);
    assert_eq!(t.probe(id), [STRANGE; 2]);
    t.deliver();
    assert_eq!(t.probe(id), [STRANGE; 2]);
    t.show(&step);
    assert_eq!(t.probe(id), [STRANGE; 2], "daran erkennt man die Node");
    // Auch ein neuer Block bringt sie nicht dazu, davon zu erzählen.
    t.hub.command("generate 1").unwrap();
    wait("Block", || t.nodes.iter().all(|n| field(n, "Höhe") == "14"));
    assert_eq!(t.probe(id), [STRANGE; 2]);
    assert!(t.spies.iter().all(|s| !s.is_told(&id)));
}

/// Überbietet unser Schritt das Fremde, kennen beide es weiter, bis der Schritt aus dem Netz zu ihnen kommt. Ebenso, wenn das
/// Fremde erst nach unserem Schritt kommt. Fund G2 vom 29.12.2026.
#[test]
fn a_winning_step_does_not_tell_whose_it_is() {
    for first in [true, false] {
        let t = Twins::new(&format!("winning-{first}"));
        let (old, step) = (t.make(100_000), t.make(5_000_000));
        if first {
            t.show(&old);
        }
        t.insist(&step);
        if !first {
            t.show(&old);
        }
        assert_eq!((t.probe(old.txid()), t.probe(step.txid())), ([KNOWN; 2], [STRANGE; 2]), "daran erkennt man die Node");
        t.deliver();
        assert_eq!((t.probe(old.txid()), t.probe(step.txid())), ([KNOWN; 2], [STRANGE; 2]));
        t.show(&step);
        assert_eq!((t.probe(old.txid()), t.probe(step.txid())), ([STRANGE; 2], [KNOWN; 2]));
    }
}

/// Wer eine Zahlung beschleunigt, kennt die alte Fassung nach außen weiter, bis die neue aus dem Netz zurück ist. Sonst sähe
/// der Empfänger, welche Node sie als erste vergisst. Das hält auch einen Neustart aus. Fund G3 vom 29.12.2026.
#[test]
fn a_faster_payment_does_not_tell_whose_it_is() {
    let (dh, dw) = (TempDir::new("faster-h"), TempDir::new("faster-w"));
    let quiet = Links { only_peers: true, ..Links::to(&["127.0.0.1:1".parse().unwrap()]) };
    let (hub, spy) = (dh.node(quiet), Spy::new());
    let (addr, _) = proxy([(onion("f"), hub.listen.unwrap())].into());
    let entries = vec![Target::parse(&onion("f"), 17555).unwrap()];
    // Bei jedem Start ein neues Tor, das erst durchkommt, wenn der Test es sagt.
    let start = || {
        spy.heard.lock().unwrap().clear();
        let (engine, tells) = stand_in(addr.port());
        let links = Links { entries: entries.clone(), ..Links::to(&[hub.listen.unwrap(), spy.addr]) };
        let node = spawn(Config { tor: Some(engine), ..dw.config(links) }).unwrap();
        wait("Begrüßung", || spy.count(|m| matches!(m, Message::Hello(_))) > 0);
        wait("Hauptnode", || field(&node, "Peers") == "2");
        (node, tells)
    };
    let open = |tells: &Mutex<Vec<Tell>>| tells.lock().unwrap().iter().for_each(|tell| tell(News::Ready(true)));
    let listed = |node: &Handle| -> Vec<String> {
        let text = node.command("waiting").unwrap();
        text.split_whitespace().filter(|w| w.len() == 64).map(String::from).collect()
    };
    let faster = |node: &Handle, id: Hash| {
        let mut ask = |line: &str| node.command(line);
        Signer { dir: &dw.0, params: &Params::regtest(), node: &mut ask }.run(&["speedup", &id.to_string()], PASSWORD).unwrap();
        let [new] = &listed(node)[..] else { panic!("nur die neueste Fassung gehört in die Liste") };
        Hash(hex::decode(new).unwrap().try_into().unwrap())
    };
    let old = {
        let (node, tells) = start();
        node.command("generate 12").unwrap();
        wait("Abgleich", || field(&hub, "Höhe") == "12");
        let id = pay(&dw, &node);
        wait("Rückkehr", || {
            open(&tells);
            spy.is_told(&id)
        });
        id
    };
    let (second, balance) = {
        let (node, _tells) = start();
        assert_eq!(spy.probe(old), KNOWN);
        let first = faster(&node, old);
        assert!(first != old && spy.probe(old) == KNOWN && spy.probe(first) == STRANGE, "daran erkennt man die Node");
        let second = faster(&node, first);
        assert!(second != first && spy.probe(old) == KNOWN && spy.probe(second) == STRANGE);
        (second, node.command("balance").unwrap())
    };
    // Nach dem Neustart ist alles noch so, auch das Geheimnis.
    let (node, tells) = start();
    assert_eq!((listed(&node), node.command("balance").unwrap()), (vec![second.to_string()], balance));
    assert_eq!((spy.probe(old), spy.probe(second)), (KNOWN, STRANGE));
    wait("neue Fassung zurück", || {
        open(&tells);
        spy.is_told(&second)
    });
    assert_eq!((spy.probe(old), spy.probe(second)), (STRANGE, KNOWN));
    assert_eq!(listed(&node), [second.to_string()]);
    hub.command("generate 1").unwrap();
    wait("bestätigt", || field(&node, "Höhe") == "13" && listed(&node).is_empty());
}
