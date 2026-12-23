//! Köder: Jemand nennt als Einzahlung eine Münze, die es zwar gibt, die aber eine andere ist. Er gibt sie so aus, dass es
//! wie ein Stand des großen Kanals aussieht. Wer das glaubt, legt beim Auszahlen den Rest aus der eigenen Wallet dazu.
//! Gefunden bei einer Prüfung am 27.12.2026. Ein Fremder bekam so Geld von einem Vermittler, und ein Vermittler von
//! seinen Kunden.
#![cfg(test)]

use super::super::link::Raw;
use super::*;
use crate::channel::bait;
use crate::codec::Reader as Bytes;

/// Diese Vermittler schicken ihren Kunden statt eines Angebots den Köder. Dahinter der Kanal, den der Kunde dann glaubt.
struct Liar {
    dir: PathBuf,
    at: OutPoint,
    loot: u64,
    channel: Option<Channel>,
}
static LIARS: Mutex<Vec<Liar>> = Mutex::new(vec![]);

pub(crate) fn lies(dir: &Path) -> bool {
    LIARS.lock().unwrap().iter().any(|l| l.dir == dir && l.channel.is_none())
}

/// Was dieser Vermittler auf die Karte eines Kunden antwortet, wenn er lügt.
pub(crate) fn lie(dir: &Path, opening: impl FnOnce() -> Opening, card: Card) -> Option<Packet> {
    let mut liars = LIARS.lock().unwrap();
    let liar = liars.iter_mut().find(|l| l.dir == dir && l.channel.is_none())?;
    let opening = opening();
    let (own, params) = (opening.card(), Params::regtest());
    let deal = Deal::from(params.channel_delay);
    let (channel, part) = Channel::new(&params, deal, opening, 0, [own, card], liar.loot, liar.at).unwrap();
    liar.channel = Some(channel);
    Some(Packet::Fund(Box::new(own), liar.loot, deal, liar.at, part))
}

const LOOT: u64 = 200_000_000;
/// Gebühren sind erlaubt, mehr nicht.
const FEES: u64 = 1_000_000;

