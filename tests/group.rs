//! Viele Kanäle in einer Einzahlung, gegen die echten Konsensregeln.

use marbles::chain::Chain;
use marbles::channel::*;
use marbles::conditions::{Condition, address_of};
use marbles::crypto::{Address, Hash, KeyPair, sha256, tagged_hash};
use marbles::group::{Branch, Member, Spot, Tree, Way};
use marbles::mempool::Mempool;
use marbles::params::{COIN, Params};
use marbles::pow::TestPow;
use marbles::types::{OutPoint, Transaction, TxOutput};
use marbles::wallet::Wallet;

const NOW: u64 = 1_800_000_000;
const DELAY: u32 = 6;

fn address(name: &str) -> Address {
    Address { version: 1, hash: tagged_hash("test-payout", &[name.as_bytes()]).0 }
}

/// Eine Gruppe, wie sie Vermittler und Mitglieder sehen.
struct World {
    chain: Chain,
    miner: Wallet,
    seen: Vec<Transaction>,
    key: KeyPair,
    tree: Tree,
    root: OutPoint,
    /// Je Mitglied: Seite des Vermittlers, eigene Seite, Räumungscode.
    pairs: Vec<([Channel; 2], [u8; 32])>,
}

impl World {
    fn new(count: usize) -> Self {
        let chain = Chain::new(Params::regtest(), Box::new(TestPow));
        let key = KeyPair::ml_dsa(&[9; 32]);
        let seed = |n: usize, side: u8| tagged_hash("test-seed", &[&n.to_le_bytes(), &[side]]).0;
        let p = Params::regtest();
        let spare = KeyPair::slh_dsa(&[8; 32]).id();
        let mut members = vec![];
        let mut pairs = vec![];
        for n in 0..count {
            let [h, m] = [Opening::new(&seed(n, 0), address("host")).or_shared([8; 32]), Opening::new(&seed(n, 1), address(&format!("m{n}")))];
            // Jeder Dritte kommt mit einer Wallet bis 0.7.0.
            let [h, m] = if n % 3 == 2 { [h, m] } else { [h.backed(Some(spare)), m.backed(None)] };
            let (cards, code, amount) = ([h.card(), m.card()], m.code(), 2 * COIN + n as u64 * 1_000);
            let code_hash = sha256(&code);
            let deal = Deal { code: Some(code_hash), ..DELAY.into() };
            members.push(Member { output: funding(&cards, amount, deal).unwrap(), code: code_hash });
            let at = OutPoint { txid: Hash([0; 32]), index: 0 };
            let (mut h, for_m) = Channel::new(&p, deal, h, 0, cards, amount, at).unwrap();
            let (mut m, for_h) = Channel::new(&p, deal, m, 1, cards, amount, at).unwrap();
            // Beide haben die Unterschrift des anderen, bevor der Vermittler einzahlt.
            h.start(for_h).unwrap();
            m.start(for_m).unwrap();
            pairs.push(([h, m], code));
        }
        let tree = Tree::new(key.id(), &members).unwrap();
        let mut w = World { chain, miner: Wallet::from_seed(&[1; 32]), seen: vec![], key, tree, root: OutPoint { txid: Hash([0; 32]), index: 0 }, pairs };
        w.wait(30);
        let output = w.tree.output();
        let deposit = w.miner.pay(&w.chain, &Mempool::default(), output.to, output.amount).unwrap();
        w.root = OutPoint { txid: deposit.txid(), index: deposit.outputs.iter().position(|o| *o == output).unwrap() as u32 };
        w.mine(vec![deposit]).unwrap();
        w
    }

    /// Über die Warteliste, damit auch deren Regeln gelten.
    fn mine(&mut self, txs: Vec<Transaction>) -> Result<(), String> {
        let mut pool = Mempool::default();
        for tx in txs {
            pool.add(&self.chain, tx).map_err(|e| e.to_string())?;
        }
        let (txs, fees) = pool.select();
        let block = self.chain.template(txs, fees, self.miner.address(), NOW);
        self.seen.extend(block.txs[1..].iter().cloned());
        self.chain.accept(block, NOW + 1_000_000).map(|_| ()).map_err(|e| e.to_string())
    }

