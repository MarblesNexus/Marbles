//! Mehrere echte Nodes über TCP auf dem eigenen Rechner.

use marbles::dial::Links;
use marbles::chain::Chain;
use marbles::crypto::{Hash, KeyPair};
use marbles::ledger::format_amount;
use marbles::mempool::Mempool;
use marbles::net::{Compact, Hello, Message, PROTOCOL};
use marbles::node::{Config, Handle, spawn};
use marbles::signer::Signer;
use marbles::params::{COIN, Params, block_reward};
use marbles::pow::TestPow;
use marbles::release::{Release, Version};
use marbles::store::{Store, prepare, set_aside};
use marbles::types::{Block, Header};
use marbles::wallet::{Wallet, WalletFile};
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PASSWORD: &str = "nur zum Testen";

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-net-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        WalletFile::create(&dir.join("wallet.txt"), PASSWORD).unwrap();
        TempDir(dir)
    }
    fn address(&self) -> String {
        WalletFile::open(&self.0.join("wallet.txt")).unwrap().address.encode("rmarble")
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn start(dir: &Path, peers: &[SocketAddr]) -> Handle {
    start_with(dir, peers, false)
}
fn start_with(dir: &Path, peers: &[SocketAddr], only_peers: bool) -> Handle {
    spawn(Config { links: Links { only_peers, ..Links::to(peers) }, ..config(dir) }).unwrap()
}
fn config(dir: &Path) -> Config {
    Config {
        params: Params::regtest(),
        dir: dir.into(),
        listen: Some("127.0.0.1:0".parse().unwrap()),
        onion: None,
        links: Links::default(),
        max_peers: 64,
        public: false,
        mine: None,
        tor: None, make_pow: || Box::new(TestPow),
        prune: false,
        verbose: false,
    }
}
/// Eine Zahlung wie aus der Oberfläche: Unterschrieben wird neben der Node.
fn signed(node: &Handle, dir: &Path, line: &str) -> Result<String, String> {
    let mut ask = |line: &str| node.command(line);
    Signer { dir, params: &Params::regtest(), node: &mut ask }.line(line).expect("braucht ein Passwort")
}
fn send(from: &Handle, dir: &TempDir, to: &TempDir, amount: &str, password: &str) -> Result<String, String> {
    signed(from, &dir.0, &format!("send {} {amount} {}", to.address(), hex::encode(password)))
}
fn addr(h: &Handle) -> SocketAddr {
    h.listen.unwrap()
}
fn field(h: &Handle, name: &str) -> String {
    let status = h.command("status").unwrap();
    let line = status.lines().find(|l| l.starts_with(name)).unwrap();
    line.split_once(':').unwrap().1.trim().into()
}
fn wait(what: &str, ok: impl Fn() -> bool) {
    let start = Instant::now();
    while !ok() {
        // macOS schreibt jeden Block bis auf die Platte durch, das dauert in Tests.
        assert!(start.elapsed() < Duration::from_secs(90), "Zeit abgelaufen: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn same_tip(a: &Handle, b: &Handle) -> bool {
    field(a, "Spitze") == field(b, "Spitze")
}
fn spendable(h: &Handle) -> String {
    h.command("balance").unwrap().lines().next().unwrap().replace("verfügbar: ", "")
}

#[test]
fn blocks_and_payments_travel_through_a_line_of_nodes() {
    let (da, db, dc) = (TempDir::new("line-a"), TempDir::new("line-b"), TempDir::new("line-c"));
    let a = start(&da.0, &[]);
    // Mehr als eine ID-Liste (500), damit auch das Weiterfragen geprüft wird.
    a.command("generate 900").unwrap();
    let b = start(&db.0, &[addr(&a)]);
    let c = start(&dc.0, &[addr(&b)]);
    wait("Erstabgleich", || same_tip(&a, &b) && same_tip(&a, &c));
    assert_eq!(field(&c, "Höhe"), "900");

    assert_eq!(send(&a, &da, &dc, "2.5", "falsches Passwort").unwrap_err(), "Passwort falsch");
    send(&a, &da, &dc, "2.5", PASSWORD).unwrap();
    wait("Zahlung erreicht C", || field(&c, "Wartende") == "1");
    c.command("generate 1").unwrap();
    wait("Block von C erreicht A", || same_tip(&a, &c));
    assert_eq!(field(&a, "Wartende"), "0");
    assert_eq!(spendable(&c), "2.50000000 MRBLS");
}

/// Ein Hinweis auf eine neue Version, unterschrieben mit dem Schlüssel fürs lokale Netz.
fn release(version: [u16; 3]) -> Release {
    Release::sign(&Params::regtest(), &KeyPair::slh_dsa(&[7; 32]), Version(version), false).unwrap()
}
fn urgent(version: [u16; 3]) -> Release {
    Release::sign(&Params::regtest(), &KeyPair::slh_dsa(&[7; 32]), Version(version), true).unwrap()
}
fn update(h: &Handle) -> Option<String> {
    h.command("view").unwrap().lines().find_map(|l| l.strip_prefix("hint info update ").map(String::from))
}

/// Der Hinweis kommt überall an, auch bei Nodes, die später dazukommen oder neu starten.
#[test]
fn a_new_version_is_announced_to_everyone() {
    let names = ["news-a", "news-b", "news-c", "news-d"];
    let [da, db, dc, dd] = names.map(TempDir::new);
    let a = start(&da.0, &[]);
    let b = start(&db.0, &[addr(&a)]);
    let c = start(&dc.0, &[addr(&b)]);
    a.command("generate 1").unwrap();
    wait("Abgleich", || same_tip(&a, &c));
    let code = |v| hex::encode(release(v).encode());

    // Die eigene Version ist keine Nachricht.
    assert!(a.command(&format!("release {}", code(Version::own().0))).is_ok());
    assert_eq!(update(&a), None);
    assert!(a.command(&format!("release {}", code([900, 1, 0]))).unwrap().ends_with("900.1.0"));
    wait("C erfährt davon", || update(&c).is_some_and(|t| t.contains("Version 900.1.0 ist da")));
    // Nur die neueste zählt.
    assert!(c.command(&format!("release {}", code([900, 0, 0]))).unwrap().ends_with("900.1.0"));
    c.command(&format!("release {}", code([900, 2, 0]))).unwrap();
    wait("auch zurück zu A", || update(&a).is_some_and(|t| t.contains("900.2.0")));

    let d = start(&dd.0, &[addr(&c)]);
    wait("Neue fragen selbst", || update(&d).is_some());
    drop(d);
    assert!(update(&start(&dd.0, &[])).unwrap().contains("900.2.0"));

    let mut bad = release([900, 3, 0]).encode();
    *bad.last_mut().unwrap() ^= 1;
    for (code, why) in [(hex::encode(bad), "Unterschrift"), ("00".into(), "lesbar"), ("x".into(), "lesbar")] {
        assert!(a.command(&format!("release {code}")).unwrap_err().contains(why));
    }
}

/// Eine Schwachstelle: Alle unter dieser Version sehen es rot und ganz oben, auch wer später dazukommt, und auch
/// noch, wenn danach etwas Gewöhnliches erscheint.
#[test]
fn urgent_news_reach_everyone() {
    let [da, db, dc] = ["urgent-a", "urgent-b", "urgent-c"].map(TempDir::new);
    let a = start(&da.0, &[]);
    let b = start(&db.0, &[addr(&a)]);
    a.command("generate 1").unwrap();
    wait("Abgleich", || same_tip(&a, &b));
    let red = |h: &Handle| h.command("view").unwrap().lines().find_map(|l| l.strip_prefix("hint ").map(String::from)).filter(|l| l.starts_with("bad update "));
    assert!(a.command(&format!("release {}", release([900, 0, 0]).code())).is_ok());
    wait("gewöhnlich", || update(&b).is_some());
    let reply = a.command(&format!("release {}", urgent([900, 0, 0]).code())).unwrap();
    assert!(reply.contains("Dringend") && reply.contains("900.0.0"), "{reply}");
    wait("dringend", || red(&b).is_some_and(|t| t.contains("Schwachstelle") && t.contains("900.0.0")));
    a.command(&format!("release {}", release([900, 0, 1]).code())).unwrap();
    wait("bleibt dringend", || red(&b).is_some_and(|t| t.contains("900.0.1")));
    drop(a);
    let c = start(&dc.0, &[addr(&b)]);
    wait("Neue fragen selbst", || red(&c).is_some());
    // Für niemanden unter ihr ist die eigene Version dringend.
    let own = Release::sign(&Params::regtest(), &KeyPair::slh_dsa(&[7; 32]), Version::own(), true).unwrap();
    let dd = TempDir::new("urgent-d");
    let d = start(&dd.0, &[]);
    d.command(&format!("release {}", own.code())).unwrap();
    assert!(red(&d).is_none() && update(&d).is_none());
    // Aus einer gewöhnlichen Meldung lässt sich keine dringende machen.
    assert!(d.command(&format!("release urgent:{}", release([900, 0, 0]).code())).unwrap_err().contains("Unterschrift"));
}

/// Ältere Versionen trennen sich bei unbekannten Nachrichten. Sie bekommen nur Fragen, die
/// sie kennen, und ihre Antwort darauf ist kein Fehler.
#[test]
fn older_nodes_never_see_the_announcement() {
    let da = TempDir::new("news-old");
    let a = start(&da.0, &[]);
    let mut old = Attacker::greeted(addr(&a));
    let (tip, index) = loop {
        if let Message::GetLeaf { tip, index } = old.next().unwrap() {
            break (tip, index);
        }
    };
    assert_eq!(Version::asked(&tip, index), Some((Version::default(), false)), "die alte Frage kommt zuerst");
    old.send(&Message::Leaf(None));
    // Die zweite Frage kennt er nicht. Für ihn ist sie die nach einem unbekannten Block.
    old.send(&Message::Leaf(None));
    a.command(&format!("release {}", release([900, 0, 0]).code())).unwrap();
    a.command(&format!("release {}", urgent([900, 0, 0]).code())).unwrap();
    a.command("generate 1").unwrap();
    loop {
        match old.next().unwrap() {
            Message::Release(_) => panic!("er hat nicht danach gefragt"),
            Message::Headers(_) => break,
            _ => {}
        }
    }
    // Wer fragt, bekommt es, aber nur, wenn es für ihn neu ist.
    for (known, fresh, urgent) in [([899, 0, 0], true, false), ([900, 0, 0], false, false), ([899, 0, 0], true, true), ([900, 0, 0], false, true)] {
        let mut x = Attacker::greeted(addr(&a));
        x.send(&Version(known).ask(urgent));
        loop {
            match x.next().unwrap() {
                Message::Release(r) => break assert!(fresh && r.version == Version([900, 0, 0]) && r.urgent == urgent),
                Message::Leaf(None) => break assert!(!fresh),
                _ => {}
            }
        }
    }
}

/// Gefälschte Hinweise bewirken nichts, und Drängler fliegen hinaus.
#[test]
fn forged_announcements_go_nowhere() {
    let da = TempDir::new("news-forged");
    let a = start(&da.0, &[]);
    let forged = Release::sign(&Params::regtest(), &KeyPair::slh_dsa(&[8; 32]), Version([999, 0, 0]), false).unwrap();
    let mut x = Attacker::greeted(addr(&a));
    for _ in 0..50 {
        x.send(&Message::Release(Box::new(forged.clone())));
    }
    // Nach der ersten Fälschung hört die Node diesem Peer gar nicht mehr zu.
    x.send(&Message::Release(Box::new(release([900, 0, 0]))));
    x.send(&Message::GetAddrs);
    while !matches!(x.next().unwrap(), Message::Addrs(_)) {}
    assert_eq!(update(&a), None);
    let mut y = Attacker::greeted(addr(&a));
    y.send(&Message::Release(Box::new(release([900, 0, 0]))));
    wait("andere dürfen", || update(&a).is_some());
    (0..20).for_each(|_| y.send(&Version::default().ask(true)));
    y.assert_kicked();
}

/// Eine Node zu Hause spricht nur mit ihren festen Peers und verrät niemanden.
#[test]
fn private_node_dials_and_reveals_nobody() {
    let names = ["priv-hub", "priv-other", "priv-home"];
    let [dh, d_other, d_home] = names.map(TempDir::new);
    let hub = start(&dh.0, &[]);
    let other = start(&d_other.0, &[addr(&hub)]);
    // Eine früher gelernte Adresse darf sie auch nicht mehr anwählen.
    let old = format!("{}\n", addr(&other));
    for file in ["peers.txt", "peers-proven.txt"] {
        std::fs::write(d_home.0.join(file), &old).unwrap();
    }
    let home = start_with(&d_home.0, &[addr(&hub)], true);
    hub.command("generate 3").unwrap();
    wait("Abgleich", || same_tip(&hub, &home) && same_tip(&hub, &other));

    let mut x = Attacker::greeted(addr(&home));
    x.send(&Message::Addrs(vec![addr(&other)]));
    x.send(&Message::GetAddrs);
    loop {
        match x.next().unwrap() {
            Message::GetAddrs => panic!("fragt Fremde nach Adressen"),
            Message::Addrs(addrs) => {
                assert_eq!(addrs, vec![]);
                break;
            }
            _ => {}
        }
    }
    // Länger als die Pause zwischen zwei Runden, in denen neue Peers gewählt werden.
    std::thread::sleep(Duration::from_secs(3));
    let peers = home.command("peers").unwrap();
    assert_eq!(peers.lines().filter(|l| l.contains("ausgehend")).count(), 1, "{peers}");
    assert!(peers.contains(&addr(&hub).to_string()), "{peers}");
    drop(home);
    assert_eq!(std::fs::read_to_string(d_home.0.join("peers.txt")).unwrap(), old, "alte Liste bleibt unberührt");
}

/// Wer nur eine Einstiegs-Node kennt, findet darüber auch später Dazugekommene und gibt
/// seinen Platz dort wieder frei.
#[test]
fn newcomer_finds_the_others_through_an_entry() {
    let dirs: Vec<_> = (0..7).map(|i| TempDir::new(&format!("entry-{i}"))).collect();
    let entry = start(&dirs[0].0, &[]);
    entry.command("generate 2").unwrap();
    // Eine tote Einstiegs-Node hält niemanden auf.
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let links = Links { entries: Links::to(&[dead, addr(&entry)]).peers, ..Links::default() };
    let early = spawn(Config { links, ..config(&dirs[1].0) }).unwrap();
    wait("Einstieg", || same_tip(&early, &entry));
    // Die anderen wählen selbst niemanden an, sie muss sie also finden.
    let later: Vec<_> = dirs[2..].iter().map(|d| start_with(&d.0, &[addr(&entry)], true)).collect();
    let begin = Instant::now();
    let line = format!("{} ausgehend", addr(&entry));
    while early.command("peers").unwrap().contains(&line) {
        assert!(begin.elapsed() < Duration::from_secs(50), "Platz der Einstiegs-Node bleibt belegt");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(entry);
    later[0].command("generate 1").unwrap();
    wait("ohne Einstieg", || later.iter().all(|n| same_tip(n, &early)) && field(&early, "Höhe") == "3");
    drop(early);
    let proven = std::fs::read_to_string(dirs[1].0.join("peers-proven.txt")).unwrap();
    assert!(!proven.contains(&line[..line.len() - 10]) && proven.lines().count() >= 4, "{proven}");
}

/// Alle selbst gewählten Verbindungen gehören einem Angreifer, der eine kürzere Kette zeigt.
/// Kennt die Node nur eine einzige ehrliche Adresse, findet sie trotzdem heraus und bleibt dort.
#[test]
fn a_surrounded_node_finds_the_real_chain() {
    let dirs: Vec<_> = (0..11).map(|i| TempDir::new(&format!("eclipse-{i}"))).collect();
    let honest = start_with(&dirs[0].0, &[], false);
    honest.command("generate 9").unwrap();
    let first = start_with(&dirs[1].0, &[], false);
    first.command("generate 2").unwrap();
    let mut evil = vec![];
    for d in &dirs[2..10] {
        evil.push(start_with(&d.0, &[addr(&first)], true));
    }
    let list: String = evil.iter().map(|e| format!("{}\n", addr(e))).collect();
    std::fs::write(dirs[10].0.join("peers-proven.txt"), list).unwrap();
    std::fs::write(dirs[10].0.join("peers.txt"), format!("{}\n", addr(&honest))).unwrap();
    let victim = start(&dirs[10].0, &[]);
    wait("echte Kette", || same_tip(&victim, &honest));
    let line = format!("{} ausgehend", addr(&honest));
    std::thread::sleep(Duration::from_secs(5));
    assert!(victim.command("peers").unwrap().contains(&line), "die ehrliche Verbindung bleibt");
}

/// Eine volle Node schickt Neue nicht mit leeren Händen weg.
#[test]
fn full_node_still_tells_newcomers_where_to_go() {
    let (da, db) = (TempDir::new("full-a"), TempDir::new("full-b"));
    let node = spawn(Config { max_peers: 1, ..config(&da.0) }).unwrap();
    let other = start(&db.0, &[addr(&node)]);
    wait("voll", || field(&node, "Peers") == "1");
    let mut x = Attacker::greeted(addr(&node));
    x.send(&Message::GetAddrs);
    loop {
        if let Message::Addrs(addrs) = x.next().unwrap() {
            assert!(addrs.contains(&addr(&other)));
            break;
        }
    }
    x.0.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    x.assert_kicked();
    assert_eq!(field(&node, "Peers"), "1");
    assert_eq!(field(&other, "Peers"), "1", "der feste Platz bleibt");
}

#[test]
fn split_network_reunites_and_keeps_payments() {
    let (da, db) = (TempDir::new("split-a"), TempDir::new("split-b"));
    let a = start(&da.0, &[]);
    let b = start(&db.0, &[addr(&a)]);
    a.command("generate 6").unwrap();
    wait("gemeinsame Basis", || same_tip(&a, &b));
    drop(b);

    send(&a, &da, &db, "1", PASSWORD).unwrap();
    a.command("generate 2").unwrap();
    // B soll A erst später finden. Sonst übernähme sie deren Block mit der Zahlung, statt ihn zu verdrängen.
    ["peers.txt", "peers-proven.txt"].iter().for_each(|list| drop(std::fs::remove_file(db.0.join(list))));
    let b = start(&db.0, &[]);
    b.command("generate 700").unwrap(); // tiefer Zweig, länger als eine ID-Liste
    drop(b);
    let b = start(&db.0, &[addr(&a)]);
    wait("längere Kette gewinnt", || same_tip(&a, &b) && field(&a, "Höhe").parse::<u64>().unwrap() >= 706);
    // Block mit der Zahlung wurde verdrängt, sie muss wieder warten.
    wait("Zahlung wartet wieder", || field(&a, "Wartende") == "1");
    // Auch B muss davon erfahren, sonst hinge sie fest, wenn nur B mint.
    wait("B kennt die Zahlung", || field(&b, "Wartende") == "1");
    b.command("generate 1").unwrap();
    wait("Zahlung bestätigt", || same_tip(&a, &b) && field(&b, "Wartende") == "0");
    let height: u64 = field(&a, "Höhe").parse().unwrap();
    assert_eq!(field(&a, "Coins"), format_amount((1..=height).map(block_reward).sum()));
}

#[test]
fn nodes_find_each_other_and_survive_restart() {
    let (da, db, dc) = (TempDir::new("find-a"), TempDir::new("find-b"), TempDir::new("find-c"));
    let b = start(&db.0, &[]);
    let a = start(&da.0, &[addr(&b)]);
    wait("A bei B", || field(&b, "Peers") == "1");
    let c = start(&dc.0, &[addr(&b)]);
    let port_a = format!(":{} ", addr(&a).port());
    let port_c = addr(&c);
    wait("C findet A über B", || {
        c.command("peers").unwrap().contains(&port_a) || field(&a, "Peers").parse::<u64>().unwrap() >= 2
    });
    // B fällt aus, A und C bleiben verbunden: kein zentraler Punkt.
    drop(b);
    c.command("generate 3").unwrap();
    wait("Abgleich ohne B", || same_tip(&a, &c));
    let tip = field(&c, "Spitze");
    drop(c);
    let c = start(&dc.0, &[]);
    assert_eq!(field(&c, "Spitze"), tip);
    assert_ne!(addr(&c), port_c);
}

struct Attacker(TcpStream);
impl Attacker {
    fn connect(to: SocketAddr) -> Self {
        let s = TcpStream::connect(to).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Attacker(s)
    }
    fn greeted(to: SocketAddr) -> Self {
        let p = Params::regtest();
        let mut a = Self::connect(to);
        let genesis = Block::genesis(&p).header.id();
        a.send(&Message::Hello(Hello { protocol: PROTOCOL, genesis, height: 9, work: 99, nonce: 1, port: 0, complete_from: 0 }));
        a
    }
    fn send(&mut self, m: &Message) {
        let _ = self.0.write_all(&m.frame(Params::regtest().network_id));
    }
    fn next(&mut self) -> std::io::Result<Message> {
        Message::read(&mut self.0, Params::regtest().network_id)
    }
    /// Liest, bis die Node auflegt.
    fn assert_kicked(mut self) {
        loop {
            match self.next() {
                Ok(_) => {}
                Err(e) => {
                    let timeout = matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut);
                    assert!(!timeout, "Node hat den Angreifer nicht getrennt");
                    return;
                }
            }
        }
    }
}

#[test]
fn garbage_gets_banned() {
    let d = TempDir::new("garbage");
    let node = start(&d.0, &[]);
    let mut x = Attacker::connect(addr(&node));
    x.0.write_all(&[0x55; 500]).unwrap();
    x.assert_kicked();
    // Gesperrt: Die nächste Verbindung wird sofort geschlossen.
    Attacker::connect(addr(&node)).assert_kicked();
    assert_eq!(field(&node, "Peers"), "0");
}

/// Nach einem Neubeginn rufen die alten Apps weiter hier an. Sie erfahren von der neuen Version, und niemand sperrt
/// die Adresse, von der gleich darauf die neue kommt.
#[test]
fn an_app_from_the_former_network_hears_of_the_new_version() {
    let d = TempDir::new("former");
    let node = start(&d.0, &[]);
    let old = Params::regtest().former[0];
    let call = |known: Version| {
        let mut s = TcpStream::connect(addr(&node)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let hello = Hello { protocol: PROTOCOL, genesis: Hash([9; 32]), height: 700, work: 5000, nonce: 1, port: 0, complete_from: 0 };
        for m in [Message::Hello(hello), Message::GetAddrs, Message::TxIds(vec![Hash([1; 32])]), known.ask(false)] {
            s.write_all(&m.frame(old)).unwrap();
        }
        let Message::Hello(hers) = Message::read(&mut s, old).unwrap() else { panic!("keine Begrüßung") };
        assert_eq!((hers.genesis, hers.height, hers.work), (Hash([9; 32]), 0, 0));
        Message::read(&mut s, old).unwrap()
    };
    assert_eq!(call(Version::default()), Message::Leaf(None), "sie weiß noch nichts");
    node.command(&format!("release {}", release([900, 1, 0]).code())).unwrap();
    let Message::Release(news) = call(Version::own()) else { panic!("kein Hinweis") };
    assert_eq!(news.version, Version([900, 1, 0]));
    assert_eq!(call(Version([900, 1, 0])), Message::Leaf(None), "schon bekannt");
    // Wer sich nur so ausgibt und uns mit Daten zuschüttet, fliegt bald hinaus.
    let s = TcpStream::connect(addr(&node)).unwrap();
    let flood = Message::TxIds(vec![Hash([1; 32]); 1000]).frame(old);
    wait("Ende der Geduld", || (&s).write_all(&flood).is_err());
    // Dieselbe Adresse, jetzt mit der neuen App.
    let mut x = Attacker::greeted(addr(&node));
    assert!(matches!(x.next().unwrap(), Message::Hello(_)));
    // Eine Nummer, die es nie gab, ist weiterhin Unsinn.
    TcpStream::connect(addr(&node)).unwrap().write_all(&Message::Ping.frame(old - 1)).unwrap();
    wait("Sperre", || {
        let mut x = Attacker::greeted(addr(&node));
        x.next().is_err()
    });
}

/// Ein Block, der genau während der Begrüßung kommt, geht nicht unter.
#[test]
fn a_block_during_the_greeting_is_announced() {
    let d = TempDir::new("greeting");
    let node = start(&d.0, &[]);
    let mut x = Attacker::connect(addr(&node));
    // Erst wer sich vorstellt, zählt als Peer. So lange, bis die Node abgehoben hat.
    std::thread::sleep(Duration::from_millis(500));
    node.command("generate 1").unwrap();
    let genesis = Block::genesis(&Params::regtest()).header.id();
    x.send(&Message::Hello(Hello { protocol: PROTOCOL, genesis, height: 0, work: 0, nonce: 1, port: 0, complete_from: 0 }));
    loop {
        if let Message::Headers(headers) = x.next().expect("Meldung kommt") {
            break assert_eq!(headers[0].height, 1);
        }
    }
}

#[test]
fn talking_before_hello_gets_banned() {
    let d = TempDir::new("nohello");
    let node = start(&d.0, &[]);
    let mut x = Attacker::connect(addr(&node));
    x.send(&Message::GetAddrs);
    x.assert_kicked();
}

#[test]
fn invalid_block_gets_banned() {
    let d = TempDir::new("badblock");
    let node = start(&d.0, &[]);
    let chain = Chain::new(Params::regtest(), Box::new(TestPow));
    let to = Wallet::from_seed(&[1; 32]).address();
    let mut bad = chain.template(vec![], 1, to, 0); // 1 Einheit zu viel
    bad.header.time = 1_797_897_601;
    let mut x = Attacker::greeted(addr(&node));
    x.send(&Message::Headers(vec![bad.header.clone()]));
    loop {
        if let Message::GetCompact(id) = x.next().unwrap() {
            assert_eq!(id, bad.header.id());
            break;
        }
    }
    x.send(&Message::Block(Box::new(bad)));
    x.assert_kicked();
    assert_eq!(field(&node, "Höhe"), "0");
}

/// Was auf einer anderen Spitze gilt, reichen auch ehrliche Nodes weiter. Wer sie dafür sperrt,
/// lässt einen Fremden mit ein paar eigenen Zahlungen das Netz zerlegen.
#[test]
fn payments_ahead_of_their_block_ban_nobody() {
    let d = TempDir::new("ahead");
    let (mut chain, w, node) = prepared(&d);
    let answers = |x: &mut Attacker| {
        x.send(&Message::GetAddrs);
        while !matches!(x.next().expect("Leitung steht noch"), Message::Addrs(_)) {}
    };
    let mut x = Attacker::greeted(addr(&node));
    let mut forged = w.pay(&chain, &Mempool::default(), w.address(), 1000).unwrap();
    // Reif erst mit dem Block, den die Node noch nicht hat. Danach fehlt ihr das Guthaben ganz.
    for _ in 0..2 {
        let next = chain.template(vec![], 0, w.address(), 1);
        chain.accept(next, u64::MAX / 2).unwrap();
    }
    let early: Vec<_> = (0..30).map(|n| w.pay(&chain, &Mempool::default(), w.address(), 29 * COIN - n).unwrap()).collect();
    early.into_iter().for_each(|tx| x.send(&Message::Tx(Box::new(tx))));
    answers(&mut x);
    assert_eq!(field(&node, "Wartende"), "0");
    // Eine falsche Unterschrift gilt nirgends.
    let last = forged.unlocks[0].len() - 1;
    forged.unlocks[0][last] ^= 1;
    for n in 0..20 {
        let mut tx = forged.clone();
        tx.outputs[0].amount -= n;
        x.send(&Message::Tx(Box::new(tx)));
    }
    x.assert_kicked();
}

/// Blöcke bestehen fast nur aus Zahlungen, die beim Empfänger schon warten.
#[test]
fn known_payments_are_not_sent_twice() {
    let (da, db) = (TempDir::new("small-a"), TempDir::new("small-b"));
    let a = start(&da.0, &[]);
    a.command("generate 30").unwrap();
    let b = start(&db.0, &[addr(&a)]);
    wait("Abgleich", || same_tip(&a, &b));
    for n in 0..5 {
        send(&a, &da, &db, &format!("0.{}", n + 1), PASSWORD).unwrap();
    }
    wait("Zahlungen bei B", || field(&b, "Wartende") == "5");
    let bytes = |h| field(h, "Blockdaten").split(' ').next().unwrap().parse::<u64>().unwrap();
    let before = bytes(&b);
    a.command("generate 1").unwrap();
    wait("Block bei B", || same_tip(&a, &b));
    let used = bytes(&b) - before;
    assert!(used < 600, "{used} Bytes für einen Block mit 5 Zahlungen zu je 4 kB");
    assert_eq!(field(&b, "Wartende"), "0");
}

/// Kette mit reifen Guthaben, ihr Schlüssel, und eine Node auf demselben Stand.
fn prepared(d: &TempDir) -> (Chain, Wallet, Handle) {
    let (mut chain, w) = (Chain::new(Params::regtest(), Box::new(TestPow)), Wallet::from_seed(&[1; 32]));
    let mut store = Store::open(&d.0.join("blocks.dat")).unwrap();
    for _ in 0..8 {
        let block = chain.template(vec![], 0, w.address(), 1);
        store.append(&block).unwrap();
        chain.accept(block, u64::MAX / 2).unwrap();
    }
    drop(store);
    let node = start(&d.0, &[]);
    assert_eq!(field(&node, "Höhe"), "8");
    (chain, w, node)
}

/// Hört dieser Peer binnen fünf Sekunden von dem Block?
fn hears_of(y: &mut Attacker, id: Hash) -> bool {
    let start = Instant::now();
    y.0.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    while start.elapsed() < Duration::from_secs(5) {
        match y.next() {
            Ok(Message::Headers(h)) if h.iter().any(|h| h.id() == id) => return true,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    false
}

/// Schickt einen neuen Block und davor, solange er unterwegs ist, noch diese Köpfe. Erfährt ein anderer Peer davon?
fn is_passed_on(name: &str, more: impl Fn(&Block, Header) -> Vec<Header>) -> bool {
    let d = TempDir::new(name);
    let (chain, w, node) = prepared(&d);
    let (mut x, mut y) = (Attacker::greeted(addr(&node)), Attacker::greeted(addr(&node)));
    wait("beide da", || field(&node, "Peers") == "2");
    let block = chain.template(vec![], 0, w.address(), 1);
    x.send(&Message::Headers(vec![block.header.clone()]));
    while x.next().unwrap() != Message::GetCompact(block.header.id()) {}
    for head in more(&block, chain.header(&chain.tip()).unwrap().clone()) {
        x.send(&Message::Headers(vec![head]));
    }
    x.send(&Message::Compact(Box::new(Compact::new(&block).unwrap())));
    wait("Block da", || field(&node, "Höhe") == "9");
    hears_of(&mut y, block.header.id())
}

/// Wer einen Block als Erster meldet, brachte die Node früher dazu, ihn für sich zu behalten. Ihr eigener Miner rechnete so
/// lange am alten weiter, bis zu 30 Sekunden. Fund H1 vom 29.12.2026.
#[test]
fn nobody_silences_a_new_block() {
    assert!(is_passed_on("once", |_, _| vec![]));
    assert!(is_passed_on("twice", |block, _| vec![block.header.clone()]), "derselbe Kopf noch einmal");
    // Ein Nebenblock unserer Spitze, den wir nicht haben und nie bekommen. Alte gibt es umsonst.
    let beside = |_: &Block, tip: Header| vec![Header { nonce: tip.nonce ^ 1, ..tip }];
    assert!(is_passed_on("beside", beside), "der Kopf eines Nebenblocks");
}

/// Legt der andere mitten im Nachladen auf, erfahren die Übrigen trotzdem, wie weit wir kamen.
#[test]
fn an_interrupted_download_is_announced() {
    let d = TempDir::new("interrupted");
    let (mut chain, w, node) = prepared(&d);
    let (mut x, mut y) = (Attacker::greeted(addr(&node)), Attacker::greeted(addr(&node)));
    wait("beide da", || field(&node, "Peers") == "2");
    let blocks: Vec<_> = (0..12).map(|_| {
        let block = chain.template(vec![], 0, w.address(), 1);
        chain.accept(block.clone(), u64::MAX / 2).unwrap();
        block
    }).collect();
    x.send(&Message::Headers(blocks.iter().map(|b| b.header.clone()).collect()));
    while !matches!(x.next().unwrap(), Message::GetBlocks(ids) if ids.len() < blocks.len()) {}
    for block in &blocks[..3] {
        x.send(&Message::Block(Box::new(block.clone())));
    }
    wait("drei Blöcke", || field(&node, "Höhe") == "11");
    drop(x);
    assert!(hears_of(&mut y, blocks[2].header.id()));
}

/// Fehlende Zahlungen werden nachgefragt. Weicht eine Unterschrift ab, kommt der ganze Block.
#[test]
fn compact_blocks_fill_gaps_and_fall_back() {
    let d = TempDir::new("compact");
    let (mut chain, w, node) = prepared(&d);
    let mut x = Attacker::greeted(addr(&node));
    let to = Wallet::from_seed(&[2; 32]).address();
    let wanted = |x: &mut Attacker, block: &Block| {
        x.send(&Message::Headers(vec![block.header.clone()]));
        while x.next().unwrap() != Message::GetCompact(block.header.id()) {}
        x.send(&Message::Compact(Box::new(Compact::new(block).unwrap())));
    };

    // Die Node kennt die Zahlung nicht.
    let tx = w.pay(&chain, &Mempool::default(), to, 1000).unwrap();
    let block = chain.template(vec![tx], 0, to, 1);
    wanted(&mut x, &block);
    while x.next().unwrap() != Message::GetBlockTxs(block.header.id(), vec![1]) {}
    x.send(&Message::BlockTxs(block.header.id(), vec![block.txs[1].clone()]));
    wait("ergänzter Block", || field(&node, "Höhe") == "9");
    chain.accept(block, u64::MAX / 2).unwrap();

    // Sie kennt sie, aber anders unterschrieben.
    let pay = || w.pay(&chain, &Mempool::default(), to, 2000).unwrap();
    let (known, mined) = (pay(), pay());
    assert!(known.txid() == mined.txid() && known != mined);
    x.send(&Message::Tx(Box::new(known)));
    wait("Zahlung wartet", || field(&node, "Wartende") == "1");
    let block = chain.template(vec![mined], 0, to, 1);
    wanted(&mut x, &block);
    while x.next().unwrap() != Message::GetBlocks(vec![block.header.id()]) {}
    x.send(&Message::Block(Box::new(block)));
    wait("ganzer Block", || field(&node, "Höhe") == "10" && field(&node, "Wartende") == "0");
}

#[test]
fn nonsense_in_the_block_relay_gets_banned() {
    for case in 0..3 {
        let d = TempDir::new(&format!("relay-{case}"));
        let (chain, w, node) = prepared(&d);
        let mut x = Attacker::greeted(addr(&node));
        let tip = chain.tip();
        match case {
            // Dieselbe Zahlung vielfach anfordern.
            0 => x.send(&Message::GetBlockTxs(tip, vec![0; 1000])),
            1 => x.send(&Message::GetBlockTxs(tip, vec![9])),
            _ => {
                let tx = w.pay(&chain, &Mempool::default(), w.address(), 1000).unwrap();
                let block = chain.template(vec![tx], 0, w.address(), 1);
                x.send(&Message::Headers(vec![block.header.clone()]));
                x.send(&Message::Compact(Box::new(Compact::new(&block).unwrap())));
                x.send(&Message::BlockTxs(block.header.id(), vec![]));
            }
        }
        x.assert_kicked();
        assert_eq!(field(&node, "Höhe"), "8");
    }
}

/// Eine sparsame Node verspricht nichts, was sie nicht hat.
#[test]
fn old_blocks_come_from_nodes_that_kept_them() {
    let (da, db, dc) = (TempDir::new("keep-a"), TempDir::new("keep-b"), TempDir::new("keep-c"));
    let a = start(&da.0, &[]);
    a.command("generate 900").unwrap();
    let b = start(&db.0, &[addr(&a)]);
    wait("Abgleich", || same_tip(&a, &b));
    drop(b);
    std::fs::remove_file(db.0.join("blocks.signatures/000000.dat")).unwrap();
    ["peers.txt", "peers-proven.txt"].iter().for_each(|list| drop(std::fs::remove_file(db.0.join(list))));
    let b = start(&db.0, &[]);
    assert!(same_tip(&a, &b));

    let c = start(&dc.0, &[addr(&b)]);
    wait("Hinweis", || c.command("view").unwrap().contains("alten Blöcke"));
    assert_eq!(field(&c, "Höhe"), "0");
    assert_eq!(field(&c, "Peers"), "1");
    drop(c);
    let c = start(&dc.0, &[addr(&b), addr(&a)]);
    wait("Abgleich über A", || same_tip(&a, &c));
    assert!(!c.command("view").unwrap().contains("alten Blöcke"));
}

#[test]
fn unsolicited_blocks_and_silent_peers_do_no_harm() {
    let d = TempDir::new("flood");
    let node = start(&d.0, &[]);
    let _silent: Vec<_> = (0..3).map(|_| Attacker::connect(addr(&node))).collect();
    let mut x = Attacker::greeted(addr(&node));
    x.send(&Message::TxIds(vec![Hash([7; 32]); 500]));
    let block = Block::genesis(&Params::regtest());
    for _ in 0..5 {
        x.send(&Message::Block(Box::new(block.clone())));
    }
    x.assert_kicked();
    node.command("generate 1").unwrap();
    assert_eq!(field(&node, "Höhe"), "1");
}

/// Wer die Kette in kleinen Stücken nachlädt, bekommt lauter alte Blöcke. Das sagt nichts über die eigene Uhr.
#[test]
fn loading_old_blocks_does_not_blame_the_clock() {
    let d = TempDir::new("clock");
    // Mit festgelegter Schwierigkeit gibt es keine Warnung.
    let params = Params { fixed_difficulty: false, ..Params::regtest() };
    let (mut chain, w) = (Chain::new(params.clone(), Box::new(TestPow)), Wallet::from_seed(&[1; 32]));
    let node = spawn(Config { params, ..config(&d.0) }).unwrap();
    let mut x = Attacker::greeted(addr(&node));
    for n in 0..8 {
        let blocks: Vec<_> = (0..2).map(|_| {
            let block = chain.template(vec![], 0, w.address(), 1);
            chain.accept(block.clone(), u64::MAX / 2).unwrap();
            block
        }).collect();
        x.send(&Message::Headers(blocks.iter().map(|b| b.header.clone()).collect()));
        while !matches!(x.next().unwrap(), Message::GetBlocks(_)) {}
        blocks.into_iter().for_each(|b| x.send(&Message::Block(Box::new(b))));
        wait("zwei Blöcke", || field(&node, "Höhe") == (2 + 2 * n).to_string());
    }
    let view = node.command("view").unwrap();
    assert!(!view.contains("Uhr"), "{view}");
}

/// Kommen Blöcke dicht hintereinander, trifft öfter einer vor seinem Vorgänger ein. Wer den dann nachreicht, wird
/// nie gesperrt, wer nur Köpfe ohne Vorgänger schickt, schon.
#[test]
fn honest_neighbours_may_be_early() {
    let d = TempDir::new("early");
    let (mut chain, w, node) = prepared(&d);
    let mut x = Attacker::greeted(addr(&node));
    let mut last = vec![];
    for _ in 0..80 {
        last = (0..2).map(|_| {
            let block = chain.template(vec![], 0, w.address(), 1);
            chain.accept(block.clone(), u64::MAX / 2).unwrap();
            block.header
        }).collect();
        x.send(&Message::Headers(vec![last[1].clone()]));
        x.send(&Message::Headers(last.clone()));
    }
    x.send(&Message::GetAddrs);
    while !matches!(x.next().expect("Leitung steht noch"), Message::Addrs(_)) {}
    for n in 0..80 {
        let mut lost = last[1].clone();
        lost.prev = Hash([n; 32]);
        x.send(&Message::Headers(vec![lost]));
    }
    x.assert_kicked();
}

/// Einer neuen Node zeigt jemand eine billige Kette. Sie warnt, bis genug Arbeit darin steckt.
#[test]
fn a_chain_without_enough_work_is_not_trusted() {
    let (da, db) = (TempDir::new("short-a"), TempDir::new("short-b"));
    let other = start(&da.0, &[]);
    other.command("generate 2").unwrap();
    let params = Params { min_work: 6, ..Params::regtest() };
    let node = spawn(Config { params, links: Links::to(&[addr(&other)]), ..config(&db.0) }).unwrap();
    wait("die kurze Kette", || same_tip(&node, &other));
    let warns = || node.command("view").unwrap().contains("Marbles lädt noch die Kette");
    assert!(warns() && node.command("status").unwrap().contains("ACHTUNG: Marbles lädt noch"));
    other.command("generate 4").unwrap();
    wait("die ganze Kette", || same_tip(&node, &other));
    assert!(!warns());
}

/// Am Tag des Starts bekommt ein Server nur eine neue Version. Die alte Kette kommt zur Seite, die Wallet
/// bleibt, und es geht im neuen Netz von vorn los.
#[test]
fn a_server_moves_to_another_network() {
    let d = TempDir::new("move");
    let genesis = |p: &Params| Block::genesis(p).header.id();
    let (old, new) = (Params::regtest(), Params { network_id: 99, birth: Some([7; 32]), ..Params::regtest() });
    let blocks = |dir: &Path| std::fs::metadata(dir.join("blocks.dat")).unwrap().len();
    let node = start(&d.0, &[]);
    node.command("generate 3").unwrap();
    std::fs::create_dir_all(d.0.join("instant")).unwrap();
    if cfg!(unix) {
        assert_eq!(set_aside(&d.0, &genesis(&new)).unwrap(), None, "die Node läuft noch");
    }
    let wallet = std::fs::read(d.0.join("wallet.txt")).unwrap();
    drop(node);
    let long = blocks(&d.0);
    assert_eq!(set_aside(&d.0, &genesis(&old)).unwrap(), None, "dasselbe Netz");
    let aside = set_aside(&d.0, &genesis(&new)).unwrap().unwrap();
    assert!(blocks(&aside) == long && aside.join("instant").exists() && !d.0.join("instant").exists());
    assert_eq!(set_aside(&d.0, &genesis(&new)).unwrap(), None, "nur einmal");
    assert_eq!(std::fs::read(d.0.join("wallet.txt")).unwrap(), wallet);
    let node = spawn(Config { params: new.clone(), ..config(&d.0) }).unwrap();
    assert_eq!(field(&node, "Höhe"), "0");
    node.command("generate 1").unwrap();
    drop(node);
    assert_eq!(set_aside(&d.0, &genesis(&new)).unwrap(), None);
    // Der alte Stand geht noch auf.
    assert_eq!(field(&start(&aside, &[]), "Höhe"), "3");
}

/// Beginnt das Testnetz neu, heißt auch der übliche Ordner anders. Wer nur aktualisiert, soll nicht vor einem leeren
/// Programm sitzen und glauben, seine Wallet wäre weg.
#[test]
fn the_wallet_comes_along_to_the_next_test_network() {
    let home = TempDir::new("along");
    let (old, new) = (home.0.join("testnet2"), home.0.join("testnet3"));
    let dirs = [&old, &new, &home.0.join("eigener"), &home.0.join("mainnet")];
    dirs.iter().for_each(|d| std::fs::create_dir_all(d).unwrap());
    let test = Params::testnet();
    prepare(&new, &test).unwrap();
    assert!(!new.join("wallet.txt").exists(), "wo keine war, kommt keine her");
    std::fs::copy(home.0.join("wallet.txt"), old.join("wallet.txt")).unwrap();
    std::fs::write(old.join("language.txt"), "en").unwrap();
    std::fs::write(old.join("peers.txt"), "1.2.3.4:5").unwrap();
    std::fs::write(old.join("wallet.addresses"), "Vorrat").unwrap();
    let read = |dir: &Path, name: &str| std::fs::read(dir.join(name)).ok();
    prepare(&new, &test).unwrap();
    assert!(read(&new, "wallet.txt").is_some() && read(&new, "wallet.txt") == read(&old, "wallet.txt"));
    assert_eq!((read(&new, "language.txt"), read(&new, "peers.txt")), (Some(b"en".to_vec()), None));
    assert_eq!(read(&new, "wallet.addresses").unwrap(), b"Vorrat");
    // Die neue lebt danach ihr eigenes Leben.
    std::fs::write(new.join("wallet.txt"), "weiter").unwrap();
    prepare(&new, &test).unwrap();
    assert_eq!(read(&new, "wallet.txt").unwrap(), b"weiter");
    // Nicht in einen selbst gewählten Ordner und nie ins echte Netz.
    prepare(dirs[2], &test).unwrap();
    prepare(dirs[3], &Params::mainnet([7; 32])).unwrap();
    assert!(read(dirs[2], "wallet.txt").is_none() && read(dirs[3], "wallet.txt").is_none());
}

/// Dasselbe mit einer Kette aus `testnet2`: Dort war der Kopf eines Blocks noch kürzer.
#[test]
fn a_chain_with_short_headers_moves_aside() {
    let d = TempDir::new("short");
    // Verweis auf die Freigaben, Version, Höhe, Vorgänger, Rest.
    let block = [&[7; 24][..], &1u32.to_le_bytes(), &1u64.to_le_bytes(), &[0xe6; 32], &[5; 400]].concat();
    let sum = &marbles::crypto::tagged_hash("marbles/store", &[&block]).0[..4];
    std::fs::write(d.0.join("blocks.dat"), [&(block.len() as u32).to_le_bytes()[..], sum, &block].concat()).unwrap();
    std::fs::create_dir_all(d.0.join("instant")).unwrap();
    let aside = prepare(&d.0, &Params::regtest()).unwrap().unwrap();
    assert!(aside.ends_with("old-network-e6e6e6e6") && aside.join("instant").exists());
    assert_eq!(field(&start(&d.0, &[]), "Höhe"), "0");
}
