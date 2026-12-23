//! Einen Wächter blenden: Der Vermittler kennt die Kennungen seiner Plätze. Mit eigenem Geld legt er eine eigene
//! Bedingung mit fremder Kennung an und gibt sie so aus, dass es wie ein neuerer Stand aussieht. Der Wächter hielt den
//! echten Stand dann für überholt, hörte auf, und ein alter Stand ging durch. Gefunden bei einer Prüfung am 27.12.2026.
use super::*;
use chacha20poly1305::aead::Payload;
use marbles::channel::Card;
use marbles::conditions::{ChannelState, Condition, Fixed, KeyId, Update, address_of, address_through, assemble, assemble_at, fingerprint, part_at, update_part};
use marbles::crypto::{Address, Hash, KeyPair};
use marbles::mempool::min_fee;
use marbles::signer::Signer;
use marbles::types::{INPUT_SIZE, OUTPUT_SIZE, TX_OVERHEAD, TX_VERSION, TxOutput};

/// Was der Vermittler über einen Platz ohnehin weiß. Hier aus seiner eigenen Datei gelesen.
struct Seat {
    keys: [KeyId; 2],
    held: u64,
    code: Hash,
}

impl Seat {
    fn id(&self) -> Hash { tagged_hash("marbles/channel-id", &self.keys.each_ref().map(|k| &k.hash.0[..])) }
    fn place(&self) -> String { hex::encode(&tagged_hash("marbles/watch-place", &[&self.id().0]).0[..16]) }
    fn newer(&self, above: u64) -> Condition {
        let mut c = Condition::keys(2, self.keys.to_vec());
        c.state = Some(ChannelState { channel: self.id(), above });
        c
    }
    fn cleared(&self) -> Condition {
        let mut c = Condition::keys(1, vec![self.keys[0]]);
        c.secrets = vec![self.code];
        c
    }
}

