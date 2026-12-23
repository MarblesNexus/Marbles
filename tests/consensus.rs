//! Angriffe auf die Konsensregeln. Nutzt billigen Test-PoW statt RandomX.

use marbles::book::MINING;
use marbles::chain::{Accepted, Chain, Checked, Error, When, check_tx};
use marbles::conditions::{Condition, KeyId, address_of, unlock};
use marbles::crypto::{Address, Hash, KeyPair, sha256};
use marbles::difficulty::meets;
use marbles::mempool::{CALM, MAX_RATE, Mempool, rate_after};
use marbles::params::{CALM_SIZE, CLOCK_WINDOW, COIN, MAX_BLOCK_SIZE, Params, SLOWEST_CLOCK, block_reward};
use marbles::pow::{Pow, TestPow};
use marbles::state::State;
use marbles::store::Store;
use marbles::types::*;
use marbles::wallet::{Funds, Key, Wallet, balance};

const NOW: u64 = 1_800_000_000;

fn chain() -> Chain {
    Chain::new(Params::regtest(), Box::new(TestPow))
}
fn wallet(n: u8) -> Wallet {
    Wallet::from_seed(&[n; 32])
}
/// Merkle-Root und Arbeitsnachweis nach einer Änderung wieder gültig machen.
fn seal(c: &Chain, mut b: Block) -> Block {
    b.header.merkle = Block::merkle_of(&b.txs);
    let seed = c.seed_for_child(b.header.prev);
    while !meets(&TestPow.hash_all(&[(seed, b.header.encode())]).unwrap()[0], b.header.difficulty) {
        b.header.nonce += 1;
    }
    b
}
fn mine_with(c: &mut Chain, w: &Wallet, txs: Vec<Transaction>) -> Result<Block, Error> {
    let b = seal(c, c.template(txs, 0, w.address(), NOW));
    c.accept(b.clone(), NOW).map(|_| b)
}
fn mine(c: &mut Chain, w: &Wallet, n: usize) {
    for _ in 0..n {
        mine_with(c, w, vec![]).unwrap();
    }
}
/// Kette, in der Alice reife Coins hat.
fn funded() -> (Chain, Wallet, Wallet) {
    let (mut c, a, b) = (chain(), wallet(1), wallet(2));
    mine(&mut c, &a, 6);
    (c, a, b)
}
fn pay(c: &Chain, from: &Wallet, to: &Wallet, coins: u64) -> Transaction {
    from.pay(c, &Mempool::default(), to.address(), coins * COIN).unwrap()
}
fn spendable(c: &Chain, w: &Wallet) -> u64 {
    balance(c, &Mempool::default(), [w.address()]).spendable
}
/// Der Block muss abgelehnt werden und darf nichts verändern.
fn rejects(c: &mut Chain, w: &Wallet, txs: Vec<Transaction>, why: &'static str) {
    let before = (c.tip(), c.supply());
    assert_eq!(mine_with(c, w, txs).unwrap_err(), Error::Invalid(why));
    assert_eq!((c.tip(), c.supply()), before);
}

#[test]
fn payment_works_and_conserves_money() {
    let (mut c, a, b) = funded();
    let mut pool = Mempool::default();
    pool.add(&c, pay(&c, &a, &b, 3)).unwrap();
    let (txs, fees) = pool.select();
    assert!(fees > 0);
    let block = seal(&c, c.template(txs, fees, a.address(), NOW));
    c.accept(block, NOW).unwrap();
    pool.refresh(&c);
    assert_eq!(pool.transactions().count(), 0);
    assert_eq!(spendable(&c, &b), 3 * COIN);
    assert_eq!(c.supply(), 7 * block_reward(1));
}

// Die drei Lücken aus dem Lernprojekt pqchain:

#[test]
fn no_free_coinbase() {
    let (mut c, a, b) = funded();
    let fake = Transaction::coinbase(7, COIN, b.address());
    rejects(&mut c, &a, vec![fake], "Transaktion ohne Input");

    let mut block = c.template(vec![], 0, a.address(), NOW);
    block.txs[0].outputs[0].amount += 1;
    let block = seal(&c, block);
    assert_eq!(c.accept(block, NOW), Err(Error::Invalid("Belohnung zu hoch")));
}

#[test]
fn no_duplicate_input() {
    let (mut c, a, b) = funded();
    let mut tx = pay(&c, &a, &b, 3);
    tx.inputs.push(tx.inputs[0]);
    rejects(&mut c, &a, vec![tx], "doppelter Input");
}

#[test]
fn no_double_spend() {
    let (mut c, a, b) = funded();
    let (t1, t2) = (pay(&c, &a, &b, 3), pay(&c, &a, &a, 4));
    assert_eq!(t1.inputs[0], t2.inputs[0]);
    rejects(&mut c, &a, vec![t1.clone(), t2.clone()], "Input fehlt oder ist ausgegeben");
    let mut pool = Mempool::default();
    pool.add(&c, t1.clone()).unwrap();
    assert!(pool.add(&c, t2.clone()).is_err());
    mine_with(&mut c, &a, vec![t1]).unwrap();
    rejects(&mut c, &a, vec![t2], "Input fehlt oder ist ausgegeben");
}

#[test]
fn no_theft_or_tampering() {
    let (mut c, a, b) = funded();
    let good = pay(&c, &a, &b, 3);

    let mut redirected = good.clone();
    let paid = good.outputs.iter().position(|o| o.to == b.address()).unwrap();
    redirected.outputs[paid].to = wallet(3).address();
    rejects(&mut c, &a, vec![redirected], "Signatur falsch");

    let mut inflated = good.clone();
    inflated.outputs[0].amount = 1000 * COIN;
    rejects(&mut c, &a, vec![inflated], "gibt mehr aus als vorhanden");

    let mut overflow = good.clone();
    overflow.outputs[0].amount = u64::MAX;
    rejects(&mut c, &a, vec![overflow], "Betrag außerhalb der Grenzen");

    let mut foreign_key = good.clone();
    mine(&mut c, &b, 6);
    foreign_key.unlocks = pay(&c, &b, &a, 1).unlocks;
    rejects(&mut c, &a, vec![foreign_key], "Bedingung passt nicht zur Adresse");

    let mut bare = good.clone();
    bare.unlocks.clear();
    rejects(&mut c, &a, vec![bare], "Freigabe fehlt oder ist überzählig");
    let mut extra = good;
    extra.unlocks.push(extra.unlocks[0].clone());
    rejects(&mut c, &a, vec![extra], "Freigabe fehlt oder ist überzählig");
}

#[test]
fn signatures_are_bound_to_one_network() {
    let (c, a, b) = funded();
    let tx = pay(&c, &a, &b, 1);
    let spent = c.utxo(&tx.inputs[0]).unwrap().output;
    let other = Transaction { unlocks: vec![], ..tx.clone() };
    let id = |p: &Params| other.spend(p, &[spent]).network_id;
    assert_ne!(id(&Params::regtest()), id(&Params::testnet()));
    let utxo = c.utxo(&tx.inputs[0]);
    assert!(check_tx(&Params::regtest(), &tx, When { height: 7, clock: 7 }, |_| utxo).is_ok());
    let foreign = Params { network_id: 1, ..Params::regtest() };
    assert_eq!(check_tx(&foreign, &tx, When { height: 7, clock: 7 }, |_| utxo), Err(Error::Invalid("Signatur falsch")));
}

/// Eine Offline-Wallet muss sich auf jeden Betrag verlassen können.
#[test]
fn signature_commits_to_all_input_amounts() {
    let (c, a, b) = funded();
    let tx = pay(&c, &a, &b, 7); // braucht zwei Inputs
    assert_eq!(tx.inputs.len(), 2);
    let spent: Vec<_> = tx.inputs.iter().map(|i| c.utxo(i).unwrap().output).collect();
    let mut lie = spent.clone();
    lie[1].amount -= 1;
    assert_ne!(tx.spend(&c.params, &spent).coins, tx.spend(&c.params, &lie).coins);
}

#[test]
fn coinbase_must_mature() {
    let (mut c, a, b) = (chain(), wallet(1), wallet(2));
    mine(&mut c, &a, 4);
    assert!(a.pay(&c, &Mempool::default(), b.address(), COIN).is_err());
    mine(&mut c, &a, 1);
    let tx = pay(&c, &a, &b, 1);
    // Dieselbe Zahlung in einer kürzeren Kette kommt zu früh.
    let mut short = chain();
    for h in 1..=4 {
        short.accept(c.block(&c.id_at(h).unwrap()).unwrap().unwrap(), NOW).unwrap();
    }
    rejects(&mut short, &a, vec![tx.clone()], "Mining-Belohnung noch nicht reif");
    mine_with(&mut c, &a, vec![tx]).unwrap();
}

#[test]
fn bad_headers_are_rejected() {
    let (mut c, a, _) = funded();
    let base = c.template(vec![], 0, a.address(), NOW);
    let mut check = |edit: fn(&mut Header), why| {
        let mut b = base.clone();
        edit(&mut b.header);
        let b = seal(&c, b);
        assert_eq!(c.accept(b, NOW), Err(Error::Invalid(why)));
    };
    check(|h| h.height += 1, "Blockhöhe");
    check(|h| h.difficulty = 2, "Schwierigkeit");
    check(|h| h.version = 2, "Blockversion");
    check(|h| h.time = 1, "Zeitstempel zu alt");
    check(|h| h.history.0[0] ^= 1, "Fingerabdruck des Verlaufs");
    check(|h| h.coins.0[0] ^= 1, "Fingerabdruck der Guthaben");

    let mut b = base.clone();
    b.header.time = NOW + 181;
    let b = seal(&c, b);
    assert_eq!(c.accept(b.clone(), NOW), Err(Error::TooEarly));
    let mut later = copy_until(&c, 6);
    assert_eq!(later.accept(b, NOW + 1), Ok(Accepted::NewTip));

    let mut b = base.clone();
    b.header.prev = Hash([9; 32]);
    assert_eq!(c.accept(b, NOW), Err(Error::Orphan));
    let mut b = seal(&c, base);
    b.txs[0].outputs[0].to = wallet(9).address();
    assert_eq!(c.accept(b, NOW), Err(Error::Invalid("Merkle-Root")));
}

