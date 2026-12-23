//! Gruppen: viele Kanäle in einer einzigen Einzahlung.
//!
//! Der Vermittler zahlt einmal ein. Wohin das Geld gehen darf, steht von Anfang an fest: Ein Baum
//! aus festen Auszahlungen teilt es auf, bis am Ende jedes Blatt die Einzahlung eines Kanals ist.
//! Der Baum steht nur als Fingerabdruck in der Kette. Benutzen lassen sich die Kanäle sofort, ohne
//! ihn je aufzuklappen.
//!
//! **Wer allein gehen will,** klappt nur seinen eigenen Weg auf. Dafür braucht er niemanden, und
//! nichts läuft je ab.
//!
//! **Wer umzieht,** bekommt sein Geld zuerst in einem anderen Kanal und verrät genau dabei seinen
//! Räumungscode. Kennt der Vermittler alle Codes unter einem Ast, holt er ihn mit einer einzigen
//! Unterschrift zurück. Ein Kanal kostet in der Kette dann rund 200 statt 16.000 Bytes.
//!
//! Eine Unterschrift aller Teilnehmer braucht es nirgends. Deshalb hält auch niemand die anderen
//! auf, wenn er gerade nicht da ist.

use crate::channel::{Purse, build};
use crate::codec::{DecodeError, Reader};
use crate::conditions::{Condition, KeyId, address_beside, address_of, address_through, assemble, assemble_at, fingerprint, part, unlock_size};
use crate::crypto::{Address, Hash, KeyPair};
use crate::mempool::min_fee;
use crate::params::{MAX_MONEY, Params};
use crate::types::{INPUT_SIZE, OUTPUT_SIZE, OutPoint, TX_OVERHEAD, TX_VERSION, Transaction, TxOutput};
use std::ops::Range;

/// So viele Äste hat jeder Knoten. Vier Ebenen je zwei Äste kosteten allein Gehende mehr.
const ARMS: usize = 4;
pub const MAX_DEPTH: usize = 3;
/// Mehr Mitglieder sparten kaum noch etwas, der Weg nach draußen würde aber länger.
pub const MAX_MEMBERS: usize = ARMS.pow(MAX_DEPTH as u32);

/// Ein Blatt: Einzahlung des Kanals und der SHA-256 seines Räumungscodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    pub output: TxOutput,
    pub code: Hash,
}

/// Ein Ast: Er zahlt genau diese Outputs aus. Daneben liegt nur noch das Räumen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub outputs: Vec<TxOutput>,
    /// Fingerabdruck der Bedingung, mit der der Vermittler räumt.
    pub sweep: Hash,
}

/// Größte Gebühr, die man zum Aufklappen eines Astes übrig haben muss.
fn unfold_fee(outputs: usize) -> u64 {
    // Ein Nachbar im Baum der Bedingungen und die Bedingung selbst: feste Größe.
    let unlock = 4 + 1 + 32 + 2 + 4 + 33;
    min_fee(TX_OVERHEAD + INPUT_SIZE + outputs * OUTPUT_SIZE + unlock, 1, outputs)
}

impl Branch {
    fn fixed(&self) -> Option<Condition> {
        Condition::fixed(&self.outputs)
    }

    pub fn address(&self) -> Option<Address> {
        Some(address_beside(&self.fixed()?, &self.sweep))
    }

    /// Die Zahlung ohne Freigabe und ohne eigenes Geld. Ihre Kennung steht damit im Voraus fest.
    pub(crate) fn unfolded(&self, at: OutPoint) -> Transaction {
        Transaction { version: TX_VERSION, height: 0, inputs: vec![at], outputs: self.outputs.clone(), unlocks: vec![] }
    }

    /// Zahlt diesen Ast aus, der als `coin` bei `at` liegt. Das darf jeder.
    pub fn unfold(&self, params: &Params, (at, coin): (OutPoint, TxOutput), purse: Option<&Purse>) -> Result<Transaction, &'static str> {
        let fixed = self.fixed().ok_or("falsche Angaben")?;
        build(params, at, coin, assemble_at(&fixed, &[self.sweep], &[], None, vec![]), self.outputs.clone(), purse, None)
    }

    fn put(&self, b: &mut Vec<u8>) {
        b.push(self.outputs.len() as u8);
        self.outputs.iter().for_each(|o| o.put(b));
        b.extend(self.sweep.0);
    }

    fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let count = Some(r.u8()?).filter(|n| (1..=ARMS as u8).contains(n)).ok_or(DecodeError)?;
        Ok(Branch { outputs: (0..count).map(|_| TxOutput::read(r)).collect::<Result<_, _>>()?, sweep: Hash(r.array()?) })
    }
}