fn seats(host: &Home) -> Vec<Seat> {
    const HEADER: &[u8] = b"marbles-instant-v3\n";
    let wallet = WalletFile::open(&host.dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap();
    let cipher = XChaCha20Poly1305::new_from_slice(&wallet.channel_file_key()[..]).unwrap();
    let p = Params::regtest();
    let start = [p.network_id.to_le_bytes(), (p.channel_delay | 1 << 31).to_le_bytes()].concat();
    let mut all = vec![];
    for (_, data) in host.records("channel") {
        let data = data.strip_prefix(HEADER).unwrap();
        let nonce: [u8; 24] = data[..24].try_into().unwrap();
        let raw = cipher.decrypt(&nonce.into(), Payload { msg: &data[24..], aad: HEADER }).unwrap();
        let Some(at) = raw.windows(8).position(|w| w == start) else { continue };
        let mut r = Reader::new(&raw[at + 8..]);
        let room = u16::from_le_bytes(r.array().unwrap());
        let cards = [Card::read(&mut r).unwrap(), Card::read(&mut r).unwrap()];
        let amount = r.u64().unwrap();
        let code = Hash(r.array().unwrap());
        r.u8().unwrap();
        let keys = cards.map(|c| { let b = c.encode(); KeyId { scheme: b[0] & 0x7f, hash: Hash(b[1..33].try_into().unwrap()) } });
        let outputs = 2 + usize::from(room);
        let held = amount + 2 * min_fee(TX_OVERHEAD + INPUT_SIZE + 200 + outputs * OUTPUT_SIZE, 1, outputs);
        all.push(Seat { keys, held, code });
    }
    all
}

/// Eigenes Geld des Vermittlers auf eine eigene Bedingung mit fremder Kennung, von dort als „Stand“ weiter, und
/// gleich wieder zurück zu ihm. Es kostet ihn nur Gebühren.
fn forge(host: &Home, seat: &Seat, number: u64) {
    let p = Params::regtest();
    let key = KeyPair::ml_dsa(&tagged_hash("forged", &[&seat.id().0, &host.height().to_le_bytes()]).0);
    let mut first = Condition::keys(1, vec![key.id()]);
    first.state = Some(ChannelState { channel: seat.id(), above: 0 });
    let own = Condition::keys(1, vec![key.id()]);
    let fee = 3_000_000;
    let coin = TxOutput { amount: seat.held + fee, to: address_of(std::slice::from_ref(&first)).unwrap() };
    let line = format!("send {} {}.{:08} {}", coin.to.encode(p.address_prefix), coin.amount / 100_000_000, coin.amount % 100_000_000, hex::encode(PASSWORD));
    let way = host.way();
    let mut ask = |line: &str| way(line);
    let sent = Signer { dir: &host.dir, params: &p, node: &mut ask }.line(&line).unwrap().unwrap();
    let id = sent.lines().next().unwrap().rsplit(' ').next().unwrap().to_string();
    let raw = host.ask(&format!("pending {id}"));
    let tx = Transaction::read(&mut Reader::new(&hex::decode(raw).unwrap())).unwrap();
    let index = tx.outputs.iter().position(|o| *o == coin).unwrap() as u32;

    host.ask("generate 1");
    // Der falsche Stand.
    let (newer, cleared, note) = (seat.newer(number), seat.cleared(), fingerprint(&own));
    let shown = TxOutput { amount: seat.held, to: address_through(&newer, &[note, fingerprint(&cleared)]) };
    let update = Update { network_id: p.network_id, number, outputs: Fixed::new(&[shown]).unwrap(), note };
    let unlock = assemble(std::slice::from_ref(&first), 0, &[], Some(&update), vec![update_part(&first, &key, &update).unwrap()]);
    let fake = Transaction { version: TX_VERSION, height: 0, inputs: vec![OutPoint { txid: tx.txid(), index }], outputs: vec![shown], unlocks: vec![unlock] };
    host.ask(&format!("submit {}", hex::encode(fake.encode())));

    host.ask("generate 1");
    // Und das Geld zurück in die eigene Wallet.
    let home = Address::decode(host.ask("address").split_whitespace().last().unwrap(), p.address_prefix).unwrap();
    let mut back = Transaction { version: TX_VERSION, height: 0, inputs: vec![OutPoint { txid: fake.txid(), index: 0 }], outputs: vec![TxOutput { amount: seat.held - fee, to: home }], unlocks: vec![] };
    let path = [fingerprint(&newer), fingerprint(&cleared)];
    let spend = back.spend(&p, &[shown]);
    back.unlocks = vec![assemble_at(&own, &path, &[], None, vec![part_at(&own, &path, &key, &spend).unwrap()])];
    host.ask(&format!("submit {}", hex::encode(back.encode())));
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Attack {
    None,
    /// Der Kunde ist länger weg als die Wartezeit.
    Long,
    /// Die Fälschung gab es schon, während er noch da war.
    Primed,
}

/// Der erste Vermittler zahlt 2 Marbles und reicht danach einen Stand von vorher ein, während der Kunde weg ist. Der
/// zweite passt auf. Dem Kunden darf nichts fehlen.
fn robbery(attack: Attack) {
    let name = format!("blind-{attack:?}").to_lowercase();
    let first = Home::new(&format!("{name}-first"), &[]);
    let second = Home::new(&format!("{name}-second"), &[first.addr()]);
    let a = Home::new(&format!("{name}-a"), &[second.addr(), first.addr()]);
    let homes = [first, second, a];
    for (n, blocks) in [(0, 20), (1, 20), (2, 16), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let mine = |count: usize| {
        homes[0].ask(&format!("generate {count}"));
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(2_500));
    };
    let (one, two) = (homes[0].start_as(true), homes[1].start_as(true));
    let codes = [host_code(&one), host_code(&two)];
    let a = homes[2].serve();
    a.keep(&codes).unwrap();
    a.load((homes[2].has() / 4).min(2_000_000_000)).unwrap();
    mine_until(&homes, "beide Vermittler", || value(&a, "state") == "ready" && teams(&homes[0]) == 1 && teams(&homes[1]) == 1 && number(&a, "opening") == 0 && number(&a, "receive") > 200_000_000);
    std::thread::sleep(Duration::from_millis(1_500));
    one.quit();
    let dir = homes[0].dir.join("instant");
    let old: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).filter(|p| p.is_file()).map(|p| (p.clone(), std::fs::read(&p).unwrap())).collect();
    let one = homes[0].start_as(true);
    wait_until("der erste ist zurück", || number(&a, "near") == number(&a, "balance"));
    let pay = |amount: u64| {
        let before = number(&a, "balance");
        one.type_in(&format!("pay {}", a.bill(amount).unwrap()));
        one.wait("Bezahlt");
        wait_until("das Geld", || number(&a, "balance") == before + amount);
        std::thread::sleep(Duration::from_millis(2_500));
    };
    pay(200_000_000);
    let targets = seats(&homes[0]);
    assert!(!targets.is_empty());
    let fake = 1_000_000;
    let guarded = || targets.iter().filter(|s| homes[1].records("watched").iter().any(|(n, _)| n.contains(&s.place()))).count();
    let all = guarded();
    assert!(all > 0);
    if attack == Attack::Primed {
        targets.iter().for_each(|s| forge(&homes[0], s, fake));
        mine(1);
        mine(104);
        pay(10_000_000);
        mine(20);
        assert_eq!(guarded(), all, "noch bewacht, der Kunde ist ja da");
    }
    let had = homes[2].has() + number(&a, "balance");
    drop(a);
    one.quit();
    match attack {
        Attack::None => { mine(1); mine(125); }
        Attack::Long => {
            targets.iter().for_each(|s| forge(&homes[0], s, fake));
            mine(1);
            mine(125);
        }
        Attack::Primed => {
            targets.iter().for_each(|s| forge(&homes[0], s, fake));
            mine(1);
            mine(1);
        }
    }

    // Jetzt der alte Stand.
    old.iter().for_each(|(path, data)| std::fs::write(path, data).unwrap());
    let one = homes[0].start();
    std::thread::sleep(Duration::from_millis(500));
    for _ in 0..6 {
        one.type_in("close-alone");
        std::thread::sleep(Duration::from_millis(700));
        homes[1].ask("generate 1");
        same_height(&homes);
    }
    for _ in 0..24 {
        homes[1].ask("generate 1");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(400));
    }
    let a = homes[2].serve();
    a.turn_off().unwrap();
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(1_100));
        if value(&a, "state") == "off" { break; }
        homes[1].ask("generate 2");
        same_height(&homes);
    }
    let now = homes[2].has() + number(&a, "balance") + number(&a, "opening") + number(&a, "closing");
    assert!(now + 1_000_000 > had, "Kunde hatte {had}, hat {now}");
    let warned = two.heard.try_iter().any(|text| text.contains("Wächter") && text.contains("ersetzt"));
    assert!(warned, "der Wächter hatte nichts zu tun, der Test prüft nichts");
    drop(a);
    one.quit();
    two.quit();
}

#[test]
fn a_watcher_stops_a_cheating_host() {
    robbery(Attack::None);
}

#[test]
fn a_watcher_cannot_be_blinded_during_a_long_absence() {
    robbery(Attack::Long);
}

#[test]
fn a_watcher_cannot_be_blinded_in_advance() {
    robbery(Attack::Primed);
}