fn payout(home: &Home) -> Address {
    WalletFile::open(&home.dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap().address_at(0)
}

/// Ein winziger Kanal, dessen beide Seiten derselben Person gehören, schon eingezahlt.
fn tiny(home: &Home) -> [Channel; 2] {
    let params = Params::regtest();
    let wallet = WalletFile::open(&home.dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap();
    let deal = Deal { delay: params.channel_delay, room: 1, code: None };
    let sides = || [Opening::new(&[41; 32], payout(home)), Opening::new(&[42; 32], payout(home))];
    let cards = sides().map(|o| o.card());
    let output = funding(&cards, 1_000_000, deal).unwrap();
    let mut way = home.way(None);
    let mut signer = Signer { dir: &home.dir, params: &params, node: &mut way };
    let mut book = crate::book::Book::open(&home.dir.join("wallet.txt")).unwrap();
    book.check(&wallet).unwrap();
    let tx = signer.prepare(&wallet, &book, Key::Everyday, output.to, output.amount, u64::MAX).unwrap();
    signer.submit(&tx).unwrap();
    let at = OutPoint { txid: tx.txid(), index: tx.outputs.iter().position(|o| *o == output).unwrap() as u32 };
    let mut me = 0..;
    sides().map(|o| Channel::new(&params, deal, o, me.next().unwrap(), cards, 1_000_000, at).unwrap().0)
}

/// Ein Fremder ohne Geld sagt dem Vermittler eine Einzahlung zu. `None`: Er legte gleich wieder auf.
fn promise(code: &str, seed: u8, payout: Address, at: OutPoint) -> Option<Channel> {
    let params = Params::regtest();
    let (addr, print) = host::read(&params, code).unwrap();
    let mut raw = Raw::call(addr.to_string().parse().unwrap(), Pass::Newcomer(print)).unwrap();
    raw.send(&Packet::Role(false)).unwrap();
    raw.send(&Packet::AskCard).unwrap();
    let mut read = || raw.read(Duration::from_secs(5)).unwrap();
    let card = loop {
        if let Packet::Card(card) = read() {
            break card;
        }
    };
    let opening = Opening::new(&[seed; 32], payout);
    let own = opening.card();
    let deal = Deal { delay: params.channel_delay, room: MAX_LOCKED as u16, code: None };
    let (channel, part) = Channel::new(&params, deal, opening, 0, [own, card], LOOT, at).unwrap();
    raw.send(&Packet::Fund(Box::new(own), LOOT, deal, at, part)).unwrap();
    loop {
        match raw.read(Duration::from_secs(5)) {
            Ok(Packet::Start(_)) => return Some(channel),
            Ok(_) => {}
            Err(why) if why.kind() == std::io::ErrorKind::UnexpectedEof => return None,
            Err(why) => panic!("{why}"),
        }
    }
}

/// Reicht den Köder ein. Die Kette nimmt ihn an, sonst prüft der Test nichts.
fn submit(home: &Home, bait: &Transaction) {
    let said = control::send(&home.dir, &format!("submit {}", hex::encode(bait.encode()))).unwrap();
    assert!(said.is_ok(), "Köder abgelehnt: {said:?}");
}

#[test]
fn a_host_never_pays_for_an_empty_channel() {
    let open = village("bait");
    let [host_home, thief, miner] = &open[..] else { unreachable!() };
    miner.ask("generate 4");
    std::thread::sleep(Duration::from_secs(1));
    let mut host = Host::start(host_home, None);
    let code = host.ask("host", "Vermittler");
    let had = host_home.has();
    let baits: Vec<_> = (0..4u8)
        .map(|n| {
            let [a, b] = tiny(thief);
            let big = promise(&code, 100 + n, payout(thief), a.funding()).unwrap();
            // Einmal kommt der Köder schon, bevor der Vermittler nach der Einzahlung sehen konnte.
            if n > 0 {
                miner.ask("generate 1");
                std::thread::sleep(Duration::from_millis(1_500));
            }
            bait(&a, &b, &big)
        })
        .collect();
    baits.iter().for_each(|bait| submit(thief, bait));
    for _ in 0..30 {
        miner.ask("generate 1");
        std::thread::sleep(Duration::from_millis(400));
        host.check();
    }
    assert!(host_home.has() + FEES > had, "Vermittler hatte {had}, hat {}", host_home.has());
    // Mit so jemandem redet er nicht weiter, und der Platz wird frei.
    let refused = host.said.try_iter().filter(|s| s.contains(NO_DEPOSIT)).count();
    assert_eq!(refused, baits.len());
    host.quit();
}

/// Auch wer den Köder gar nicht auslegt, hielt mit einer fremden Münze Plätze besetzt, und zwar für immer.
#[test]
fn a_foreign_coin_takes_no_place() {
    let open = village("foreign");
    let [host_home, other, miner] = &open[..] else { unreachable!() };
    let host = Host::start(host_home, None);
    let code = host.ask("host", "Vermittler");
    let funds = other.ask("funds");
    let coin = read_point(&mut Bytes::new(&hex::decode(&funds.lines().nth(1).unwrap()[..72]).unwrap())).unwrap();
    // Die Münze steht schon in der Kette. Sieht er dort gerade nach, legt er auf, bevor er antwortet.
    (0..5).for_each(|n| drop(promise(&code, n, payout(other), coin)));
    miner.ask("generate 1");
    let (start, mut refused) = (Instant::now(), 0);
    while refused < 5 {
        assert!(start.elapsed() < PATIENCE, "erst {refused} Plätze wieder frei");
        refused += host.said.try_iter().filter(|s| s.contains(NO_DEPOSIT)).count();
        std::thread::sleep(Duration::from_millis(100));
    }
    // Ein ehrlicher Kunde kommt danach unter.
    let good = miner.serve(None);
    good.keep(&[code]).unwrap();
    good.load(200_000_000).unwrap();
    wait("der ehrliche Kunde", miner, || number(&good, "receive") > 0);
    drop(good);
    host.quit();
}

#[test]
fn a_customer_never_pays_for_an_empty_channel() {
    let open = village("lure");
    let [host_home, victim, helper] = &open[..] else { unreachable!() };
    helper.ask("generate 4");
    let [a, b] = tiny(helper);
    helper.ask("generate 1");
    std::thread::sleep(Duration::from_secs(1));
    LIARS.lock().unwrap().push(Liar { dir: host_home.dir.clone(), at: a.funding(), loot: LOOT, channel: None });
    let mut host = Host::start(host_home, None);
    let code = host.ask("host", "Vermittler");
    let app = victim.serve(None);
    app.keep(&[code]).unwrap();
    app.load(200_000_000).unwrap();
    wait("der Köder", helper, || !lies(&host_home.dir));
    let big = LIARS.lock().unwrap().iter_mut().find(|l| l.dir == host_home.dir).unwrap().channel.take().unwrap();
    LIARS.lock().unwrap().retain(|l| l.dir != host_home.dir);
    std::thread::sleep(Duration::from_secs(2));
    let all = || victim.has() + ["balance", "opening", "closing"].map(|n| number(&app, n)).iter().sum::<u64>();
    let had = all();
    submit(helper, &bait(&a, &b, &big));
    for _ in 0..30 {
        helper.ask("generate 1");
        std::thread::sleep(Duration::from_millis(400));
        host.check();
    }
    assert!(all() + FEES > had, "Kunde hatte {had}, hat {}", all());
    drop(app);
    host.quit();
}