/// Weg eines Mitglieds von der Einzahlung zu seinem Kanal: je Ast, welcher Output weiterführt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Way(pub Vec<(Branch, u8)>);

impl Way {
    pub fn put(&self, b: &mut Vec<u8>) {
        b.push(self.0.len() as u8);
        for (branch, arm) in &self.0 {
            branch.put(b);
            b.push(*arm);
        }
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let count = Some(usize::from(r.u8()?)).filter(|n| *n <= MAX_DEPTH).ok_or(DecodeError)?;
        let step = |r: &mut Reader| {
            let branch = Branch::read(r)?;
            let arm = Some(r.u8()?).filter(|n| usize::from(*n) < branch.outputs.len()).ok_or(DecodeError)?;
            Ok((branch, arm))
        };
        Ok(Way((0..count).map(|_| step(r)).collect::<Result<_, DecodeError>>()?))
    }

    /// Führt das Guthaben `root` sicher zu `leaf`? Das prüft jedes Mitglied selbst, bevor es dem
    /// Kanal traut. `sweeps`: die Bedingungen zum Räumen, eine je Ast. Jede muss auch unseren
    /// `code` verlangen, sonst käme der Vermittler ohne uns an das Geld.
    pub fn leads(&self, root: &TxOutput, sweeps: &[Condition], leaf: &TxOutput, code: &Hash) -> bool {
        let mut at = *root;
        for ((branch, arm), sweep) in self.0.iter().zip(sweeps) {
            // So viel, wie ein ehrlicher Vermittler hineinlegt, siehe `grow`.
            let needs_us = sweep.required > 0 && sweep.state.is_none() && sweep.secrets.contains(code) && address_of(std::slice::from_ref(sweep)).is_some();
            let sum = branch.outputs.iter().try_fold(2 * unfold_fee(branch.outputs.len()), |sum, o| sum.checked_add(o.amount));
            let pays = sum.is_some_and(|sum| sum <= at.amount) && at.amount <= MAX_MONEY;
            if !needs_us || !pays || fingerprint(sweep) != branch.sweep || branch.address() != Some(at.to) {
                return false;
            }
            at = branch.outputs[usize::from(*arm)];
        }
        self.0.len() == sweeps.len() && at == *leaf
    }
}

/// Teil des Baums, wie ihn der Vermittler kennt.
struct Twig {
    output: TxOutput,
    /// Diese Mitglieder liegen darunter.
    range: Range<usize>,
    /// Bei einem Blatt leer.
    arms: Vec<Twig>,
}

pub struct Tree {
    host: KeyId,
    members: Vec<Member>,
    root: Twig,
}

/// Was der Vermittler an einer Stelle des Baums gerade tun kann.
#[derive(Debug, PartialEq, Eq)]
pub enum Spot {
    /// Ein Ast: sein Zweig und die Outputs, zu denen er sich aufklappen lässt.
    Branch(Branch),
    /// Ein Kanal: Nummer des Mitglieds.
    Leaf(usize),
}

impl Tree {
    pub fn new(host: KeyId, members: &[Member]) -> Option<Self> {
        if members.is_empty() || members.len() > MAX_MEMBERS {
            return None;
        }
        let members = members.to_vec();
        let root = Self::grow(&host, &members, 0..members.len())?;
        Some(Tree { host, members, root })
    }

    fn sweep(host: &KeyId, members: &[Member]) -> Condition {
        let mut c = Condition::keys(1, vec![*host]);
        c.secrets = members.iter().map(|m| m.code).collect();
        c
    }

    fn grow(host: &KeyId, members: &[Member], range: Range<usize>) -> Option<Twig> {
        if range.len() == 1 {
            return Some(Twig { output: members[range.start].output, range, arms: vec![] });
        }
        let size = range.len().div_ceil(ARMS);
        let part = |from: usize| Self::grow(host, members, from..(from + size).min(range.end));
        let arms = range.clone().step_by(size).map(part).collect::<Option<Vec<_>>>()?;
        let outputs: Vec<_> = arms.iter().map(|a| a.output).collect();
        // Das Doppelte, damit es auch bei etwas volleren Blöcken ohne eigenes Geld geht.
        let sum = outputs.iter().try_fold(2 * unfold_fee(outputs.len()), |sum, o| sum.checked_add(o.amount)).filter(|s| *s <= MAX_MONEY)?;
        let branch = Branch { outputs, sweep: fingerprint(&Self::sweep(host, &members[range.clone()])) };
        Some(Twig { output: TxOutput { amount: sum, to: branch.address()? }, range, arms })
    }

