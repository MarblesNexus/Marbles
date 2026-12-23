//! Die Unterschriften unter einem Stand binden nur seinen ersten Ausgang. Wer ihn einreicht, darf an die tausend eigene
//! anhängen. Die leichte Wallet fragte früher nach jedem davon, zwanzig je halbe Sekunde, fing mit jedem neuen Block von
//! vorn an und kam nicht mehr dazu, den alten Stand zu ersetzen. Fund N6 vom 28.12.2026, alle Nodes sind ehrlich.
use super::dust::copy_chain;
use super::*;
use marbles::conditions::{Condition, address_of, assemble, part, update_in};
use marbles::crypto::{Address, KeyPair};
use marbles::net::{Hello, Message, PROTOCOL};
use marbles::signer::Signer;
use marbles::types::{Block, TxOutput};
use std::io::Write as _;

const EXTRAS: u64 = 990;
/// So viel Geld steckt der Angreifer in seinen Eingang.
const MONEY: u64 = 10_000_000;
const FEE: u64 = 2_000_000;

/// Mint einen Block mit genau diesen Zahlungen, am Wartebereich vorbei. Jeder Miner darf hineinnehmen, was gültig ist.
pub fn mine_ourselves(home: &Home, txs: Vec<Transaction>) {
    let node = home.addr();
    let (net, genesis) = (Params::regtest().network_id, Block::genesis(&Params::regtest()).header.id());
    let mut chain = copy_chain(node);
    let sum = |tx: &Transaction| (tx.inputs.iter().map(|at| chain.utxo(at).unwrap().output.amount).sum::<u64>(), tx.outputs.iter().map(|o| o.amount).sum::<u64>());
    let fees = txs.iter().map(sum).map(|(brought, spent)| brought - spent).sum();
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let block = chain.template(txs, fees, Address { version: 1, hash: [3; 32] }, now);
    chain.accept(block.clone(), now + 1_000_000).unwrap();
    let mut s = std::net::TcpStream::connect(node).unwrap();
    s.set_read_timeout(Some(PATIENCE)).unwrap();
    s.write_all(&Message::Hello(Hello { protocol: PROTOCOL, genesis, height: chain.height(), work: chain.work(), nonce: 4712, port: 0, complete_from: 0 }).frame(net)).unwrap();
    s.write_all(&Message::Headers(vec![block.header.clone()]).frame(net)).unwrap();
    while !matches!(Message::read(&mut s, net).unwrap(), Message::GetBlocks(_) | Message::GetCompact(_)) {}
    s.write_all(&Message::Block(Box::new(block)).frame(net)).unwrap();
    let start = Instant::now();
    while home.height() < chain.height() {
        assert!(start.elapsed() < PATIENCE, "Die Node nimmt den Block nicht");
        std::thread::sleep(Duration::from_millis(50));
    }
}
/// Abstand der Blöcke. Alle Ausgänge abzufragen dauerte rund acht Mal so lange.
const PACE: Duration = Duration::from_secs(3);

/// Startet a, lässt es allein schließen und fängt ab, was es einreichen will.
fn record(home: &Home) -> Transaction {
    let (lines, typed) = channel::<String>();
    let (said, heard) = channel();
    let (send, got) = channel::<Transaction>();
    let (dir, listen, node) = (home.dir.clone(), home.listen, home.way());
    let way = move |line: &str| match line.strip_prefix("insist ") {
        Some(raw) => {
            let _ = send.send(Transaction::read(&mut Reader::new(&hex::decode(raw).unwrap())).unwrap());
            Ok("wartet".into())
        }
        None => node(line),
    };
    let thread = std::thread::spawn(move || open_with(&dir, way, listen, typed, &said, [false, false]));
    let side = Side { lines: Some(lines), heard, thread: Some(thread) };
    side.wait("Bereit");
    side.type_in("close-alone");
    let is_state = |tx: &Transaction| tx.unlocks.first().and_then(|u| update_in(u)).is_some();
    let tx = std::iter::from_fn(|| got.recv_timeout(PATIENCE).ok()).find(is_state).expect("a reicht nichts ein");
    side.quit();
    tx
}

/// Hängt an einen Stand Ausgänge auf lauter verschiedene Adressen, bezahlt aus `purse`.
fn pad(state: &Transaction, before: TxOutput, purse: (OutPoint, TxOutput), key: &KeyPair, extras: u64) -> Transaction {
    let extra = |n: u64| {
        let mut hash = [9; 32];
        hash[..8].copy_from_slice(&n.to_le_bytes());
        TxOutput { amount: 1, to: Address { version: 1, hash } }
    };
    let mut tx = Transaction { inputs: vec![state.inputs[0], purse.0], outputs: vec![state.outputs[0]], unlocks: vec![], ..state.clone() };
    tx.outputs.extend((0..extras).map(extra));
    tx.outputs.push(TxOutput { amount: MONEY - FEE - extras, to: purse.1.to });
    let own = [Condition::keys(1, vec![key.id()])];
    let spend = tx.spend(&Params::regtest(), &[before, purse.1]);
    tx.unlocks = vec![state.unlocks[0].clone(), assemble(&own, 0, &[], None, vec![part(&own, 0, key, &spend).unwrap()])];
    tx
}

