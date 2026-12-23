//! Leichte Wallet: gegen nachgebaute Lügner und gegen echte Nodes.

use marbles::book::Own;
use marbles::chain::Chain;
use marbles::dial::Links;
use marbles::crypto::{Hash, KeyPair};
use marbles::difficulty;
use marbles::history::History;
use marbles::light::check::{Checker, Fault, Source};
use marbles::light::{Config as LightConfig, Light};
use marbles::net::{Hello, Message, PROTOCOL};
use marbles::node::{Config, Handle, spawn};
use marbles::release::{Release, Version};
use marbles::signer::Signer;
use marbles::params::{Params, seed_height};
use marbles::pow::{Pow, TestPow};
use marbles::state::State;
use marbles::store::Store;
use marbles::types::{Block, Header, Transaction, TxOutput};
use marbles::instant::Desk;
use marbles::wallet::{Wallet, WalletFile};
use marbles::words::{Hint, UNSAVED};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PASSWORD: &str = "nur zum Testen";

// -- Nachgebaute Ketten --------------------------------------------------

/// Schwierigkeit 4: Ein erfundener Block besteht die Prüfung in einem von vier Fällen.
fn params() -> Params {
    Params { initial_difficulty: 4, min_difficulty: 2, ..Params::testnet() }
}

#[derive(Clone, Default)]
struct Fake {
    headers: Vec<Header>,
    /// Behauptete Gesamtarbeit.
    works: Vec<u128>,
    /// Wird bei der ersten Frage aufgebaut.
    asked: usize,
}

impl Fake {
    fn new() -> Self {
        Fake { headers: vec![Block::genesis(&params()).header], works: vec![1], asked: 0 }
    }

    fn history(&self, count: usize) -> History {
        let mut h = History::default();
        self.headers.iter().zip(&self.works).take(count).for_each(|(b, w)| h.push(&b.id(), *w));
        h
    }

    fn cut(&self, len: usize) -> Self {
        Fake { headers: self.headers[..=len].to_vec(), works: self.works[..=len].to_vec(), asked: 0 }
    }

    /// Hängt `count` Blöcke an. `real`: mit echtem Arbeitsnachweis. `mark` unterscheidet Zweige.
    fn grow(mut self, count: usize, real: bool, mark: u8) -> Self {
        let p = params();
        let mut history = self.history(self.headers.len());
        for _ in 0..count {
            let parent = self.headers.last().unwrap();
            let height = parent.height + 1;
            let start = self.headers.get(1).map_or(0, |h| h.time);
            let mut header = Header {
                height,
                clock: height,
                prev: parent.id(),
                merkle: Hash([mark; 32]),
                history: history.root(),
                time: parent.time + 60,
                difficulty: difficulty::next(&p, start, parent.height, parent.time),
                nonce: 0,
                ..parent.clone()
            };
            let seed = self.headers[seed_height(height) as usize].id();
            while real && {
                let hash = TestPow.hash_all(&[(seed, header.encode())]).unwrap()[0];
                !difficulty::meets(&hash, header.difficulty)
            } {
                header.nonce += 1;
            }
            let work = self.works.last().unwrap() + u128::from(header.difficulty);
            history.push(&header.id(), work);
            self.works.push(work);
            self.headers.push(header);
        }
        self
    }
}

struct Served(Fake, History);
type Faults = Vec<(usize, Fault)>;

impl Source for &mut Served {
    fn ask(&mut self, question: &Message) -> Result<Message, Fault> {
        let Served(f, history) = &mut **self;
        f.asked += 1;
        let prove = |tip: &Hash, index: usize| {
            let count = f.headers.iter().rposition(|h| h.id() == *tip)?;
            Some(Box::new(history.prove(index as u64, count as u64, f.headers.get(index)?.id(), f.works[index])?))
        };
        Ok(match question {
            Message::GetRange { from, count } => {
                let from = (*from).min(f.headers.len() as u64 - 1) as usize;
                Message::Headers(f.headers.iter().skip(from).take((*count).min(200) as usize).cloned().collect())
            }
            Message::GetLeaf { tip, index } => Message::Leaf(prove(tip, *index as usize)),
            Message::GetLeafAtWork { tip, work } => Message::Leaf(prove(tip, f.works.partition_point(|w| w <= work))),
            _ => unreachable!(),
        })
    }
}

/// Nummer der gewählten Quelle, Kennung ihrer Spitze und alle Vorfälle.
fn judge(chains: &[&Fake]) -> (Result<(usize, Hash), Fault>, Faults) {
    let mut served: Vec<_> = chains.iter().map(|f| Served((*f).clone(), f.history(f.headers.len()))).collect();
    let (p, mut faults) = (params(), vec![]);
    let now = chains.iter().map(|f| f.headers.last().unwrap().time).max().unwrap();
    let mut checker = Checker { params: &p, pow: &TestPow, now, known: None, sources: served.iter_mut().collect() };
    let best = checker.best(&mut faults).map(|c| (c.source, c.id));
    (best, faults)
}

/// Zählt, wie viel nachgerechnet wird.
struct Counting(std::cell::Cell<usize>);
impl Pow for Counting {
    fn hash_all(&self, inputs: &[marbles::pow::PowInput]) -> Result<Vec<Hash>, String> {
        self.0.set(self.0.get() + inputs.len());
        TestPow.hash_all(inputs)
    }
}

/// Wer schon einmal geprüft hat, rechnet nur Neues nach. Erfundenes fällt trotzdem auf.
#[test]
fn a_known_tip_saves_work_but_not_care() {
    let old = Fake::new().grow(300, true, 1);
    let seen = Some((300, tip(&old), old.works[300]));
    let try_one = |chain: &Fake, known| {
        let mut served = Served(chain.clone(), chain.history(chain.headers.len()));
        let (p, pow, mut faults) = (params(), Counting(0.into()), vec![]);
        let now = chain.headers.last().unwrap().time;
        let ok = Checker { params: &p, pow: &pow, now, known, sources: vec![&mut served] }.best(&mut faults).is_ok();
        (ok, pow.0.get())
    };
    assert_eq!(try_one(&old, None), (true, 50));
    assert_eq!(try_one(&old, seen), (true, 0));
    let new = old.clone().grow(3, true, 1);
    assert_eq!(try_one(&new, seen), (true, 14));
    assert_eq!(try_one(&old.clone().grow(80, true, 1), seen), (true, 50), "zu lange her");
    // Erfundene Blöcke auf einer bekannten Spitze, und eine andere Kette derselben Länge.
    assert!(!try_one(&old.clone().grow(20, false, 2), seen).0);
    assert_eq!(try_one(&old.cut(290).grow(12, true, 3), seen), (true, 50));
    assert!(!try_one(&old.cut(290).grow(20, false, 3), seen).0);
}