#[test]
fn insufficient_work_is_rejected() {
    let mut c = Chain::new(Params::testnet(), Box::new(TestPow));
    let block = c.template(vec![], 0, wallet(1).address(), NOW);
    assert_eq!(c.accept(block, NOW), Err(Error::Invalid("Arbeitsnachweis reicht nicht")));
}

/// Übernimmt die ersten `height` Blöcke von `from`.
fn copy_until(from: &Chain, height: u64) -> Chain {
    let mut c = chain();
    for h in 1..=height {
        c.accept(from.block(&from.id_at(h).unwrap()).unwrap().unwrap(), NOW).unwrap();
    }
    c
}

#[test]
fn heavier_branch_wins_and_state_matches() {
    let (mut c, a, b) = funded();
    let mut rival = copy_until(&c, 6);
    let tx = pay(&c, &a, &b, 3);
    mine_with(&mut c, &a, vec![tx.clone()]).unwrap();
    mine(&mut rival, &b, 2);

    let r7 = rival.block(&rival.id_at(7).unwrap()).unwrap().unwrap();
    let r8 = rival.block(&rival.id_at(8).unwrap()).unwrap().unwrap();
    assert_eq!(c.accept(r8.clone(), NOW), Err(Error::Orphan));
    assert_eq!(c.accept(r7.clone(), NOW), Ok(Accepted::SideBranch)); // Gleichstand: erster bleibt
    assert_eq!(c.accept(r7, NOW), Err(Error::Duplicate));
    assert_eq!(spendable(&c, &b), 3 * COIN);
    assert_eq!(c.accept(r8, NOW), Ok(Accepted::NewTip));

    assert_eq!(c.tip(), rival.tip());
    for w in [&a, &b] {
        assert_eq!(c.utxos_of(w.address()), rival.utxos_of(w.address()));
    }
    // Die verdrängte Zahlung ist wieder gültig.
    mine_with(&mut c, &a, vec![tx]).unwrap();
    assert_eq!(spendable(&c, &b), 3 * COIN);
}

#[test]
fn invalid_heavier_branch_is_rolled_back() {
    let (mut c, a, b) = funded();
    let rival = copy_until(&c, 6);
    let tx = pay(&c, &a, &b, 3);
    mine_with(&mut c, &a, vec![tx]).unwrap();
    let (tip, coins) = (c.tip(), c.utxos_of(b.address()));

    // Zweig mit zu hoher Belohnung in Block 7, darauf ein sauberer Block 8.
    let mut bad = rival.template(vec![], 0, b.address(), NOW);
    bad.txs[0].outputs[0].amount += 1;
    let bad = seal(&rival, bad);
    assert_eq!(c.accept(bad.clone(), NOW), Ok(Accepted::SideBranch));
    let mut child = bad.clone();
    child.header.prev = bad.header.id();
    (child.header.height, child.header.clock) = (8, bad.header.clock + 1);
    child.header.time += 1;
    child.txs = vec![Transaction::coinbase(8, COIN, b.address())];
    let child = seal(&c, child);

    assert_eq!(c.accept(child.clone(), NOW), Err(Error::Invalid("Belohnung zu hoch")));
    assert_eq!((c.tip(), c.utxos_of(b.address())), (tip, coins));
    assert_eq!(c.accept(child, NOW), Err(Error::Invalid("als ungültig bekannt")));
    mine(&mut c, &a, 1);
}

#[test]
fn chained_spend_in_one_block_and_undo() {
    let (mut c, a, b) = funded();
    let rival = copy_until(&c, 6);
    // b gibt im selben Block weiter, was a ihm gerade zahlt.
    let t1 = pay(&c, &a, &b, 3);
    let mut preview = copy_until(&c, 6);
    mine_with(&mut preview, &a, vec![t1.clone()]).unwrap();
    let t2 = pay(&preview, &b, &wallet(3), 1);
    mine_with(&mut c, &a, vec![t1, t2]).unwrap();
    assert_eq!(spendable(&c, &wallet(3)), COIN);

    let mut rival = rival;
    mine(&mut rival, &b, 2);
    for h in 7..=8 {
        c.accept(rival.block(&rival.id_at(h).unwrap()).unwrap().unwrap(), NOW).unwrap();
    }
    assert_eq!(c.supply(), rival.supply());
    assert_eq!(c.utxos_of(a.address()), rival.utxos_of(a.address()));
    assert!(c.utxos_of(wallet(3).address()).is_empty());
}

fn open(path: &std::path::Path) -> Result<Chain, String> {
    let store = Store::open(path).map_err(|e| e.to_string())?;
    Chain::open(Params::regtest(), Box::new(TestPow), store, Some(State::open(&path.with_extension("db")).unwrap())).map_err(|e| e.to_string())
}

#[test]
fn store_survives_restart_and_torn_write() {
    let path = std::env::temp_dir().join(format!("marbles-test-{}.dat", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (c, a, _) = funded();
    let mut stored = open(&path).unwrap();
    for b in blocks(&c, 1) {
        stored.accept(b, NOW).unwrap();
    }
    assert!(open(&path).is_err(), "zweiter Zugriff muss scheitern");
    drop(stored);
    let again = open(&path).unwrap();
    assert_eq!(again.tip(), c.tip());
    assert_eq!(again.utxos_of(a.address()), c.utxos_of(a.address()));
    drop(again);

    let full = std::fs::read(&path).unwrap();
    std::fs::write(&path, &full[..full.len() - 5]).unwrap();
    let mut torn = open(&path).unwrap();
    assert_eq!(torn.height(), 5);
    torn.accept(blocks(&c, 6)[0].clone(), NOW).unwrap();
    drop(torn);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), full.len() as u64);
    let full = std::fs::read(&path).unwrap();
    assert_eq!(open(&path).unwrap().block(&c.tip()).unwrap(), c.block(&c.tip()).unwrap());

    // Die Länge kam noch auf die Platte, der Inhalt des letzten Satzes nicht.
    let last = full.len() - 100;
    for (from, height) in [(last, 5), (full.len(), 6)] {
        let _ = std::fs::remove_file(path.with_extension("db"));
        let mut lost = full.clone();
        lost.resize(if from == full.len() { from + 700 } else { full.len() }, 0);
        lost[from..].fill(0);
        std::fs::write(&path, lost).unwrap();
        assert_eq!(open(&path).unwrap().height(), height);
    }

    let mut flipped = full;
    flipped[50] ^= 1;
    std::fs::write(&path, flipped).unwrap();
    // Mit gesichertem Stand fällt der Schaden erst beim Lesen des Blocks auf.
    let damaged = open(&path).unwrap();
    assert!(matches!(damaged.block(&damaged.id_at(1).unwrap()), Err(Error::Internal(_))));
    drop(damaged);
    std::fs::remove_file(path.with_extension("db")).unwrap();
    assert!(open(&path).is_err());
    clean(&path);
}

fn clean(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("db"));
    let _ = std::fs::remove_dir_all(path.with_extension("signatures"));
}

/// Alte Signaturen löschen: Geld, Verlauf und Neuaufbau müssen das überstehen. Fehlen
/// aber frische, darf die Node den Blöcken nicht mehr trauen.
#[test]
fn old_signatures_can_go_but_recent_ones_must_not() {
    let path = std::env::temp_dir().join(format!("marbles-prune-{}.dat", std::process::id()));
    clean(&path);
    let (mut c, a, b) = (open(&path).unwrap(), wallet(1), wallet(2));
    mine(&mut c, &a, 6);
    let tx = pay(&c, &a, &b, 3);
    let paid = mine_with(&mut c, &a, vec![tx]).unwrap().header.id();
    let later = NOW + 100_000;
    for _ in 0..4500 {
        let block = seal(&c, c.template(vec![], 0, a.address(), NOW));
        c.accept(block, later).unwrap();
    }
    let block = seal(&c, c.template(vec![pay(&c, &a, &b, 2)], 0, a.address(), NOW));
    c.accept(block, later).unwrap();

    c.forget_signatures(3000).unwrap();
    assert_eq!(c.complete_from(), Ok(1000));
    assert_eq!(c.block(&paid), Ok(None));
    let content = c.content(&paid).unwrap().unwrap();
    assert!(content.txs[1].unlocks.is_empty() && content.txs[1].outputs.iter().any(|o| o.amount == 3 * COIN));
    let (tip, next) = (c.tip(), c.template(vec![], 0, a.address(), NOW).header);
    drop(c);

    // Neuaufbau nur aus der Blockdatei.
    std::fs::remove_file(path.with_extension("db")).unwrap();
    let mut c = open(&path).unwrap();
    assert_eq!((c.tip(), c.template(vec![], 0, a.address(), NOW).header), (tip, next));
    assert_eq!(spendable(&c, &b), 5 * COIN);

    // Entsteht die gelöschte Datei neu, zeigen alte Verweise nicht auf fremde Daten.
    let other = seal(&c, Block { header: Header { nonce: 9, ..c.header(&paid).unwrap().clone() }, txs: vec![Transaction::coinbase(7, 1, b.address())] });
    assert_eq!(c.accept(other.clone(), later), Ok(Accepted::SideBranch));
    assert!(c.block(&other.header.id()).unwrap().is_some());
    assert_eq!(c.block(&paid), Ok(None));
    c.forget_signatures(3000).unwrap();
    assert_eq!(c.complete_from(), Ok(1000));
    drop(c);

    // Eine ältere Version hat sich beim Löschen nichts gemerkt. Dann genügt einmal der gesicherte Stand.
    let folder = path.with_extension("signatures");
    std::fs::remove_file(folder.join("checked")).unwrap();
    for without_state in [false, true] {
        if without_state {
            std::fs::remove_file(path.with_extension("db")).unwrap();
        }
        let c = open(&path).unwrap();
        assert_eq!((c.tip(), c.complete_from(), spendable(&c, &b)), (tip, Ok(1000), 5 * COIN));
    }
    // Ist beides weg, gilt nichts mehr als geprüft. Die Node lädt dann alles neu.
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::remove_file(path.with_extension("db")).unwrap();
    for _ in 0..2 {
        let c = open(&path).unwrap();
        assert_eq!((c.height(), c.has_body(&paid), spendable(&c, &b)), (0, false, 0));
    }
    clean(&path);
}

