//! Zufallstests: beschädigte Daten von außen und zufällige Ketten gegen eine zweite,
//! bewusst einfache Rechnung. Länger laufen lassen mit MARBLES_ROUNDS=20.

mod common;
use common::{Dice, rounds};
use marbles::chain::{Chain, Error};
use marbles::coins::{Coins, Utxo};
use marbles::conditions::{self, Condition, ChannelState, Fixed, Scene, Update, assemble, unlock, update_part};
use marbles::crypto::{Address, Hash, KeyPair, sha256, tagged_hash};
use marbles::history::History;
use marbles::light::{self, Light};
use marbles::mempool::Mempool;
use marbles::net::{Compact, Hello, Message, PROTOCOL};
use marbles::params::{COIN, Params, block_reward};
use marbles::pow::TestPow;
use marbles::state::State;
use marbles::store::Store;
use marbles::types::*;
use marbles::wallet::{Wallet, WalletFile};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Uhrzeit, zu der jeder Block hier schon gelten darf.
const LATER: u64 = 1_900_000_000;

fn wallet(n: u8) -> Wallet {
    Wallet::from_seed(&[n; 32])
}

fn new_chain() -> Chain {
    Chain::new(Params::regtest(), Box::new(TestPow))
}

/// Nichts darf abstürzen, und jede Nachricht hat genau eine gültige Schreibweise.
#[test]
fn damaged_messages_are_harmless() {
    let net = Params::regtest().network_id;
    let mut chain = new_chain();
    let w = wallet(1);
    for _ in 0..12 {
        let b = chain.template(vec![], 0, w.address(), 1);
        chain.accept(b, LATER).unwrap();
    }
    let tx = w.pay(&chain, &Mempool::default(), wallet(2).address(), COIN).unwrap();
    let block = chain.template(vec![tx.clone()], 0, w.address(), 1);
    let (tip, id) = (chain.tip(), Hash([7; 32]));
    let proofs = chain.prove_coins(&[vec![w.address(), wallet(2).address()]]).unwrap().remove(0);
    let genesis = chain.id_at(0).unwrap();
    let samples = [
        Message::Hello(Hello { protocol: PROTOCOL, genesis, height: 3, work: 4, nonce: 5, port: 6, complete_from: 0 }),
        Message::Addrs(vec!["1.2.3.4:5".parse().unwrap(), "[2001:db8::1]:9".parse().unwrap()]),
        Message::Locate(chain.locator()),
        Message::Headers(chain.headers_from(1, 5)),
        Message::Tx(Box::new(tx.clone())),
        Message::Compact(Box::new(Compact::new(&block).unwrap())),
        Message::GetBlockTxs(id, vec![1, 2, 3]),
        Message::BlockTxs(id, vec![tx.clone()]),
        Message::Block(Box::new(block)),
        Message::Leaf(chain.prove_block(&tip, 3).map(Box::new)),
        Message::GetCoins(vec![w.address()]),
        Message::Coins { tip, proofs },
    ];
    std::thread::scope(|s| {
        for (i, m) in samples.iter().enumerate() {
            s.spawn(move || {
                let mut dice = Dice::new("message", i);
                let good = m.frame(net);
                for _ in 0..rounds(1500) {
                    let data = dice.damage(&good[13..]);
                    let mut frame = good[..5].to_vec();
                    if dice.roll(10) == 0 {
                        frame[4] = dice.roll(24) as u8;
                    }
                    frame.extend((data.len() as u32).to_le_bytes());
                    frame.extend(&tagged_hash("marbles/frame", &[&data]).0[..4]);
                    frame.extend(data);
                    if let Ok(read) = Message::read(&mut &frame[..], net) {
                        assert!(read.frame(net) == frame, "zwei Schreibweisen für {read:?}");
                    }
                }
            });
        }
    });
}