fn tip(f: &Fake) -> Hash {
    f.headers.last().unwrap().id()
}

fn lied(faults: &[(usize, Fault)], who: usize) -> bool {
    faults.iter().any(|(s, f)| *s == who && matches!(f, Fault::Lie(_)))
}

#[test]
fn honest_nodes_agree_and_small_differences_are_fine() {
    let genesis = Fake::new();
    assert_eq!(judge(&[&genesis]), (Ok((0, tip(&genesis))), vec![]));
    for len in [1, 2, 49, 50, 51, 400] {
        let long = Fake::new().grow(len, true, 1);
        let short = long.cut(len - 1);
        // Ein kurzer ehrlicher Seitenzweig verliert, gilt aber nicht als Lüge.
        let side = long.cut(len / 2).grow(1, true, 2);
        assert_eq!(judge(&[&short, &long]), (Ok((1, tip(&long))), vec![]));
        let (best, faults) = judge(&[&side, &genesis, &long]);
        assert!(best.is_ok() && faults.is_empty(), "{len}: {faults:?}");
        if len > 2 {
            assert_eq!(best.unwrap().1, tip(&long));
        }
    }
}

/// Alle Lügner behaupten mehr Arbeit als die echte Kette.
#[test]
fn invented_work_is_exposed() {
    let honest = Fake::new().grow(6500, true, 1);
    let base = honest.cut(100);
    let liars = [
        ("alles erfunden", base.clone().grow(8000, false, 2)),
        ("kurzer Zweig erfunden", honest.cut(6300).grow(300, false, 2)),
        ("echtes Ende, erfundene Mitte", base.clone().grow(5400, false, 2).grow(1100, true, 2)),
        ("nur kurz vor dem Ende erfunden", base.grow(3500, true, 2).grow(2000, false, 2).grow(1100, true, 2)),
        ("echte Kette mit erfundener Verlängerung", honest.clone().grow(60, false, 2)),
    ];
    std::thread::scope(|s| {
        for (name, liar) in &liars {
            let honest = &honest;
            s.spawn(move || {
                assert!(liar.works.last() > honest.works.last(), "{name}");
                for order in 0..4 {
                    let who = usize::from(order % 2 == 0);
                    let chains = if who == 1 { [honest, liar] } else { [liar, honest] };
                    let (best, faults) = judge(&chains);
                    assert_eq!(best, Ok((1 - who, tip(honest))), "{name}: {faults:?}");
                    assert!(lied(&faults, who), "{name}: {faults:?}");
                }
            });
        }
    });
}

#[test]
fn wrong_sums_and_impossible_difficulty_are_exposed() {
    let honest = Fake::new().grow(300, true, 1);
    // Echte Blöcke, aber eine zu hohe Gesamtarbeit mittendrin.
    let mut inflated = honest.cut(200);
    *inflated.works.last_mut().unwrap() += 1_000_000;
    let inflated = inflated.grow(20, true, 2);
    let (best, faults) = judge(&[&inflated, &honest]);
    assert_eq!(best, Ok((1, tip(&honest))));
    assert!(lied(&faults, 0));

    // Schwierigkeit frei erfunden, um mit einem Block alle zu übertreffen.
    let mut jump = honest.cut(299).grow(1, false, 2);
    jump.headers[300].difficulty = 1 << 40;
    jump.works[300] = jump.works[299] + (1 << 40);
    let (best, faults) = judge(&[&jump, &honest]);
    assert_eq!(best, Ok((1, tip(&honest))));
    assert!(lied(&faults, 0));

    // Nur Lügner: lieber keine Antwort als eine falsche.
    assert!(judge(&[&jump, &inflated]).0.is_err());
}

#[test]
fn more_real_work_wins_even_after_a_long_split() {
    let ours = Fake::new().grow(3000, true, 1);
    let theirs = ours.cut(500).grow(2600, true, 2);
    for chains in [[&ours, &theirs], [&theirs, &ours]] {
        let (best, faults) = judge(&chains);
        assert_eq!(best.unwrap().1, tip(&theirs));
        assert_eq!(faults, vec![]);
    }
}

/// Antwortet erst richtig und verfälscht dann einzelne Bytes.
struct Garbled<'a> {
    from: &'a mut Served,
    dice: Option<[u8; 32]>,
}

