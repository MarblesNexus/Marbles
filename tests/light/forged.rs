//! Ein einziger Block mit echter Arbeit, aber erfundenen Guthaben, zeigte der leichten Wallet Geld, das es nie gab, und
//! zwar scheinbar gut bestätigt. Gefunden bei einer Prüfung am 27.12.2026. Steht eine ehrliche Node daneben, fällt es
//! heute auf.
use super::*;
use marbles::coins::{Coins, Utxo};
use marbles::crypto::Address;
use marbles::types::OutPoint;

const INVENTED: u64 = 1000 * 100_000_000;
const CAUGHT: &str = "hat erfundenes Guthaben gezeigt";
const ALONE: &str = "Nur eine Node hat dein Guthaben bestätigt";
const OPEN: &str = "Nicht alle gefragten Nodes haben dein Guthaben bestätigt";
const CROWDED: &str = "Dein bisheriges Geld ist sicher";
const UNPROVEN: &str = "ließ sich nicht nachprüfen";

/// Eine echte Kette und dahinter Blöcke mit echter Arbeit, die keine Node annehmen würde.
struct Forged {
    headers: Vec<Header>,
    /// Was der Verlauf über jeden Block behauptet. Auch das kann erfunden sein.
    leaves: Vec<(Hash, u128)>,
    history: History,
    coins: Coins,
    /// Die eigenen Blöcke, der neueste zuletzt.
    blocks: Vec<Block>,
}

/// Hängt `count` Blöcke an. Der letzte nennt als einziges Guthaben 1000, die es nie gab, angeblich aus Block `from`.
/// `None`: gar keines.
fn forge(headers: Vec<Header>, count: usize, victim: Address, from: Option<u64>) -> Forged {
    let output = TxOutput { amount: INVENTED, to: victim };
    let coin = from.map(|height| (OutPoint { txid: Hash([9; 32]), index: 0 }, Utxo { output, height, clock: height, coinbase: false }));
    forge_on(headers, count, coin, None)
}

/// Wie `forge`. Der Verlauf nennt statt des echten Blocks auf dieser Höhe `fake`.
fn forge_on(mut headers: Vec<Header>, count: usize, coin: Option<(OutPoint, Utxo)>, fake: Option<&Block>) -> Forged {
    let (mut history, mut leaves, mut work) = (History::default(), vec![], 0);
    let mut add = |h: &Header, history: &mut History| {
        work += if h.height == 0 { 1 } else { u128::from(h.difficulty) };
        let id = fake.filter(|f| f.header.height == h.height).map_or(h.id(), |f| f.header.id());
        leaves.push((id, work));
        history.push(&id, work);
    };
    headers.iter().for_each(|h| add(h, &mut history));
    let mut coins = Coins::default();
    if let Some((at, utxo)) = coin {
        coins.insert(at, utxo);
    }
    let mut blocks: Vec<Block> = fake.into_iter().cloned().collect();
    for n in 1..=count {
        let last = headers.last().unwrap();
        let height = last.height + 1;
        let txs = vec![Transaction::coinbase(height, 1, Wallet::from_seed(&[2; 32]).address())];
        let mut header = Header {
            height,
            clock: last.clock + 1,
            prev: last.id(),
            merkle: Block::merkle_of(&txs),
            history: history.root(),
            coins: coins.root(),
            time: last.time + 1,
            nonce: 0,
            ..last.clone()
        };
        let seed = headers[seed_height(height) as usize].id();
        while !difficulty::meets(&TestPow.hash_all(&[(seed, header.encode())]).unwrap()[0], header.difficulty) {
            header.nonce += 1;
        }
        // Der Verlauf nennt immer nur die Blöcke davor.
        if n < count {
            add(&header, &mut history);
        } else {
            add(&header, &mut History::default());
        }
        headers.push(header.clone());
        blocks.push(Block { header, txs });
    }
    Forged { headers, leaves, history, coins, blocks }
}