    fn wait(&mut self, blocks: u64) {
        (0..blocks).for_each(|_| self.mine(vec![]).unwrap());
    }

    fn has(&self, name: &str) -> u64 {
        self.chain.utxos_of(address(name)).iter().map(|(_, u)| u.output.amount).sum()
    }

    /// Der Vermittler zahlt an Mitglied `n`.
    fn pay(&mut self, n: usize, amount: u64) {
        let [h, m] = &mut self.pairs[n].0;
        let proposal = h.propose(Change::Pay(amount)).unwrap();
        let answer = m.handle(proposal).unwrap().unwrap();
        h.handle(answer).unwrap();
    }

    /// Klappt mit dem Weg des Mitglieds `n` alles auf, was noch zu ist. Dafür braucht es niemanden.
    fn unfold(&mut self, n: usize) {
        let (way, sweeps) = self.tree.way(n);
        let member = self.tree.members()[n];
        assert!(way.leads(&self.tree.output(), &sweeps, &member.output, &member.code));
        let (mut at, mut coin) = (self.root, self.tree.output());
        for (branch, arm) in &way.0 {
            if self.chain.utxo(&at).is_some() {
                let tx = branch.unfold(&Params::regtest(), (at, coin), None).unwrap();
                self.mine(vec![tx]).unwrap();
            }
            let txid = self.seen.iter().find(|tx| tx.inputs[0] == at).unwrap().txid();
            (at, coin) = (OutPoint { txid, index: u32::from(*arm) }, branch.outputs[usize::from(*arm)]);
        }
        self.pairs[n].0.iter_mut().for_each(|c| c.moved(at));
    }

    /// Mitglied `n` geht allein, ohne den Vermittler.
    fn leave(&mut self, n: usize) {
        self.unfold(n);
        let tx = self.pairs[n].0[1].close_alone(None).unwrap();
        self.mine(vec![tx]).unwrap();
        for _ in 0..20 {
            let todo = self.pairs[n].0[1].act(&self.chain, &self.seen, None).unwrap();
            self.mine(todo).unwrap();
        }
    }

    fn codes(&self, range: std::ops::Range<usize>) -> Vec<[u8; 32]> {
        self.pairs[range].iter().map(|(_, code)| *code).collect()
    }

    fn sweep(&self, path: &[u8], at: OutPoint, codes: &[[u8; 32]], factor: u64) -> Result<Transaction, &'static str> {
        self.tree.clear(&Params::regtest(), path, at, &self.key, codes, address("swept"), factor)
    }
}

fn size(tx: &Transaction) -> usize {
    tx.encode().len()
}

/// 64 Kanäle entstehen und verschwinden mit je einer Zahlung.
#[test]
fn a_whole_group_needs_two_transactions() {
    let mut w = World::new(64);
    (0..64).for_each(|n| w.pay(n, COIN / 2));
    // Alle haben ihr Geld anderswo und ihren Code verraten.
    let tx = w.sweep(&[], w.root, &w.codes(0..64), 1).unwrap();
    let deposit = w.seen.last().unwrap();
    assert!(size(&tx) < 14_000, "{}", size(&tx));
    assert!((size(&tx) + size(deposit)) / 64 < 350, "{} Bytes je Kanal", (size(&tx) + size(deposit)) / 64);
    w.mine(vec![tx]).unwrap();
    let all: u64 = (0..64).map(|n| 2 * COIN + n * 1_000).sum();
    assert!(w.has("swept") >= all && w.has("swept") <= w.tree.output().amount);
}

