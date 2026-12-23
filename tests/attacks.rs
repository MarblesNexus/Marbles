//! Angriffe auf eine laufende Node: Speicher füllen, Blöcke zurückhalten, beschäftigen.

use marbles::dial::Links;
use marbles::chain::Chain;
use marbles::crypto::Hash;
use marbles::net::{Hello, Message, PROTOCOL};
use marbles::node::{Config, Handle, spawn};
use marbles::params::Params;
use marbles::pow::TestPow;
use marbles::store::Store;
use marbles::types::{Block, TxOutput};
use marbles::wallet::{Wallet, WalletFile};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(target_os = "linux")]
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

mod common;

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-attack-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        WalletFile::create(&dir.join("wallet.txt"), "nur zum Testen").unwrap();
        TempDir(dir)
    }
    fn start(&self, peers: &[SocketAddr]) -> Handle {
        spawn(self.config(peers)).unwrap()
    }
    fn config(&self, peers: &[SocketAddr]) -> Config {
        Config {
            params: Params::regtest(),
            dir: self.0.clone(),
            listen: Some("127.0.0.1:0".parse().unwrap()),
            onion: None,
            links: Links::to(peers),
            max_peers: 64,
            public: false,
            mine: None,
            tor: None, make_pow: || Box::new(TestPow),
            prune: false,
            verbose: false,
        }
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn addr(h: &Handle) -> SocketAddr {
    h.listen.unwrap()
}
fn height(h: &Handle) -> u64 {
    let status = h.command("status").unwrap();
    status.lines().find(|l| l.starts_with("Höhe")).unwrap().split_once(':').unwrap().1.trim().parse().unwrap()
}
fn greet(to: SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(to).unwrap();
    let genesis = Block::genesis(&Params::regtest()).header.id();
    let hello = Hello { protocol: PROTOCOL, genesis, height: 0, work: 0, nonce: 1, port: 0, complete_from: 0 };
    send(&mut s, &Message::Hello(hello));
    s
}
fn send(s: &mut TcpStream, m: &Message) -> bool {
    s.write_all(&m.frame(Params::regtest().network_id)).is_ok()
}

/// Kette mit einem fast vollen Block (rund 900 kB) an der Spitze, für alle Tests dieselbe.
fn big_chain() -> &'static [Block] {
    static BLOCKS: OnceLock<Vec<Block>> = OnceLock::new();
    BLOCKS.get_or_init(|| {
        let mut chain = Chain::new(Params::regtest(), Box::new(TestPow));
        let w = Wallet::from_seed(&[1; 32]);
        let mut blocks = vec![];
        let mut add = |chain: &mut Chain, txs| {
            let block = chain.template(txs, 0, w.address(), 1);
            chain.accept(block.clone(), u64::MAX / 2).unwrap();
            blocks.push(block);
        };
        (0..235).for_each(|_| add(&mut chain, vec![]));
        let to = [TxOutput { amount: 1000, to: w.address() }];
        let txs = (0..165).map(|i| w.pay_many(&chain, i, &to).unwrap()).collect();
        add(&mut chain, txs);
        assert!(blocks.last().unwrap().encode().len() > 850_000);
        blocks
    })
}

fn with_big_chain(name: &str) -> (TempDir, Handle, Hash) {
    let d = TempDir::new(name);
    let mut store = Store::open(&d.0.join("blocks.dat")).unwrap();
    big_chain().iter().for_each(|b| assert!(store.append(b).is_ok()));
    drop(store);
    let node = d.start(&[]);
    assert_eq!(height(&node), 236);
    (d, node, big_chain().last().unwrap().header.id())
}