/// Ein nie geprüfter Nebenzweig darf nach dem Löschen der Signaturen nicht als geprüft
/// gelten. Sonst ließen sich dort Coins ohne gültige Unterschrift ausgeben.
#[test]
fn deleted_signatures_never_vouch_for_side_branches() {
    let path = std::env::temp_dir().join(format!("marbles-vouch-{}.dat", std::process::id()));
    clean(&path);
    let (mut c, a, later) = (open(&path).unwrap(), wallet(1), NOW + 1_000_000);
    mine(&mut c, &a, 6);
    // Zahlung mit gefälschter Unterschrift in einem Nebenzweig.
    let mut theft = pay(&c, &a, &wallet(3), 3);
    *theft.unlocks[0].last_mut().unwrap() ^= 1;
    let forged = seal(&c, c.template(vec![theft], 0, a.address(), NOW));
    let base = copy_until(&c, 6);
    for _ in 0..2 {
        let block = seal(&c, c.template(vec![], 0, a.address(), NOW));
        c.accept(block, later).unwrap();
    }
    assert_eq!(c.accept(forged.clone(), later), Ok(Accepted::SideBranch));
    for _ in 0..4500 {
        let block = seal(&c, c.template(vec![], 0, a.address(), NOW));
        c.accept(block, later).unwrap();
    }
    c.forget_signatures(3000).unwrap();
    assert_eq!(c.complete_from(), Ok(1000));
    assert!(!c.has_body(&forged.header.id()), "ungeprüfter Block gilt als vorhanden");
    let tip = c.tip();
    drop(c);
    let c = open(&path).unwrap();
    assert!(c.tip() == tip && !c.has_body(&forged.header.id()), "nach einem Neustart");
    drop(c);
    std::fs::remove_file(path.with_extension("db")).unwrap();
    let mut c = open(&path).unwrap();
    assert!(c.tip() == tip && !c.has_body(&forged.header.id()), "nach einem Neuaufbau");

    // Ein stärkerer Zweig, der noch ankommt, behält seine Signaturen bis zur Prüfung.
    let (mut long, other) = (base, wallet(2).address());
    for _ in 0..4600 {
        let block = seal(&long, long.template(vec![], 0, other, NOW));
        long.accept(block, later).unwrap();
    }
    let all = blocks(&long, 7);
    let headers: Vec<_> = all.iter().map(|b| b.header.clone()).collect();
    c.accept_headers(&headers, later).unwrap();
    let (last, first) = all.split_last().unwrap();
    for b in first {
        let _ = c.accept(b.clone(), later).unwrap();
        if b.header.height % 1500 == 0 {
            c.forget_signatures(3000).unwrap();
        }
    }
    assert!(c.block(&all[0].header.id()).unwrap().is_some(), "Signaturen vor der Prüfung gelöscht");
    c.accept(last.clone(), later).unwrap();
    c.settle(later + 100_000).unwrap();
    assert_eq!(c.tip(), long.tip());
    c.forget_signatures(3000).unwrap();
    assert_eq!(c.block(&all[0].header.id()), Ok(None));
    drop(c);
    clean(&path);
}

/// Umschreibungen, Sichern, Neustarts und Abstürze in zufälliger Folge: Der Stand auf
/// der Platte muss immer dem einer Kette entsprechen, die nur im Speicher lebt.
#[test]
fn saved_state_always_equals_a_fresh_replay() {
    let dir = std::env::temp_dir().join(format!("marbles-state-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut path = dir.join("0.dat");
    let (base, a, b) = funded();
    let mut plain = copy_until(&base, base.height());
    let mut disk = open(&path).unwrap();
    for x in blocks(&base, 1) {
        disk.accept(x, NOW).unwrap();
    }
    let mut x = 7u64;
    let mut random = |n: u64| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (x >> 33) % n
    };
    let people: Vec<_> = (1..8).map(|n| wallet(n).address()).collect();
    let mut reorgs = 0;
    for step in 0..120 {
        // Auf der Spitze weiterbauen oder ein paar Blöcke darunter abzweigen.
        let back = if random(4) == 0 { 1 + random(5).min(plain.height() - 7) } else { 0 };
        reorgs += u64::from(back > 0);
        let mut fork = (back > 0).then(|| copy_until(&plain, plain.height() - back));
        for _ in 0..=back {
            let on = fork.as_ref().unwrap_or(&plain);
            let mut txs = vec![];
            if let Ok(tx) = [&a, &b][random(2) as usize].pay(on, &Mempool::default(), people[random(6) as usize], 1000 + random(COIN)) {
                txs.push(tx);
            }
            let to = people[random(6) as usize];
            let block = seal(on, on.template(txs, 0, to, NOW));
            for c in fork.iter_mut().chain([&mut plain, &mut disk]) {
                c.accept(block.clone(), NOW).unwrap();
            }
        }
        match random(6) {
            0 => disk.save().unwrap(),
            1 => {
                drop(disk);
                disk = open(&path).unwrap();
            }
            // Absturz: Kopie der Dateien, ohne dass die Kette sich sauber beendet.
            2 => {
                let next = dir.join(format!("{}.dat", step + 1));
                disk.crash(&path, &next).unwrap();
                disk = open(&next).unwrap();
                path = next;
            }
            _ => {}
        }
        assert_eq!((disk.tip(), disk.supply()), (plain.tip(), plain.supply()));
        let next = |c: &Chain| c.template(vec![], 0, a.address(), NOW).header;
        assert_eq!(next(&disk), next(&plain), "Fingerabdrücke");
        for who in &people {
            assert_eq!(disk.utxos_of(*who), plain.utxos_of(*who));
        }
    }
    assert!(reorgs > 15);
    drop(disk);

    // Unbrauchbare Datenbank: Alles entsteht aus der Blockdatei neu.
    std::fs::write(path.with_extension("db"), b"kaputt").unwrap();
    assert_eq!(open(&path).unwrap().tip(), plain.tip());
    // Blockdatei kürzer als der gesicherte Stand.
    std::fs::write(&path, &std::fs::read(&path).unwrap()[..9000]).unwrap();
    let short = open(&path).unwrap();
    assert!(short.height() > 0 && short.height() < plain.height());
    drop(short);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Tiefer als `KEEP_UNDO`: Der Stand muss aus den Blöcken neu entstehen.
#[test]
fn very_deep_rewrite_rebuilds_state() {
    let (mut c, a, b) = funded();
    let mut rival = copy_until(&c, 6);
    let tx = pay(&c, &a, &b, 3);
    mine_with(&mut c, &a, vec![tx]).unwrap();
    mine_long(&mut c, &a, 2900);
    mine_long(&mut rival, &b, 2902);
    for x in blocks(&rival, 7) {
        c.accept(x, LATE).unwrap();
    }
    assert!(c.settle(LATE + 200_000).unwrap());
    assert_eq!(c.tip(), rival.tip());
    assert_eq!(c.supply(), rival.supply());
    for w in [&a, &b] {
        assert_eq!(c.utxos_of(w.address()), rival.utxos_of(w.address()));
    }
}
const LATE: u64 = NOW + 100_000;
fn mine_long(c: &mut Chain, w: &Wallet, n: u64) {
    for i in 0..n {
        let b = seal(c, c.template(vec![], 0, w.address(), NOW + i));
        c.accept(b, LATE).unwrap();
    }
}

/// Köpfe allein kosten kaum Speicher. Inhalte werden nur für Zweige verlangt, die
/// stärker sind oder knapp daneben liegen.
#[test]
fn cheap_branches_do_not_get_their_blocks_downloaded() {
    let (mut c, a, b) = funded();
    let mut rival = copy_until(&c, 6);
    mine(&mut c, &a, 30);
    mine(&mut rival, &b, 31);
    let heads: Vec<_> = blocks(&rival, 7).into_iter().map(|b| b.header).collect();
    c.accept_headers(&heads[..15], NOW).unwrap();
    assert!(c.missing_bodies(heads[14].id()).is_empty(), "schwächerer Zweig");
    c.accept_headers(&heads, NOW).unwrap();
    let want: Vec<_> = heads.iter().map(Header::id).collect();
    assert_eq!(c.missing_bodies(heads[30].id()), want);
    assert_eq!(c.height(), 36, "Köpfe allein ändern nichts");

    // Ein falscher Kopf in der Mitte: Alles davor bleibt, der Rest nicht.
    let mut fresh = copy_until(&c, 6);
    let mut bad = heads.clone();
    bad[10].difficulty = 7;
    assert_eq!(fresh.accept_headers(&bad, NOW), Err(Error::Invalid("Schwierigkeit")));
    assert!(fresh.header(&want[9]).is_some() && fresh.header(&want[11]).is_none());
}

#[test]
fn headers_without_work_are_forgotten() {
    let mut c = Chain::new(Params::testnet(), Box::new(TestPow));
    let head = c.template(vec![], 0, wallet(1).address(), NOW).header;
    assert_eq!(c.accept_headers(std::slice::from_ref(&head), NOW), Err(Error::Invalid("Arbeitsnachweis reicht nicht")));
    assert!(c.header(&head.id()).is_none());
}

/// Viele billige Seitenzweige dürfen den Speicher nicht füllen, der eigene Aufbau
/// eines stärkeren Zweigs bleibt möglich.
/// Nur Zweige aus einer früheren Zeit brauchen einen neuen RandomX-Schlüssel. Daran erkennt die
/// Node, wofür Fremde sie rechnen lassen.
#[test]
fn only_old_branches_need_another_seed() {
    let (mut c, w) = (chain(), wallet(1));
    mine_long(&mut c, &w, 2200);
    let next = |c: &Chain| c.template(vec![], 0, w.address(), NOW).header;
    let part = |n: usize| {
        let mut part = chain();
        blocks(&c, 1).into_iter().take(n).for_each(|b| _ = part.accept(b, LATE).unwrap());
        part
    };
    let (old, recent) = (part(50), part(2150));
    assert!(!c.needs_other_seed(&[next(&c)]));
    assert!(!c.needs_other_seed(&[next(&recent)]));
    assert!(c.needs_other_seed(&[next(&old)]));
    // Bekannte davor lenken nicht ab, und was in der Luft hängt, kostet nichts.
    let known = c.header(&c.id_at(51).unwrap()).unwrap().clone();
    assert!(c.needs_other_seed(&[known.clone(), next(&old)]));
    assert!(!c.needs_other_seed(&[known]));
    let lost = Header { prev: Hash([9; 32]), ..next(&old) };
    assert!(!c.needs_other_seed(&[lost]));
    assert!(!c.needs_other_seed(&[]));
}

#[test]
fn worthless_headers_are_forgotten() {
    let (mut c, a, _) = funded();
    mine(&mut c, &a, 10);
    let base = c.header(&c.id_at(1).unwrap()).unwrap().clone();
    let header = |prev: &Header, n: u64| {
        let mut h = Header { prev: prev.id(), height: prev.height + 1, clock: prev.clock + 1, time: prev.time + 1, ..base.clone() };
        h.merkle.0[..8].copy_from_slice(&n.to_le_bytes());
        h
    };
    // Einzelne Köpfe auf Block 1, alle schwächer als wir.
    let spam: Vec<_> = (0..60_000).map(|n| header(&base, n)).collect();
    for part in spam.chunks(1000) {
        c.accept_headers(part, NOW).unwrap();
    }
    // Aufgeräumt wird in Schüben, mehr als zwei davon bleiben nie liegen.
    let left = spam.iter().filter(|h| c.header(&h.id()).is_some()).count();
    assert!(left <= 41_000, "{left} wertlose Köpfe");
    assert!(c.header(&spam[0].id()).is_none());

    // Ein langer Zweig kommt in Stücken an, bevor sein erster Inhalt geladen ist.
    let mut long = vec![base.clone()];
    for n in 0..25_000 {
        long.push(header(&long[n as usize], n));
    }
    for part in long[1..].chunks(200) {
        c.accept_headers(part, NOW + 100_000).unwrap();
    }
    assert_eq!(c.missing_bodies(long.last().unwrap().id()).len(), 25_000);
    mine(&mut c, &a, 1);
}

#[test]
fn full_waiting_list_prefers_better_payers() {
    let (mut c, a, _) = funded();
    let people: Vec<_> = (10..16).map(wallet).collect();
    for w in &people {
        let tx = pay(&c, &a, w, 3);
        mine_with(&mut c, &a, vec![tx]).unwrap();
    }
    let offers: Vec<_> = people.iter().map(|w| pay(&c, w, &a, 1)).collect();
    let size = offers[0].encode().len();
    let mut pool = Mempool::with_limit(3 * size + size / 2);
    let ids: Vec<_> = offers[..3].iter().map(|tx| pool.add(&c, tx.clone()).unwrap()).collect();
    assert_eq!(pool.add(&c, offers[3].clone()), Err(Error::Full), "zahlt nicht mehr als die anderen");
    let better = people[4].speed_up(&c, &offers[4], &[MINING], 1, 10_000).unwrap();
    let better = pool.add(&c, better).unwrap();
    let gone: Vec<_> = (0..3).filter(|i| pool.get(&ids[*i]).is_none()).collect();
    assert!(gone.len() == 1 && pool.get(&better).is_some());
    assert!(!pool.is_spent(&offers[gone[0]].inputs[0]));
    pool.refresh(&c);
    assert_eq!(pool.ids().len(), 3);
}

/// Die Kette aus Sicht einer Wallet, der jemand sagt, was gerade zu bieten ist.
struct Bidding<'a>(&'a Chain, u64);
impl Funds for Bidding<'_> {
    fn params(&self) -> &Params {
        &self.0.params
    }
    fn height(&self) -> u64 {
        self.0.height()
    }
    fn clock(&self) -> u64 {
        self.0.clock()
    }
    fn utxos_of(&self, address: Address) -> Vec<(OutPoint, marbles::chain::Utxo)> {
        self.0.utxos_of(address)
    }
    fn utxo(&self, at: &OutPoint) -> Option<marbles::chain::Utxo> {
        self.0.utxo(at)
    }
    fn rate(&self) -> u64 {
        self.1
    }
}