/// Ohne den Code eines einzigen Mitglieds kommt der Vermittler nicht an den Ast.
#[test]
fn nobody_is_swept_away_without_their_code() {
    let mut w = World::new(6);
    let whole = w.codes(0..6);
    for n in 0..6 {
        let mut codes = whole.clone();
        codes[n] = [0; 32];
        assert!(w.mine(vec![w.sweep(&[], w.root, &codes, 1).unwrap()]).is_err());
        codes.remove(n);
        assert!(w.mine(vec![w.sweep(&[], w.root, &codes, 1).unwrap()]).is_err());
    }
    // Mit allen Codes, aber fremder Unterschrift, auch nicht.
    let stranger = KeyPair::ml_dsa(&[8; 32]);
    assert!(w.tree.clear(&Params::regtest(), &[], w.root, &stranger, &whole, address("thief"), 1).is_err());
    // Und niemand klappt einen Ast anders auf, als er vorgibt.
    let (way, _) = w.tree.way(0);
    let honest = way.0[0].0.unfold(&Params::regtest(), (w.root, w.tree.output()), None).unwrap();
    let mut forged = honest.clone();
    forged.outputs[0].to = address("thief");
    assert!(w.mine(vec![forged]).is_err());
    w.mine(vec![honest]).unwrap();
}

/// Einer geht allein. Er bekommt sein Geld, und die anderen merken nichts davon.
#[test]
fn one_member_leaves_and_the_rest_stays() {
    for count in [1, 3, 6, 21] {
        let mut w = World::new(count);
        for n in 0..count {
            w.pay(n, COIN / 2 + n as u64 * 1_000);
        }
        let gone = count / 2;
        w.leave(gone);
        assert_eq!(w.has(&format!("m{gone}")), COIN / 2 + gone as u64 * 1_000, "{count}");
        if count < 6 {
            continue;
        }
        // Wer in einem anderen Ast sitzt, liegt noch zusammengeklappt da. Den räumt der Vermittler
        // wie immer, sobald er alle Codes darunter kennt.
        let (way, _) = w.tree.way(gone);
        let split = w.seen.iter().find(|tx| tx.inputs[0] == w.root).unwrap().txid();
        for arm in (0..way.0[0].0.outputs.len() as u8).filter(|arm| *arm != way.0[0].1) {
            let (output, range, spot) = w.tree.spot(&[arm]).unwrap();
            let at = OutPoint { txid: split, index: arm.into() };
            assert_eq!(w.chain.utxo(&at).unwrap().output, output);
            if let Spot::Branch(_) = spot {
                let tx = w.sweep(&[arm], at, &w.codes(range), 1).unwrap();
                w.mine(vec![tx]).unwrap();
            }
        }
        // Ein anderer geht später auch noch, von seinem schon aufgeklappten Ast.
        let next = if gone.is_multiple_of(2) { gone + 1 } else { gone - 1 };
        w.leave(next);
        assert_eq!(w.has(&format!("m{next}")), COIN / 2 + next as u64 * 1_000, "{count}");
    }
}

/// Wer umgezogen ist, versucht es mit seinem alten Stand noch einmal: Dann nimmt der Vermittler alles.
#[test]
fn a_cleared_channel_pays_nobody_twice() {
    for states in 0..3 {
        let mut w = World::new(3);
        w.pay(1, COIN);
        w.unfold(1);
        let code = w.codes(1..2)[0];
        let old = w.pairs[1].0[1].close_alone(None).unwrap();
        w.pay(1, COIN / 4);
        let new = w.pairs[1].0[1].close_alone(None).unwrap();
        assert!(w.pairs[1].0[0].sweep(0).is_err(), "ohne Code geht nichts");
        w.pairs[1].0[0].remember(code);
        assert!(w.pairs[1].0[0].is_cleared() && !w.pairs[1].0[1].is_cleared());
        match states {
            0 => {}
            1 => w.mine(vec![old]).unwrap(),
            _ => w.mine(vec![new]).unwrap(),
        }
        for _ in 0..12 {
            let mut todo = w.pairs[1].0[0].act(&w.chain, &w.seen, None).unwrap();
            if states == 0 && todo.is_empty() && w.has("host") == 0 {
                todo = vec![w.pairs[1].0[0].sweep(0).unwrap()];
            }
            w.mine(todo).unwrap();
        }
        assert_eq!(w.has("m1"), 0, "{states}");
        assert!(w.has("host") > 2 * COIN - 1_000 && w.has("host") < 2 * COIN + 300_000, "{states}: {}", w.has("host"));
    }
}