/// Ein Kopf mit unmöglicher Zeit, ohne Rechenarbeit, von einer Node, die das Opfer selbst angerufen hat. Dorthin kommt
/// jeder: anmelden, einen Port nennen, auflegen und warten. Bis 0.7.2 beendete das die Node.
#[test]
fn impossible_time_does_not_stop_the_node() {
    let d = TempDir::new("time");
    let node = d.start(&[]);
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    let genesis = Block::genesis(&Params::regtest()).header.id();
    let hello = |nonce| {
        let port = trap.local_addr().unwrap().port();
        Message::Hello(Hello { protocol: PROTOCOL, genesis, height: 0, work: 0, nonce, port, complete_from: 0 })
    };
    let mut first = TcpStream::connect(addr(&node)).unwrap();
    assert!(send(&mut first, &hello(1)));
    std::thread::sleep(Duration::from_millis(500));
    drop(first);
    trap.set_nonblocking(true).unwrap();
    let start = Instant::now();
    let mut s = loop {
        if let Ok((s, _)) = trap.accept() {
            break s;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "kein Rückruf");
        std::thread::sleep(Duration::from_millis(20));
    };
    s.set_nonblocking(false).unwrap();
    assert!(send(&mut s, &hello(2)));
    let chain = Chain::new(Params::regtest(), Box::new(TestPow));
    let mut head = chain.template(vec![], 0, Wallet::from_seed(&[1; 32]).address(), 1).header;
    for time in [i64::MAX as u64, 1 << 63, (1 << 63) + 1, u64::MAX] {
        head.time = time;
        assert!(send(&mut s, &Message::Headers(vec![head.clone()])));
    }
    // Kommt die Antwort, sind auch die Köpfe davor bearbeitet.
    assert!(send(&mut s, &Message::GetRange { from: 0, count: 1 }));
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    while !matches!(Message::read(&mut s, Params::regtest().network_id).expect("die Node lebt"), Message::Headers(_)) {}
    assert_eq!(height(&node), 0);
    node.command("stop").unwrap();
    node.join().expect("gewolltes Ende ist kein Fehler");
}

/// Ein Megabyte ankündigen, aber nie fertig werden. Wer nichts liefern soll, kommt damit nicht weit.
#[test]
fn unordered_blocks_are_refused_at_the_first_bytes() {
    let d = TempDir::new("unordered");
    let node = spawn(Config { onion: Some("127.0.0.1:0".parse().unwrap()), ..d.config(&[]) }).unwrap();
    let crowd: Vec<_> = (0..20).map(|_| greet(node.onion.unwrap())).collect();
    std::thread::sleep(Duration::from_millis(500));
    // Block, Zahlungen eines Blocks, Beweise über Guthaben.
    for (i, mut s) in crowd.into_iter().enumerate() {
        let mut start = Params::regtest().network_id.to_le_bytes().to_vec();
        start.push([7, 14, 20][i % 3]);
        start.extend(1_000_000u32.to_le_bytes());
        start.extend([0; 4]);
        s.write_all(&start).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let end = s.read_to_end(&mut vec![]);
        assert!(!end.is_err_and(|e| matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)), "die Node wartet auf den Rest");
    }
    assert_eq!(height(&node), 0);
}

/// Große Blöcke bestellen und nie abholen.
#[test]
fn lazy_reader_cannot_fill_the_memory() {
    let (_d, node, big) = with_big_chain("lazy");
    let mut x = greet(addr(&node));
    for _ in 0..7 {
        send(&mut x, &Message::GetBlocks(vec![big; 8]));
    }
    std::thread::sleep(Duration::from_secs(4));
    // Was die Node für uns aufgehoben hat, kommt jetzt an.
    x.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (mut total, mut buffer) = (0, vec![0; 1 << 20]);
    while let Ok(n @ 1..) = x.read(&mut buffer) {
        total += n;
    }
    assert!(total < 25_000_000, "{} MB lagen für einen einzigen Peer bereit", total / 1_000_000);
}

/// Eine Nachricht bestellt dieselbe Zahlung eine Viertelmillion Mal. Früher legte die Node alle Kopien
/// an, bevor sie die Bestellung prüfte.
#[cfg(target_os = "linux")]
#[test]
fn one_question_cannot_fill_the_memory() {
    // Gemessen wird der ganze Prozess. Nebenher laufen andere Angriffe, also braucht dieser hier einen eigenen.
    if std::env::var_os("MARBLES_ALONE").is_none() {
        let mut alone = std::process::Command::new(std::env::current_exe().unwrap());
        let done = alone.args(["one_question_cannot_fill_the_memory", "--exact", "--nocapture"]).env("MARBLES_ALONE", "1").output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout) + String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    let (_d, node, big) = with_big_chain("copies");
    let peak = || {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:")).unwrap();
        line.trim().trim_end_matches(" kB").parse::<u64>().unwrap() / 1_000
    };
    let mut x = greet(addr(&node));
    std::thread::sleep(Duration::from_millis(500));
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let before = peak();
    send(&mut x, &Message::GetBlockTxs(big, vec![1; 27_000]));
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(height(&node), 236);
    println!("von {before} auf {} MB", peak());
    assert!(peak() < before + 50, "von {before} auf {} MB", peak());
}