/// Eine beschädigte Freigabe darf nie gelten.
#[test]
fn damaged_unlocks_never_open_anything() {
    let keys = [1, 2, 3].map(|n| KeyPair::ml_dsa(&[n; 32]));
    let backup = KeyPair::slh_dsa(&[4; 32]);
    let mut all = vec![
        Condition::keys(1, vec![keys[0].id()]),
        Condition::keys(2, keys.iter().map(KeyPair::id).collect()),
        Condition::keys(1, vec![backup.id()]),
    ];
    all[1].secrets = vec![sha256(&[9; 32]); 3];
    // Kanalstand mit vorgeschriebenen Outputs, der ganz ohne Unterschrift auszahlt.
    let outputs = [TxOutput { amount: 5, to: conditions::address_of(&all).unwrap() }];
    let update = Update { network_id: 1, number: 7, outputs: Fixed::new(&outputs).unwrap(), note: Hash([7; 32]) };
    let mut channel = Condition::keys(2, keys[..2].iter().map(KeyPair::id).collect());
    channel.state = Some(ChannelState { channel: Hash([3; 32]), above: 6 });
    let mut fixed = Condition::fixed(&outputs).unwrap();
    fixed.secrets = vec![sha256(&[9; 32])];
    all.extend([channel, fixed]);
    let scene = Scene { outputs: &outputs, clock: 10, newest: 1, leads: true };
    let address = conditions::address_of(&all).unwrap();
    let spend = conditions::Spend { network_id: 1, txid: Hash([1; 32]), coins: Hash([2; 32]) };
    std::thread::scope(|s| {
        for i in 0..5 {
            let (all, keys, backup) = (&all, &keys, &backup);
            s.spawn(move || {
                let signers: Vec<_> = keys.iter().chain([backup]).collect();
                let good = if i == 3 {
                    let parts = signers[..2].iter().map(|k| update_part(&all[3], k, &update).unwrap()).collect();
                    assemble(all, 3, &[], Some(&update), parts)
                } else {
                    unlock(all, i, &vec![[9; 32]; all[i].secrets.len()], &signers, &spend).unwrap()
                };
                assert_eq!(conditions::check(&address, &good, &spend, &scene), Ok(true));
                let mut dice = Dice::new("unlock", i);
                for _ in 0..rounds(800) {
                    let bad = dice.damage(&good);
                    if bad != good {
                        let result = conditions::check(&address, &bad, &spend, &scene);
                        assert!(result.is_err(), "{result:?} trotz Schaden");
                    }
                    conditions::secrets_in(&bad);
                }
            });
        }
    });
}

/// Ein beschädigter Beweis fliegt auf oder sagt trotzdem die Wahrheit.
#[test]
fn damaged_proofs_never_lie() {
    let mut dice = Dice::new("proof", 0);
    let owner = |n: usize| Address { version: 1, hash: [n as u8; 32] };
    let (mut coins, mut history) = (Coins::default(), History::default());
    for n in 0..60usize {
        let at = OutPoint { txid: tagged_hash("t", &[&n.to_le_bytes()]), index: 0 };
        coins.insert(at, Utxo { output: TxOutput { amount: 5, to: owner(n % 9) }, height: 3, clock: 3, coinbase: false });
        history.push(&at.txid, n as u128);
    }
    let (root, top) = (coins.root(), history.root());
    let net = 5;
    for round in 0..rounds(4000) {
        let who = owner(round % 11);
        let proof = coins.prove(who, usize::MAX).unwrap();
        let truth = proof.verify(&root, who).unwrap();
        let leaf = history.prove(round as u64 % 60, 60, tagged_hash("t", &[&(round % 60).to_le_bytes()]), (round % 60) as u128);
        for m in [Message::Coins { tip: root, proofs: vec![proof] }, Message::Leaf(leaf.clone().map(Box::new))] {
            let good = m.frame(net);
            let data = dice.damage(&good[13..]);
            let mut frame = good[..5].to_vec();
            frame.extend((data.len() as u32).to_le_bytes());
            frame.extend(&tagged_hash("marbles/frame", &[&data]).0[..4]);
            frame.extend(data);
            match Message::read(&mut &frame[..], net) {
                Ok(Message::Coins { proofs, .. }) => {
                    for p in proofs {
                        if let Some(mut said) = p.verify(&root, who) {
                            let mut truth = truth.clone();
                            said.sort_by_key(|c| c.0.txid);
                            truth.sort_by_key(|c| c.0.txid);
                            assert_eq!(said, truth);
                        }
                    }
                }
                Ok(Message::Leaf(Some(p))) if p.verify(&top) => {
                    let honest = history.prove(p.index, 60, tagged_hash("t", &[&(p.index as usize).to_le_bytes()]), p.index.into());
                    assert_eq!(Some(*p), honest);
                }
                _ => {}
            }
        }
    }
}