fn answer(f: &mut Forged, question: &Message) -> Option<Message> {
    let evil = f.headers.last().unwrap().id();
    Some(match question {
        Message::GetRange { from, count } => {
            let from = (*from).min(f.headers.len() as u64 - 1) as usize;
            Message::Headers(f.headers.iter().skip(from).take((*count).min(200) as usize).cloned().collect())
        }
        Message::GetLeaf { tip, index } if let Some(own) = f.blocks.iter().find(|b| b.header.id() == *tip) => {
            let (id, work) = f.leaves[*index as usize];
            Message::Leaf(f.history.prove(*index, own.header.height, id, work).map(Box::new))
        }
        Message::GetCoins(all) => Message::Coins { tip: evil, proofs: all.iter().map(|a| f.coins.prove(*a, 100).unwrap()).collect() },
        Message::GetBlocks(ids) if let Some(own) = f.blocks.iter().find(|b| ids.contains(&b.header.id())) => Message::Block(Box::new(own.clone())),
        _ => return None,
    })
}

/// Legt auf beiden Seiten auf. Sonst bliebe die Verbindung zur echten Node offen, und die nimmt je Rechner nur wenige an.
fn hang_up(ends: &[&TcpStream]) {
    ends.iter().for_each(|end| drop(end.shutdown(std::net::Shutdown::Both)));
}

/// Reicht alles an die echte Node weiter, außer den Fragen zur Kette.
fn liar(node: SocketAddr, forged: Forged) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let forged = Arc::new(Mutex::new(forged));
    std::thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let (mut server, forged, net) = (TcpStream::connect(node).unwrap(), forged.clone(), Params::regtest().network_id);
            let out = Arc::new(Mutex::new(client.try_clone().unwrap()));
            let (back, mut from) = (out.clone(), server.try_clone().unwrap());
            std::thread::spawn(move || {
                while let Ok(m) = Message::read(&mut from, net) {
                    if back.lock().unwrap().write_all(&m.frame(net)).is_err() {
                        break;
                    }
                }
                hang_up(&[&from, &back.lock().unwrap()]);
            });
            std::thread::spawn(move || {
                while let Ok(m) = Message::read(&mut client, net) {
                    let reply = answer(&mut forged.lock().unwrap(), &m);
                    let sent = match reply {
                        Some(reply) => out.lock().unwrap().write_all(&reply.frame(net)),
                        None => server.write_all(&m.frame(net)),
                    };
                    if sent.is_err() {
                        break;
                    }
                }
                hang_up(&[&client, &server]);
            });
        }
    });
    addr
}

fn all_headers(node: &Handle) -> Vec<Header> {
    let mut stream = TcpStream::connect(node.listen.unwrap()).unwrap();
    let net = Params::regtest().network_id;
    let mut all = vec![Block::genesis(&Params::regtest()).header];
    let hello = Hello { protocol: PROTOCOL, genesis: all[0].id(), height: 0, work: 1, nonce: 78, port: 0, complete_from: 0 };
    stream.write_all(&Message::Hello(hello).frame(net)).unwrap();
    stream.write_all(&Message::GetRange { from: 1, count: 200 }.frame(net)).unwrap();
    loop {
        if let Message::Headers(headers) = Message::read(&mut stream, net).unwrap() {
            all.extend(headers);
            return all;
        }
    }
}

pub struct Stage {
    pub dir: TempDir,
    pub wallet: TempDir,
    pub node: Handle,
    pub to: Address,
}

impl Stage {
    pub fn new(name: &str) -> Self {
        let (dir, wallet) = (TempDir::new(&format!("{name}-a")), TempDir::new(&format!("{name}-l")));
        let node = dir.node(&[]);
        node.command("generate 100").unwrap();
        let mut light = wallet.light(&[node.listen.unwrap()]);
        let to = Address::decode(&run(&mut light, "address").unwrap(), Params::regtest().address_prefix).unwrap();
        // Etwas echtes Geld, das dabei nie verschwinden darf.
        signed(&node, &dir.0, &format!("send {} 5 {}", to.encode(Params::regtest().address_prefix), hex::encode(PASSWORD))).unwrap();
        node.command("generate 3").unwrap();
        Stage { dir, wallet, node, to }
    }

    pub fn real(&self) -> SocketAddr {
        self.node.listen.unwrap()
    }

    fn liar_from(&self, count: usize, from: Option<u64>) -> SocketAddr {
        liar(self.real(), forge(all_headers(&self.node), count, self.to, from))
    }

