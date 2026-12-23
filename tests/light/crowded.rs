//! Die Adresse eines Kanals ist überfüllt, oder jemand behauptet das nur. Die leichte Wallet muss trotzdem merken, ob die
//! Einzahlung noch da ist: Sonst ginge ein alter Stand durch. Fund N5 vom 28.12.2026.
use super::forged::{Stage, crowder};
use super::*;
use marbles::crypto::Address;

/// Ein Guthaben der Node, das gleich ausgegeben wird, auf einer Adresse, die nicht der Wallet gehört.
struct Coin {
    point: String,
    to: Address,
    /// Ganze Zeile, wie sie in der Antwort steht.
    line: String,
}

impl Coin {
    fn ask(&self, from: u64) -> String {
        format!("{}:{}:{from}", self.point, hex::encode(self.to.to_bytes()))
    }
}

/// Bezahlt etwas und liefert, was dabei ausgegeben wird. Noch steht es in keinem Block.
fn spend(s: &Stage) -> Coin {
    let to = s.to.encode(Params::regtest().address_prefix);
    let sent = signed(&s.node, &s.dir.0, &format!("send {to} 1 {}", hex::encode(PASSWORD))).unwrap();
    let id = sent.split_whitespace().find(|w| w.len() == 64 && hex::decode(w).is_ok()).unwrap();
    let raw = hex::decode(s.node.command(&format!("pending {id}")).unwrap()).unwrap();
    // Version, Höhe, dann Anzahl und Punkte.
    let tx = Transaction::read(&mut marbles::codec::Reader::new(&raw)).unwrap();
    let point = hex::encode([&tx.inputs[0].txid.0[..], &tx.inputs[0].index.to_le_bytes()].concat());
    let line = s.node.command(&format!("utxos {point}")).unwrap().lines().nth(1).unwrap().to_string();
    let start = 2 * (36 + 8);
    let to = Address::from_bytes(hex::decode(&line[start..start + 2 * Address::LEN]).unwrap().try_into().unwrap());
    Coin { point, to, line }
}

fn found(light: &mut Light, coin: &Coin, from: u64) -> Vec<String> {
    run(light, &format!("utxos {}", coin.ask(from))).unwrap().lines().skip(1).map(String::from).collect()
}

/// Eine Node sagt nur, die Adresse sei überfüllt. Die ehrliche daneben mit derselben Spitze widerlegt es.
#[test]
fn a_liar_cannot_call_a_channel_crowded() {
    let s = Stage::new("cc-liar");
    let coin = spend(&s);
    let bad = crowder(s.real(), coin.to);
    for peers in [vec![bad, s.real()], vec![s.real(), bad], vec![bad, s.real(), bad]] {
        // Viel zu spät gesucht: Hier zählt nur der Beweis.
        assert_eq!(found(&mut s.only(&peers), &coin, 1 << 40), [&*coin.line]);
        std::fs::remove_file(s.wallet.0.join("light-spots.dat")).unwrap();
    }
}

/// Niemand beweist etwas, die Wallet liest die Blöcke selbst: das Guthaben, sein Ende, und auch nach einem Neustart.
#[test]
fn a_crowded_channel_is_read_from_the_blocks() {
    let s = Stage::new("cc-read");
    let coin = spend(&s);
    let bad = crowder(s.real(), coin.to);
    let unclear = format!("?{}", coin.point);
    let file = s.wallet.0.join("light-spots.dat");
    {
        let mut light = s.only(&[bad, bad]);
        assert_eq!(found(&mut light, &coin, 1 << 40), [&*unclear], "nie „nichts da“ sagen, wenn wir es nicht wissen");
        // Ein ungeklärtes hält die anderen nicht auf.
        let other = format!("{}:{}", "11".repeat(36), hex::encode(Wallet::from_seed(&[77; 32]).address().to_bytes()));
        let answer = run(&mut light, &format!("utxos {} {other}", coin.ask(1 << 40))).unwrap();
        assert_eq!(answer.lines().skip(1).collect::<Vec<_>>(), [&*unclear]);
    }
    std::fs::remove_file(&file).unwrap();
    assert_eq!(found(&mut s.only(&[bad, bad]), &coin, 0), [&*coin.line]);
    let known = std::fs::read(&file).unwrap();
    s.node.command("generate 2").unwrap();
    // Nach dem Neustart weiß sie noch, wie weit sie war. Sonst fände sie hier nichts.
    assert_eq!(found(&mut s.only(&[bad, bad]), &coin, 1 << 40), [""; 0], "ausgegeben");
    // Ohne die Datei genügt es, ab irgendwann davor zu suchen.
    std::fs::remove_file(&file).unwrap();
    assert_eq!(found(&mut s.only(&[bad, bad]), &coin, 102), [""; 0]);
    // Eine beschädigte ist so viel wert wie keine.
    std::fs::write(&file, &known[1..]).unwrap();
    assert_eq!(found(&mut s.only(&[bad, bad]), &coin, 1 << 40), [&*unclear]);
}

/// Eine Node beantwortet nur zwei solche Fragen je Sekunde. Einzeln gestellt dauerte jeder Block bei einer Auszahlung
/// viele Sekunden.
#[test]
fn many_channels_are_asked_about_together() {
    let s = Stage::new("cc-many");
    let mut light = s.only(&[s.real()]);
    run(&mut light, "balance").unwrap();
    let foreign = |n: u64| {
        let mut to = [7; Address::LEN];
        to[0] = 1;
        to[1..9].copy_from_slice(&n.to_le_bytes());
        format!(" {}:{}:0", "22".repeat(36), hex::encode(to))
    };
    let all: String = (0..40).map(foreign).collect();
    let start = Instant::now();
    assert_eq!(run(&mut light, &format!("utxos{all}")).unwrap().lines().count(), 1);
    assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
    // Auch sehr viele dürfen das eigene Guthaben nicht aufhalten. Wofür die Fragen nicht reichen, das ist ungeklärt oder
    // in den Blöcken nachgelesen, aber nie erfunden.
    let all: String = (100..1_300).map(foreign).collect();
    let start = Instant::now();
    let answer = run(&mut light, &format!("utxos{all}")).unwrap();
    assert!(answer.lines().skip(1).all(|line| line.starts_with('?')), "{answer}");
    s.node.command("generate 1").unwrap();
    run(&mut light, "sync").unwrap();
    assert!(start.elapsed() < Duration::from_secs(16), "{:?}", start.elapsed());
}

/// Die Kette wird umgeschrieben, und das Ausgegebene ist wieder da.
#[test]
fn a_rewritten_chain_brings_the_coin_back() {
    let s = Stage::new("cc-fork");
    let (_dir, behind) = s.left_behind("cc-fork-b");
    let coin = spend(&s);
    let ask = |node: &Handle, from| {
        let bad = crowder(node.listen.unwrap(), coin.to);
        found(&mut s.only(&[bad, bad]), &coin, from)
    };
    assert_eq!(ask(&s.node, 0), [&*coin.line]);
    s.node.command("generate 2").unwrap();
    assert_eq!(ask(&s.node, 1 << 40), [""; 0]);
    behind.command("generate 4").unwrap();
    assert_eq!(ask(&behind, 1 << 40), [&*coin.line]);
}
