//! Was eine Node mit `--prune` nach einem Neustart noch glaubt. Gefunden bei einer Prüfung am 27.12.2026: Ein nie geprüfter
//! Block mit gefälschter Unterschrift galt danach als geprüft.
#![cfg(test)]

use marbles::chain::{Accepted, Chain, Error};
use marbles::crypto::Hash;
use marbles::difficulty::meets;
use marbles::history::History;
use marbles::mempool::Mempool;
use marbles::params::{COIN, Params, seed_height};
use marbles::pow::{Pow, TestPow};
use marbles::state::State;
use marbles::store::Store;
use marbles::types::*;
use marbles::wallet::Wallet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const NOW: u64 = 1_800_000_000;
const LATER: u64 = NOW + 3_000_000;
/// So viele Blöcke behalten hier ihre Signaturen.
const KEEP: u64 = 3000;

/// Jede nur einmal: Ein Schlüsselpaar zu erzeugen dauert länger als viele Blöcke.
fn wallet(n: u8) -> &'static Wallet {
    static ALL: [OnceLock<Wallet>; 4] = [const { OnceLock::new() }; 4];
    ALL[usize::from(n)].get_or_init(|| Wallet::from_seed(&[n; 32]))
}

fn solve(seed: Hash, b: &mut Block) {
    b.header.merkle = Block::merkle_of(&b.txs);
    while !meets(&TestPow.hash_all(&[(seed, b.header.encode())]).unwrap()[0], b.header.difficulty) {
        b.header.nonce += 1;
    }
}

fn mine(c: &mut Chain, to: &Wallet, txs: Vec<Transaction>) -> Block {
    let mut b = c.template(txs, 0, to.address(), NOW);
    solve(c.seed_for_child(b.header.prev), &mut b);
    c.accept(b.clone(), LATER).unwrap();
    b
}

