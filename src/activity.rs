//! Verlauf der eigenen Zahlungen, aus der Kette abgelesen. Wird nicht gespeichert.

use crate::book::Book;
use crate::chain::Chain;
use crate::crypto::Hash;
use crate::types::OutPoint;
use crate::words::{Judge, confirmations};
use std::collections::HashMap;

/// So viele Zahlungen nennt `view` höchstens.
const SHOWN: usize = 500;
/// In so viele Stufen zerfällt alles Geminte in der Kurve ungefähr.
const STEPS: u64 = 250;
const DAY: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mined,
    Received,
    Sent,
    /// Von eigenen Adressen an eigene.
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub height: u64,
    pub time: u64,
    pub txid: Hash,
    pub kind: Kind,
    /// Was hereinkam oder an andere ging, ohne Gebühr.
    pub amount: u64,
    /// Nur bei eigenen Zahlungen.
    pub fee: u64,
}

impl Entry {
    pub fn line(&self) -> Line {
        let kind = match self.kind {
            Kind::Mined => "mined",
            Kind::Received => "in",
            Kind::Sent => "out",
            Kind::Internal => "self",
        };
        Line { kind, height: self.height, time: self.time, amount: self.amount, fee: self.fee, txid: self.txid }
    }
}

/// Eine Zeile im Verlauf, wie sie `view` nennt.
#[derive(Debug, Clone)]
pub struct Line {
    pub kind: &'static str,
    /// 0: wartet noch.
    pub height: u64,
    pub time: u64,
    pub amount: u64,
    pub fee: u64,
    pub txid: Hash,
}

/// Der Verlauf für `view`, `lines` mit dem Neuesten zuerst und ohne Wartendes. Wer viel mint, fände zwischen
/// Hunderten Blöcken seine Zahlungen nicht mehr. Deshalb:
/// - `mined ANZAHL SUMME HÖHE BETRAG HÖHE BETRAG SEKUNDEN`: alles je Geminte, der neueste Block, der nächste, der
///   frei wird, und wie lange das etwa noch dauert (0: unbekannt)
/// - `entry` je Zahlung, Gemintes in einer Zeile je Tag (UTC) mit der Kennung `mined-ANZAHL-TAG`
/// - `move mined`: dasselbe Geminte in kleineren Stufen, nur für die Kurve
pub fn tell(lines: &[Line], judge: &Judge) -> Vec<String> {
    let mined = || lines.iter().filter(|l| l.kind == "mined");
    let mut days: HashMap<u64, (u64, u64)> = HashMap::new();
    for l in mined() {
        let day = days.entry(l.time / DAY).or_default();
        *day = (day.0 + 1, day.1 + l.amount);
    }
    let (count, sum) = days.values().fold((0, 0), |(n, s), d| (n + d.0, s + d.1));
    let mut out = vec![];
    if let Some(newest) = mined().next() {
        let next = mined().take_while(|l| confirmations(l.height, judge.tip) < judge.maturity).last();
        let (height, amount) = next.map_or((0, 0), |l| (l.height, l.amount));
        let wait = next.and_then(|l| judge.wait(judge.maturity - confirmations(l.height, judge.tip))).unwrap_or(0);
        out.push(format!("mined {count} {sum} {} {} {height} {amount} {wait}", newest.height, newest.amount));
    }
    let size = count.div_ceil(STEPS);
    // Die angefangene Stufe: wie viele Blöcke, dann Höhe, Zeit und Summe.
    let mut step: Option<(u64, u64, u64, u64)> = None;
    let end = |step: &mut Option<_>| step.take().map(|(_, height, time, sum)| format!("move mined {height} {time} {sum} 0 -"));
    let mut shown = 0;
    for l in lines {
        if l.kind != "mined" {
            if shown == SHOWN {
                break;
            }
            shown += 1;
            out.extend(end(&mut step));
            out.push(format!("entry {} {} {} {} {} {} {}", l.kind, l.height, l.time, l.amount, l.fee, l.txid, judge.standing(l.kind, l.height)));
            continue;
        }
        let day = l.time / DAY;
        if let Some((count, sum)) = days.remove(&day) {
            out.extend(end(&mut step));
            out.push(format!("entry mined {} {} {sum} 0 mined-{count}-{day} {}", l.height, l.time, judge.mined(l.height, count)));
        }
        let (n, _, _, sum) = step.get_or_insert((0, l.height, l.time, 0));
        (*n, *sum) = (*n + 1, *sum + l.amount);
        if *n == size {
            out.extend(end(&mut step));
        }
    }
    out.extend(end(&mut step));
    out
}

#[derive(Default)]
pub struct Activity {
    /// Untersuchte Blöcke, Index = Höhe.
    blocks: Vec<Hash>,
    /// Alles, was uns je gehörte. Nach Umschreibungen Überflüssiges schadet nicht.
    owned: HashMap<OutPoint, u64>,
    entries: Vec<Entry>,
}