/// Kaputte Dateien: Fehlermeldung oder richtiger Stand, aber nie ein Absturz oder
/// falsches Geld.
#[test]
fn damaged_files_are_noticed() {
    let root = std::env::temp_dir().join(format!("marbles-random-{}", std::process::id()));
    let good = root.join("good");
    std::fs::create_dir_all(&good).unwrap();
    WalletFile::create(&good.join("wallet.txt"), "nur zum Testen").unwrap();
    let open = |dir: &std::path::Path| {
        let state = State::open(&dir.join("state.db")).map_err(|e| e.to_string())?;
        let store = Store::open(&dir.join("blocks.dat")).map_err(|e| e.to_string())?;
        Chain::open(Params::regtest(), Box::new(TestPow), store, Some(state)).map_err(|e| e.to_string())
    };
    let w = wallet(1);
    let mut chain = open(&good).unwrap();
    let mut tips = vec![(chain.tip(), chain.supply())];
    for i in 0..20 {
        let txs = if i > 8 { vec![w.pay(&chain, &Mempool::default(), wallet(2).address(), COIN).unwrap()] } else { vec![] };
        let b = chain.template(txs, 0, w.address(), 1);
        chain.accept(b, LATER).unwrap();
        tips.push((chain.tip(), chain.supply()));
    }
    drop(chain);
    let config = |dir| light::Config { params: Params::regtest(), dir, links: Default::default(), tor: None, make_pow: || Box::new(TestPow) };
    drop(Light::open(config(good.clone())).unwrap());
    std::fs::write(good.join("light.dat"), {
        // Fassung, Netz, dann alles leer.
        let mut b = vec![2];
        b.extend(tips[0].0.0);
        b.extend([0; 73]);
        b
    })
    .unwrap();
    assert!(Light::open(config(good.clone())).is_ok());
    let files = ["blocks.dat", "blocks.signatures/000000.dat", "state.db", "wallet.txt", "wallet.addresses", "light.dat"];
    std::thread::scope(|s| {
        for (t, file) in files.iter().enumerate() {
            let (root, good, tips, open) = (&root, &good, &tips, &open);
            s.spawn(move || {
                let mut dice = Dice::new("file", t);
                // Bei der Datenbank trifft nur ein Teil der Schäden etwas Benutztes.
                let normal = if *file == "state.db" { 100 } else { 25 };
                for round in 0..rounds(normal) {
                    let dir = root.join(format!("{t}-{round}"));
                    std::fs::create_dir_all(&dir).unwrap();
                    marbles::store::copy(&good.join("blocks.dat"), &dir.join("blocks.dat")).unwrap();
                    for f in ["state.db", "wallet.txt", "wallet.addresses", "light.dat"] {
                        std::fs::copy(good.join(f), dir.join(f)).unwrap();
                    }
                    let bad = dice.damage(&std::fs::read(dir.join(file)).unwrap());
                    std::fs::write(dir.join(file), bad).unwrap();
                    let opened = open(&dir);
                    if *file == "state.db" {
                        // Alles darin steht auch in der Blockdatei, es darf nichts fehlen.
                        assert_eq!(opened.as_ref().map(Chain::tip).ok(), tips.last().map(|t| t.0), "Runde {round}");
                    }
                    if let Ok(mut chain) = opened {
                        // Fehlt das Ende der Datei, ist die Kette kürzer, aber echt.
                        assert!(tips.contains(&(chain.tip(), chain.supply())), "{file}, Runde {round}");
                        let b = chain.template(vec![], 0, w_address(), 1);
                        let result = chain.accept(b, LATER);
                        assert!(matches!(result, Ok(_) | Err(Error::Internal(_))), "{file}, Runde {round}: {result:?}");
                        assert!(result.is_ok() || *file != "state.db", "Runde {round}: {result:?}");
                        if result.is_ok() {
                            let sum: u64 = [1, 2].iter().flat_map(|n| chain.utxos_of(wallet(*n).address())).map(|c| c.1.output.amount).sum();
                            assert_eq!(sum, chain.supply(), "{file}, Runde {round}");
                        }
                    }
                    // Das Passwort zu prüfen dauert absichtlich lange.
                    if *file == "wallet.txt" {
                        let _ = WalletFile::open(&dir.join("wallet.txt")).map(|f| f.unlock("falsches Passwort").is_err());
                    }
                    let _ = Light::open(config(dir.clone()));
                    std::fs::remove_dir_all(&dir).unwrap();
                }
            });
        }
    });
    std::fs::remove_dir_all(&root).unwrap();
}
fn w_address() -> Address {
    wallet(1).address()
}