    /// Eine zweite Zahlung in jedem von `count` Blöcken.
    fn pay(&self, count: usize) {
        for _ in 0..count {
            signed(&self.node, &self.dir.0, &format!("send {} 1 {}", self.to.encode(Params::regtest().address_prefix), hex::encode(PASSWORD))).unwrap();
            self.node.command("generate 1").unwrap();
        }
    }

    /// Eine zweite echte Node, die beim jetzigen Stand stehen bleibt.
    pub fn left_behind(&self, name: &str) -> (TempDir, Handle) {
        let dir = TempDir::new(name);
        let node = dir.node(&[self.real()]);
        wait("Abgleich", || field(&node, "Höhe") == field(&self.node, "Höhe"));
        drop(node);
        // Sonst findet sie über eine der beiden Listen gleich wieder Anschluss.
        ["peers.txt", "peers-proven.txt"].iter().for_each(|list| drop(std::fs::remove_file(dir.0.join(list))));
        let node = dir.node(&[]);
        (dir, node)
    }

    /// Fragt nur diese Nodes und sucht keine weiteren.
    pub fn only(&self, peers: &[SocketAddr]) -> Light {
        let links = Links { only_peers: true, ..Links::to(peers) };
        Light::open(LightConfig { params: Params::regtest(), dir: self.wallet.0.clone(), links, tor: None, make_pow: || Box::new(TestPow) }).unwrap()
    }

    fn liar(&self, count: usize) -> SocketAddr {
        self.liar_from(count, Some(5))
    }
}

/// Ohne eine zweite Node lässt sich das nicht erkennen. Dann muss es wenigstens dabeistehen.
#[test]
fn a_single_node_is_not_trusted_blindly() {
    let s = Stage::new("alone");
    let mut light = s.wallet.light(&[s.liar(1)]);
    let shown = run(&mut light, "balance").unwrap();
    assert!(shown.contains("1000.0"), "der Köder wirkt nicht, die anderen Tests prüfen nichts: {shown}");
    assert!(shown.contains(ALONE), "{shown}");
}

#[test]
fn one_block_does_not_prove_an_old_payment() {
    let s = Stage::new("forged");
    let (real, one, two) = (s.real(), s.liar(1), s.liar(1));
    for peers in [vec![real, one], vec![one, real], vec![one, real, two]] {
        let mut light = s.wallet.light(&peers);
        let shown = run(&mut light, "balance").unwrap();
        assert!(shown.contains("verfügbar: 5.0") && !shown.contains("1000"), "{shown}");
        assert_eq!(shown.matches(CAUGHT).count(), peers.len() - 1, "{shown}");
        assert!(!run(&mut light, "coins").unwrap().contains("1000"));
    }
    // Danach geht alles weiter wie immer.
    let mut light = s.wallet.light(&[real, one]);
    s.node.command("generate 2").unwrap();
    assert!(run(&mut light, "balance").unwrap().contains("Block 105"));
}

/// Zwei erfundene Blöcke auf einem älteren Stand: Die ehrliche Node hat einen anderen Zweig, und zwar den kürzeren. Wer
/// recht hat, zeigt der Block, in dem das Geld angekommen sein soll.
#[test]
fn a_longer_forged_branch_is_not_believed() {
    let s = Stage::new("branch");
    let liar = s.liar(2);
    s.node.command("generate 1").unwrap();
    for (blocks, caught) in [(0, 1), (3, 0)] {
        if blocks > 0 {
            s.node.command(&format!("generate {blocks}")).unwrap();
        }
        for peers in [[s.real(), liar], [liar, s.real()]] {
            let mut light = s.wallet.light(&peers);
            let shown = run(&mut light, "balance").unwrap();
            assert!(shown.contains("verfügbar: 5.0") && !shown.contains("1000"), "{shown}");
            assert_eq!(shown.matches(CAUGHT).count(), caught, "{shown}");
        }
    }
    drop(s.dir);
}

/// Was eine Node mit Fragen macht, die sie nicht beantworten will.
#[derive(Clone, Copy)]
enum Mood {
    Silent,
    HangsUp,
}