    /// Das zahlt der Vermittler ein.
    pub fn output(&self) -> TxOutput {
        self.root.output
    }

    pub fn members(&self) -> &[Member] {
        &self.members
    }

    fn branch(&self, twig: &Twig) -> Branch {
        let sweep = fingerprint(&Self::sweep(&self.host, &self.members[twig.range.clone()]));
        Branch { outputs: twig.arms.iter().map(|a| a.output).collect(), sweep }
    }

    /// Weg zum Mitglied `n` und die Bedingungen, mit denen es ihn prüft.
    pub fn way(&self, n: usize) -> (Way, Vec<Condition>) {
        let (mut way, mut sweeps, mut twig) = (vec![], vec![], &self.root);
        while let Some(arm) = twig.arms.iter().position(|a| a.range.contains(&n)) {
            way.push((self.branch(twig), arm as u8));
            sweeps.push(Self::sweep(&self.host, &self.members[twig.range.clone()]));
            twig = &twig.arms[arm];
        }
        (Way(way), sweeps)
    }

    /// Stelle im Baum: Nummern der Outputs, denen man von der Einzahlung aus folgt.
    fn twig(&self, path: &[u8]) -> Option<&Twig> {
        path.iter().try_fold(&self.root, |t, arm| t.arms.get(usize::from(*arm)))
    }

    pub fn spot(&self, path: &[u8]) -> Option<(TxOutput, Range<usize>, Spot)> {
        let twig = self.twig(path)?;
        let spot = if twig.arms.is_empty() { Spot::Leaf(twig.range.start) } else { Spot::Branch(self.branch(twig)) };
        Some((twig.output, twig.range.clone(), spot))
    }