// -- Zweite Rechnung -----------------------------------------------------

/// Guthaben als einfache Liste, ohne eine Zeile aus `chain` oder `coins`.
#[derive(Clone, Default)]
struct Simple {
    height: u64,
    work: u64,
    coins: HashMap<OutPoint, (u64, Address, Option<u64>)>,
}

impl Simple {
    /// `forged`: Diese Zahlungen haben eine falsche Unterschrift.
    fn add(&self, txs: &[Transaction], forged: &[Hash]) -> Option<Self> {
        let mut next = Simple { height: self.height + 1, work: self.work + 1, coins: self.coins.clone() };
        let mut fees = 0u128;
        for tx in &txs[1..] {
            let mut sum = 0u128;
            for at in &tx.inputs {
                let (amount, _, mined) = next.coins.remove(at)?;
                if mined.is_some_and(|h| next.height < h + 5) {
                    return None;
                }
                sum += u128::from(amount);
            }
            let out: u128 = tx.outputs.iter().map(|o| u128::from(o.amount)).sum();
            if out > sum || tx.outputs.iter().any(|o| o.amount == 0) || tx.outputs.is_empty() || forged.contains(&tx.txid()) {
                return None;
            }
            fees += sum - out;
            next.create(tx, None);
        }
        let paid: u128 = txs[0].outputs.iter().map(|o| u128::from(o.amount)).sum();
        if paid > u128::from(block_reward(next.height)) + fees || txs[0].outputs.iter().any(|o| o.amount == 0) {
            return None;
        }
        next.create(&txs[0], Some(next.height));
        Some(next)
    }
    fn create(&mut self, tx: &Transaction, mined: Option<u64>) {
        for (i, o) in tx.outputs.iter().enumerate() {
            self.coins.insert(OutPoint { txid: tx.txid(), index: i as u32 }, (o.amount, o.to, mined));
        }
    }
}

/// Zufällige Blöcke auf zufälligen Zweigen, viele davon ungültig. Node und einfache
/// Rechnung müssen sich nach jedem Schritt einig sein.
#[test]
fn random_chains_match_a_second_calculation() {
    let seen = &[const { AtomicUsize::new(0) }; 2];
    let keys: Vec<_> = (0..4u8).map(|n| KeyPair::ml_dsa(&[n + 1; 32])).collect();
    std::thread::scope(|s| {
        for t in 0..8 {
            let keys = &keys;
            s.spawn(move || (0..rounds(3)).for_each(|r| random_chain(keys, r * 8 + t, seen)));
        }
    });
    let [invalid, switches] = seen.each_ref().map(|n| n.load(Ordering::Relaxed));
    // Ein einzelner Lauf darf auch einmal ohne auskommen, alle zusammen nicht.
    assert!(invalid > 0 && switches > 0, "{invalid} ungültige, {switches} Wechsel");
}