/// Reicht alles weiter, außer den Fragen, auf die `ignores` zutrifft.
fn moody(node: SocketAddr, mood: Mood, ignores: fn(&Message) -> bool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let (mut server, net) = (TcpStream::connect(node).unwrap(), Params::regtest().network_id);
            let (mut out, mut from) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut from, &mut out));
            std::thread::spawn(move || {
                while let Ok(m) = Message::read(&mut client, net) {
                    match (ignores(&m), mood) {
                        (true, Mood::Silent) => continue,
                        (true, Mood::HangsUp) => break,
                        _ => {}
                    }
                    if server.write_all(&m.frame(net)).is_err() {
                        break;
                    }
                }
                hang_up(&[&client, &server]);
            });
        }
    });
    addr
}

const COINS: fn(&Message) -> bool = |m| matches!(m, Message::GetCoins(_));
const BLOCKS: fn(&Message) -> bool = |m| matches!(m, Message::GetBlocks(_));
const BOTH: fn(&Message) -> bool = |m| COINS(m) || BLOCKS(m);

/// Fund N1 vom 28.12.2026: Antwortete die ehrliche Node auf die Frage nach Guthaben nicht, galt das erfundene als bestätigt.
/// Heute verrät der Block, aus dem es stammen soll, den Lügner. Mehr sagt die ehrliche Node dann nicht.
fn silence_confirms_nothing(name: &str, mood: Mood, honest_first: bool) {
    let s = Stage::new(name);
    let mut peers = [moody(s.real(), mood, COINS), s.liar(1)];
    if !honest_first {
        peers.reverse();
    }
    let mut light = s.wallet.light(&peers);
    let shown = run(&mut light, "balance");
    assert!(shown.as_ref().is_err_and(|e| e.contains(CAUGHT)), "{shown:?}");
    assert!(!run(&mut light, "view").unwrap().contains(&INVENTED.to_string()));
}

#[test]
fn silence_does_not_confirm_invented_coins() {
    silence_confirms_nothing("silent", Mood::Silent, true);
}

#[test]
fn silence_after_a_lie_does_not_confirm_it() {
    silence_confirms_nothing("silent-last", Mood::Silent, false);
}

#[test]
fn hanging_up_does_not_confirm_invented_coins() {
    silence_confirms_nothing("gone", Mood::HangsUp, true);
    silence_confirms_nothing("gone-last", Mood::HangsUp, false);
    // Eine dritte, die antwortet, genügt.
    let s = Stage::new("third");
    let mut light = s.wallet.light(&[moody(s.real(), Mood::HangsUp, COINS), s.liar(1), s.real()]);
    let shown = run(&mut light, "balance").unwrap();
    assert!(shown.contains("verfügbar: 5.0") && shown.contains(CAUGHT) && shown.contains(ALONE) && shown.contains("1 Nodes gefragt"), "{shown}");
}

/// Gibt auch niemand den Block her, lässt es sich nicht klären. Dann steht es dabei, auch wenn sich zwei Lügner einig sind.
#[test]
fn unproven_coins_come_with_a_warning() {
    let s = Stage::new("unproven");
    let quiet = moody(s.real(), Mood::HangsUp, BOTH);
    let liar = moody(s.liar(1), Mood::HangsUp, |m| matches!(m, Message::GetLeaf { index: 5, .. }));
    for (peers, warning) in [(vec![quiet, liar], ALONE), (vec![quiet, liar, liar], OPEN)] {
        let mut light = s.wallet.light(&peers);
        let shown = run(&mut light, "balance").unwrap();
        assert!(shown.contains("1000.0") && shown.contains(warning) && !shown.contains(CAUGHT), "{shown}");
    }
}

/// Fund N2: Ein geminter Block ohne jedes Guthaben sperrte Wallets mit Geld aus mehr als zehn Blöcken aus.
#[test]
fn a_block_without_coins_does_not_lock_anyone_out() {
    let s = Stage::new("empty");
    s.pay(12);
    let liar = s.liar_from(1, None);
    s.node.command("generate 2").unwrap();
    for peers in [[s.real(), liar], [liar, s.real()]] {
        let mut light = s.wallet.light(&peers);
        for _ in 0..2 {
            let shown = run(&mut light, "balance").unwrap();
            assert!(shown.contains("verfügbar: 17.0") && shown.contains(ALONE) && !shown.contains(CAUGHT), "{shown}");
        }
    }
}