/// Eine eigene Zahlung, wie sie die Node kennt.
fn send(home: &Home, to: &str, amount: &str) -> Transaction {
    let mut node = |line: &str| home.way()(line);
    let sent = Signer { dir: &home.dir, params: &Params::regtest(), node: &mut node }.run(&["send", to, amount], PASSWORD).unwrap();
    let id = sent.split_whitespace().find(|w| w.len() == 64).unwrap();
    Transaction::read(&mut Reader::new(&hex::decode(home.ask(&format!("pending {id}"))).unwrap())).unwrap()
}

/// a hat 1 und dann 4 bezahlt und will den Stand nach der ersten Zahlung einreichen, mit so vielen eigenen Ausgängen.
fn outdated(name: &str, other: fn(&str, &[SocketAddr]) -> Home, extras: u64) -> (World, Transaction) {
    let (mut w, a, b) = World::with(name, other);
    a.type_in("pay 1");
    a.wait("Bezahlt: ");
    a.quit();
    let old = std::fs::read(w.a.file()).unwrap();
    let a = w.a.start();
    a.type_in("pay 4");
    a.wait("Bezahlt: ");
    a.quit();
    b.quit();
    // Kleingeld für das Ersetzen, und der eigene Eingang des Angreifers.
    send(&w.a, &w.b.ask("address"), "1");
    w.blocks(1);
    let key = KeyPair::ml_dsa(&[42; 32]);
    let to = address_of(&[Condition::keys(1, vec![key.id()])]).unwrap();
    let paid = send(&w.a, &to.encode(Params::regtest().address_prefix), "0.1");
    let index = paid.outputs.iter().position(|o| o.to == to).unwrap();
    let purse = (OutPoint { txid: paid.txid(), index: index as u32 }, paid.outputs[index]);
    w.blocks(1);
    // Sie sollen sich nicht mehr finden, sonst erfährt a den neuesten Stand.
    (w.a.listen, w.b.listen) = (free_port(), free_port());
    std::fs::write(w.a.file(), old).unwrap();
    let state = record(&w.a);
    let raw = hex::encode([&state.inputs[0].txid.0[..], &state.inputs[0].index.to_le_bytes()].concat());
    let line = hex::decode(w.a.ask(&format!("utxos {raw}")).lines().nth(1).unwrap()).unwrap();
    let (amount, to) = line[36..].split_at(8);
    let deposit = TxOutput { amount: u64::from_le_bytes(amount.try_into().unwrap()), to: Address::from_bytes(to[..Address::LEN].try_into().unwrap()) };
    let tx = pad(&state, deposit, purse, &key, extras);
    (w, tx)
}

