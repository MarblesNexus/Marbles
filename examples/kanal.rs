//! Vorführung der zweiten Ebene, alles nur im Speicher und mit Spielgeld:
//! cargo run --release --example kanal

use marbles::chain::Chain;
use marbles::channel::*;
use marbles::conditions::{Condition, address_of};
use marbles::crypto::{Address, KeyPair, tagged_hash};
use marbles::ledger::format_amount;
use marbles::mempool::Mempool;
use marbles::params::{COIN, Params};
use marbles::pow::TestPow;
use marbles::types::{OutPoint, Transaction};
use marbles::wallet::Wallet;
use std::time::Instant;

const NOW: u64 = 1_800_000_000;
const DELAY: u32 = 10;

fn block(chain: &mut Chain, txs: Vec<Transaction>) {
    let miner = Wallet::from_seed(&[1; 32]).address();
    let block = chain.template(txs, 0, miner, NOW);
    chain.accept(block, NOW + 1_000_000).expect("gültiger Block");
}

fn pay(from: &mut Channel, to: &mut Channel, amount: u64) {
    let propose = from.propose(Change::Pay(amount)).expect("am Zug");
    let accept = to.handle(propose).expect("gültig").expect("Antwort");
    from.handle(accept).expect("gültig");
}

fn main() {
    let names = ["Anna", "Bäcker"];
    let payout = names.map(|n| Address { version: 1, hash: tagged_hash("demo", &[n.as_bytes()]).0 });
    let mut chain = Chain::new(Params::regtest(), Box::new(TestPow));
    (0..12).for_each(|_| block(&mut chain, vec![]));

    let key = KeyPair::ml_dsa(&tagged_hash("demo-pocket", &[]).0);
    let pocket = vec![Condition::keys(1, vec![key.id()])];
    let change = address_of(&pocket).expect("gültige Bedingung");
    let coin = Wallet::from_seed(&[1; 32]).pay(&chain, &Mempool::default(), change, COIN / 100).expect("genug Guthaben");
    block(&mut chain, vec![coin]);

    println!("1. Anna hinterlegt 10 Marbles auf einer Adresse, die beide Unterschriften braucht.");
    let mut seeds = [[0u8; 32]; 2];
    seeds.iter_mut().for_each(|s| getrandom::fill(s).expect("Zufall"));
    let [a, b] = [0, 1].map(|i| Opening::new(&seeds[i], payout[i]));
    let cards = [a.card(), b.card()];
    let output = funding(&cards, 10 * COIN, DELAY).expect("Betrag passt");
    let deposit =
        Wallet::from_seed(&[1; 32]).pay(&chain, &Mempool::default(), output.to, output.amount).expect("genug Guthaben");
    let index = deposit.outputs.iter().position(|o| *o == output).expect("Einzahlung") as u32;
    let at = OutPoint { txid: deposit.txid(), index };
    let p = Params::regtest();
    let (mut anna, for_b) = Channel::new(&p, DELAY, a, 0, cards, 10 * COIN, at).expect("Kanal");
    let (mut baker, for_a) = Channel::new(&p, DELAY, b, 1, cards, 10 * COIN, at).expect("Kanal");
    anna.start(for_a).expect("Unterschrift");
    baker.start(for_b).expect("Unterschrift");
    println!("   Bevor das Geld hineingeht, hat sie schon die unterschriebene Auszahlung zurück.");
    block(&mut chain, vec![deposit]);
    (0..DELAY).for_each(|_| block(&mut chain, vec![]));
    assert!(baker.is_funded(&chain));

    println!("\n2. Sie kauft 1.000 Mal für 0.005 Marbles ein.");
    let (start, height) = (Instant::now(), chain.height());
    let mut old = None;
    for i in 0..1000 {
        if i == 100 {
            old = Some(anna.close_alone(None).expect("Auszahlung"));
        }
        pay(&mut anna, &mut baker, COIN / 200);
    }
    println!("   Rechenzeit je Einkauf: {:.1} ms für beide zusammen", start.elapsed().as_secs_f64());
    println!("   Neue Blöcke dafür:     {}", chain.height() - height);
    for (name, side) in names.iter().zip([&anna, &baker]) {
        println!("   {name:<7} {}", format_amount(side.balance()));
    }

    println!("\n3. Anna betrügt: Sie reicht den Stand nach 100 Einkäufen ein, da hatte sie noch 9.5.");
    let old = old.expect("eben gemerkt");
    block(&mut chain, vec![old.clone()]);
    println!("   Ausgezahlt würde er erst nach {DELAY} Blöcken. Der Bäcker reicht vorher den neuesten ein.");
    let mut seen = vec![old];
    let (at, coin) = chain.utxos_of(change)[0];
    let purse = Purse { at, output: coin.output, conditions: &pocket, key: &key, change, bid: Bid::default() };
    let newest = baker.act(&chain, &seen, Some(&purse)).expect("gehört zum Kanal");
    seen.extend(newest.clone());
    block(&mut chain, newest);
    (0..DELAY).for_each(|_| block(&mut chain, vec![]));
    let out = anna.act(&chain, &seen, None).expect("gehört zum Kanal");
    block(&mut chain, out);
    println!("   Nach der Wartezeit gilt die richtige Aufteilung:");
    for (name, address) in names.iter().zip(payout) {
        let sum = chain.utxos_of(address).iter().map(|(_, u)| u.output.amount).sum();
        println!("   {name:<7} {}", format_amount(sum));
    }
}