/// Warten mehr Zahlungen, als in einen Block passen, bietet die Wallet genug, um trotzdem in
/// den nächsten zu kommen. Danach kostet es wieder das Mindeste.
#[test]
fn a_crowd_raises_the_fee_and_leaves_again() {
    let (mut c, a, b) = funded();
    let coin = |to: &Wallet| TxOutput { amount: COIN / 100, to: to.address() };
    let split = a.pay_many(&c, 0, &vec![coin(&a); 230]).unwrap();
    mine_with(&mut c, &a, vec![split]).unwrap();
    let tx = pay(&c, &a, &b, 1);
    mine_with(&mut c, &a, vec![tx]).unwrap();
    let small: Vec<_> = c.utxos_of(a.address()).iter().enumerate().filter(|(_, (_, u))| u.output.amount == COIN / 100).map(|(i, _)| i).collect();
    let back = TxOutput { amount: COIN / 1000, to: b.address() };
    let mut offers: Vec<_> = small[..230].iter().map(|i| a.pay_many(&c, *i, &[back]).unwrap()).collect();

    let mut pool = Mempool::default();
    let rest = offers.split_off(120);
    offers.into_iter().for_each(|tx| _ = pool.add(&c, tx).unwrap());
    assert_eq!(pool.rate(), CALM, "ein halber Block ist kein Andrang");
    rest.into_iter().for_each(|tx| _ = pool.add(&c, tx).unwrap());
    let rate = pool.rate();
    assert!((CALM * 5 / 4..CALM * 13 / 10).contains(&rate), "{rate}");

    let hurry = |rate| b.pay_from(Key::Everyday, &Bidding(&c, rate), &Mempool::default(), [(MINING, b.address())], MINING, a.address(), COIN / 2).unwrap();
    let urgent = pool.add(&c, hurry(rate)).unwrap();
    let (chosen, fees) = pool.select();
    assert!(chosen.len() < 200 && chosen[0].txid() == urgent, "{}", chosen.len());

    // Wer nur den fertigen Block sieht, wie eine leichte Wallet, kommt zum selben Schluss.
    let block = seal(&c, c.template(chosen, fees, a.address(), NOW));
    c.accept(block.clone(), NOW).unwrap();
    let after = rate_after(&block);
    assert!((CALM * 5 / 4..CALM * 13 / 10).contains(&after), "{after}");
    pool.extended(&c);
    assert_eq!(pool.rate(), CALM, "der Rest passt in den nächsten");
    let (chosen, fees) = pool.select();
    let block = seal(&c, c.template(chosen, fees, a.address(), NOW));
    c.accept(block.clone(), NOW).unwrap();
    assert_eq!((rate_after(&block), rate_after(&Block::genesis(&c.params))), (CALM, CALM));
}

/// Ein Miner kann seinen Block mit eigenen Zahlungen füllen und sich dabei jede Gebühr selbst
/// geben. Mehr als die Obergrenze bietet trotzdem niemand.
#[test]
fn a_boasting_miner_does_not_empty_wallets() {
    let (c, a, b) = funded();
    let tx = pay(&c, &a, &b, 1);
    let mut block = c.template(vec![tx; 200], 0, a.address(), NOW);
    assert_eq!(rate_after(&block), CALM, "voll, aber ohne Gebühren");
    block.txs[0].outputs[0].amount = 40_000_000 * COIN;
    assert_eq!(rate_after(&block), MAX_RATE);
    block.txs[0].outputs[0].amount = 0;
    assert_eq!(rate_after(&block), CALM);
    block.txs.clear();
    assert_eq!(rate_after(&block), CALM);
}

/// Alle Blöcke von `from` ab Höhe `start`.
fn blocks(from: &Chain, start: u64) -> Vec<Block> {
    (start..=from.height()).map(|h| from.block(&from.id_at(h).unwrap()).unwrap().unwrap()).collect()
}

/// Eigene Kette mit 12 Blöcken nach der Gabelung, Rivale mit `n`.
fn deep_fork(n: usize) -> (Chain, Chain, Wallet, Wallet) {
    let (mut c, a, b) = funded();
    let mut rival = copy_until(&c, 6);
    mine(&mut c, &a, 12);
    mine(&mut rival, &b, n);
    (c, rival, a, b)
}

#[test]
fn deep_rewrite_must_stay_ahead_in_public() {
    let (mut c, rival, a, _) = deep_fork(13);
    let tip = c.tip();
    let all = blocks(&rival, 7);
    for b in &all[..12] {
        assert_eq!(c.accept(b.clone(), NOW), Ok(Accepted::SideBranch));
    }
    assert_eq!(c.accept(all[12].clone(), NOW), Ok(Accepted::Waiting));
    let wait = 12 * 60 * 3;
    assert_eq!(c.rival().unwrap().ready, NOW + wait);
    assert!(!c.settle(NOW + wait - 1).unwrap());
    assert_eq!(c.tip(), tip);
    assert!(c.settle(NOW + wait).unwrap());
    assert_eq!(c.tip(), rival.tip());
    assert_eq!(c.supply(), rival.supply());
    assert_eq!(c.rival(), None);
    mine(&mut c, &a, 1);
}