impl Source for Garbled<'_> {
    fn ask(&mut self, question: &Message) -> Result<Message, Fault> {
        let answer = (&mut *self.from).ask(question)?;
        let Some(dice) = &mut self.dice else { return Ok(answer) };
        let mut roll = |below: usize| {
            *dice = marbles::crypto::tagged_hash("dice", &[&dice[..]]).0;
            usize::from(u16::from_le_bytes([dice[0], dice[1]])) % below
        };
        if roll(3) > 0 {
            return Ok(answer);
        }
        let mut data = answer.frame(1)[13..].to_vec();
        if data.len() > 8 {
            // Ganze Zahlen auf Extremwerte setzen findet mehr als einzelne Bits.
            let at = if roll(2) == 0 { [0, 4, 8, 48, 144, 152, 156][roll(7)] } else { roll(data.len()) };
            let at = at.min(data.len() - 8);
            let value = [0, 1, u64::MAX, u64::MAX - 1, 1 << 63, 7][roll(6)];
            data[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        let mut frame = answer.frame(1)[..5].to_vec();
        frame.extend((data.len() as u32).to_le_bytes());
        frame.extend(&marbles::crypto::tagged_hash("marbles/frame", &[&data]).0[..4]);
        frame.extend(data);
        Message::read(&mut &frame[..], 1).map_err(|e| Fault::Gone(e.to_string()))
    }
}

/// Unsinn in jeder Antwort, auch Extremwerte: kein Absturz, und die ehrliche Kette gewinnt.
#[test]
fn garbled_answers_change_nothing() {
    let honest = Fake::new().grow(1300, true, 1);
    let other = honest.cut(150).grow(1100, true, 2);
    std::thread::scope(|s| {
        for t in 0..8u8 {
            let (honest, other) = (&honest, &other);
            s.spawn(move || {
                let p = params();
                let mut served = [honest, other, honest].map(|f| Served(f.clone(), f.history(f.headers.len())));
                for round in 0..60u8 {
                    let garbled = served.iter_mut().enumerate().map(|(i, from)| Garbled {
                        from,
                        dice: (i < 2).then_some([t ^ (i as u8) << 4; 32].map(|b| b ^ round.wrapping_mul(29))),
                    });
                    let now = honest.headers.last().unwrap().time;
                    let mut checker = Checker { params: &p, pow: &TestPow, now, known: None, sources: garbled.collect() };
                    let best = checker.best(&mut vec![]).expect("eine ist ehrlich");
                    assert_eq!(best.id, tip(honest));
                }
            });
        }
    });
}

/// Eine Kette mit absurder Höhe, deren Beweise trotzdem aufgehen.
struct Endless(Header);
impl Source for Endless {
    fn ask(&mut self, question: &Message) -> Result<Message, Fault> {
        let genesis = Block::genesis(&params()).header.id();
        let zero = Hash::default();
        Ok(match question {
            Message::GetRange { from: 1, .. } => Message::Headers(vec![Header { height: 1, clock: 1, ..self.0.clone() }]),
            Message::GetRange { .. } => Message::Headers(vec![self.0.clone()]),
            Message::GetLeaf { index, .. } => {
                let count = self.0.height;
                let id = if *index == 0 { genesis } else { zero };
                let proof = marbles::history::HistoryProof { index: *index, count, id, work: 1, path: vec![zero; 63], peaks: vec![zero; 64] };
                Message::Leaf(Some(Box::new(proof)))
            }
            _ => Message::Leaf(None),
        })
    }
}

#[test]
fn absurd_heights_do_not_crash() {
    let p = params();
    for height in [u64::MAX, u64::MAX - 1, 1 << 63, 1 << 41] {
        let header = Header { height, difficulty: u64::MAX, ..Block::genesis(&p).header };
        let sources = vec![Endless(header.clone()), Endless(header)];
        let mut checker = Checker { params: &p, pow: &TestPow, now: u64::MAX, known: None, sources };
        assert!(checker.best(&mut vec![]).is_err());
    }
}

// -- Echte Nodes ---------------------------------------------------------

/// Eine Zahlung wie aus der Oberfläche: Unterschrieben wird neben der Node.
fn signed(node: &Handle, dir: &Path, line: &str) -> Result<String, String> {
    let mut ask = |line: &str| node.command(line);
    Signer { dir, params: &Params::regtest(), node: &mut ask }.line(line).expect("braucht ein Passwort")
}
struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-light-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        WalletFile::create(&dir.join("wallet.txt"), PASSWORD).unwrap();
        TempDir(dir)
    }
    fn node(&self, peers: &[SocketAddr]) -> Handle {
        spawn(Config {
            params: Params::regtest(),
            dir: self.0.clone(),
            listen: Some("127.0.0.1:0".parse().unwrap()),
            onion: None,
            links: Links::to(peers),
            max_peers: 64,
            public: false,
            mine: None,
            prune: false,
            tor: None, make_pow: || Box::new(TestPow),
            verbose: false,
        })
        .unwrap()
    }
    fn light(&self, peers: &[SocketAddr]) -> Light {
        // Nur die genannten Nodes, nicht die vom letzten Mal.
        ["peers.txt", "peers-proven.txt"].iter().for_each(|list| drop(std::fs::remove_file(self.0.join(list))));
        self.open_light(peers).unwrap()
    }
    fn open_light(&self, peers: &[SocketAddr]) -> Result<Light, String> {
        let (dir, links) = (self.0.clone(), Links::to(peers));
        Light::open(LightConfig { params: Params::regtest(), dir, links, tor: None, make_pow: || Box::new(TestPow) })
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(light: &mut Light, line: &str) -> Result<String, String> {
    light.command(&line.split(' ').collect::<Vec<_>>()).expect("bekannter Befehl")
}
/// Mit Passwort: Unterschrieben wird neben der leichten Wallet.
fn secret(light: &mut Light, dir: &TempDir, line: &str) -> Result<String, String> {
    let mut ask = |line: &str| run(light, line);
    Signer { dir: &dir.0, params: &Params::regtest(), node: &mut ask }.line(&format!("{line} {}", password())).unwrap()
}
/// Verlaufszeilen ohne Uhrzeit und Kennung: Art, Höhe, Betrag.
fn history(light: &mut Light) -> Vec<String> {
    run(light, "sync").unwrap();
    let view = run(light, "view").unwrap();
    let lines = view.lines().map(|l| l.split(' ').collect::<Vec<_>>());
    lines
        .filter_map(|w| match w[0] {
            "wait" => Some(format!("wait {} {}", w[1], w[2])),
            "entry" => Some(format!("{} {} {}", w[1], w[2], w[4])),
            _ => None,
        })
        .collect()
}
fn amounts(light: &mut Light) -> [String; 3] {
    let text = run(light, "balance").unwrap();
    let mut lines = text.lines().map(|l| l.split_once(':').unwrap().1.trim().replace(" MRBLS", ""));
    [lines.next().unwrap(), lines.next().unwrap(), lines.next().unwrap()]
}
fn field(h: &Handle, name: &str) -> String {
    let status = h.command("status").unwrap();
    status.lines().find(|l| l.starts_with(name)).unwrap().split_once(':').unwrap().1.trim().into()
}
fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(20), "Zeit abgelaufen: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn password() -> String {
    hex::encode(PASSWORD)
}

/// Mit `only_peers` fragt die Wallet nur die genannten Nodes und merkt sich keine anderen.
#[test]
fn private_light_wallet_asks_only_named_nodes() {
    let (da, db, dl) = (TempDir::new("only-a"), TempDir::new("only-b"), TempDir::new("only-l"));
    let a = da.node(&[]);
    a.command("generate 3").unwrap();
    let b = db.node(&[a.listen.unwrap()]);
    wait("Abgleich", || field(&b, "Höhe") == "3");
    let open = |only_peers| {
        let links = Links { only_peers, ..Links::to(&[a.listen.unwrap()]) };
        Light::open(LightConfig { params: Params::regtest(), dir: dl.0.clone(), links, tor: None, make_pow: || Box::new(TestPow) })
    };
    let list = dl.0.join("peers.txt");
    run(&mut open(true).unwrap(), "balance").unwrap();
    assert!(!list.exists());
    // Gegenprobe: Sonst hätte sie über A auch B gefunden.
    run(&mut open(false).unwrap(), "balance").unwrap();
    assert!(std::fs::read_to_string(list).unwrap().contains(&b.listen.unwrap().to_string()));
}