/// Wer ohne Pause nach Guthaben fragt, bekommt seine Antworten, hält die Node aber nicht auf.
/// Der volle Block an der Spitze macht jede Runde teuer.
#[test]
fn endless_questions_leave_time_for_the_rest() {
    let (_d, node, _) = with_big_chain("questions");
    let done = Arc::new(AtomicBool::new(false));
    let to = Wallet::from_seed(&[1; 32]).address();
    let askers: Vec<_> = (0..4).map(|_| {
        let (mut s, done) = (greet(addr(&node)), done.clone());
        std::thread::spawn(move || {
            let mut answers = 0;
            while !done.load(Ordering::Relaxed) {
                send(&mut s, &Message::GetCoins(vec![to; 3]));
                while !matches!(Message::read(&mut s, Params::regtest().network_id).expect("Verbindung bleibt"), Message::Coins { .. }) {}
                answers += 1;
            }
            answers
        })
    }).collect();
    let (start, mut waits) = (Instant::now(), vec![]);
    while start.elapsed() < Duration::from_secs(4) {
        let asked = Instant::now();
        height(&node);
        waits.push(asked.elapsed());
        std::thread::sleep(Duration::from_millis(5));
    }
    done.store(true, Ordering::Relaxed);
    let answers: Vec<i32> = askers.into_iter().map(|a| a.join().unwrap()).collect();
    let busy: Duration = waits.iter().filter(|w| **w > Duration::from_millis(5)).sum();
    assert!(answers.iter().all(|n| *n > 0), "{answers:?}");
    assert!(busy < Duration::from_secs(2), "{busy:?} von 4 s belegt, {answers:?}");
}

