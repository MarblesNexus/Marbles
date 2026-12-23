//! Zahlungen an uns, die noch in keinem Block stehen.
//!
//! Beweisen kann sie niemand: Der Absender kann dasselbe Geld noch anders ausgeben, und
//! eine Node kann eine Zahlung frei erfinden. Deshalb zeigen wir nur, was die Mehrheit der
//! gefragten Nodes angenommen hat, und auch das nur als Ankündigung.

use super::{MAX_TXS, Remote};
use crate::crypto::Hash;
use crate::types::Transaction;
use std::collections::{HashMap, HashSet};
use std::io;

/// So viele Zahlungen sehen wir je Node und Runde höchstens durch.
const MAX_ROUND: usize = 10 * MAX_TXS;
/// So viele durchgesehene merken wir uns.
const MAX_SEEN: usize = 50_000;

#[derive(Default)]
pub(super) struct Incoming {
    /// Zahlungen an uns und ob die Mehrheit sie bestätigt.
    ours: HashMap<Hash, (Transaction, bool)>,
    /// Schon durchgesehen.
    seen: HashSet<Hash>,
}

/// Stellt allen Nodes zugleich ihre Frage. Wer nicht antwortet, fliegt raus.
fn ask_all<T: Send>(nodes: &mut Vec<Remote>, ask: impl Fn(usize, &mut Remote) -> io::Result<T> + Sync) -> Vec<T> {
    let ask = &ask;
    let answers: Vec<_> = std::thread::scope(|scope| {
        let running: Vec<_> = nodes.iter_mut().enumerate().map(|(i, n)| scope.spawn(move || ask(i, n).ok())).collect();
        running.into_iter().map(|r| r.join().ok().flatten()).collect()
    });
    let mut alive = answers.iter().map(Option::is_some);
    nodes.retain(|_| alive.next() == Some(true));
    answers.into_iter().flatten().collect()
}

impl Incoming {
    pub fn update(&mut self, nodes: &mut Vec<Remote>, is_ours: impl Fn(&Transaction) -> bool) {
        // Holt die Ankündigungen ab, die inzwischen eingetroffen sind.
        ask_all(nodes, |_, node| node.txs(&[]));
        // Jede neue Zahlung laden wir nur von einer Node. Hat die sie nicht, ist beim
        // nächsten Mal eine andere dran.
        let mut asked = HashSet::new();
        let orders: Vec<Vec<Hash>> = nodes
            .iter_mut()
            .map(|node| {
                let mut order = vec![];
                node.heard.retain(|id| {
                    if self.seen.contains(id) {
                        return false;
                    }
                    let take = order.len() < MAX_ROUND && asked.insert(*id);
                    if take {
                        order.push(*id);
                    }
                    !take
                });
                order
            })
            .collect();
        let new = ask_all(nodes, |i, node| {
            let mut all = HashMap::new();
            for part in orders[i].chunks(MAX_TXS) {
                all.extend(node.txs(part)?);
            }
            Ok(all)
        });
        if self.seen.len() > MAX_SEEN {
            self.seen.clear();
        }
        for (id, tx) in new.into_iter().flatten() {
            self.seen.insert(id);
            if !is_ours(&tx) {
                continue;
            }
            if self.ours.len() >= MAX_TXS {
                // Erfundenes soll Echtes nicht verdrängen.
                self.ours.retain(|_, (_, confirmed)| *confirmed);
            }
            if self.ours.len() < MAX_TXS {
                self.ours.insert(id, (tx, false));
            }
        }
        self.ours.retain(|_, (tx, _)| is_ours(tx));
        if self.ours.is_empty() {
            return;
        }
        let ids: Vec<_> = self.ours.keys().copied().collect();
        let held = ask_all(nodes, |_, node| node.txs(&ids));
        self.ours.retain(|id, (_, confirmed)| {
            let holders = held.iter().filter(|h| h.contains_key(id)).count();
            *confirmed = holders * 2 > held.len();
            // Ersetzt, abgelaufen oder in einem Block.
            holders > 0
        });
    }

    pub fn confirmed(&self) -> impl Iterator<Item = (&Hash, &Transaction)> {
        self.ours.iter().filter(|(_, (_, confirmed))| *confirmed).map(|(id, (tx, _))| (id, tx))
    }
}