/// Fund N3: Aus dem letzten Block der ehrlichen Node und aus noch jüngeren ließ sich Geld erfinden, ohne dass es auffiel.
#[test]
fn recent_coins_are_checked_too() {
    let s = Stage::new("recent");
    let tip = all_headers(&s.node).last().unwrap().height;
    for from in [tip - 1, tip, tip + 1, tip + 2, u64::MAX] {
        let mut light = s.wallet.light(&[s.real(), s.liar_from(1, Some(from))]);
        let shown = run(&mut light, "balance").unwrap();
        assert!(shown.contains("verfügbar: 5.0") && shown.contains(CAUGHT), "Block {from}: {shown}");
    }
    // Echtes Geld aus dem neuesten Block bleibt, auch wenn eine Node noch einen Block zurück ist.
    s.pay(1);
    let (_dir, behind) = s.left_behind("recent-b");
    s.node.command("generate 1").unwrap();
    let mut light = s.only(&[s.real(), behind.listen.unwrap()]);
    let shown = run(&mut light, "balance").unwrap();
    assert_ne!(field(&behind, "Höhe"), field(&s.node, "Höhe"));
    assert!(shown.contains("verfügbar: 6.0") && shown.contains("2 Nodes gefragt") && !shown.contains(CAUGHT) && !shown.contains(ALONE), "{shown}");
}

/// Leitet alles weiter, behauptet aber, diese Adresse sei überfüllt. Das darf jeder ohne Beweis.
pub fn crowder(node: SocketAddr, victim: Address) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let (mut server, net) = (TcpStream::connect(node).unwrap(), Params::regtest().network_id);
            let (mut out, mut from) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            // An welcher Stelle der letzten Frage die Adresse stand.
            let place = Arc::new(Mutex::new(None::<usize>));
            let asked = place.clone();
            std::thread::spawn(move || {
                while let Ok(mut m) = Message::read(&mut from, net) {
                    if let (Message::Coins { proofs, .. }, Some(at)) = (&mut m, *place.lock().unwrap()) {
                        proofs.truncate(at);
                    }
                    if out.write_all(&m.frame(net)).is_err() {
                        break;
                    }
                }
                hang_up(&[&from, &out]);
            });
            std::thread::spawn(move || {
                while let Ok(m) = Message::read(&mut client, net) {
                    if let Message::GetCoins(all) = &m {
                        *asked.lock().unwrap() = all.iter().position(|a| *a == victim);
                    }
                    if server.write_all(&m.frame(net)).is_err() {
                        break;
                    }
                }
                hang_up(&[&client, &server]);
            });
        }
    });
    addr
}

/// Fund N4 vom 28.12.2026: Wer einmal nur einen Lügner erreichte, merkte sich dessen Geld. Erklärte später jemand die
/// Adresse für überfüllt, zeigte die Wallet es weiter an, ohne jede Warnung.
#[test]
fn a_remembered_lie_does_not_come_back() {
    for name in ["twin", "twin-first", "behind", "alone"] {
        let s = Stage::new(&format!("lie-{name}"));
        let shown = run(&mut s.wallet.light(&[s.liar(1)]), "balance").unwrap();
        assert!(shown.contains("1000.0") && shown.contains(ALONE), "{shown}");
        s.node.command("generate 2").unwrap();
        let behind = (name == "behind").then(|| s.left_behind("lie-b"));
        s.node.command("generate 1").unwrap();
        let bad = crowder(s.real(), s.to);
        let (peers, balance) = match (name, &behind) {
            ("twin", _) => (vec![s.real(), bad], "5.0"),
            ("twin-first", _) => (vec![bad, s.real()], "5.0"),
            // Sie kennt den neuesten Block noch nicht und kann den Fingerabdruck darin nicht belegen.
            ("behind", Some((_, node))) => (vec![bad, node.listen.unwrap()], "0.0"),
            _ => (vec![bad], "0.0"),
        };
        let mut light = s.only(&peers);
        for _ in 0..2 {
            let shown = run(&mut light, "balance").unwrap();
            assert!(shown.contains(&format!("verfügbar: {balance}")) && !shown.contains(UNPROVEN), "{name}: {shown}");
        }
        assert!(!run(&mut light, "view").unwrap().contains(&INVENTED.to_string()), "{name}");
        assert!(behind.is_none_or(|(_, node)| field(&node, "Höhe") != field(&s.node, "Höhe")));
        drop(light);
        let shown = run(&mut s.wallet.light(&[s.real()]), "balance").unwrap();
        assert!(shown.contains("verfügbar: 5.0"), "{name}: {shown}");
    }
}