/// Einen neuen Block als Erster ankündigen und dann nicht liefern.
#[test]
fn withheld_block_arrives_from_others() {
    let (da, db) = (TempDir::new("hold-a"), TempDir::new("hold-b"));
    let a = da.start(&[]);
    a.command("generate 5").unwrap();
    let b = db.start(&[addr(&a)]);
    let start = Instant::now();
    while height(&b) != 5 {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    // Der Angreifer hört bei A zu und ist bei B schneller.
    let mut ear = greet(addr(&a));
    let mut x = greet(addr(&b));
    std::thread::sleep(Duration::from_millis(300));
    let chain_tip = |s: &mut TcpStream| loop {
        if let Message::Headers(h) = Message::read(s, Params::regtest().network_id).unwrap()
            && h[0].height == 6
        {
            return h;
        }
    };
    // B ist kurz getrennt, damit die Reihenfolge feststeht.
    drop(b);
    a.command("generate 1").unwrap();
    let header = chain_tip(&mut ear);
    drop(x);
    let b = db.start(&[]);
    x = greet(addr(&b));
    send(&mut x, &Message::Headers(header));
    std::thread::sleep(Duration::from_millis(300));
    ["peers.txt", "peers-proven.txt"].iter().for_each(|list| drop(std::fs::remove_file(db.0.join(list))));
    // Jetzt meldet sich die ehrliche Node.
    let start = Instant::now();
    let dc = TempDir::new("hold-c");
    let _c = dc.start(&[addr(&a), addr(&b)]);
    while height(&b) != 6 {
        assert!(start.elapsed() < Duration::from_secs(20), "ein Angreifer hält den Block auf");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Acht Verbindungen stellen pausenlos die teuerste Frage. Die Node muss trotzdem
/// flott antworten.
#[test]
fn flood_of_questions_does_not_block_the_node() {
    let (_d, node, big) = with_big_chain("flood");
    let to = addr(&node);
    for _ in 0..8 {
        std::thread::spawn(move || {
            let mut x = greet(to);
            let mut reader = x.try_clone().unwrap();
            std::thread::spawn(move || {
                let mut buffer = vec![0; 1 << 20];
                while let Ok(1..) = reader.read(&mut buffer) {}
            });
            while send(&mut x, &Message::GetBlocks(vec![big; 8])) {}
        });
    }
    std::thread::sleep(Duration::from_secs(1));
    let mut slowest = Duration::ZERO;
    let mut busy = Duration::ZERO;
    for _ in 0..40 {
        let start = Instant::now();
        node.command("peers").unwrap();
        slowest = slowest.max(start.elapsed());
        busy += start.elapsed();
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(busy / 40 < Duration::from_millis(400), "im Schnitt {:?}, längstens {slowest:?}", busy / 40);
}

/// Verbindung mit wählbarer Absenderadresse. Das geht nur auf Linux, dort gehört uns ganz
/// 127.0.0.0/8.
#[cfg(target_os = "linux")]
fn greet_from(ip: [u8; 4], to: SocketAddr) -> Option<TcpStream> {
    let make = |ip: [u8; 4], port: u16| libc::sockaddr_in {
        sin_family: libc::AF_INET as u16,
        sin_port: port.to_be(),
        sin_addr: libc::in_addr { s_addr: u32::from_ne_bytes(ip) },
        sin_zero: [0; 8],
    };
    let (own, their) = (make(ip, 0), make([127, 0, 0, 1], to.port()));
    let size = size_of::<libc::sockaddr_in>() as u32;
    // SAFETY: Die Adressen leben bis nach den Aufrufen, der Socket gehört danach `TcpStream`.
    let mut s = unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        let s = TcpStream::from_raw_fd(fd);
        if libc::bind(fd, (&raw const own).cast(), size) != 0 || libc::connect(fd, (&raw const their).cast(), size) != 0 {
            return None;
        }
        s
    };
    let genesis = Block::genesis(&Params::regtest()).header.id();
    let hello = Hello { protocol: PROTOCOL, genesis, height: 0, work: 0, nonce: 1, port: 0, complete_from: 0 };
    send(&mut s, &Message::Hello(hello)).then_some(s)
}

/// Wer sich nur verbindet, darf die Adressliste nicht mit erfundenen Adressen füllen und die
/// echten verdrängen.
#[test]
fn invented_addresses_do_not_push_out_real_ones() {
    let dir = TempDir::new("addresses");
    let node = dir.start(&[]);
    for round in 0..3u8 {
        let mut s = greet(addr(&node));
        for part in 0..8u8 {
            let list = (0..100u8).map(|i| SocketAddr::from(([10, 100 + round, part, i], 9))).collect();
            assert!(send(&mut s, &Message::Addrs(list)));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    drop(node);
    let known = std::fs::read_to_string(dir.0.join("peers.txt")).unwrap().lines().count();
    assert!(known <= 60, "{known} erfundene Adressen gemerkt");
}

/// Immer neue schwache Zweige kosten uns Prüfungen. Irgendwann ist Schluss.
#[test]
fn endless_weak_headers_get_banned() {
    let (_d, node, _) = with_big_chain("weak");
    let mut x = greet(addr(&node));
    // Gleich jetzt: Hat der andere schon aufgelegt, nimmt macOS das nicht mehr an.
    x.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut sent = 0;
    'flood: for n in 0..20u8 {
        let mut side = Chain::new(Params::regtest(), Box::new(TestPow));
        let to = Wallet::from_seed(&[n + 50; 32]).address();
        for _ in 0..200 {
            let block = side.template(vec![], 0, to, 1);
            side.accept(block, u64::MAX / 2).unwrap();
        }
        if !send(&mut x, &Message::Headers(side.headers_from(1, 200))) {
            break 'flood;
        }
        sent += 200;
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut left = vec![];
    let end = x.read_to_end(&mut left);
    assert!(!end.is_err_and(|e| matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)), "nach {sent} Köpfen noch verbunden");
    assert!(sent >= 2000, "zu früh getrennt: {sent}");
    assert_eq!(height(&node), 236);
}

/// Viele zusammen dürfen auch nicht mehr Speicher belegen, als für alle vorgesehen ist.
#[cfg(target_os = "linux")]
#[test]
fn many_lazy_readers_share_one_limit() {
    let (_d, node, big) = with_big_chain("lazy-crowd");
    let mut crowd: Vec<_> = (0..60).filter_map(|i| greet_from([127, 1, i, 1], addr(&node))).collect();
    assert_eq!(crowd.len(), 60);
    // Jeder für sich bleibt knapp unter der Grenze für einen einzelnen Peer.
    for x in &mut crowd {
        send(x, &Message::GetBlocks(vec![big; 8]));
    }
    std::thread::sleep(Duration::from_secs(6));
    let total: usize = std::thread::scope(|s| {
        let readers: Vec<_> = crowd
            .iter_mut()
            .map(|x| {
                s.spawn(|| {
                    x.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let (mut total, mut buffer) = (0, vec![0; 1 << 20]);
                    while let Ok(n @ 1..) = x.read(&mut buffer) {
                        total += n;
                    }
                    total
                })
            })
            .collect();
        readers.into_iter().map(|r| r.join().unwrap()).sum()
    });
    // Einiges steckt zusätzlich in den Leitungen des Betriebssystems.
    assert!(total > 20_000_000, "der Versuch hat nichts belegt: {total}");
    assert!(total < 350_000_000, "{} MB lagen für 60 Peers bereit", total / 1_000_000);
    assert_eq!(height(&node), 236);
}

/// Was kosten viele Peers? Für die Wahl von `PEERS` und `PUBLIC_PEERS`. Aufruf:
/// cargo test --release --test attacks -- --ignored --nocapture
#[cfg(target_os = "linux")]
#[test]
#[ignore = "Messung"]
fn cost_of_many_peers() {
    let proc = |file: &str, name: &str| -> u64 {
        let text = std::fs::read_to_string(format!("/proc/self/{file}")).unwrap();
        text.lines().find_map(|l| l.strip_prefix(name)).unwrap().split_whitespace().next().unwrap().parse().unwrap()
    };
    let cpu = || {
        let mut t = unsafe { std::mem::zeroed::<libc::timespec>() };
        // SAFETY: `t` ist gültiger Speicher für das Ergebnis.
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &raw mut t) };
        t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
    };
    let d = TempDir::new("cost");
    let node = spawn(Config { max_peers: 2_000, ..d.config(&[]) }).unwrap();
    let mut crowd = vec![];
    for goal in [0u16, 64, 256, 1_000, 2_000] {
        while crowd.len() < goal.into() {
            let n = crowd.len() as u16;
            let mut quiet = greet_from([127, 1, (n >> 8) as u8, n as u8], addr(&node)).unwrap();
            quiet.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            Message::read(&mut quiet, Params::regtest().network_id).unwrap();
            crowd.push(quiet);
        }
        std::thread::sleep(Duration::from_secs(1));
        let (before, start) = (cpu(), Instant::now());
        std::thread::sleep(Duration::from_secs(5));
        let load = (cpu() - before) / start.elapsed().as_secs_f64() * 100.0;
        let files = std::fs::read_dir("/proc/self/fd").unwrap().count() - crowd.len();
        println!("{goal} Peers: {} kB, {} Threads, {files} Dateien, {load:.1} % CPU", proc("status", "VmRSS:"), proc("status", "Threads:"));
    }
    drop(node);
}

/// 200 Absender schicken beschädigte Nachrichten aller Art. Die Node läuft weiter, bleibt
/// auf ihrer Kette und gleicht sich nebenher mit einer ehrlichen ab.
#[cfg(target_os = "linux")]
#[test]
fn node_survives_a_storm_of_garbage() {
    let (_d, node, big) = with_big_chain("storm");
    let to = addr(&node);
    let headers: Vec<_> = big_chain().iter().rev().take(5).map(|b| b.header.clone()).collect();
    let next = big_chain().last().unwrap();
    let samples = [
        Message::Headers(headers),
        Message::Locate(vec![big, Hash([1; 32])]),
        Message::GetBlocks(vec![big]),
        Message::TxIds(vec![Hash([3; 32]); 9]),
        Message::GetTxs(vec![next.txs[1].txid()]),
        Message::Tx(Box::new(next.txs[1].clone())),
        Message::GetCompact(big),
        Message::GetBlockTxs(big, vec![0, 1]),
        Message::BlockTxs(big, vec![next.txs[1].clone()]),
        Message::GetRange { from: 3, count: 7 },
        Message::GetLeaf { tip: big, index: 5 },
        Message::GetLeafAtWork { tip: big, work: 9 },
        Message::GetCoins(vec![next.txs[1].outputs[0].to; 3]),
        Message::Addrs(vec!["127.0.0.1:1".parse().unwrap()]),
        Message::GetAddrs,
    ];
    let honest = TempDir::new("storm-honest");
    std::thread::scope(|s| {
        for t in 0..8u8 {
            let samples = &samples;
            s.spawn(move || {
                let mut dice = [t; 32];
                let mut roll = |below: usize| {
                    dice = marbles::crypto::tagged_hash("dice", &[&dice]).0;
                    usize::from(u16::from_le_bytes([dice[0], dice[1]])) % below
                };
                for n in 0..25u8 {
                    let Some(mut x) = greet_from([127, t + 1, n, 2], to) else { continue };
                    x.set_nonblocking(false).unwrap();
                    x.set_write_timeout(Some(Duration::from_millis(500))).unwrap();
                    for _ in 0..40 {
                        let good = samples[roll(samples.len())].frame(Params::regtest().network_id);
                        let mut data = good[13..].to_vec();
                        if !data.is_empty() && roll(3) > 0 {
                            let at = roll(data.len());
                            data[at] = [0, 1, 0x80, 0xff][roll(4)];
                        }
                        let mut frame = good[..5].to_vec();
                        frame.extend((data.len() as u32).to_le_bytes());
                        frame.extend(&marbles::crypto::tagged_hash("marbles/frame", &[&data]).0[..4]);
                        frame.extend(data);
                        if x.write_all(&frame).is_err() {
                            break;
                        }
                    }
                }
            });
        }
        let friend = honest.start(&[to]);
        let start = Instant::now();
        while height(&friend) != 236 {
            assert!(start.elapsed() < Duration::from_secs(40), "ehrliche Node kommt nicht durch");
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    assert_eq!(height(&node), 236);
    node.command("generate 1").unwrap();
    assert_eq!(height(&node), 237);
}

/// Was kostet eine lange Kette? 525.600 Blöcke sind ein Jahr. Aufruf:
/// cargo test --release --test attacks long_chain -- --ignored --nocapture
#[cfg(target_os = "linux")]
#[test]
#[ignore = "Messung"]
fn cost_of_a_long_chain() {
    use marbles::state::State;
    let memory = || -> u64 {
        // SAFETY: gibt nur freien Speicher zurück, sonst zählte er mit.
        unsafe { libc::malloc_trim(0) };
        let text = std::fs::read_to_string("/proc/self/status").unwrap();
        text.lines().find_map(|l| l.strip_prefix("VmRSS:")).unwrap().split_whitespace().next().unwrap().parse().unwrap()
    };
    let blocks: u64 = std::env::var("MARBLES_BLOCKS").ok().and_then(|n| n.parse().ok()).unwrap_or(50_000);
    let d = TempDir::new("long");
    let open = || {
        let (store, state) = (Store::open(&d.0.join("blocks.dat")).unwrap(), State::open(&d.0.join("state.db")).unwrap());
        Chain::open(Params::regtest(), Box::new(TestPow), store, Some(state)).unwrap()
    };
    let to = Wallet::from_seed(&[1; 32]).address();
    let (mut chain, start) = (open(), Instant::now());
    for _ in 0..blocks {
        let b = chain.template(vec![], 0, to, 1);
        chain.accept(b, 1_900_000_000).unwrap();
    }
    println!("{blocks} Blöcke übernommen in {:?}", start.elapsed());
    drop(chain);
    let (before, start) = (memory(), Instant::now());
    let chain = open();
    let (took, more) = (start.elapsed(), memory() - before);
    let disk: u64 = ["blocks.dat", "state.db"].iter().map(|f| std::fs::metadata(d.0.join(f)).unwrap().len()).sum();
    assert_eq!(chain.height(), blocks);
    println!("Start in {took:?}, {} Bytes Speicher und {} Bytes Platte je Block", more * 1024 / blocks, disk / blocks);
}

/// Alles, was hier ankommt, ist echt: richtige Blöcke, Köpfe, Zahlungen und Beweise. Nur kommt es durcheinander, doppelt,
/// ungefragt und zum falschen Block. Die Node darf auflegen, aber weder abstürzen noch sich etwas Falsches merken.
#[test]
fn real_messages_in_the_wrong_order_harm_nobody() {
    let w = Wallet::from_seed(&[1; 32]);
    let (mut main, mut side) = (Chain::new(Params::regtest(), Box::new(TestPow)), Chain::new(Params::regtest(), Box::new(TestPow)));
    let mut blocks = vec![];
    let mut add = |chain: &mut Chain, to, pays: bool| {
        let txs = if pays { (0..2).map(|i| w.pay_many(chain, i, &[TxOutput { amount: 1000, to: w.address() }]).unwrap()).collect() } else { vec![] };
        let block = chain.template(txs, 0, to, 1);
        chain.accept(block.clone(), u64::MAX / 2).unwrap();
        blocks.push(block.clone());
        block
    };
    for n in 0..24 {
        let block = add(&mut main, w.address(), n > 18);
        if n < 18 {
            side.accept(block, u64::MAX / 2).unwrap();
        }
    }
    (0..5).for_each(|_| drop(add(&mut side, Wallet::from_seed(&[2; 32]).address(), false)));
    let best = main.height();
    let friend_home = TempDir::new("order-friend");
    let mut store = Store::open(&friend_home.0.join("blocks.dat")).unwrap();
    blocks.iter().take(24).for_each(|b| assert!(store.append(b).is_ok()));
    drop(store);
    let friend = friend_home.start(&[]);
    assert_eq!(height(&friend), best);
    let (tip, coins) = (main.tip(), main.prove_coins(&[vec![w.address()]]).unwrap().remove(0));
    let (leaf, locator, to) = (main.prove_block(&tip, 3).map(Box::new), main.locator(), addr(&friend));
    let sent = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for t in 0..4 {
            let (blocks, coins, leaf, locator, sent) = (&blocks, &coins, &leaf, &locator, &sent);
            s.spawn(move || {
                for seed in 0..common::rounds(12) {
                    let mut dice = common::Dice::new("order", seed * 4 + t);
                    let home = TempDir::new(&format!("order-{t}-{seed}"));
                    let node = home.start(&[]);
                    let mut x = greet(addr(&node));
                    let mut answers = x.try_clone().unwrap();
                    std::thread::spawn(move || while answers.read(&mut [0; 65_536]).is_ok_and(|n| n > 0) {});
                    for _ in 0..300 {
                        let [a, b] = [0; 2].map(|_| &blocks[dice.roll(blocks.len())]);
                        let far = [0, 1, 7, u64::from(u32::MAX), u64::MAX][dice.roll(5)];
                        let id = if dice.roll(6) == 0 { Hash([9; 32]) } else { a.header.id() };
                        let message = match dice.roll(24) {
                            // Der Reihe nach, damit es auch vorangeht.
                            0..=4 => Message::Headers(blocks.iter().skip(dice.roll(3)).take(1 + dice.roll(24)).map(|b| b.header.clone()).collect()),
                            5..=7 => Message::Block(Box::new(a.clone())),
                            8 => Message::Compact(Box::new(marbles::net::Compact::new(a).unwrap())),
                            9 => Message::BlockTxs(id, b.txs.clone()),
                            10 => Message::GetBlockTxs(id, vec![0, 1, far as u32]),
                            11 => Message::Tx(Box::new(a.txs[dice.roll(a.txs.len())].clone())),
                            12 => Message::TxIds(a.txs.iter().map(marbles::types::Transaction::txid).collect()),
                            13 => Message::GetTxs(vec![b.txs[0].txid(); 3]),
                            14 => Message::Leaf(leaf.clone().filter(|_| dice.roll(2) == 0)),
                            15 => Message::Coins { tip: id, proofs: if dice.roll(2) == 0 { vec![] } else { coins.clone() } },
                            16 => Message::GetRange { from: far, count: far as u32 },
                            17 => Message::GetLeaf { tip: id, index: far },
                            18 => Message::GetLeafAtWork { tip: id, work: u128::from(far) << dice.roll(65) },
                            19 => Message::Locate(if dice.roll(2) == 0 { vec![] } else { locator.clone() }),
                            20 => Message::GetCoins(vec![w_address(); dice.roll(3)]),
                            21 => Message::GetCompact(id),
                            22 => Message::GetBlocks(vec![id, b.header.id(), id]),
                            _ => [Message::Ping, Message::GetAddrs][dice.roll(2)].clone(),
                        };
                        if !send(&mut x, &message) {
                            break;
                        }
                        sent.fetch_add(1, Ordering::Relaxed);
                    }
                    let reached = height(&node);
                    assert!(reached <= best, "{t}-{seed}: {reached}");
                    // Was auf der Platte liegt, taugt noch: Mit einem ehrlichen Nachbarn kommt sie an die Spitze.
                    drop(node);
                    let node = home.start(&[to]);
                    let start = Instant::now();
                    while height(&node) != best {
                        assert!(start.elapsed() < Duration::from_secs(30), "{t}-{seed}: bleibt bei {} stehen", height(&node));
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            });
        }
    });
    let sent = sent.load(Ordering::Relaxed);
    println!("{sent} Nachrichten");
    assert!(sent > 500, "{sent} sind zu wenig, der Test prüft nichts");
}

fn w_address() -> marbles::crypto::Address {
    Wallet::from_seed(&[1; 32]).address()
}