/// Datenordner einer Node mit 18 Blöcken, dazu alle Blöcke eines stärkeren Zweigs ab 7.
fn attacked(name: &str) -> (std::path::PathBuf, Chain, Vec<Block>, Wallet) {
    let path = std::env::temp_dir().join(format!("marbles-wait-{}-{name}.dat", std::process::id()));
    clean(&path);
    let (mem, rival, a, _) = deep_fork(14);
    let mut c = open(&path).unwrap();
    for b in blocks(&mem, 1) {
        c.accept(b, NOW).unwrap();
    }
    (path, c, blocks(&rival, 7), a)
}

/// Ein Absturz: Die Kette kann sich nicht mehr ordentlich verabschieden.
fn crash(path: &std::path::Path, c: Chain, name: &str) -> std::path::PathBuf {
    let next = path.with_file_name(format!("marbles-wait-{}-{name}.dat", std::process::id()));
    clean(&next);
    c.crash(path, &next).unwrap();
    clean(path);
    next
}

/// Wer eine Node zum Neustart bringt, umgeht damit nicht die Wartezeit.
#[test]
fn restart_does_not_shorten_the_wait() {
    const WAIT: u64 = 12 * 60 * 3;
    for crashed in [false, true] {
        let (mut path, mut c, rival, a) = attacked(&format!("restart-{crashed}"));
        let tip = c.tip();
        for b in &rival {
        c.accept(b.clone(), NOW).unwrap();
    }
        assert_eq!(c.rival().unwrap().ready, NOW + WAIT);
        if crashed {
            path = crash(&path, c, "restart-copy");
        } else {
            drop(c);
        }
        let mut c = open(&path).unwrap();
        assert_eq!(c.tip(), tip, "Neustart hat die Wartezeit umgangen");
        // Kurz vor Ablauf neu gestartet: erst hören, was die anderen Nodes sagen.
        assert!(!c.settle(NOW + WAIT - 5).unwrap());
        assert_eq!(c.rival().unwrap().ready, NOW + WAIT - 5 + 600);
        assert!(!c.settle(NOW + WAIT + 1).unwrap());
        // Holt die eigene Kette auf, ist die Umschreibung vom Tisch.
        mine(&mut c, &a, 2);
        assert_eq!(c.rival(), None);
        drop(c);
        let mut c = open(&path).unwrap();
        assert_eq!((c.rival(), c.settle(u64::MAX / 2)), (None, Ok(false)));
        assert_eq!(c.height(), 20);
        drop(c);
        clean(&path);
    }
}