/// Datenordner, der danach wieder verschwindet.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-pruned-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
    fn open(&self) -> Chain {
        let path = self.0.join("blocks.dat");
        let state = State::open(&path.with_extension("db")).unwrap();
        Chain::open(Params::regtest(), Box::new(TestPow), Store::open(&path).unwrap(), Some(state)).unwrap()
    }
    fn state(&self) -> PathBuf {
        self.0.join("blocks.db")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Theft {
    start: Vec<Block>,
    /// Zweig des Angreifers ab Höhe 7. Block 8 gibt fremdes Geld ohne gültige Unterschrift aus.
    evil: Vec<Block>,
}

/// Der Zweig entsteht aus einem gültigen Zwilling, in dem dann ein Bit der Unterschrift kippt.
fn theft(len: u64) -> Theft {
    let mut twin = Chain::new(Params::regtest(), Box::new(TestPow));
    let (victim, thief, miner) = (wallet(1), wallet(3), wallet(2));
    let start: Vec<_> = (0..6).map(|_| mine(&mut twin, victim, vec![])).collect();
    let mut twins = vec![mine(&mut twin, miner, vec![])];
    let stolen = victim.pay(&twin, &Mempool::default(), thief.address(), 3 * COIN).unwrap();
    twins.push(mine(&mut twin, miner, vec![stolen]));
    while twin.height() < len {
        twins.push(mine(&mut twin, miner, vec![]));
    }
    let genesis = twin.id_at(0).unwrap();
    let (mut ids, mut history) = (vec![genesis], History::default());
    history.push(&genesis, 1);
    for b in &start {
        ids.push(b.header.id());
        history.push(&b.header.id(), twin.work_of(&b.header.id()).unwrap());
    }
    let mut evil = vec![];
    for mut b in twins {
        let work = twin.work_of(&b.header.id()).unwrap();
        if b.header.height == 8 {
            *b.txs[1].unlocks[0].last_mut().unwrap() ^= 1;
        }
        (b.header.prev, b.header.history, b.header.nonce) = (*ids.last().unwrap(), history.root(), 0);
        solve(ids[seed_height(b.header.height) as usize], &mut b);
        ids.push(b.header.id());
        history.push(&b.header.id(), work);
        evil.push(b);
    }
    Theft { start, evil }
}

#[derive(Clone, Copy, PartialEq)]
enum When {
    Never,
    /// Während der Angreifer liefert.
    Restart,
    /// Danach, und `state.db` ist verloren.
    Rebuild,
}

/// Der Angreifer schickt den gefälschten Block früh, wartet, bis die Node seine Unterschriften löscht, und bringt dann
/// mehr Arbeit als alle Ehrlichen.
fn attack(name: &str, s: &Theft, honest: u64, keep: u64, prune: bool, when: When) {
    let folder = Folder::new(name);
    let (mut c, me) = (folder.open(), wallet(1));
    let maintain = |c: &mut Chain| if prune { c.forget_signatures(keep).unwrap() };
    for b in &s.start {
        c.accept(b.clone(), LATER).unwrap();
    }
    mine(&mut c, me, vec![]);
    mine(&mut c, me, vec![]);
    let headers: Vec<_> = s.evil.iter().map(|b| b.header.clone()).collect();
    c.accept_headers(&headers[..2], LATER).unwrap();
    for b in &s.evil[..2] {
        assert_eq!(c.accept(b.clone(), LATER), Ok(Accepted::SideBranch));
    }
    let forged = headers[1].id();
    c.save().unwrap();
    while c.height() < honest {
        mine(&mut c, me, vec![]);
        if c.height().is_multiple_of(500) {
            maintain(&mut c);
        }
    }
    maintain(&mut c);
    let tip = c.tip();
    // Alle Köpfe, aber nur der erste Block. Damit entsteht die gelöschte Signaturdatei neu.
    c.accept_headers(&headers, LATER).unwrap();
    let last = headers.last().unwrap().id();
    if c.missing_bodies(last)[0] == headers[0].id() {
        assert_eq!(c.accept(s.evil[0].clone(), LATER), Ok(Accepted::SideBranch));
    }
    maintain(&mut c);
    if when == When::Restart {
        drop(c);
        c = folder.open();
        assert!(!prune || !c.has_body(&forged), "{name}: gilt als vorhanden, obwohl nie geprüft");
        assert!(!prune || c.complete_from().unwrap() > 8, "{name}: verspricht anderen Blöcke, die fehlen");
    }
    assert_eq!(c.tip(), tip);
    c.accept_headers(&headers, LATER).unwrap();
    for id in c.missing_bodies(last) {
        let b = &s.evil[(c.header(&id).unwrap().height - 7) as usize];
        let _ = c.accept(b.clone(), LATER);
        if b.header.height.is_multiple_of(500) {
            maintain(&mut c);
        }
    }
    if when == When::Rebuild {
        drop(c);
        std::fs::remove_file(folder.state()).unwrap();
        c = folder.open();
    }
    let settled = c.settle(LATER + 90_000);
    assert!(!matches!(settled, Err(Error::Internal(_))), "{name}: {settled:?}");
    for _ in 0..2 {
        assert_eq!((c.tip(), c.utxos_of(wallet(3).address()).len()), (tip, 0), "{name}: gestohlenes Geld gilt");
        drop(c);
        c = folder.open();
    }
}

fn attack_all(honest: u64, keep: u64) {
    let s = &theft(honest + 100);
    std::thread::scope(|t| {
        for (name, prune, when) in [
            ("full", false, When::Restart),
            ("full-rebuild", false, When::Rebuild),
            ("prune", true, When::Never),
            ("prune-restart", true, When::Restart),
            ("prune-rebuild", true, When::Rebuild),
        ] {
            t.spawn(move || attack(&format!("{name}-{keep}"), s, honest, keep, prune, when));
        }
    });
}

#[test]
fn a_forged_block_is_never_taken_for_checked() {
    attack_all(4508, KEEP);
}

/// Mit dem echten Wert aus `node.rs`.
#[test]
#[ignore = "dauert"]
fn the_same_with_the_real_limit() {
    attack_all(21_300, 20_160);
}

/// Verliert die Node nach dem Löschen eine lange Umschreibung, gehört der gemerkte Block zur alten Kette. Was beiden
/// gemeinsam ist, gilt weiter, und die neue Kette übersteht einen Neustart, auch ohne `state.db`.
#[test]
fn a_rewrite_after_pruning_survives_restarts() {
    let folder = Folder::new("rewrite");
    let mut c = folder.open();
    let mut rival = Chain::new(Params::regtest(), Box::new(TestPow));
    for _ in 0..2500 {
        let b = mine(&mut c, wallet(1), vec![]);
        rival.accept(b, LATER).unwrap();
    }
    for _ in 0..4100 {
        mine(&mut c, wallet(1), vec![]);
    }
    c.forget_signatures(KEEP).unwrap();
    assert_eq!(c.complete_from(), Ok(3000));
    let old = c.id_at(2700).unwrap();
    let more: Vec<_> = (0..4200).map(|_| mine(&mut rival, wallet(2), vec![])).collect();
    c.accept_headers(&more.iter().map(|b| b.header.clone()).collect::<Vec<_>>(), LATER).unwrap();
    for b in more {
        let height = b.header.height;
        c.accept(b, LATER).unwrap();
        if height.is_multiple_of(700) {
            c.forget_signatures(KEEP).unwrap();
        }
    }
    let start = c.block(&rival.id_at(2600).unwrap()).unwrap();
    assert!(start.is_some(), "Signaturen vor der Prüfung gelöscht");
    assert_eq!(c.settle(LATER + 90_000), Ok(true));
    let expect = |c: &Chain, rival: &Chain| assert_eq!((c.tip(), c.supply()), (rival.tip(), rival.supply()));
    expect(&c, &rival);
    for rebuild in [false, true] {
        c.forget_signatures(KEEP).unwrap();
        assert!(c.complete_from().unwrap() >= 3000);
        drop(c);
        if rebuild {
            std::fs::remove_file(folder.state()).unwrap();
        }
        c = folder.open();
        expect(&c, &rival);
        assert!(!rebuild || !c.has_body(&old), "nie nachgewiesen, also neu zu laden");
        mine(&mut rival, wallet(2), vec![]);
        let next = rival.block(&rival.tip()).unwrap().unwrap();
        assert_eq!(c.accept(next, LATER), Ok(Accepted::NewTip));
    }
}

/// Ist die gemerkte Stelle beschädigt, vertraut die Node keinem Block ohne Signaturen, stürzt aber auch nicht ab.
#[test]
fn damage_to_the_note_does_no_harm() {
    let folder = Folder::new("damage");
    let mut c = folder.open();
    for _ in 0..4100 {
        mine(&mut c, wallet(1), vec![]);
    }
    c.forget_signatures(KEEP).unwrap();
    let tip = c.tip();
    drop(c);
    let note = |f: &Path| f.join("blocks.signatures/checked");
    let good = std::fs::read(note(&folder.0)).unwrap();
    for bad in [vec![], good[..20].to_vec(), good.iter().map(|b| b ^ 1).collect()] {
        std::fs::remove_file(folder.state()).unwrap();
        std::fs::write(note(&folder.0), bad).unwrap();
        assert_eq!(folder.open().height(), 0);
        std::fs::remove_file(folder.state()).unwrap();
        std::fs::write(note(&folder.0), &good).unwrap();
        assert_eq!(folder.open().tip(), tip);
    }
}

/// Ein ungültiger Zweig, der eine Weile stärker war, steht für immer in der Blockdatei. Ging später `state.db` verloren,
/// startete die Node nicht mehr.
#[test]
fn an_invalid_branch_does_not_stop_a_rebuild() {
    let folder = Folder::new("brick");
    let mut c = folder.open();
    for _ in 0..6 {
        mine(&mut c, wallet(1), vec![]);
    }
    let mut next = c.template(vec![], 0, wallet(2).address(), NOW);
    next.txs[0].outputs[0].amount += 1;
    for _ in 0..11 {
        mine(&mut c, wallet(1), vec![]);
    }
    for i in 0..14 {
        solve(c.id_at(0).unwrap(), &mut next);
        assert_eq!(c.accept(next.clone(), LATER).unwrap() == Accepted::Waiting, i > 10, "{i}");
        let old = next.header;
        let header = Header { prev: old.id(), height: old.height + 1, clock: old.clock + 1, time: old.time + 60, nonce: 0, ..old };
        next = Block { txs: vec![Transaction::coinbase(header.height, 1, wallet(2).address())], header };
    }
    assert_eq!(c.settle(LATER + 90_000), Ok(false));
    for _ in 0..30 {
        mine(&mut c, wallet(1), vec![]);
    }
    let tip = c.tip();
    drop(c);
    for damage in [None, Some(vec![]), Some(vec![7; 100_000])] {
        match damage {
            Some(data) if data.is_empty() => std::fs::remove_file(folder.state()).unwrap(),
            Some(data) => std::fs::write(folder.state(), data).unwrap(),
            None => {}
        }
        for _ in 0..2 {
            assert_eq!(folder.open().tip(), tip);
        }
    }
}