#[test]
fn a_padded_old_state_is_replaced_in_time() {
    let (w, tx) = outdated("padded", Home::phone, EXTRAS);
    let before = w.b.has();
    let refused = w.a.way()(&format!("submit {}", hex::encode(tx.encode())));
    assert!(refused.is_err_and(|why| why.contains("Beiwerk")), "weiterreichen soll so etwas niemand");
    let b = w.b.start();
    mine_ourselves(&w.a, vec![tx]);
    // Wie die App: alle paar Sekunden hinhören, sonst erfährt die leichte Wallet nichts von neuen Blöcken.
    let (stop, listen) = (Arc::new(AtomicUsize::new(0)), w.b.way());
    let stopped = stop.clone();
    let app = std::thread::spawn(move || {
        while stopped.load(Ordering::Relaxed) == 0 {
            let _ = listen("listen");
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    // Ab jetzt wartet niemand auf die leichte Wallet. Nach zehn Blöcken gälte der alte Stand.
    let start = Instant::now();
    let mut done = None;
    for block in 1..=9 {
        std::thread::sleep(PACE);
        if done.is_none() && b.heard.try_iter().any(|text| text.contains("nächster Schritt der Auszahlung verschickt")) {
            done = Some((block, start.elapsed()));
        }
        w.a.ask("generate 1");
    }
    stop.store(1, Ordering::Relaxed);
    app.join().unwrap();
    assert!(done.is_some(), "Der alte Stand wurde nicht ersetzt");
    for _ in 0..30 {
        w.blocks(1);
        if w.b.has() > before + 400_000_000 {
            break;
        }
    }
    let got = w.b.has() - before;
    assert!((490_000_000..=500_000_000).contains(&got), "Empfangen hatte er 5, bekommen hat er {got}, ersetzt nach {done:?}");
    b.quit();
}

/// Fund F1 vom 28.12.2026: Der alte Stand liegt nur bei der Node von b. Die anderen haben eine Zahlung aus demselben Geld des
/// Angreifers und nehmen ihn deshalb nicht. Die Node von b wies dessen Schließung ab und sagte niemandem etwas davon.
#[test]
fn a_blocked_close_still_reaches_the_others() {
    let (w, tx) = outdated("torn", Home::new, 0);
    let own = [Condition::keys(1, vec![KeyPair::ml_dsa(&[42; 32]).id()])];
    let (key, mine) = (KeyPair::ml_dsa(&[42; 32]), TxOutput { amount: MONEY, to: tx.outputs[1].to });
    let split = |extras: u64| {
        let extra = |n: u64| {
            let mut hash = [9; 32];
            hash[..8].copy_from_slice(&n.to_le_bytes());
            TxOutput { amount: 1, to: Address { version: 1, hash } }
        };
        let mut outputs: Vec<_> = (0..extras).map(extra).collect();
        outputs.push(TxOutput { amount: MONEY - extras - FEE - 30_000, to: mine.to });
        let mut z = Transaction { version: 1, height: 0, inputs: vec![tx.inputs[1]], outputs, unlocks: vec![] };
        let spend = z.spend(&Params::regtest(), &[mine]);
        z.unlocks = vec![assemble(&own, 0, &[], None, vec![part(&own, 0, &key, &spend).unwrap()])];
        format!("submit {}", hex::encode(z.encode()))
    };
    let point = hex::encode([&tx.inputs[0].txid.0[..], &tx.inputs[0].index.to_le_bytes()].concat());
    let waiting = |home: &Home| {
        let text = home.ask(&format!("rival {point}"));
        let raw = text.split(' ').nth(2)?.to_string();
        Some(Transaction::read(&mut Reader::new(&hex::decode(raw).unwrap())).unwrap().txid())
    };
    assert!(w.a.way()(&split(999)).is_err_and(|why| why.contains("zu viele Guthaben")), "sperrig darf sie nicht sein");
    // Beide zugleich, sonst sagt die eine Node ihre Zahlung schon der anderen weiter.
    let (split, outdated) = (split(99), format!("submit {}", hex::encode(tx.encode())));
    std::thread::scope(|s| {
        s.spawn(|| w.a.ask(&split));
        s.spawn(|| w.b.ask(&outdated));
    });
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!((waiting(&w.a), waiting(&w.b)), (None, Some(tx.txid())), "die beiden Wartebereiche sind geteilt");
    let b = w.b.start();
    std::thread::sleep(Duration::from_millis(1_500));
    b.type_in("close-alone");
    // Noch bevor ein Block kommt.
    let start = Instant::now();
    while waiting(&w.a).is_none() {
        assert!(start.elapsed() < Duration::from_secs(20), "Bei den anderen kam nichts an");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(waiting(&w.b), Some(tx.txid()), "bei b liegt der alte Stand noch immer im Weg");
    w.a.ask("generate 1");
    let start = Instant::now();
    while w.b.ask(&format!("utxos {point}")).lines().nth(1).is_some() {
        assert!(start.elapsed() < PATIENCE, "Der Kanal ist nicht geschlossen");
        std::thread::sleep(Duration::from_millis(100));
    }
    b.quit();
}

/// Fund E1 vom 28.12.2026: Ein alter Stand hängt mit hoher Gebühr im Wartebereich, und kein Block nimmt ihn. b will schließen
/// und kam mit seinen üblichen Geboten nicht daran vorbei. Jetzt sieht es, was im Weg liegt, und überbietet es.
#[test]
fn a_hanging_old_state_is_outbid() {
    let (w, tx) = outdated("hanging", Home::new, 0);
    let point = hex::encode([&tx.inputs[0].txid.0[..], &tx.inputs[0].index.to_le_bytes()].concat());
    let waiting = || {
        let text = w.b.ask(&format!("rival {point}"));
        let [fee, _, raw] = text.split(' ').collect::<Vec<_>>()[..] else { panic!("nichts wartet: {text}") };
        let tx = Transaction::read(&mut Reader::new(&hex::decode(raw).unwrap())).unwrap();
        (fee.parse::<u64>().unwrap(), tx.txid())
    };
    w.b.ask(&format!("submit {}", hex::encode(tx.encode())));
    let theirs = waiting();
    assert_eq!(theirs.1, tx.txid());
    let b = w.b.start();
    std::thread::sleep(Duration::from_millis(1_500));
    b.type_in("close-alone");
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!(waiting(), theirs, "Er könnte noch in den nächsten Block kommen");
    let mut blocks = 0;
    while waiting() == theirs {
        assert!(blocks < 6, "nach {blocks} Blöcken hängt der alte Stand noch");
        mine_ourselves(&w.b, vec![]);
        blocks += 1;
        std::thread::sleep(Duration::from_millis(2_500));
    }
    let ours = waiting();
    assert!((theirs.0..theirs.0 + 40_000).contains(&ours.0), "nicht mehr als nötig: {} gegen {}", ours.0, theirs.0);
    // Uns selbst überbieten wir danach nicht.
    mine_ourselves(&w.b, vec![]);
    std::thread::sleep(Duration::from_millis(2_500));
    assert_eq!(waiting(), ours);
    b.quit();
}