fn random_chain(keys: &[KeyPair], seed: usize, seen: &[AtomicUsize; 2]) {
    let conditions: Vec<_> = keys.iter().map(|k| vec![Condition::keys(1, vec![k.id()])]).collect();
    let addresses: Vec<_> = conditions.iter().map(|c| conditions::address_of(c).unwrap()).collect();
    let mut dice = Dice::new("chain", seed);
    let mut chain = new_chain();
    let genesis = chain.header(&chain.tip()).unwrap().clone();
    // Alle gültigen Blöcke: Kopf, Stand danach und die Fingerabdrücke für den nächsten.
    let mut tree = vec![(genesis, Simple::default(), vec![])];
    let mut best = 0;
    for step in 0..150 {
        // Meist hinten, damit die Zweige sich überholen, aber höchstens 9 zurück.
        let on = (0..20).map(|_| tree.len() - 1 - dice.roll(6).min(tree.len() - 1)).find(|i| {
            // Tiefere Umschreibungen hält die Node absichtlich auf.
            let shared = tree[*i].2.iter().chain([i]).zip(tree[best].2.iter().chain([&best])).take_while(|(a, b)| a == b).count();
            tree[best].1.height + 1 - shared as u64 <= 10
        });
        let on = if step < 12 { best } else { on.unwrap_or(best) };
        let (parent, simple, path): (Header, Simple, Vec<usize>) = tree[on].clone();
        let height = parent.height + 1;
        let (mut txs, mut forged, mut spent) = (vec![], vec![], vec![]);
        let mut owned: Vec<_> = simple.coins.iter().map(|(at, c)| (*at, *c)).collect();
        owned.sort_by_key(|(at, _)| (at.txid, at.index));
        for _ in 0..dice.roll(4) {
            let mut inputs = vec![];
            for _ in 0..=dice.roll(2) {
                if let Some((at, c)) = owned.get(dice.roll(owned.len())).copied() {
                    let ripe = c.2.is_none_or(|h| height >= h + 5);
                    let fresh = !spent.contains(&at) && inputs.iter().all(|(i, _)| *i != at);
                    // Fehler nur ab und zu, sonst wäre fast jeder Block ungültig.
                    if (ripe && fresh) || (dice.roll(25) == 0 && inputs.iter().all(|(i, _)| *i != at)) {
                        inputs.push((at, c));
                    }
                }
            }
            if inputs.is_empty() {
                continue;
            }
            let sum: u64 = inputs.iter().map(|(_, c)| c.0).sum();
            let mut left = if dice.roll(25) == 0 { sum + 1 } else { sum - dice.roll(1000).min(sum as usize) as u64 };
            let mut outputs = vec![];
            for _ in 0..dice.roll(3) {
                let part = dice.roll(left as usize) as u64;
                if part > 0 {
                    outputs.push(TxOutput { amount: part, to: addresses[dice.roll(4)] });
                    left -= part;
                }
            }
            outputs.push(TxOutput { amount: left, to: addresses[dice.roll(4)] });
            let mut tx = Transaction {
                version: 1,
                height: 0,
                inputs: inputs.iter().map(|(at, _)| *at).collect(),
                outputs,
                unlocks: vec![],
            };
            let coins: Vec<_> = inputs.iter().map(|(_, c)| TxOutput { amount: c.0, to: c.1 }).collect();
            let what = tx.spend(&Params::regtest(), &coins);
            let mut owners: Vec<usize> = vec![];
            for (_, c) in &inputs {
                let who = addresses.iter().position(|a| *a == c.1).unwrap();
                if !owners.contains(&who) {
                    owners.push(who);
                }
            }
            for who in owners {
                let mut open = unlock(&conditions[who], 0, &[], &[&keys[who]], &what).unwrap();
                if dice.roll(40) == 0 {
                    let at = open.len() - 1 - dice.roll(1000);
                    open[at] ^= 1;
                    forged.push(tx.txid());
                }
                tx.unlocks.push(open);
            }
            spent.extend(&tx.inputs);
            // Im selben Block gleich weiter ausgebbar.
            for (i, o) in tx.outputs.iter().enumerate() {
                owned.push((OutPoint { txid: tx.txid(), index: i as u32 }, (o.amount, o.to, None)));
            }
            txs.push(tx);
        }
        let extra = if dice.roll(30) == 0 { 1_000_000 } else { 0 };
        txs.insert(0, Transaction::coinbase(height, block_reward(height) + extra, addresses[dice.roll(4)]));
        // Fingerabdrücke aus frisch aufgebauten Strukturen statt aus der Node.
        let (mut history, mut coins) = (History::default(), Coins::default());
        path.iter().chain([&on]).enumerate().for_each(|(h, i)| history.push(&tree[*i].0.id(), h as u128 + 1));
        for (at, (amount, to, mined)) in &simple.coins {
            let made = tree_height(&tree, &path, on, at);
            coins.insert(*at, Utxo { output: TxOutput { amount: *amount, to: *to }, height: made, clock: made, coinbase: mined.is_some() });
        }
        let header = Header {
            height,
            clock: height,
            prev: parent.id(),
            merkle: Block::merkle_of(&txs),
            history: history.root(),
            coins: coins.root(),
            time: parent.time + 60,
            nonce: step,
            ..parent
        };
        let expected = simple.add(&txs, &forged);
        let before = chain.tip();
        let result = chain.accept(Block { header: header.clone(), txs }, LATER);
        let matters = tree[on].1.work + 1 > tree[best].1.work;
        match (&expected, matters) {
            // Schwächere Zweige prüft die Node erst, wenn sie zählen.
            (_, false) => assert!(result.is_ok(), "Lauf {seed}, Schritt {step}: {result:?}"),
            (Some(_), true) => assert!(result.is_ok(), "Lauf {seed}, Schritt {step}: {result:?}"),
            (None, true) => {
                assert!(matches!(result, Err(Error::Invalid(_))), "Lauf {seed}, Schritt {step}: {result:?}");
                seen[0].fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(next) = expected {
            let mut path = path;
            path.push(on);
            tree.push((header, next, path));
            if matters {
                seen[1].fetch_add(usize::from(on != best), Ordering::Relaxed);
                best = tree.len() - 1;
            }
        }
        let simple = &tree[best].1;
        assert_eq!((chain.tip(), chain.height()), (tree[best].0.id(), simple.height), "Lauf {seed}, Schritt {step}");
        assert!(chain.tip() == before || matters);
        assert_eq!(chain.supply(), simple.coins.values().map(|c| c.0).sum::<u64>());
        for a in &addresses {
            let mut real: Vec<_> = chain.utxos_of(*a).iter().map(|(at, u)| (*at, u.output.amount)).collect();
            let mut want: Vec<_> = simple.coins.iter().filter(|(_, c)| c.1 == *a).map(|(at, c)| (*at, c.0)).collect();
            real.sort_by_key(|(at, _)| (at.txid, at.index));
            want.sort_by_key(|(at, _)| (at.txid, at.index));
            assert_eq!(real, want);
        }
    }
}

type Tree = Vec<(Header, Simple, Vec<usize>)>;

/// In welcher Höhe ist dieses Guthaben auf dem Zweig zuerst da?
fn tree_height(tree: &Tree, path: &[usize], on: usize, at: &OutPoint) -> u64 {
    let first = path.iter().chain([&on]).find(|i| tree[**i].1.coins.contains_key(at)).unwrap();
    tree[*first].0.height
}