impl Activity {
    pub fn update(&mut self, chain: &Chain, book: &Book) -> Result<&[Entry], String> {
        while self.blocks.last().is_some_and(|id| chain.id_at(self.blocks.len() as u64 - 1) != Some(*id)) {
            self.blocks.pop();
        }
        let from = self.blocks.len() as u64;
        self.entries.truncate(self.entries.partition_point(|e| e.height < from));
        for height in from..=chain.height() {
            let id = chain.id_at(height).expect("Höhe eben geprüft");
            let block = chain.content(&id).map_err(|e| e.to_string())?.ok_or("Blockinhalt fehlt")?;
            for tx in &block.txs {
                let spent: u64 = tx.inputs.iter().filter_map(|at| self.owned.get(at)).sum();
                let (mut own, mut others) = (0, 0);
                let mut txid = None;
                for (i, o) in tx.outputs.iter().enumerate() {
                    if book.find(&o.to).is_none() {
                        others += o.amount;
                        continue;
                    }
                    own += o.amount;
                    let txid = *txid.get_or_insert_with(|| tx.txid());
                    self.owned.insert(OutPoint { txid, index: i as u32 }, o.amount);
                }
                if spent == 0 && own == 0 {
                    continue;
                }
                let (kind, amount) = match (spent, others) {
                    (0, _) if tx.is_coinbase() => (Kind::Mined, own),
                    (0, _) => (Kind::Received, own),
                    (_, 0) => (Kind::Internal, own),
                    (_, sent) => (Kind::Sent, sent),
                };
                let fee = if spent > 0 { spent.saturating_sub(own + others) } else { 0 };
                let txid = txid.unwrap_or_else(|| tx.txid());
                self.entries.push(Entry { height, time: block.header.time, txid, kind, amount, fee });
            }
            self.blocks.push(id);
        }
        Ok(&self.entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: &'static str, height: u64, amount: u64) -> Line {
        // 100 Blöcke am Tag.
        Line { kind, height, time: height * DAY / 100, amount, fee: 0, txid: Hash([height as u8; 32]) }
    }

    fn judge(tip: u64) -> Judge {
        Judge { tip, safe: 11, unrest: false, maturity: 50, pace: None, target: 60 }
    }

    /// Zwischen tausend gefundenen Blöcken bleibt jede Zahlung zu sehen, und die Summen stimmen auf den Block.
    #[test]
    fn a_thousand_blocks_do_not_bury_the_payments() {
        let kind = |h| if h == 305 { ("out", 7) } else if h == 650 { ("in", 9) } else { ("mined", 3) };
        let lines: Vec<_> = (1..=1000).rev().map(|h| line(kind(h).0, h, kind(h).1)).collect();
        let told = tell(&lines, &judge(1000));
        assert_eq!(told[0], "mined 998 2994 1000 3 952 3 0");
        let entries: Vec<_> = told.iter().filter(|l| l.starts_with("entry")).map(|l| l.split(' ').skip(1).take(6).collect::<Vec<_>>()).collect();
        let kinds: Vec<_> = entries.iter().map(|e| e[0]).collect();
        assert_eq!(kinds.iter().filter(|k| **k != "mined").collect::<Vec<_>>(), [&"in", &"out"]);
        assert_eq!((entries.len(), entries[0][5], entries[1][5]), (13, "mined-1-10", "mined-100-9"));
        assert!(told[1].ends_with("info frei in 49 Blöcken") && told.iter().any(|l| l.contains("mined-100-9 info noch nicht alles frei · Alles frei in 48 Blöcken")), "{told:?}");
        assert!(told.iter().any(|l| l.contains("mined-100-1 good gehört dir ✓✓")));
        // Die Kurve bekommt alles, nur gröber, und nie über eine Zahlung hinweg.
        let moves: Vec<Vec<u64>> = told.iter().filter(|l| l.starts_with("move mined ")).map(|l| l.split(' ').skip(2).take(3).map(|n| n.parse().unwrap()).collect()).collect();
        assert!(moves.len() < 270 && moves.iter().map(|m| m[2]).sum::<u64>() == 2994, "{}", moves.len());
        assert!([304, 649].iter().all(|h| moves.iter().any(|m| m[0] == *h)));
        let heights: Vec<u64> = told[1..].iter().map(|l| l.split(' ').nth(2).unwrap().parse().unwrap()).collect();
        assert!(heights.is_sorted_by(|a, b| a >= b), "der Reihe nach");
    }

    #[test]
    fn short_and_endless_histories() {
        assert!(tell(&[], &judge(9)).is_empty());
        let one = tell(&[line("mined", 5, 3)], &judge(60));
        assert_eq!(one, ["mined 1 3 5 3 0 0 0", "entry mined 5 4320 3 0 mined-1-0 good gehört dir ✓✓", "move mined 5 4320 3 0 -"]);
        // Reißt die Liste ab, endet auch die Kurve dort.
        let lines: Vec<_> = (1..=1200).rev().map(|h| line(if h % 2 == 0 { "in" } else { "mined" }, h, 1)).collect();
        let told = tell(&lines, &judge(1200));
        assert_eq!((told[0].as_str(), told.iter().filter(|l| l.starts_with("entry in")).count()), ("mined 600 600 1199 1 1153 1 0", SHOWN));
        assert!(told.iter().filter(|l| l.starts_with("move")).all(|l| l.split(' ').nth(2).unwrap().parse::<u64>().unwrap() > 200));
    }
}