    /// Räumt den ganzen Ast bei `path`. `codes`: die Codes seiner Mitglieder, der Reihe nach.
    #[allow(clippy::too_many_arguments)]
    pub fn clear(&self, params: &Params, path: &[u8], at: OutPoint, key: &KeyPair, codes: &[[u8; 32]], to: Address, factor: u64) -> Result<Transaction, &'static str> {
        let twig = self.twig(path).filter(|t| !t.arms.is_empty()).ok_or("falsche Angaben")?;
        let fixed = self.branch(twig).fixed().ok_or("falsche Angaben")?;
        let both = [Self::sweep(&self.host, &self.members[twig.range.clone()]), fixed];
        // Die Reihenfolge ändert die Adresse nicht: Nachbarn stehen darin sortiert.
        debug_assert_eq!(address_of(&both), Some(address_through(&both[0], &[fingerprint(&both[1])])));
        let size = TX_OVERHEAD + INPUT_SIZE + OUTPUT_SIZE + unlock_size(&both, 0);
        let fee = min_fee(size, 1, 1).saturating_mul(factor).min(twig.output.amount / 2);
        let outputs = vec![TxOutput { amount: twig.output.amount - fee, to }];
        let mut tx = Transaction { version: TX_VERSION, height: 0, inputs: vec![at], outputs, unlocks: vec![] };
        let spend = tx.spend(params, &[twig.output]);
        tx.unlocks = vec![assemble(&both, 0, codes, None, vec![part(&both, 0, key, &spend)?])];
        Ok(tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::sha256;
    use crate::params::COIN;

    fn members(count: usize) -> Vec<Member> {
        let one = |n: usize| Member { output: TxOutput { amount: (n as u64 + 1) * COIN, to: Address { version: 1, hash: [n as u8; 32] } }, code: sha256(&[n as u8; 32]) };
        (0..count).map(one).collect()
    }

    #[test]
    fn everyone_finds_and_proves_their_channel() {
        let host = KeyPair::ml_dsa(&[1; 32]);
        for count in [1, 2, 3, 4, 5, 16, 17, 21, 63, 64] {
            let members = members(count);
            let tree = Tree::new(host.id(), &members).unwrap();
            let root = tree.output();
            assert!(root.amount - members.iter().map(|m| m.output.amount).sum::<u64>() < count as u64 * 15_000, "{count}: {}", root.amount);
            for (n, m) in members.iter().enumerate() {
                let (way, sweeps) = tree.way(n);
                assert!(way.0.len() <= MAX_DEPTH);
                assert!(way.leads(&root, &sweeps, &m.output, &m.code), "{n} von {count}");
                let mut raw = vec![];
                way.put(&mut raw);
                assert!(raw.len() <= 3 * (ARMS * OUTPUT_SIZE + 34) + 1, "{}", raw.len());
                assert_eq!(Way::read(&mut Reader::new(&raw)), Ok(way));
            }
        }
        assert!(Tree::new(host.id(), &[]).is_none() && Tree::new(host.id(), &members(MAX_MEMBERS + 1)).is_none());
    }

    /// Mit der einfachen Gebühr käme das Aufklappen bei volleren Blöcken nicht ohne eigenes Geld durch. Ein ehrlicher
    /// Vermittler legt das Doppelte hinein.
    #[test]
    fn a_branch_must_carry_twice_its_fee() {
        let host = KeyPair::ml_dsa(&[1; 32]);
        let members = members(20);
        let tree = Tree::new(host.id(), &members).unwrap();
        let (way, sweeps) = tree.way(7);
        let (sum, fee) = (way.0[0].0.outputs.iter().map(|o| o.amount).sum::<u64>(), unfold_fee(way.0[0].0.outputs.len()));
        let leads = |amount| way.leads(&TxOutput { amount, ..tree.output() }, &sweeps, &members[7].output, &members[7].code);
        assert!(leads(sum + 2 * fee) && !leads(sum + 2 * fee - 1) && !leads(sum + fee));
    }

    /// Jede Lüge des Vermittlers fällt auf, bevor im Kanal ein Marble liegt.
    #[test]
    fn a_false_way_is_noticed() {
        let host = KeyPair::ml_dsa(&[1; 32]);
        let members = members(20);
        let tree = Tree::new(host.id(), &members).unwrap();
        let (root, me) = (tree.output(), members[7]);
        let (way, sweeps) = tree.way(7);
        let good = |way: &Way, sweeps: &[Condition], root: &TxOutput| way.leads(root, sweeps, &me.output, &me.code);
        assert!(good(&way, &sweeps, &root));
        // Zu wenig eingezahlt, andere Adresse.
        assert!(!good(&way, &sweeps, &TxOutput { amount: root.amount / 2, ..root }));
        assert!(!good(&way, &sweeps, &members[0].output));
        // Der Weg eines anderen, zu kurz, zu lang, ohne Bedingungen.
        assert!(!good(&tree.way(8).0, &tree.way(8).1, &root));
        assert!(!good(&Way(way.0[1..].to_vec()), &sweeps[1..], &root) && !good(&way, &sweeps[..1], &root) && !good(&way, &[], &root));
        for level in 0..way.0.len() {
            // Räumen ohne unseren Code, mit Code, aber ohne Unterschrift, oder eine andere Bedingung als behauptet.
            for change in [|c: &mut Condition, me: &Hash| c.secrets.retain(|s| s != me), |c: &mut Condition, _: &Hash| c.required = 0, |c: &mut Condition, _: &Hash| c.keys.clear()] {
                let (mut way, mut sweeps) = (way.clone(), sweeps.clone());
                change(&mut sweeps[level], &me.code);
                assert!(!good(&way, &sweeps, &root));
                // Auch wenn der ganze Baum dazu passt.
                way.0[level].0.sweep = fingerprint(&sweeps[level]);
                for n in (0..way.0.len()).rev().skip(1) {
                    let to = way.0[n + 1].0.address().unwrap();
                    let arm = usize::from(way.0[n].1);
                    way.0[n].0.outputs[arm].to = to;
                }
                let root = TxOutput { to: way.0[0].0.address().unwrap(), ..root };
                assert!(!good(&way, &sweeps, &root), "Ebene {level}");
            }
            let mut other = way.clone();
            other.0[level].1 ^= 1;
            assert!(!good(&other, &sweeps, &root));
            // Ein Ast, der mehr verspricht, als er hat, ließe sich nie aufklappen.
            let mut greedy = way.clone();
            greedy.0[level].0.outputs[0].amount += 1_000 * COIN;
            assert!(!good(&greedy, &sweeps, &root));
        }
    }
}