/// Ist die Zeit um, gilt der Zweig, und zwar auch nach Absturz und Neuaufbau.
#[test]
fn accepted_rewrite_stays_accepted() {
    let (path, mut c, rival, _) = attacked("stays");
    for b in &rival {
        c.accept(b.clone(), NOW).unwrap();
    }
    drop(c);
    let mut c = open(&path).unwrap();
    assert!(!c.settle(NOW).unwrap());
    // Eine Uhr, die beim ersten Lauf falsch ging, sperrt den Zweig nicht für immer.
    assert!(c.rival().unwrap().ready <= NOW + 36 * 60);
    assert!(c.settle(NOW + 36 * 60).unwrap());
    let tip = c.tip();
    assert_eq!(tip, rival.last().unwrap().header.id());
    assert_eq!(c.unrest(NOW + 36 * 60 + 9), Some((12, 9)));
    assert_eq!(c.unrest(NOW + 3 * 24 * 3600), None);
    let path = crash(&path, c, "stays-copy");
    let c = open(&path).unwrap();
    assert_eq!((c.tip(), c.rival()), (tip, None));
    assert!(c.unrest(NOW + 36 * 60 + 9).is_some());
    drop(c);

    // Neuaufbau nach einem Formatwechsel: Die Genehmigung ist noch bekannt.
    {
        let db = redb::Database::open(path.with_extension("db")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(redb::TableDefinition::<&str, &[u8]>::new("meta")).unwrap().insert("format", &b"alt"[..]).unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(open(&path).unwrap().tip(), tip);
    clean(&path);
}

/// Blöcke, die kurz vor einem Absturz kamen und von denen der Stand nichts weiß.
#[test]
fn unknown_rewrite_on_disk_starts_its_clock_now() {
    let (path, c, rival, _) = attacked("unknown");
    let tip = c.tip();
    drop(c);
    let mut store = Store::open(&path).unwrap();
    for b in &rival {
        store.append(b).unwrap();
    }
    drop(store);
    let mut c = open(&path).unwrap();
    assert_eq!(c.tip(), tip);
    assert!(!c.settle(NOW).unwrap());
    assert_eq!(c.rival().unwrap().ready, NOW + 12 * 60 * 3);
    assert!(c.settle(NOW + 12 * 60 * 3).unwrap());
    drop(c);
    clean(&path);
}

#[test]
fn rewrite_that_falls_behind_starts_over() {
    let (mut c, mut rival, a, b) = deep_fork(13);
    for x in blocks(&rival, 7) {
        let _ = c.accept(x, NOW);
    }
    assert!(c.rival().is_some());
    mine(&mut c, &a, 1); // Gleichstand
    assert_eq!(c.rival(), None);
    assert!(!c.settle(NOW + 1_000_000).unwrap());

    mine(&mut rival, &b, 1);
    let later = NOW + 5000;
    assert_eq!(c.accept(blocks(&rival, 20)[0].clone(), later), Ok(Accepted::Waiting));
    assert_eq!(c.rival().unwrap().ready, later + 13 * 60 * 3);
}

#[test]
fn lonely_miner_joins_the_real_network_at_once() {
    let (mut c, rival, _, _) = deep_fork(120);
    let mut results: Vec<_> = blocks(&rival, 7).into_iter().map(|b| c.accept(b, NOW).unwrap()).collect();
    assert_eq!(c.tip(), rival.tip());
    results.dedup();
    assert_eq!(results, [Accepted::SideBranch, Accepted::Waiting, Accepted::NewTip]);
}

/// In einem kleinen Netz hat schon ein Server zehnfache Leistung. Was wir selbst haben
/// entstehen sehen, schreibt er trotzdem nicht ohne Wartezeit um, auch nicht nach einem
/// Neustart. Auf einmal untergeschobene Blöcke schützen dagegen nichts.
#[test]
fn a_strong_attacker_cannot_skip_the_wait() {
    let (mem, rival, _, _) = deep_fork(200);
    let path = std::env::temp_dir().join(format!("marbles-watch-{}.dat", std::process::id()));
    for (gap, protected) in [(31, true), (1, false)] {
        clean(&path);
        let mut c = open(&path).unwrap();
        for (i, b) in blocks(&mem, 1).into_iter().enumerate() {
            c.accept(b, NOW).unwrap();
            c.watch(NOW + i as u64 * gap);
        }
        let tip = c.tip();
        drop(c);
        let mut c = open(&path).unwrap();
        let later = NOW + 2000;
        for b in blocks(&rival, 7) {
            c.accept(b, later).unwrap();
        }
        assert_eq!(c.tip() == tip, protected, "Abstand {gap}");
        if protected {
            assert_eq!(c.rival().unwrap().ready, later + 12 * 60 * 3);
            // Es bleibt eine Bremse: Danach gewinnt die meiste Arbeit.
            assert!(c.settle(later + 12 * 60 * 3).unwrap());
        }
        assert_eq!(c.tip(), rival.tip());
        drop(c);
    }
    clean(&path);
}

#[test]
fn invalid_waiting_branch_survives_restart_without_harm() {
    let (mut c, _, _, b) = deep_fork(1);
    let base = copy_until(&c, 6);
    let path = std::env::temp_dir().join(format!("marbles-rival-{}.dat", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut store = Store::open(&path).unwrap();
    for x in blocks(&c, 1) {
        store.append(&x).unwrap();
    }

    // Erster Block des Zweigs zahlt zu viel, der Rest baut darauf auf.
    let mut prev = base.template(vec![], 0, b.address(), NOW);
    prev.txs[0].outputs[0].amount += 1;
    prev = seal(&base, prev);
    for n in 1..=13u64 {
        let want = if n == 13 { Accepted::Waiting } else { Accepted::SideBranch };
        assert_eq!(c.accept(prev.clone(), NOW), Ok(want));
        store.append(&prev).unwrap();
        let mut next = prev.clone();
        next.header.prev = prev.header.id();
        next.header.height += 1;
        next.header.clock += 1;
        next.header.time += 1;
        next.txs = vec![Transaction::coinbase(next.header.height, 1, b.address())];
        prev = seal(&c, next);
    }
    drop(store);
    let tip = c.tip();
    assert!(!c.settle(NOW + 1_000_000).unwrap(), "ungültiger Zweig darf nie gewinnen");
    assert_eq!((c.tip(), c.rival()), (tip, None));

    assert_eq!(open(&path).unwrap().tip(), tip);
    clean(&path);
}

/// Die oberen Bits der Version sind für Meldungen der Miner frei.
#[test]
fn miners_can_signal_without_splitting_the_network() {
    let (mut c, a, _) = funded();
    let mut b = c.template(vec![], 0, a.address(), NOW);
    b.header.version |= 0xabcdef00;
    let b = seal(&c, b);
    assert_eq!(c.accept(b, NOW), Ok(Accepted::NewTip));
}

/// Zahlung mit `n` Ausgängen von je 1 Einheit an `to`, Rest zurück. `n + 1` Guthaben.
fn dust(c: &Chain, from: &Wallet, to: &Wallet, n: usize, coin: usize) -> Transaction {
    from.pay_many(c, coin, &vec![TxOutput { amount: 1, to: to.address() }; n]).unwrap()
}

#[test]
fn blocks_cannot_flood_nodes_with_tiny_coins() {
    let (mut c, a, b) = funded();
    // Coinbase 1, Zahlung +999: genau am Deckel.
    let full = dust(&c, &a, &b, 999, 0);
    let mut over = c.template(vec![dust(&c, &a, &b, 1000, 0)], 0, a.address(), NOW);
    over = seal(&c, over);
    assert_eq!(c.accept(over, NOW), Err(Error::Invalid("zu viele neue Guthaben")));
    // Auch verteilt auf mehrere Zahlungen.
    let parts = vec![dust(&c, &a, &b, 600, 0), dust(&c, &a, &b, 400, 1)];
    rejects(&mut c, &a, parts, "zu viele neue Guthaben");

    let mut pool = Mempool::default();
    // Warten darf nur, was höchstens 100 anlegt. So passt es fast immer noch in den Block.
    for n in [101, 600, 1000] {
        assert_eq!(pool.add(&c, dust(&c, &a, &b, n, 0)), Err(Error::Refused("Zahlung legt zu viele Guthaben an")));
    }
    mine_with(&mut c, &a, vec![full]).unwrap();
    assert_eq!(c.utxos_of(b.address()).len(), 999);

    let split = a.pay_many(&c, 1, &[TxOutput { amount: COIN / 10, to: a.address() }; 12]).unwrap();
    mine_with(&mut c, &a, vec![split]).unwrap();
    let coins = c.utxos_of(a.address());
    let small = (0..coins.len()).filter(|i| coins[*i].1.output.amount == COIN / 10);
    small.for_each(|i| _ = pool.add(&c, dust(&c, &a, &b, 100, i)).unwrap());
    let (chosen, fees) = pool.select();
    assert_eq!((pool.ids().len(), chosen.len()), (12, 9), "der Miner muss den Deckel einhalten");
    let block = seal(&c, c.template(chosen, fees, a.address(), NOW));
    assert_eq!(c.accept(block, NOW), Ok(Accepted::NewTip));
}

/// Nach jeder Umschreibung muss der Fingerabdruck dem einer Node gleichen, die nur
/// den Gewinnerzweig kennt.
#[test]
fn commitments_survive_reorgs() {
    let (mut c, a, b) = funded();
    let mut rival = copy_until(&c, 6);
    let tx = pay(&c, &a, &b, 3);
    mine_with(&mut c, &a, vec![tx.clone()]).unwrap();
    mine(&mut c, &a, 2);
    mine(&mut rival, &b, 2);
    mine_with(&mut rival, &b, vec![tx]).unwrap();
    mine(&mut rival, &b, 2);
    for x in blocks(&rival, 7) {
        c.accept(x, NOW).unwrap();
    }
    assert_eq!(c.tip(), rival.tip());
    let next = |c: &Chain| c.template(vec![], 0, a.address(), NOW).header;
    assert_eq!(next(&c), next(&rival));
}

// Bedingungen: Wer darf ausgeben?

fn key(n: u8) -> KeyPair {
    KeyPair::ml_dsa(&[n; 32])
}
/// Zahlt 3 Marbles an `to` und bestätigt sie. Liefert den Ort des Guthabens.
fn fund(c: &mut Chain, a: &Wallet, to: Address) -> OutPoint {
    let tx = a.pay(c, &Mempool::default(), to, 3 * COIN).unwrap();
    let index = tx.outputs.iter().position(|o| o.to == to).unwrap() as u32;
    let at = OutPoint { txid: tx.txid(), index };
    mine_with(c, a, vec![tx]).unwrap();
    at
}
/// Unfertige Zahlung über alles in `coins` an `to`.
fn draft(c: &Chain, coins: &[OutPoint], to: &Wallet) -> (Transaction, Vec<TxOutput>) {
    let spent: Vec<_> = coins.iter().map(|p| c.utxo(p).unwrap().output).collect();
    let amount = spent.iter().map(|o| o.amount).sum::<u64>() - COIN / 100;
    let outputs = vec![TxOutput { amount, to: to.address() }];
    (Transaction { version: TX_VERSION, height: 0, inputs: coins.to_vec(), outputs, unlocks: vec![] }, spent)
}
fn spend(c: &Chain, at: OutPoint, all: &[Condition], i: usize, secrets: &[[u8; 32]], keys: &[&KeyPair]) -> Transaction {
    let (mut tx, spent) = draft(c, &[at], &wallet(9));
    tx.unlocks = vec![unlock(all, i, secrets, keys, &tx.spend(&c.params, &spent)).unwrap()];
    tx
}
/// Prüft wie für den nächsten Block, ohne ihn zu minen.
fn try_tx(c: &Chain, tx: &Transaction) -> Result<bool, &'static str> {
    match check_tx(&c.params, tx, When::after(c.height(), c.clock()), |p| c.utxo(p)) {
        Ok(Checked { known, .. }) => Ok(known),
        Err(Error::Invalid(why)) => Err(why),
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn two_of_three_need_two_different_keys() {
    let (mut c, a, _) = funded();
    let keys = [key(11), key(12), key(13)];
    let all = [Condition::keys(2, keys.iter().map(KeyPair::id).collect())];
    let at = fund(&mut c, &a, address_of(&all).unwrap());
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        assert_eq!(try_tx(&c, &spend(&c, at, &all, 0, &[], &[&keys[i], &keys[j]])), Ok(true));
    }
    let (tx, spent) = draft(&c, &[at], &wallet(9));
    let what = tx.spend(&c.params, &spent);
    for signers in [&[&keys[0]][..], &[&keys[0], &keys[0]], &[&keys[0], &key(99)]] {
        assert!(unlock(&all, 0, &[], signers, &what).is_err());
    }

    // Von Hand gefälscht: dieselbe Unterschrift zweimal, oder in falscher Reihenfolge.
    let good = spend(&c, at, &all, 0, &[], &[&keys[0], &keys[1]]);
    let head = 1 + 2 + all[0].encode().len();
    let each = (good.unlocks[0].len() - head) / 2;
    let (first, second) = good.unlocks[0][head..].split_at(each);
    for parts in [[first, first], [second, first], [second, second]] {
        let mut bad = good.clone();
        bad.unlocks[0] = [&good.unlocks[0][..head], parts[0], parts[1]].concat();
        assert_eq!(try_tx(&c, &bad), Err("Freigabe hat falsche Form"));
        // Auch mit umgeschriebener Schlüsselnummer.
        let (n, other) = (all[0].keys.len(), head + each);
        for claimed in 0..n as u8 {
            bad.unlocks[0][other] = claimed;
            if parts != [first, second] {
                assert!(try_tx(&c, &bad).is_err());
            }
        }
    }
    mine_with(&mut c, &a, vec![good]).unwrap();
    assert_eq!(c.utxos_of(wallet(9).address()).len(), 1);
}

#[test]
fn time_locks_hold_until_the_exact_block() {
    let (mut c, a, _) = funded();
    let k = key(11);
    let mut late = Condition::keys(1, vec![k.id()]);
    late.after_clock = 12;
    let mut aged = Condition::keys(1, vec![k.id()]);
    aged.after_ticks = 4;
    let (late, aged) = ([late], [aged]);
    let l = fund(&mut c, &a, address_of(&late).unwrap()); // Höhe 7
    let o = fund(&mut c, &a, address_of(&aged).unwrap()); // Höhe 8
    let young = fund(&mut c, &a, address_of(&aged).unwrap()); // Höhe 9
    let (tl, to) = (spend(&c, l, &late, 0, &[], &[&k]), spend(&c, o, &aged, 0, &[], &[&k]));
    // Zwei Guthaben, eine Freigabe: Es zählt das jüngste.
    let (mut both, spent) = draft(&c, &[o, young], &wallet(9));
    both.unlocks = vec![unlock(&aged, 0, &[], &[&k], &both.spend(&c.params, &spent)).unwrap()];
    for next in 10..=14 {
        assert_eq!(try_tx(&c, &tl), if next >= 12 { Ok(true) } else { Err("Zeitsperre noch aktiv") });
        assert_eq!(try_tx(&c, &to), if next >= 12 { Ok(true) } else { Err("Wartezeit noch nicht um") });
        assert_eq!(try_tx(&c, &both), if next >= 13 { Ok(true) } else { Err("Wartezeit noch nicht um") });
        mine(&mut c, &a, 1);
    }
}

/// Ein Guthaben, mit dem sich Blöcke beliebig groß machen lassen: Bei einer Art von Adresse, die noch
/// niemand kennt, darf in der Freigabe alles stehen.
struct Filler(OutPoint, TxOutput);

impl Filler {
    fn new(c: &mut Chain, a: &Wallet) -> Self {
        let to = Address { version: 9, hash: [9; 32] };
        let at = fund(c, a, to);
        Filler(at, c.utxo(&at).unwrap().output)
    }

    /// Nächster Block, der insgesamt `size` Bytes groß ist.
    fn block(&mut self, c: &Chain, a: &Wallet, size: usize) -> Block {
        let mut tx = Transaction { version: TX_VERSION, height: 0, inputs: vec![self.0], outputs: vec![self.1], unlocks: vec![vec![]] };
        let empty = c.template(vec![tx.clone()], 0, a.address(), NOW).encode().len();
        tx.unlocks = vec![vec![0; size - empty]];
        self.0 = OutPoint { txid: tx.txid(), index: 0 };
        let block = seal(c, c.template(vec![tx], 0, a.address(), NOW));
        assert_eq!(block.encode().len(), size);
        block
    }

    fn mine(&mut self, c: &mut Chain, a: &Wallet, size: usize, n: usize) {
        for _ in 0..n {
            let block = self.block(c, a, size);
            c.accept(block, NOW + 1_000_000).unwrap();
        }
    }
}

/// Wo die ruhige Uhr stehen muss, aus den Blöcken selbst ausgerechnet.
fn clock_of(c: &Chain) -> u64 {
    let sizes: Vec<_> = (0..=c.height()).map(|h| c.block(&c.id_at(h).unwrap()).unwrap().unwrap().encode().len()).collect();
    let calm = |h: usize| {
        let mut last = sizes[(h + 1).saturating_sub(CLOCK_WINDOW)..=h].to_vec();
        last.sort_unstable();
        last[last.len() / 2] <= CALM_SIZE
    };
    (1..sizes.len()).filter(|h| (*h as u64).is_multiple_of(SLOWEST_CLOCK) || calm(*h)).count() as u64
}

/// Sind die Blöcke voll, läuft jede Frist langsamer. Einzelne volle ändern nichts, und ganz stehen bleibt
/// die Uhr nie.
#[test]
fn a_crowd_gets_more_time() {
    let (mut c, a, _) = funded();
    let k = key(11);
    let mut aged = [Condition::keys(1, vec![k.id()])];
    aged[0].after_ticks = 30;
    let mut filler = Filler::new(&mut c, &a);
    let coin = fund(&mut c, &a, address_of(&aged).unwrap());
    let start = c.clock();
    assert_eq!((start, c.height(), c.utxo(&coin).unwrap().clock), (8, 8, 8));
    // Fünf von elf reichen nicht, auch dreiviertel volle zählen als ruhig.
    filler.mine(&mut c, &a, CALM_SIZE, 11);
    filler.mine(&mut c, &a, CALM_SIZE + 1, 5);
    assert_eq!((c.clock(), c.height()), (24, 24));
    filler.mine(&mut c, &a, MAX_BLOCK_SIZE, 40);
    assert_eq!((c.clock(), c.height(), clock_of(&c)), (29, 64, 29));
    assert_eq!(c.header(&c.tip()).unwrap().clock, 29);
    // 56 Blöcke alt und nach 30 trotzdem noch gesperrt.
    let tx = spend(&c, coin, &aged, 0, &[], &[&k]);
    assert_eq!(try_tx(&c, &tx), Err("Wartezeit noch nicht um"));

    // Danach geht es weiter wie zuvor, sobald die Mehrheit wieder ruhig ist.
    mine(&mut c, &a, 5);
    assert_eq!(c.clock(), 29);
    mine(&mut c, &a, 7);
    assert_eq!((c.clock(), try_tx(&c, &tx)), (36, Err("Wartezeit noch nicht um")));
    mine(&mut c, &a, 1);
    assert_eq!((c.clock(), clock_of(&c), try_tx(&c, &tx)), (37, 37, Ok(true)));

    // Ein anderer kommt mit denselben Blöcken zum selben Stand, auch in Teilen und nach einem Umweg.
    let mut other = copy_until(&c, 40);
    mine(&mut other, &wallet(5), 3);
    for b in blocks(&c, 41) {
        other.accept(b, NOW + 1_000_000).unwrap();
    }
    assert_eq!((other.tip(), other.clock()), (c.tip(), c.clock()));
}

/// Kein Miner stellt die Uhr, wie er will.
#[test]
fn nobody_sets_the_clock_by_hand() {
    let (mut c, a, _) = funded();
    let mut filler = Filler::new(&mut c, &a);
    let with = |c: &Chain, mut block: Block, clock: u64| {
        block.header.clock = clock;
        seal(c, block)
    };
    let refused = |c: &mut Chain, block: Block| {
        let before = (c.tip(), c.clock());
        assert_eq!(c.accept(block, NOW + 1_000_000), Err(Error::Invalid("ruhige Uhr")));
        assert_eq!((c.tip(), c.clock()), before);
    };
    // In ruhigen Zeiten darf sie weder stehen bleiben noch springen.
    for clock in [0, 6, 7, 9, u64::MAX] {
        let block = with(&c, c.template(vec![], 0, a.address(), NOW), clock);
        refused(&mut c, block);
    }
    filler.mine(&mut c, &a, MAX_BLOCK_SIZE, 13);
    assert_eq!((c.height(), c.clock()), (20, 13));
    // In vollen darf sie nicht weiterlaufen, und wer den eigenen Block klein hält, ändert daran nichts.
    let full = filler.block(&c, &a, MAX_BLOCK_SIZE);
    for block in [full, c.template(vec![], 0, a.address(), NOW)] {
        assert_eq!(block.header.clock, 13);
        for clock in [12, 14, 15] {
            let block = with(&c, block.clone(), clock);
            refused(&mut c, block);
        }
    }
    // Der achte schlägt immer.
    mine(&mut c, &a, 3);
    let block = c.template(vec![], 0, a.address(), NOW);
    assert_eq!((block.header.height, block.header.clock), (24, 14));
    let block = with(&c, block, 13);
    refused(&mut c, block);
}

/// Die Uhr übersteht einen Neustart, auch wenn der Stand aus der Blockdatei neu entsteht und die alten
/// Signaturen darin schon fehlen.
#[test]
fn the_clock_survives_a_rebuild() {
    let path = std::env::temp_dir().join(format!("marbles-clock-{}.dat", std::process::id()));
    clean(&path);
    let (mut c, a) = (open(&path).unwrap(), wallet(1));
    mine(&mut c, &a, 6);
    let mut filler = Filler::new(&mut c, &a);
    let later = NOW + 1_000_000;
    let empty = |c: &mut Chain, n: usize| {
        for _ in 0..n {
            let block = seal(c, c.template(vec![], 0, a.address(), NOW));
            c.accept(block, later).unwrap();
        }
    };
    // Volle Blöcke auf beiden Seiten der Stelle, bis zu der gleich die Signaturen fehlen.
    empty(&mut c, 983);
    filler.mine(&mut c, &a, CALM_SIZE + 1, 20);
    empty(&mut c, 3010);
    filler.mine(&mut c, &a, CALM_SIZE + 1, 7);
    let state = (c.tip(), c.clock(), clock_of(&c));
    assert_eq!(state.1, state.2);
    drop(c);
    let c = open(&path).unwrap();
    assert_eq!((c.tip(), c.clock()), (state.0, state.1));
    drop(c);
    for forget in [false, true] {
        let mut c = open(&path).unwrap();
        if forget {
            c.forget_signatures(3000).unwrap();
            assert_eq!(c.complete_from(), Ok(1000));
        }
        drop(c);
        std::fs::remove_file(path.with_extension("db")).unwrap();
        let c = open(&path).unwrap();
        assert_eq!((c.tip(), c.clock()), (state.0, state.1));
    }
    clean(&path);
}

/// Der Grundbaustein der zweiten Ebene: Bob bekommt das Geld mit dem Geheimcode,
/// sonst kann Alice es nach einer Frist zurückholen.
#[test]
fn secret_or_refund() {
    let (mut c, a, _) = funded();
    let (alice, bob, code) = (key(11), key(12), [77; 32]);
    let mut claim = Condition::keys(1, vec![bob.id()]);
    claim.secrets = vec![sha256(&code)];
    let mut refund = Condition::keys(1, vec![alice.id()]);
    refund.after_clock = 10;
    let all = [claim, refund];
    let at = fund(&mut c, &a, address_of(&all).unwrap());

    assert_eq!(try_tx(&c, &spend(&c, at, &all, 0, &[code], &[&bob])), Ok(true));
    assert_eq!(try_tx(&c, &spend(&c, at, &all, 0, &[[1; 32]], &[&bob])), Err("Geheimcode falsch"));
    assert!(try_tx(&c, &spend(&c, at, &all, 0, &[], &[&bob])).is_err());
    let back = spend(&c, at, &all, 1, &[], &[&alice]);
    assert_eq!(try_tx(&c, &back), Err("Zeitsperre noch aktiv"));
    // Überflüssiger Geheimcode wäre ein versteckter Datenkanal.
    assert!(try_tx(&c, &spend(&c, at, &all, 1, &[code], &[&alice])).is_err());
    mine(&mut c, &a, 2);
    assert_eq!(try_tx(&c, &back), Ok(true));
}

/// Vorbestimmte Auszahlung: Jeder darf sie einreichen, und der Rest ist die Gebühr.
#[test]
fn fixed_payout_travels_like_any_payment() {
    let (mut c, a, b) = funded();
    let rest = 20_000;
    let goal = [TxOutput { amount: 3 * COIN - rest, to: b.address() }];
    let all = [Condition::fixed(&goal).unwrap()];
    let at = fund(&mut c, &a, address_of(&all).unwrap());
    let mut tx = Transaction { version: TX_VERSION, height: 0, inputs: vec![at], outputs: goal.to_vec(), unlocks: vec![] };
    tx.unlocks = vec![unlock(&all, 0, &[], &[], &tx.spend(&c.params, &[c.utxo(&at).unwrap().output])).unwrap()];
    assert!(tx.encode().len() < 200, "ohne Unterschrift ist sie winzig");
    let mut pool = Mempool::default();
    assert_eq!(pool.add(&c, tx.clone()).map(|id| pool.fee(&id)), Ok(Some(rest)));
    let before = spendable(&c, &b);
    let block = mine_with(&mut c, &a, vec![tx]).unwrap();
    assert_eq!(Block::decode(&block.encode()).unwrap(), block);
    assert_eq!(spendable(&c, &b), before + goal[0].amount);
}

/// Derselbe Schlüssel in zwei Wegen: Die Unterschrift für den einen öffnet nicht den
/// anderen, sonst ließe sich eine Zeitsperre umgehen.
#[test]
fn signature_is_bound_to_the_chosen_condition() {
    let (mut c, a, _) = funded();
    let k = key(11);
    let mut free = Condition::keys(1, vec![k.id()]);
    let mut salted = free.clone();
    salted.salt = Some(Hash([5; 32]));
    free.salt = Some(Hash([6; 32]));
    let all = [free.clone(), salted.clone()];
    let at = fund(&mut c, &a, address_of(&all).unwrap());
    let (x, y) = (spend(&c, at, &all, 0, &[], &[&k]), spend(&c, at, &all, 1, &[], &[&k]));
    let head = 1 + 32 + 2 + free.encode().len();
    let mut mixed = x.clone();
    mixed.unlocks[0] = [&x.unlocks[0][..head], &y.unlocks[0][head..]].concat();
    assert_eq!(try_tx(&c, &mixed), Err("Signatur falsch"));

    // Kein einziges Byte der Freigabe ist beliebig.
    let step = |i: usize| i < head + 40 || i.is_multiple_of(97) || i + 100 > x.unlocks[0].len();
    for i in (0..x.unlocks[0].len()).filter(|i| step(*i)) {
        let mut bad = x.clone();
        bad.unlocks[0][i] ^= 1;
        assert!(try_tx(&c, &bad).is_err(), "Byte {i}");
    }
    for cut in [0, 1, head, x.unlocks[0].len() - 1] {
        let mut bad = x.clone();
        bad.unlocks[0].truncate(cut);
        assert!(try_tx(&c, &bad).is_err());
    }
    let mut long = x.clone();
    long.unlocks[0].push(0);
    assert!(try_tx(&c, &long).is_err());
}

#[test]
fn backup_key_can_rescue_coins() {
    let (mut c, a, b) = funded();
    let normal = pay(&c, &a, &b, 7);
    let rescue = a.pay_from(Key::Backup, &c, &Mempool::default(), [(MINING, a.address())], MINING, b.address(), 7 * COIN).unwrap();
    // Zwei Inputs derselben Adresse, eine Freigabe.
    assert_eq!((normal.inputs.len(), normal.unlocks.len()), (2, 1));
    println!("Zahlung: {} Bytes, Notfall: {} Bytes", normal.encode().len(), rescue.encode().len());
    assert!(normal.encode().len() < 5600 && rescue.encode().len() < 8300);
    let mut pool = Mempool::default();
    pool.add(&c, rescue.clone()).unwrap();
    mine_with(&mut c, &a, vec![rescue]).unwrap();
    assert_eq!(spendable(&c, &b), 7 * COIN);
}

/// Platz für spätere Regeln: Blöcke dürfen Unbekanntes enthalten, sonst würde jede
/// Neuerung alte Nodes abhängen. Weitergeleitet wird es aber nicht.
#[test]
fn unknown_features_are_allowed_in_blocks_but_not_relayed() {
    let (mut c, a, _) = funded();
    let future = Address { version: 2, hash: [7; 32] };
    let to_future = a.pay(&c, &Mempool::default(), future, COIN).unwrap();
    assert_eq!(Mempool::default().add(&c, to_future), Err(Error::Unknown));
    let at = fund(&mut c, &a, future);
    let (mut tx, _) = draft(&c, &[at], &wallet(9));
    assert!(try_tx(&c, &tx).is_err(), "auch hier genau eine Freigabe");
    tx.unlocks = vec![b"noch unbekannt".to_vec()];
    assert_eq!(try_tx(&c, &tx), Ok(false));
    assert_eq!(Mempool::default().add(&c, tx.clone()), Err(Error::Unknown));
    mine_with(&mut c, &a, vec![tx]).unwrap();

    // Unbekanntes Verfahren neben einem bekannten: Das bekannte wird voll geprüft.
    let k = key(11);
    let new = KeyId { scheme: 200, hash: Hash([1; 32]) };
    let all = [Condition::keys(2, vec![k.id(), new])];
    let at = fund(&mut c, &a, address_of(&all).unwrap());
    let single = [Condition::keys(1, vec![k.id()])];
    let (mut tx, spent) = draft(&c, &[at], &wallet(9));
    let mut data = vec![0];
    data.extend((all[0].encode().len() as u16).to_le_bytes());
    data.extend(all[0].encode());
    let own = unlock(&single, 0, &[], &[&k], &tx.spend(&c.params, &spent)).unwrap();
    data.extend(&own[own.len() - 1 - 1952 - 3309..]);
    data.extend([1, 3, 0, 0, 0, 9, 9, 9]);
    tx.unlocks = vec![data];
    assert_eq!(try_tx(&c, &tx), Err("Signatur falsch"), "Unterschrift galt einer anderen Bedingung");
}

/// Ein ungültiger Block auf der Spitze darf den ehrlichen Zweig darunter nicht
/// aufhalten.
#[test]
fn invalid_tip_does_not_delay_the_honest_branch() {
    let (mut c, rival, _, b) = deep_fork(13);
    for x in blocks(&rival, 7) {
        let _ = c.accept(x, NOW);
    }
    let ready = c.rival().unwrap().ready;
    // Echte Arbeit, aber zu hohe Belohnung. Kommt kurz vor Ablauf der Wartezeit.
    let mut bad = rival.template(vec![], 0, b.address(), NOW);
    bad.txs[0].outputs[0].amount += 1;
    let bad = seal(&rival, bad);
    let _ = c.accept(bad, ready - 5);
    let _ = c.settle(ready + 1);
    let _ = c.settle(ready + 2);
    assert_eq!(c.tip(), rival.tip(), "ehrlicher Zweig wurde nicht übernommen");
}

/// Auch viele ungültige Blöcke auf verschiedenen Höhen helfen dem Angreifer nicht, und ein
/// Zweig, der ohne sie nicht stärker ist, gewinnt durch sie nichts.
#[test]
fn many_invalid_tips_change_nothing() {
    let bad_after = |chain: &Chain, b: &Wallet, extra: u64| {
        let mut bad = chain.template(vec![], 0, b.address(), NOW);
        bad.txs[0].outputs[0].amount += extra;
        seal(chain, bad)
    };
    let (mut c, rival, _, b) = deep_fork(14);
    let (old, shorter) = (c.tip(), copy_until(&rival, 19));
    for x in blocks(&rival, 7) {
        let _ = c.accept(x, NOW);
    }
    let ready = c.rival().unwrap().ready;
    for (chain, extra) in [(&rival, 1), (&rival, 2), (&shorter, 3), (&rival, 4)] {
        let _ = c.accept(bad_after(chain, &b, extra), ready - 5);
    }
    assert_eq!(c.settle(ready - 1), Ok(false));
    assert_eq!(c.tip(), old);
    assert_eq!(c.settle(ready), Ok(true), "in einem Durchgang");
    assert_eq!(c.tip(), rival.tip());
    assert_eq!(c.supply(), rival.supply());

    // Gleich viel Arbeit wie unsere Kette, nur der ungültige Block macht ihn stärker.
    let (mut c, rival, _, b) = deep_fork(12);
    for x in blocks(&rival, 7) {
        let _ = c.accept(x, NOW);
    }
    let old = c.tip();
    assert_eq!(c.rival(), None);
    let _ = c.accept(bad_after(&rival, &b, 1), NOW);
    let ready = c.rival().unwrap().ready;
    assert_eq!(c.settle(ready), Ok(false));
    assert_eq!((c.tip(), c.rival()), (old, None));
}

/// Gegenprobe ohne den ungültigen Block.
#[test]
fn honest_branch_is_adopted_after_the_wait() {
    let (mut c, rival, _, _) = deep_fork(13);
    for x in blocks(&rival, 7) {
        let _ = c.accept(x, NOW);
    }
    let ready = c.rival().unwrap().ready;
    assert_eq!(c.settle(ready + 1), Ok(true));
    assert_eq!(c.tip(), rival.tip());
}

/// Der erste Tag des echten Netzes: Nichts darf aus der Zeit vor dem Start stammen, und kommen genau so
/// viele Miner wie erwartet, bleibt die Schwierigkeit, wo sie ist.
#[test]
fn the_real_network_begins_at_its_start() {
    let real = Params::mainnet([7; 32]);
    let first = Chain::new(real.clone(), Box::new(TestPow));
    assert_eq!(first.next_difficulty(first.tip()), 2_000_000);
    assert_eq!(first.supply(), 0, "kein Premine");
    // Dasselbe mit einer Schwierigkeit, die dieser Test schafft.
    let start = real.genesis_time;
    let mut c = Chain::new(Params { initial_difficulty: 100, min_difficulty: 1, ..real }, Box::new(TestPow));
    let w = wallet(1);
    let block = |c: &Chain, time| {
        let mut b = c.template(vec![], 0, w.address(), time);
        b.header.time = time;
        seal(c, b)
    };
    assert!(c.accept(block(&c, start), start + 60).is_err(), "Uhrzeit des Starts selbst");
    assert!(c.accept(block(&c, start - 3600), start + 60).is_err(), "vor dem Start");
    for n in 1..=30 {
        let now = start + 60 * n;
        c.accept(block(&c, now), now).unwrap();
        assert!(c.next_difficulty(c.tip()).abs_diff(100) <= 1, "{}", c.next_difficulty(c.tip()));
    }
    assert_eq!(c.supply(), 30 * block_reward(1));
}

/// Die ruhige Uhr lässt sich in vollen Zeiten auch ohne Mehrheit antreiben. Früher stand überall das Gegenteil. Der Test hält
/// fest, was wirklich gilt: Mit 30 % leeren Blöcken geht sie rund anderthalbmal so schnell, nie schneller als die Blöcke.
#[test]
fn a_minority_can_push_the_calm_clock_only_so_far() {
    for (percent, fits) in [(0u64, 1.0..1.01), (30, 1.2..2.0)] {
        let (mut c, a, _) = funded();
        let mut filler = Filler::new(&mut c, &a);
        filler.mine(&mut c, &a, MAX_BLOCK_SIZE, 11);
        let (height, clock, mut x) = (c.height(), c.clock(), 42u64);
        for _ in 0..800 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if x % 100 < percent { mine(&mut c, &a, 1) } else { filler.mine(&mut c, &a, MAX_BLOCK_SIZE, 1) }
        }
        let faster = (c.clock() - clock) as f64 * SLOWEST_CLOCK as f64 / (c.height() - height) as f64;
        assert!(fits.contains(&faster), "{percent} %: {faster}");
    }
}
