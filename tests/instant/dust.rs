//! Der Partner schüttet die Adresse des Kanals mit Kleinstbeträgen zu und reicht dann einen alten Stand ein. Die leichte
//! Wallet sah danach nicht mehr hin und verlor, was sie seitdem bekommen hatte. Fund N5 vom 28.12.2026, alle Nodes sind
//! ehrlich.
use super::*;
use marbles::chain::Chain;
use marbles::crypto::Address;
use marbles::net::{Hello, Message, PROTOCOL};
use marbles::types::{Block, TxOutput};
use std::io::Write as _;

/// So viele Kleinstbeträge passen in eine Zahlung, und mit so vielen Zahlungen passt der Beweis in keine Antwort mehr.
const PART: usize = 990;
const PARTS: usize = 11;

/// Alle Blöcke einer Node, wie sie jeder laden kann.
pub fn copy_chain(node: SocketAddr) -> Chain {
    let mut chain = Chain::new(Params::regtest(), Box::new(TestPow));
    let net = Params::regtest().network_id;
    let mut s = std::net::TcpStream::connect(node).unwrap();
    let hello = Hello { protocol: PROTOCOL, genesis: Block::genesis(&Params::regtest()).header.id(), height: 0, work: 1, nonce: 4711, port: 0, complete_from: 0 };
    s.write_all(&Message::Hello(hello).frame(net)).unwrap();
    s.write_all(&Message::GetRange { from: 1, count: 200 }.frame(net)).unwrap();
    let headers = loop {
        if let Message::Headers(h) = Message::read(&mut s, net).unwrap() {
            break h;
        }
    };
    for h in headers {
        s.write_all(&Message::GetBlocks(vec![h.id()]).frame(net)).unwrap();
        loop {
            if let Message::Block(b) = Message::read(&mut s, net).unwrap() {
                chain.accept(*b, u64::MAX / 4).unwrap();
                break;
            }
        }
    }
    chain
}

/// Schließt die leichte Wallet und öffnet sie neu, wie nach einem Neustart des Telefons.
fn reopen(home: &mut Home, peer: SocketAddr) {
    home.light = None;
    let config = || marbles::light::Config { params: Params::regtest(), dir: home.dir.clone(), links: Links::to(&[peer]), tor: None, make_pow: || Box::new(TestPow) };
    let start = Instant::now();
    let light = loop {
        match Light::open(config()) {
            Ok(light) => break light,
            Err(why) => assert!(start.elapsed() < PATIENCE, "{why}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    home.light = Some(Arc::new(Mutex::new(light)));
}

#[test]
fn a_flooded_channel_is_still_watched() {
    let (mut w, a, b) = World::with("dust", Home::phone);
    a.type_in("pay 1");
    a.wait("Bezahlt: ");
    a.quit();
    let old = std::fs::read(w.a.file()).unwrap();
    let a = w.a.start();
    a.type_in("pay 4");
    a.wait("Bezahlt: ");
    let own = w.b.ask("address");
    a.quit();
    // Kleingeld für das Ersetzen.
    let mut node = |line: &str| w.a.way()(line);
    marbles::signer::Signer { dir: &w.a.dir, params: &Params::regtest(), node: &mut node }.run(&["send", &own, "1"], PASSWORD).unwrap();
    w.blocks(1);
    // Die Einzahlung ist das einzige Guthaben über gut 10 Marbles, das keine Belohnung ist.
    let chain = copy_chain(w.a.addr());
    let wallet = WalletFile::open(&w.a.dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap();
    let blocks = (1..=chain.height()).map(|h| chain.block(&chain.id_at(h).unwrap()).unwrap().unwrap());
    let paid: Vec<_> = blocks.flat_map(|b| b.txs.into_iter().skip(1).flat_map(|t| t.outputs)).filter(|o| (1_000_000_000..1_000_100_000).contains(&o.amount)).collect();
    let [TxOutput { to, .. }] = paid[..] else { panic!("{} mögliche Einzahlungen", paid.len()) };
    for _ in 0..PARTS {
        let chain = copy_chain(w.a.addr());
        let tx = wallet.pay_many(&chain, 0, &vec![TxOutput { amount: 1, to }; PART]).unwrap();
        // Warten dürfte sie nicht, aber wer mint, darf sie in seinen Block nehmen.
        super::padded::mine_ourselves(&w.a, vec![tx]);
        w.wait_for_blocks();
    }
    let dust = |to: Address| copy_chain(w.a.addr()).utxos_of(to).len();
    assert_eq!(dust(to), PART * PARTS + 1);
    // Im Kanal geht alles weiter: kein Alarm, und der Empfänger kann bezahlen.
    let a = w.a.start();
    b.type_in("pay 0.5");
    b.wait("Bezahlt: ");
    b.quit();
    a.quit();
    let before = w.b.has();
    let peer = w.a.addr();
    reopen(&mut w.b, peer);
    std::fs::write(w.a.file(), old).unwrap();
    let a = w.a.start();
    a.type_in("close-alone");
    a.wait("Eingereicht");
    w.blocks(1);
    let b = w.b.start();
    b.wait("nächster Schritt der Auszahlung verschickt");
    for _ in 0..30 {
        w.blocks(1);
        if w.b.has() > before + 400_000_000 {
            break;
        }
    }
    let got = w.b.has() - before;
    assert!((440_000_000..=450_000_000).contains(&got), "Empfangen hatte er 5 und 0,5 wieder ausgegeben, bekommen hat er {got}");
    a.quit();
    b.quit();
}