/// Gibt niemand den Block her, bleibt das Gemerkte stehen, aber nie ohne Warnung. Echtes Geld verschwindet dabei nicht.
#[test]
fn a_memory_nobody_can_prove_comes_with_a_warning() {
    let s = Stage::new("memory");
    let quiet = moody(crowder(s.real(), s.to), Mood::HangsUp, BLOCKS);
    for (honest, amount) in [(true, "5.0"), (false, "1000.0")] {
        let first = if honest { s.real() } else { s.liar(1) };
        run(&mut s.wallet.light(&[first]), "balance").unwrap();
        s.node.command("generate 3").unwrap();
        let shown = run(&mut s.wallet.light(&[quiet, quiet]), "balance").unwrap();
        assert!(shown.contains(&format!("verfügbar: {amount}")) && shown.contains(UNPROVEN) && !shown.contains(CROWDED), "{shown}");
    }
}

/// Echtes Geld auf einer verstopften Adresse bleibt, und zwar ohne falschen Alarm.
#[test]
fn a_crowded_address_keeps_proven_coins() {
    let s = Stage::new("kept");
    run(&mut s.wallet.light(&[s.real()]), "balance").unwrap();
    let bad = crowder(s.real(), s.to);
    for _ in 0..2 {
        let shown = run(&mut s.wallet.light(&[bad, bad]), "balance").unwrap();
        assert!(shown.contains("verfügbar: 5.0") && shown.contains(CROWDED) && !shown.contains(UNPROVEN), "{shown}");
        s.node.command("generate 1").unwrap();
    }
}

/// Fund 3.3: Mit derselben Behauptung ließ sich eine Zahlung verschweigen, obwohl eine ehrliche Node dabei war.
#[test]
fn calling_an_address_crowded_hides_nothing() {
    let s = Stage::new("hide");
    let bad = crowder(s.real(), s.to);
    for peers in [vec![s.real(), bad], vec![bad, s.real()], vec![bad, s.real(), bad]] {
        // Nichts gemerkt, wie bei einer Wallet, die noch nie abgeglichen hat.
        let _ = std::fs::remove_file(s.wallet.0.join("light.dat"));
        let shown = run(&mut s.wallet.light(&peers), "balance").unwrap();
        assert!(shown.contains("verfügbar: 5.0") && !shown.contains(CROWDED), "{shown}");
    }
}

/// Zwei Lügner, zwei geminte Blöcke, und ihr Verlauf nennt einen Block, den es nie gab. Was der eine damit „belegt“, darf
/// gegenüber der ehrlichen Node nicht als nachgelesen gelten.
#[test]
fn liars_cannot_vouch_for_each_other() {
    let s = Stage::new("vouch");
    let headers = all_headers(&s.node);
    let txs = vec![Transaction::coinbase(5, INVENTED, s.to)];
    let fake = Block { header: Header { merkle: Block::merkle_of(&txs), ..headers[5].clone() }, txs };
    let coin = (OutPoint { txid: fake.txs[0].txid(), index: 0 }, Utxo { output: fake.txs[0].outputs[0], height: 5, clock: headers[5].clock, coinbase: true });
    let one = crowder(liar(s.real(), forge_on(headers.clone(), 1, Some(coin), Some(&fake))), s.to);
    let two = liar(s.real(), forge_on(headers, 2, Some(coin), Some(&fake)));
    let shown = run(&mut s.wallet.light(&[two]), "balance").unwrap();
    assert!(shown.contains("1000.0"), "der Köder wirkt nicht: {shown}");
    // Einen eigenen Zweig der ehrlichen Node, sonst verrät schon ihre Spitze den Lügner.
    s.node.command("generate 1").unwrap();
    for peers in [[two, one, s.real()], [two, s.real(), one], [s.real(), one, two], [one, s.real(), two]] {
        let _ = std::fs::remove_file(s.wallet.0.join("light.dat"));
        let shown = run(&mut s.wallet.light(&peers), "balance").unwrap();
        assert!(!shown.contains("1000") && shown.contains(CAUGHT), "{shown}");
    }
}