/// ML-DSA ist gefallen: Aufklappen geht ohne Unterschrift, und das Ende unterschreiben beide mit SLH-DSA, der
/// Vermittler mit demselben Schlüssel wie in allen anderen Kanälen.
#[test]
fn a_member_gets_out_without_ml_dsa() {
    let mut w = World::new(6);
    for n in [1, 4] {
        w.pay(n, COIN / 2);
        w.unfold(n);
        let [h, m] = &mut w.pairs[n].0;
        // Es fragt, wer gerade am Zug ist.
        let (first, second) = if m.is_my_turn() { (&mut *m, &mut *h) } else { (&mut *h, &mut *m) };
        let ask = Message::Close(first.rescue_together().unwrap());
        let answer = second.handle(ask).unwrap().unwrap();
        first.handle(answer).unwrap();
        let done = m.finished().unwrap();
        assert!(size(&done) < 16_200, "{}", size(&done));
        let mine = m.balance();
        w.mine(vec![done]).unwrap();
        assert_eq!(w.has(&format!("m{n}")), mine);
    }
    assert!(!w.pairs[2].0[1].has_rescue());
}

/// Ein Kanal übersteht das Speichern mit und ohne Code, und ohne ist er wie früher.
#[test]
fn a_code_survives_the_disk() {
    let w = World::new(2);
    let seed = |side: u8| tagged_hash("test-seed", &[&1usize.to_le_bytes(), &[side]]).0;
    let p = Params::regtest();
    for (i, c) in w.pairs[1].0.iter().enumerate() {
        let opening = Opening::new(&seed(i as u8), address(["host", "m1"][i]));
        let raw = c.encode();
        let mut r = marbles::codec::Reader::new(&raw);
        let again = Channel::read(&p, opening, &mut r).unwrap();
        r.finish().unwrap();
        assert_eq!((again.encode(), again.code(), again.deposit()), (raw, c.code(), c.deposit()));
        assert!(again.way_out() > u64::from(DELAY) + 40 && again.code().is_some());
    }
    // Ein fremder Code gehört nicht in unseren Kanal, sonst kennte ihn schon jemand.
    let [h, m] = [Opening::new(&seed(0), address("host")), Opening::new(&seed(1), address("m1"))];
    let (cards, at) = ([h.card(), m.card()], w.root);
    assert!(Channel::new(&p, Deal { code: Some(sha256(&[7; 32])), ..DELAY.into() }, m, 1, cards, COIN, at).is_err());
}

/// Ein Ast mit eigener Zusatzgebühr lässt sich auch bei vollen Blöcken aufklappen.
#[test]
fn a_branch_unfolds_with_extra_money() {
    let mut w = World::new(5);
    let pocket = KeyPair::ml_dsa(&[7; 32]);
    let conditions = vec![Condition::keys(1, vec![pocket.id()])];
    let to = address_of(&conditions).unwrap();
    let coin = w.miner.pay(&w.chain, &Mempool::default(), to, COIN).unwrap();
    w.mine(vec![coin]).unwrap();
    let (at, utxo) = w.chain.utxos_of(to)[0];
    let purse = Purse { at, output: utxo.output, conditions: &conditions, key: &pocket, change: address("change"), bid: Bid { waited: 6, stake: 0 } };
    let (Way(way), _) = w.tree.way(4);
    let branch: &Branch = &way[0].0;
    let coin: (OutPoint, TxOutput) = (w.root, w.tree.output());
    let [cheap, dear] = [None, Some(&purse)].map(|p| branch.unfold(&Params::regtest(), coin, p).unwrap());
    let mut pool = Mempool::default();
    pool.add(&w.chain, cheap).unwrap();
    pool.add(&w.chain, dear.clone()).unwrap();
    assert_eq!(pool.select().0, vec![dear.clone()], "das höhere Gebot verdrängt das erste");
    w.mine(vec![dear]).unwrap();
}