/// Ohne eine einzige bekannte Node hilft die Einstiegs-Node weiter.
#[test]
fn light_wallet_starts_from_an_entry() {
    let (da, db, dl) = (TempDir::new("entry-a"), TempDir::new("entry-b"), TempDir::new("entry-l"));
    let a = da.node(&[]);
    a.command("generate 3").unwrap();
    let b = db.node(&[a.listen.unwrap()]);
    wait("Abgleich", || field(&b, "Höhe") == "3");
    let open = |only_peers, peers: &[SocketAddr]| {
        let links = Links { entries: Links::to(&[a.listen.unwrap()]).peers, only_peers, ..Links::to(peers) };
        Light::open(LightConfig { params: Params::regtest(), dir: dl.0.clone(), links, tor: None, make_pow: || Box::new(TestPow) })
    };
    assert!(run(&mut open(true, &[]).unwrap(), "balance").is_err());
    run(&mut open(false, &[]).unwrap(), "balance").unwrap();
    assert!(std::fs::read_to_string(dl.0.join("peers.txt")).unwrap().contains(&b.listen.unwrap().to_string()));
}

#[test]
fn light_wallet_receives_and_pays() {
    let (da, db, dl) = (TempDir::new("pay-a"), TempDir::new("pay-b"), TempDir::new("pay-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let b = db.node(&[a.listen.unwrap()]);
    wait("Abgleich", || field(&b, "Höhe") == "20");
    let peers = [a.listen.unwrap(), b.listen.unwrap()];

    let mut light = dl.light(&peers);
    assert_eq!(amounts(&mut light), ["0.00000000"; 3]);
    let first = run(&mut light, "address").unwrap();
    signed(&a, &da.0, &format!("send {first} 5 {}", password())).unwrap();
    a.command("generate 1").unwrap();
    wait("Block bei B", || field(&b, "Höhe") == "21");
    // Der Fingerabdruck im Kopf gilt für den Stand davor, den neuesten Block liest sie selbst.
    assert_eq!(amounts(&mut light)[0], "5.00000000");
    assert!(run(&mut light, "coins").unwrap().contains("1 Blöcke"));
    a.command("generate 1").unwrap();
    wait("Block bei B", || field(&b, "Höhe") == "22");
    assert_eq!(amounts(&mut light)[0], "5.00000000");
    assert_ne!(run(&mut light, "address").unwrap(), first, "jede Adresse nur einmal");
    assert!(run(&mut light, "coins").unwrap().contains("2 Blöcke"));

    let shop = b.command("address").unwrap();
    let sent = secret(&mut light, &dl, &format!("send {shop} 2")).unwrap();
    assert!(sent.contains("angenommen von 2 Nodes"), "{sent}");
    assert_eq!(amounts(&mut light), ["0.00000000", "0.00000000", "5.00000000"]);
    assert!(secret(&mut light, &dl, &format!("send {shop} 1")).unwrap_err().contains("nicht genug"));
    drop(light);

    // Auch nach einem Neustart weiß sie von der wartenden Zahlung.
    let mut light = dl.light(&peers);
    assert!(run(&mut light, "waiting").unwrap().contains("ausgehend 2.0"));
    a.command("generate 2").unwrap();
    wait("Block bei B", || field(&b, "Höhe") == "24");
    let after = amounts(&mut light);
    assert!(after[0].starts_with("2.9999") && after[2] == "0.00000000", "{after:?}");
    assert_eq!(run(&mut light, "waiting").unwrap(), "keine wartenden Zahlungen");
    assert_eq!(b.command("balance").unwrap().lines().next().unwrap(), "verfügbar: 2.00000000 MRBLS");
    drop(light);

    // Dieselbe Wallet mit eigener Node sieht dasselbe. Beides zugleich geht nicht.
    let own = dl.node(&peers);
    wait("eigene Node", || field(&own, "Höhe") == "24");
    assert!(own.command("balance").unwrap().contains(&after[0]));
    assert!(dl.open_light(&peers).err().unwrap().contains("läuft schon eine Node"));
}

/// Ohne die neue Datei ist der Zähler vielleicht alt: Dann sucht sie wieder überall.
#[test]
fn a_light_wallet_without_its_new_stock_searches_everything() {
    let (da, dl) = (TempDir::new("stock-a"), TempDir::new("stock-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let peers = [a.listen.unwrap()];
    let wallet = WalletFile::open(&dl.0.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap();
    assert_eq!(amounts(&mut dl.light(&peers))[0], "0.00000000");
    for own in [Own::short(60), Own::long(500)] {
        let to = wallet.address_at(own).encode("rmarble");
        signed(&a, &da.0, &format!("send {to} 2 {}", password())).unwrap();
        a.command("generate 1").unwrap();
    }
    // Die Blöcke mit den Zahlungen sind nicht mehr der neueste, den sie selbst liest.
    a.command("generate 2").unwrap();
    assert_eq!(amounts(&mut dl.light(&peers))[0], "0.00000000", "so weit hinten sucht sie sonst nicht");
    std::fs::write(dl.0.join("wallet.addresses-v3"), "kaputt").unwrap();
    let mut light = dl.light(&peers);
    assert_eq!(amounts(&mut light)[0], "2.00000000");
    secret(&mut light, &dl, "shared-key").unwrap();
    run(&mut light, "sync").unwrap();
    assert_eq!(amounts(&mut light)[0], "4.00000000");
}

/// Auch ohne eigene Node erfährt man von einer neuen Version, und nur von einer echten.
#[test]
fn light_wallet_hears_of_a_new_version() {
    let (da, dl) = (TempDir::new("news-a"), TempDir::new("news-l"));
    let a = da.node(&[]);
    a.command("generate 3").unwrap();
    let hears = |light: &mut Light, what: &str| {
        run(light, "sync").unwrap();
        run(light, "view").unwrap().lines().any(|l| l.starts_with(what))
    };
    let update = |light: &mut Light| hears(light, "hint info update Version 900.0.0 ");
    assert!(!update(&mut dl.light(&[a.listen.unwrap()])));
    let release = |seed| Release::sign(&Params::regtest(), &KeyPair::slh_dsa(&[seed; 32]), Version([900, 0, 0]), false).unwrap();
    a.command(&format!("release {}", hex::encode(release(7).encode()))).unwrap();
    let liar = between(a.listen.unwrap(), |m| {
        if let Message::Release(r) = m {
            **r = Release::sign(&Params::regtest(), &KeyPair::slh_dsa(&[8; 32]), Version([900, 0, 0]), false).unwrap();
        }
    });
    assert!(!update(&mut dl.light(&[liar])));
    assert!(update(&mut dl.light(&[a.listen.unwrap()])));
    // Gemerkt, auch wenn die nächste Node nichts davon weiß.
    assert!(update(&mut dl.light(&[liar])));
    // Und wenn es eilt, erst recht.
    let urgent = Release::sign(&Params::regtest(), &KeyPair::slh_dsa(&[7; 32]), Version([900, 0, 0]), true).unwrap();
    a.command(&format!("release {}", urgent.code())).unwrap();
    assert!(!hears(&mut dl.light(&[liar]), "hint bad update "), "eine falsche Unterschrift zählt nicht");
    assert!(hears(&mut dl.light(&[a.listen.unwrap()]), "hint bad update "));
    assert!(hears(&mut dl.light(&[liar]), "hint bad update "));
}

/// Steht zwischen Wallet und echter Node und verfälscht die Antworten.
fn between(node: SocketAddr, change: fn(&mut Message)) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let server = TcpStream::connect(node).unwrap();
            let pipe = |mut from: TcpStream, mut to: TcpStream, change: fn(&mut Message)| {
                std::thread::spawn(move || {
                    let net = Params::regtest().network_id;
                    while let Ok(mut m) = Message::read(&mut from, net) {
                        change(&mut m);
                        if to.write_all(&m.frame(net)).is_err() {
                            break;
                        }
                    }
                    let _ = to.shutdown(std::net::Shutdown::Both);
                });
            };
            pipe(client.try_clone().unwrap(), server.try_clone().unwrap(), |_| {});
            pipe(server, client, change);
        }
    });
    addr
}

#[test]
fn nodes_cannot_hide_or_invent_coins() {
    let (da, dl) = (TempDir::new("lie-a"), TempDir::new("lie-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let real = a.listen.unwrap();
    let mut light = dl.light(&[real]);
    let to = run(&mut light, "address").unwrap();
    signed(&a, &da.0, &format!("send {to} 5 {}", password())).unwrap();
    a.command("generate 2").unwrap();
    assert_eq!(amounts(&mut light)[0], "5.00000000");
    assert!(run(&mut light, "balance").unwrap().contains("Nur eine Node"));
    let to = run(&mut light, "address").unwrap();
    signed(&a, &da.0, &format!("send {to} 1 {}", password())).unwrap();
    a.command("generate 1").unwrap();
    assert_eq!(amounts(&mut light)[0], "6.00000000");
    drop(light);

    let tricks: [fn(&mut Message); 5] = [
        |m| {
            if let Message::Coins { proofs, .. } = m {
                proofs.iter_mut().for_each(|p| p.coins.clear());
            }
        },
        |m| {
            if let Message::Coins { proofs, .. } = m {
                proofs.iter_mut().flat_map(|p| &mut p.coins).for_each(|c| c.1.output.amount *= 2);
            }
        },
        // Verfälscht den neuesten Block.
        |m| {
            if let Message::Block(b) = m {
                b.txs.iter_mut().flat_map(|tx| &mut tx.outputs).for_each(|o| o.amount *= 2);
            }
        },
        |m| {
            if let Message::Block(b) = m {
                b.txs.truncate(1);
            }
        },
        // Behauptet, der letzte Block sei nie passiert.
        |m| {
            if let Message::Headers(h) = m
                && h.len() == 1
                && h[0].height > 1
            {
                h[0].coins = Hash([1; 32]);
            }
        },
    ];
    for trick in tricks {
        let liar = between(real, trick);
        assert!(run(&mut dl.light(&[liar]), "balance").is_err());
        assert_eq!(amounts(&mut dl.light(&[liar, real]))[0], "6.00000000");
    }
}

#[test]
fn outdated_nodes_are_noticed() {
    let (da, db, dl) = (TempDir::new("old-a"), TempDir::new("old-b"), TempDir::new("old-l"));
    let (a, b) = (da.node(&[]), db.node(&[]));
    a.command("generate 30").unwrap();
    b.command("generate 10").unwrap();
    let (new, old) = (a.listen.unwrap(), b.listen.unwrap());
    assert!(run(&mut dl.light(&[old, new]), "balance").unwrap().contains("Block 30"));
    assert!(run(&mut dl.light(&[old]), "balance").unwrap_err().contains("älteren Stand"));
    assert!(run(&mut dl.light(&[new]), "balance").is_ok());
}

/// Viele Fragen mitten im Betrieb dürfen den Stand der Node nicht verändern.
#[test]
fn questions_do_not_disturb_the_node() {
    let (da, dl) = (TempDir::new("calm-a"), TempDir::new("calm-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let mut light = dl.light(&[a.listen.unwrap()]);
    for _ in 0..5 {
        let to = run(&mut light, "address").unwrap();
        signed(&a, &da.0, &format!("send {to} 0.5 {}", password())).unwrap();
        a.command("generate 1").unwrap();
        run(&mut light, "balance").unwrap();
    }
    a.command("generate 1").unwrap();
    assert_eq!(amounts(&mut light)[0], "2.50000000");
    drop(light);
    let before = field(&a, "Coins im Umlauf");
    drop(a);
    let a = da.node(&[]);
    assert_eq!((field(&a, "Höhe"), field(&a, "Coins im Umlauf")), ("26".into(), before));
    a.command("generate 1").unwrap();
}

#[test]
fn light_wallet_keeps_a_history() {
    let (da, dl) = (TempDir::new("hist-a"), TempDir::new("hist-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let mut light = dl.light(&[a.listen.unwrap()]);
    let to = run(&mut light, "address").unwrap();
    signed(&a, &da.0, &format!("send {to} 5 {}", password())).unwrap();
    a.command("generate 2").unwrap();
    assert_eq!(history(&mut light), ["in 21 500000000"]);

    let shop = a.command("address").unwrap();
    secret(&mut light, &dl, &format!("send {shop} 2")).unwrap();
    assert_eq!(history(&mut light), ["wait out 200000000", "in 21 500000000"]);
    let view = run(&mut light, "view").unwrap();
    let id = view.lines().find(|l| l.starts_with("wait")).unwrap().split(' ').nth(4).unwrap().to_string();
    secret(&mut light, &dl, &format!("speedup {id}")).unwrap();
    assert_eq!(history(&mut light).len(), 2, "eine Zahlung, zwei Fassungen");
    let newer = run(&mut light, "view").unwrap();
    assert!(!newer.contains(&id));
    a.command("generate 2").unwrap();
    assert_eq!(history(&mut light), ["out 23 200000000", "in 21 500000000"]);

    // Die eigene Node erzählt dieselbe Geschichte, mit denselben Uhrzeiten und Gebühren.
    let entries = |view: &str| view.lines().filter(|l| l.starts_with("entry")).map(String::from).collect::<Vec<_>>();
    let mine = run(&mut light, "view").unwrap();
    assert!(mine.contains("\nbalance 2999") && mine.contains("\npeers 1"), "{mine}");
    drop(light);
    let mut light = dl.light(&[a.listen.unwrap()]);
    assert_eq!(entries(&run(&mut light, "view").unwrap()), entries(&mine), "auch ohne Verbindung nach dem Neustart");
    drop(light);
    let own = dl.node(&[a.listen.unwrap()]);
    wait("eigene Node", || field(&own, "Höhe") == "24");
    assert_eq!(entries(&own.command("view").unwrap()), entries(&mine));
}

/// Verschwindet ein Block wieder, wartet die Zahlung aufs Neue.
#[test]
fn light_wallet_follows_a_rewrite() {
    let (da, db, dl) = (TempDir::new("back-a"), TempDir::new("back-b"), TempDir::new("back-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let mut light = dl.light(&[a.listen.unwrap()]);
    let to = run(&mut light, "address").unwrap();
    signed(&a, &da.0, &format!("send {to} 5 {}", password())).unwrap();
    a.command("generate 2").unwrap();
    // B hat denselben Stand, geht dann aber eigene Wege.
    let b = db.node(&[a.listen.unwrap()]);
    wait("Abgleich", || field(&b, "Höhe") == "22");
    drop(b);
    for list in ["peers.txt", "peers-proven.txt"] {
        let _ = std::fs::remove_file(db.0.join(list)); // soll A nicht wiederfinden
    }
    let b = db.node(&[]);

    let shop = a.command("address").unwrap();
    assert_eq!(history(&mut light), ["in 21 500000000"]);
    secret(&mut light, &dl, &format!("send {shop} 2")).unwrap();
    a.command("generate 2").unwrap();
    assert_eq!(history(&mut light), ["out 23 200000000", "in 21 500000000"]);
    drop(light);
    b.command("generate 6").unwrap();
    let mut light = dl.light(&[b.listen.unwrap()]);
    assert_eq!(history(&mut light), ["wait out 200000000", "in 21 500000000"]);
    assert_eq!(amounts(&mut light)[2], "5.00000000");
    // Sie reicht die Zahlung von selbst noch einmal ein.
    wait("Zahlung bei B", || field(&b, "Wartende") == "1");
    b.command("generate 2").unwrap();
    assert_eq!(history(&mut light), ["out 29 200000000", "in 21 500000000"]);
}

/// Dieselben 24 Wörter auf zwei Geräten: Der Verlauf muss immer zum Guthaben passen.
#[test]
fn two_devices_with_the_same_words_stay_consistent() {
    let (da, dl) = (TempDir::new("two-a"), TempDir::new("two-l"));
    let dm = TempDir::new("two-m");
    for name in ["wallet.txt", "wallet.addresses"] {
        std::fs::copy(dl.0.join(name), dm.0.join(name)).unwrap();
    }
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let (mut one, mut two) = (dl.light(&[a.listen.unwrap()]), dm.light(&[a.listen.unwrap()]));
    let to = run(&mut one, "address").unwrap();
    signed(&a, &da.0, &format!("send {to} 5 {}", password())).unwrap();
    a.command("generate 2").unwrap();
    let shop = a.command("address").unwrap();
    assert_eq!(history(&mut two), ["in 21 500000000"]);
    assert_eq!(history(&mut one), ["in 21 500000000"]);
    // Beide bezahlen mit demselben Guthaben. Die zweite Zahlung lehnt die Node ab.
    secret(&mut one, &dl, &format!("send {shop} 2")).unwrap();
    let late = secret(&mut two, &dm, &format!("send {shop} 1")).unwrap();
    assert!(late.contains("Noch keine Node"), "{late}");
    a.command("generate 2").unwrap();
    assert_eq!(history(&mut one), ["out 23 200000000", "in 21 500000000"]);
    let (lines, left) = (history(&mut two), amounts(&mut two));
    assert_eq!(lines.len(), 1, "nur das Wechselgeld: {lines:?}");
    assert!(lines[0].starts_with("in 23 2999") && left[0].starts_with("2.999") && left[2] == "0.00000000", "{lines:?} {left:?}");
}

fn announced(light: &mut Light) -> Vec<String> {
    run(light, "listen").unwrap();
    history(light).into_iter().filter(|l| l.starts_with("wait in")).collect()
}

/// Eine Zahlung ist nach Sekunden zu sehen, zählt aber erst in einem Block.
#[test]
fn payments_are_announced_before_a_block() {
    let (da, db, dl) = (TempDir::new("soon-a"), TempDir::new("soon-b"), TempDir::new("soon-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let b = db.node(&[a.listen.unwrap()]);
    wait("Abgleich", || field(&b, "Höhe") == "20");
    let peers = [a.listen.unwrap(), b.listen.unwrap()];
    let mut light = dl.light(&peers);
    let to = run(&mut light, "address").unwrap();
    // Eine wartet schon beim Verbinden, eine kommt danach, eine ist nicht für uns.
    signed(&a, &da.0, &format!("send {to} 5 {}", password())).unwrap();
    wait("Zahlung bei B", || field(&b, "Wartende") == "1");
    assert_eq!(announced(&mut light), ["wait in 500000000"]);
    signed(&a, &da.0, &format!("send {to} 1 {}", password())).unwrap();
    signed(&a, &da.0, &format!("send {} 1 {}", b.command("address").unwrap(), password())).unwrap();
    wait("Zahlungen bei B", || field(&b, "Wartende") == "3");
    let mut both = announced(&mut light);
    both.sort();
    assert_eq!(both, ["wait in 100000000", "wait in 500000000"]);
    assert!(run(&mut light, "waiting").unwrap().contains("eingehend 5.0"));
    let view = run(&mut light, "view").unwrap();
    assert!(view.contains("\nbalance 0 0 0\n"), "nur angekündigt: {view}");
    assert!(view.contains("\nhint info announced 6,00 Marbles kommen gerade an") && view.contains(" info kommt an ✓"), "{view}");
    assert_ne!(secret(&mut light, &dl, &format!("send {to} 1")).map(|_| ()), Ok(()));

    // Beschleunigt der Absender, gilt nur noch die neue Fassung.
    let id = |light: &mut Light| {
        let mut found = vec![];
        // Die Ankündigung kann einen Augenblick länger brauchen als der Weg zu B.
        wait("Ankündigung", || {
            run(light, "listen").unwrap();
            let view = run(light, "view").unwrap();
            let ids = view.lines().filter(|l| l.starts_with("wait in 500000000 ")).map(|l| l.split(' ').nth(4).unwrap().to_string());
            found = ids.collect();
            !found.is_empty()
        });
        assert_eq!(found.len(), 1, "{found:?}");
        found.remove(0)
    };
    let old = id(&mut light);
    signed(&a, &da.0, &format!("speedup {old} {}", password())).unwrap();
    wait("neue Fassung bei B", || !b.command("waiting").unwrap().contains(&old) && field(&b, "Wartende") == "3");
    assert_ne!(id(&mut light), old);

    // Der neue Block fällt beim Hinhören auf, ganz ohne „sync“.
    a.command("generate 1").unwrap();
    wait("Block bei B", || field(&b, "Höhe") == "21");
    run(&mut light, "listen").unwrap();
    assert!(!run(&mut light, "view").unwrap().contains("wait in"));
    assert!(run(&mut light, "view").unwrap().contains("\nbalance 600000000 0 0\n"));

    // Die eigene Zahlung meldet sie nicht als eingehend, auch nicht wegen des Wechselgelds.
    let shop = b.command("address").unwrap();
    secret(&mut light, &dl, &format!("send {shop} 2")).unwrap();
    assert_eq!(announced(&mut light), [""; 0]);
    // Fällt eine Node aus, hört sie bei der anderen weiter zu.
    drop(a);
    b.command("generate 1").unwrap();
    assert_eq!(announced(&mut light), [""; 0]);
    let view = run(&mut light, "view").unwrap();
    // Was der neueste Block ausgibt, ist sofort weg, das Wechselgeld sofort da.
    assert!(view.contains("chain 22 ") && view.contains("\nbalance 3999") && view.contains("\nentry out 22 "), "{view}");
}

/// Eine einzelne Node kann keine Zahlung vortäuschen, wenn andere sie nicht kennen.
#[test]
fn announcements_need_a_majority() {
    let (da, db, dc, dl) = (TempDir::new("few-a"), TempDir::new("few-b"), TempDir::new("few-c"), TempDir::new("few-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let b = db.node(&[a.listen.unwrap()]);
    let c = dc.node(&[a.listen.unwrap()]);
    wait("Abgleich", || field(&b, "Höhe") == "20" && field(&c, "Höhe") == "20");
    let secretive = |node: &Handle| between(node.listen.unwrap(), |m| {
        if matches!(m, Message::TxIds(_) | Message::Tx(_)) {
            *m = Message::Ping;
        }
    });
    // Nur diese drei, sonst findet sie die echten Nodes dahinter.
    let only = |peers: Vec<SocketAddr>| {
        let links = Links { peers: peers.into_iter().map(Into::into).collect(), only_peers: true, ..Links::default() };
        Light::open(LightConfig { params: Params::regtest(), dir: dl.0.clone(), links, tor: None, make_pow: || Box::new(TestPow) }).unwrap()
    };
    let mut light = only(vec![a.listen.unwrap(), secretive(&b), secretive(&c)]);
    let to = run(&mut light, "address").unwrap();
    signed(&a, &da.0, &format!("send {to} 5 {}", password())).unwrap();
    assert_eq!(announced(&mut light), [""; 0]);
    drop(light);
    wait("Zahlung bei B", || field(&b, "Wartende") == "1");
    let mut light = only(vec![a.listen.unwrap(), b.listen.unwrap(), secretive(&c)]);
    assert_eq!(announced(&mut light), ["wait in 500000000"]);
}

/// Auch ohne eigene Node: Eine Zahlung, die hinausging, darf nicht wie gescheitert aussehen.
#[test]
fn a_light_payment_that_cannot_be_saved_still_goes_out() {
    let (da, dl) = (TempDir::new("unsaved-a"), TempDir::new("unsaved-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    let mut light = dl.light(&[a.listen.unwrap()]);
    let to = run(&mut light, "address").unwrap();
    signed(&a, &da.0, &format!("send {to} 5 {}", password())).unwrap();
    a.command("generate 1").unwrap();
    assert_eq!(amounts(&mut light)[0], "5.00000000");

    let shop = a.command("address").unwrap();
    let blocked = dl.0.join("light.tmp");
    let mut ask = |line: &str| {
        // Erst beim Verschicken ist die Platte voll.
        if line.starts_with("submit ") {
            std::fs::create_dir(&blocked).unwrap();
        }
        run(&mut light, line)
    };
    let said = Signer { dir: &dl.0, params: &Params::regtest(), node: &mut ask }.line(&format!("send {shop} 2 {}", password())).unwrap().unwrap();
    assert!(said.contains("angenommen von 1 Nodes") && said.ends_with(UNSAVED), "{said}");
    assert!(run(&mut light, "view").unwrap().contains(&Hint::unsaved().line()));
    assert!(secret(&mut light, &dl, &format!("send {shop} 2")).unwrap_err().contains("nicht genug"), "sie weiß davon");
    std::fs::remove_dir(&blocked).unwrap();
    a.command("generate 1").unwrap();
    let after = amounts(&mut light);
    assert!(after[0].starts_with("2.9999") && after[2] == "0.00000000", "{after:?}");
    assert!(!run(&mut light, "view").unwrap().contains(&Hint::unsaved().line()));
}

/// Auch die leichte Wallet merkt am letzten Block, dass viel los ist. Sie zeigt die Gebühr vor
/// dem Senden und zahlt dann nicht mehr als gezeigt.
#[test]
fn a_light_wallet_shows_and_pays_the_fee_for_a_crowd() {
    let (da, dl) = (TempDir::new("busy-a"), TempDir::new("busy-l"));
    let rich = Wallet::from_seed(&[1; 32]);
    let own = WalletFile::open(&dl.0.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap();
    {
        let store = Store::open(&da.0.join("blocks.dat")).unwrap();
        let state = State::open(&da.0.join("state.db")).unwrap();
        let mut c = Chain::open(Params::regtest(), Box::new(TestPow), store, Some(state)).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let mine = |c: &mut Chain, txs: Vec<Transaction>, fees| {
            let mut b = c.template(txs, fees, rich.address(), now);
            while !difficulty::meets(&TestPow.hash_all(&[(c.seed_for_child(b.header.prev), b.header.encode())]).unwrap()[0], b.header.difficulty) {
                b.header.nonce += 1;
            }
            c.accept(b, now).unwrap();
        };
        (0..6).for_each(|_| mine(&mut c, vec![], 0));
        let coin = |amount, to| TxOutput { amount, to };
        let mut outputs = vec![coin(1_000_000, rich.address()); 200];
        outputs.push(coin(300_000_000, own.address_at(Own::short(1))));
        let split = rich.pay_many(&c, 0, &outputs).unwrap();
        mine(&mut c, vec![split], 0);
        let all = c.utxos_of(rich.address());
        let small = all.iter().enumerate().filter(|(_, (_, u))| u.output.amount == 1_000_000);
        let crowd: Vec<_> = small.map(|(i, _)| rich.pay_many(&c, i, &[coin(100_000, own.address_at(Own::short(2)))]).unwrap()).take(180).collect();
        let fees = crowd.iter().map(|tx| 1_000_000 - tx.outputs.iter().map(|o| o.amount).sum::<u64>()).sum();
        mine(&mut c, crowd, fees);
    }
    let a = da.node(&[]);
    let light = Mutex::new(dl.light(&[a.listen.unwrap()]));
    let jump = Arc::new(AtomicBool::new(false));
    let light: &'static Mutex<Light> = Box::leak(Box::new(light));
    let suddenly = jump.clone();
    let node = move |line: &str| {
        let answer = run(&mut light.lock().unwrap(), line)?;
        if line == "funds" && suddenly.load(Ordering::Relaxed) {
            let (first, rest) = answer.split_once('\n').unwrap();
            return Ok(format!("{} 6400\n{rest}", first.rsplit_once(' ').unwrap().0));
        }
        Ok(answer)
    };
    let desk = Desk::new(dl.0.clone(), Params::regtest(), Links::default(), vec![], false, Arc::new(node.clone()));
    let shop = a.command("address").unwrap();
    let check = || {
        let answer = desk.line(&format!("check-pay {shop} 1")).unwrap().unwrap();
        let way = answer.strip_prefix("address 100000000 ").unwrap().to_string();
        way.split_once(':').map(|(kind, fee)| (kind.to_string(), fee.parse::<u64>().unwrap()))
    };
    // Vor dem ersten Abgleich weiß sie es nicht, und sagt dann auch nichts Falsches.
    assert!(node("funds-now").is_err());
    node("sync").unwrap();
    let (kind, shown) = check().unwrap();
    assert!(kind == "busy" && (7_000..11_000).contains(&shown), "{kind} {shown}");
    jump.store(true, Ordering::Relaxed);
    let sent = desk.line(&format!("send {shop} 1 {}", password())).unwrap().unwrap();
    let fee = |units: u64| format!("0.{units:08}");
    assert!(sent.contains(&fee(shown)), "{shown}: {sent}");
    // Ein leerer Block später ist es wieder ruhig.
    a.command("generate 2").unwrap();
    node("sync").unwrap();
    let (kind, calm) = check().unwrap();
    assert!(kind == "chain" && calm * 6 / 5 < shown, "{kind} {calm}");
}

/// Fremde können so viele Kleinstbeträge auf eine Adresse schicken, dass sie in keine Antwort
/// mehr passen. Die Node lässt sie dann aus, alles andere muss weiter gehen.
#[test]
fn a_crowded_address_does_not_stop_the_light_wallet() {
    static CROWDED: AtomicBool = AtomicBool::new(false);
    let (da, dl) = (TempDir::new("crowd-a"), TempDir::new("crowd-l"));
    let a = da.node(&[]);
    a.command("generate 20").unwrap();
    // Die Adresse mit den 7 Marbles gilt als verstopft.
    let relay = between(a.listen.unwrap(), |m| {
        let full = |p: &marbles::coins::CoinsProof| p.coins.iter().any(|(_, u)| u.output.amount == 700_000_000);
        if let Message::Coins { proofs, .. } = m
            && CROWDED.load(Ordering::Relaxed)
            && let Some(at) = proofs.iter().position(full)
        {
            proofs.truncate(at);
        }
    });
    let mut light = dl.light(&[relay]);
    for amount in [7, 3] {
        let to = run(&mut light, "address").unwrap();
        signed(&a, &da.0, &format!("send {to} {amount} {}", password())).unwrap();
        a.command("generate 2").unwrap();
        run(&mut light, "sync").unwrap();
    }
    let hint = "sehr viele Kleinstbeträge";
    let view = run(&mut light, "view").unwrap();
    assert!(view.contains("\nbalance 1000000000 ") && !view.contains(hint), "{view}");

    CROWDED.store(true, Ordering::Relaxed);
    let to = run(&mut light, "address").unwrap();
    signed(&a, &da.0, &format!("send {to} 2 {}", password())).unwrap();
    a.command("generate 2").unwrap();
    run(&mut light, "sync").unwrap();
    let view = run(&mut light, "view").unwrap();
    assert!(view.contains("\nbalance 1200000000 ") && view.contains(hint), "{view}");

    // Auch das Geld auf der verstopften Adresse lässt sich ausgeben und zählt danach nicht doppelt.
    let shop = a.command("address").unwrap();
    secret(&mut light, &dl, &format!("send {shop} 6")).unwrap();
    a.command("generate 2").unwrap();
    run(&mut light, "sync").unwrap();
    let view = run(&mut light, "view").unwrap();
    assert!(view.contains("\nbalance 5999") && !view.contains("\nwait"), "{view}");
}

/// Auch die leichte Wallet lässt sich keine zu kurze Kette zeigen.
#[test]
fn a_light_wallet_refuses_a_chain_without_enough_work() {
    let (da, dl) = (TempDir::new("short-a"), TempDir::new("short-l"));
    let a = da.node(&[]);
    a.command("generate 2").unwrap();
    let links = Links { only_peers: true, ..Links::to(&[a.listen.unwrap()]) };
    let params = Params { min_work: 6, ..Params::regtest() };
    WalletFile::open(&dl.0.join("wallet.txt")).unwrap();
    let mut light = Light::open(LightConfig { params, dir: dl.0.clone(), links, tor: None, make_pow: || Box::new(TestPow) }).unwrap();
    assert!(run(&mut light, "balance").unwrap_err().contains("zu kurze Kette"));
    a.command("generate 4").unwrap();
    run(&mut light, "balance").unwrap();
}

#[path = "light/forged.rs"]
mod forged;
#[path = "light/crowded.rs"]
mod crowded;
