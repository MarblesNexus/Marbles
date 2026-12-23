//! Welche der gefragten Nodes zeigt die echte Kette?
//!
//! Jeder Block-Kopf legt alle Vorgänger samt ihrer Arbeit fest. Sind sich die Nodes
//! einig, genügt es, die Arbeit der neuesten Blöcke nachzurechnen. Sonst suchen wir den
//! letzten gemeinsamen Block und prüfen die Kette, die ab dort mehr Arbeit behauptet:
//! bei kurzen Zweigen jeden Block, bei langen zufällige Stichproben. Wer mindestens die
//! Hälfte der Arbeit erfindet, fällt damit fast immer auf. Solange eine der Nodes ehrlich
//! ist, gewinnt also die echte Kette.
//!
//! Anders als eine Node prüfen wir nicht, ob alle Zahlungen darin gültig sind. Darauf
//! achten die Miner, sonst nimmt ihnen niemand ihre Blöcke ab.

use crate::crypto::Hash;
use crate::difficulty;
use crate::history::HistoryProof;
use crate::net::{MAX_HEADERS, Message};
use crate::params::{MAX_FUTURE_SECS, MEDIAN_WINDOW, Params, seed_height};
use crate::pow::{Pow, count_good};
use crate::types::{BLOCK_VERSION, BLOCK_VERSION_MASK, Block, Header};
use std::collections::HashMap;

/// So viele Blöcke am Ende werden immer nachgerechnet.
const TAIL: u64 = 50;
/// So viele Blöcke am Ende eines strittigen Zweigs prüfen wir vollständig.
const FULL: u64 = 1000;
/// Zufällige Stellen im Rest: so viele im ganzen Zweig, noch einmal so viele in der
/// hinteren Hälfte, im hinteren Viertel und so weiter. Gleichmäßig verteilt fiele es
/// kaum auf, wenn nur ein Stück kurz vor dem Ende erfunden ist.
const SAMPLES: usize = 12;
/// So kurz nach der Gabelung hören wir auch auf den Zweig, der verloren hat, siehe `Rival`.
const NEAR: u64 = 10;
/// So viele Blöcke in Folge je Stelle. Einzelne sehr schwere Blöcke, die jemand mit
/// Glück gefunden hat, sollen nicht für eine lange Kette durchgehen.
const RUN: u64 = 10;

/// Jemand, der Fragen über seine Kette beantwortet.
pub trait Source {
    fn ask(&mut self, question: &Message) -> Result<Message, Fault>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Antwortet nicht (mehr) oder hat gerade die Kette gewechselt.
    Gone(String),
    /// Hat nachweislich etwas Falsches behauptet.
    Lie(&'static str),
    /// Fehler bei uns, etwa zu wenig Speicher.
    Own(String),
}

fn ensure(ok: bool, why: &'static str) -> Result<(), Fault> {
    if ok { Ok(()) } else { Err(Fault::Lie(why)) }
}

/// Ein Block, wie ihn das Verlaufsfeld nennt: Kennung und Gesamtarbeit bis dahin.
type Leaf = (Hash, u128);

/// Was eine Quelle über ihre Kette behauptet.
pub struct Claim {
    /// Nummer der Quelle.
    pub source: usize,
    pub tip: Header,
    pub id: Hash,
    pub work: u128,
    /// Zeitstempel von Block 1, Bezugspunkt der Schwierigkeit.
    start: u64,
    /// Ab dieser Höhe ist die Arbeit geprüft.
    checked: u64,
    leaves: HashMap<u64, Leaf>,
    /// Quellen, die eine andere Spitze zeigen.
    pub rivals: Vec<Rival>,
    /// Quellen mit genau dieser Spitze.
    pub twins: Vec<usize>,
}

/// Eine Quelle, die der besten Kette nicht oder noch nicht folgt. Vielleicht hat sie nur den neuesten Block noch
/// nicht, vielleicht lehnt sie ihn ab, weil darin etwas erfunden ist. Das können wir selbst nicht sehen, aber
/// vergleichen, was beide über unser Guthaben sagen.
pub struct Rival {
    pub source: usize,
    pub tip: Header,
    pub id: Hash,
    /// Der letzte Block, in dem sich beide einig sind.
    pub fork: (u64, Hash),
}

impl Rival {
    /// Ist ihre Spitze ein Vorgänger der besten? Dann ist auch wahr, was darin steht.
    pub fn is_behind(&self) -> bool {
        self.fork.0 == self.tip.height
    }

    /// Bis zu dieser Höhe müssen beide dieselben Guthaben kennen. Der Fingerabdruck in ihrer Spitze gilt für den
    /// Stand davor.
    pub fn covers(&self) -> u64 {
        self.fork.0.min(self.tip.height.saturating_sub(1))
    }
}

pub struct Checker<'a, S> {
    pub params: &'a Params,
    pub pow: &'a dyn Pow,
    pub now: u64,
    /// Zuletzt geprüfte Spitze: Höhe, Kennung und Gesamtarbeit. Baut eine Kette darauf auf,
    /// genügt es, die neuen Blöcke nachzurechnen.
    pub known: Option<(u64, Hash, u128)>,
    pub sources: Vec<S>,
}

fn random(below: u128) -> Result<u128, Fault> {
    let mut b = [0; 16];
    getrandom::fill(&mut b).map_err(|e| Fault::Own(e.to_string()))?;
    Ok(u128::from_le_bytes(b) % below.max(1))
}

impl<S: Source> Checker<'_, S> {
    fn headers(&mut self, source: usize, from: u64, count: u64) -> Result<Vec<Header>, Fault> {
        let mut found = vec![];
        while (found.len() as u64) < count {
            let (at, left) = (from + found.len() as u64, count - found.len() as u64);
            let question = Message::GetRange { from: at, count: left.min(MAX_HEADERS as u64) as u32 };
            match self.sources[source].ask(&question)? {
                Message::Headers(h) if h.first().is_some_and(|h| h.height == at) && h.len() as u64 <= left => found.extend(h),
                _ => return Err(Fault::Gone("falsche Köpfe".into())),
            }
        }
        Ok(found)
    }

    fn proof(&mut self, source: usize, tip: &Header, question: &Message) -> Result<HistoryProof, Fault> {
        let Message::Leaf(Some(proof)) = self.sources[source].ask(question)? else {
            return Err(Fault::Gone("Kette hat sich geändert".into()));
        };
        ensure(proof.count == tip.height && proof.verify(&tip.history), "falscher Beweis zum Verlauf")?;
        Ok(*proof)
    }

    /// Block auf Höhe `index` in der behaupteten Kette, die Spitze eingeschlossen.
    fn leaf(&mut self, claim: &mut Claim, index: u64) -> Result<Leaf, Fault> {
        if index == claim.tip.height {
            return Ok((claim.id, claim.work));
        }
        if let Some(leaf) = claim.leaves.get(&index) {
            return Ok(*leaf);
        }
        let proof = self.proof(claim.source, &claim.tip, &Message::GetLeaf { tip: claim.id, index })?;
        ensure(proof.index == index, "Beweis für einen anderen Block")?;
        claim.leaves.insert(index, (proof.id, proof.work));
        Ok((proof.id, proof.work))
    }

    /// Holt die Spitze einer Quelle und wie viel Arbeit sie behauptet.
    pub fn claim(&mut self, source: usize) -> Result<Claim, Fault> {
        let question = Message::GetRange { from: u64::MAX, count: 1 };
        let Message::Headers(mut tips) = self.sources[source].ask(&question)? else {
            return Err(Fault::Gone("falsche Antwort".into()));
        };
        let tip = tips.pop().ok_or(Fault::Gone("keine Spitze".into()))?;
        let genesis = Block::genesis(self.params).header.id();
        // Mehr gibt es in zwei Millionen Jahren nicht. So kann beim Rechnen nichts überlaufen.
        ensure(tip.height < 1 << 40, "unmögliche Höhe")?;
        let id = tip.id();
        // Genesis zählt als Arbeit 1.
        let mut claim = Claim { source, id, work: 1, start: tip.time, checked: tip.height, leaves: HashMap::new(), rivals: vec![], twins: vec![], tip };
        if claim.tip.height == 0 {
            ensure(id == genesis, "anderes Netz")?;
            return Ok(claim);
        }
        ensure(self.leaf(&mut claim, 0)? == (genesis, 1), "anderes Netz")?;
        let before = claim.tip.height - 1;
        let (parent, work) = self.leaf(&mut claim, before)?;
        ensure(parent == claim.tip.prev, "Verlauf passt nicht zum Vorgänger")?;
        claim.work = work.checked_add(claim.tip.difficulty.into()).ok_or(Fault::Lie("unmögliche Arbeit"))?;
        if claim.tip.height > 1 {
            let first = self.headers(source, 1, 1)?.remove(0);
            ensure(first.id() == self.leaf(&mut claim, 1)?.0, "falscher erster Block")?;
            claim.start = first.time;
        }
        Ok(claim)
    }

    /// Letzte Höhe, bis zu der sich beide einig sind. Danach streiten sie sich.
    fn fork(&mut self, a: &mut Claim, b: &mut Claim) -> Result<u64, (usize, Fault)> {
        let (mut same, mut differs) = (0, a.tip.height.min(b.tip.height) + 1);
        // Die häufigsten Fälle zuerst: Einer ist nur ein paar Blöcke voraus.
        let mut at = differs - 1;
        while same + 1 < differs {
            let left = self.leaf(a, at).map_err(|e| (a.source, e))?;
            let right = self.leaf(b, at).map_err(|e| (b.source, e))?;
            if left == right {
                same = at;
            } else {
                differs = at;
            }
            at = same + (differs - same) / 2;
        }
        Ok(same)
    }

    /// Prüft die Köpfe nach dem ersten: Reihenfolge, Schwierigkeit, Uhrzeit und Arbeit.
    fn check_run(&mut self, claim: &mut Claim, run: &[Header]) -> Result<(), Fault> {
        let mut inputs = vec![];
        for (i, pair) in run.windows(2).enumerate() {
            let [parent, header] = pair else { unreachable!("Fenster von zwei") };
            ensure(header.prev == parent.id() && parent.height.checked_add(1) == Some(header.height), "Köpfe hängen nicht zusammen")?;
            ensure(header.clock_follows(parent), "ruhige Uhr")?;
            ensure(header.version & BLOCK_VERSION_MASK == BLOCK_VERSION, "Blockversion")?;
            let wanted = difficulty::next(self.params, claim.start, parent.height, parent.time);
            ensure(header.difficulty == wanted, "Schwierigkeit")?;
            if let Some(from) = (i + 1).checked_sub(MEDIAN_WINDOW) {
                let mut times: Vec<_> = run[from..=i].iter().map(|h| h.time).collect();
                times.sort_unstable();
                ensure(header.time > times[MEDIAN_WINDOW / 2], "Zeitstempel zu alt")?;
            }
            // Vielleicht geht nur eine der Uhren falsch.
            if header.time > self.now.saturating_add(MAX_FUTURE_SECS) {
                return Err(Fault::Gone("Zeitstempel in der Zukunft, geht deine Uhr richtig?".into()));
            }
            let seed = self.leaf(claim, seed_height(header.height))?.0;
            inputs.push((seed, header.encode()));
        }
        let good = count_good(self.pow, &inputs, |i, hash| difficulty::meets(hash, run[i + 1].difficulty)).map_err(Fault::Own)?;
        ensure(good + 1 == run.len(), "erfundene Arbeit")
    }

    /// Prüft jeden Block nach Höhe `from`.
    fn check_all(&mut self, claim: &mut Claim, from: u64) -> Result<(), Fault> {
        let run = self.headers(claim.source, from, claim.tip.height - from + 1)?;
        let (id, mut work) = self.leaf(claim, from)?;
        if run[0].id() != id || run.last().map(Header::id) != Some(claim.id) {
            return Err(Fault::Gone("Kette hat sich geändert".into()));
        }
        self.check_run(claim, &run)?;
        for h in &run[1..] {
            work = work.checked_add(h.difficulty.into()).ok_or(Fault::Lie("unmögliche Arbeit"))?;
        }
        ensure(work == claim.work, "falsch zusammengezählte Arbeit")
    }

    /// Prüft den Block, in dem die Gesamtarbeit `work` überschreitet, und einige danach.
    fn check_at(&mut self, claim: &mut Claim, work: u128) -> Result<(), Fault> {
        let proof = self.proof(claim.source, &claim.tip, &Message::GetLeafAtWork { tip: claim.id, work })?;
        let index = proof.index;
        ensure(index > 0, "Beweis für einen anderen Block")?;
        // Vorgänger, der Block selbst und die folgenden.
        let run = self.headers(claim.source, index - 1, (claim.tip.height - index + 2).min(RUN + 1))?;
        let header = &run[1];
        ensure(header.id() == proof.id, "Kopf passt nicht zum Verlauf")?;
        let before = proof.work.checked_sub(header.difficulty.into()).ok_or(Fault::Lie("unmögliche Arbeit"))?;
        ensure(before <= work && work < proof.work, "Lücke in der Arbeit")?;
        // Auch der Block selbst muss diese Arbeit nennen. Sonst könnte ein echter Block
        // an vielen Stellen als Beleg dienen.
        if index > 1 {
            let own = self.proof(claim.source, header, &Message::GetLeaf { tip: proof.id, index: index - 1 })?;
            ensure((own.index, own.id, own.work) == (index - 1, header.prev, before), "Arbeit passt nicht zum Vorgänger")?;
        }
        self.check_run(claim, &run)
    }

    /// Prüft die behauptete Arbeit nach Höhe `from`.
    fn check(&mut self, claim: &mut Claim, from: u64) -> Result<(), Fault> {
        if from >= claim.checked {
            return Ok(());
        }
        if claim.tip.height - from <= FULL {
            self.check_all(claim, from)?;
        } else {
            let rest = claim.tip.height - FULL;
            self.check_all(claim, rest)?;
            let (base, top) = (self.leaf(claim, from)?.1, self.leaf(claim, rest)?.1);
            ensure(base < top, "unmögliche Arbeit")?;
            let (mut places, mut window) = (vec![], claim.work - base);
            while claim.work - window < top {
                let start = claim.work - window;
                for _ in 0..SAMPLES {
                    places.push(start + random(top - start)?);
                }
                window /= 2;
            }
            // Benachbarte Stellen teilen sich oft den teuren RandomX-Speicher.
            places.sort_unstable();
            for work in places {
                self.check_at(claim, work)?;
            }
        }
        claim.checked = from;
        Ok(())
    }

    /// Findet unter allen Quellen die Kette mit der meisten echten Arbeit. `faults`
    /// sammelt, wer ausgefallen ist oder gelogen hat.
    pub fn best(&mut self, faults: &mut Vec<(usize, Fault)>) -> Result<Claim, Fault> {
        let mut open = vec![];
        for source in 0..self.sources.len() {
            match self.claim(source) {
                Ok(claim) => open.push(claim),
                Err(e) => faults.push((source, e)),
            }
        }
        loop {
            // Wer am meisten behauptet, muss es gegen jeden anderen belegen.
            let Some(i) = (0..open.len()).max_by_key(|i| open[*i].work) else {
                return Err(Fault::Gone("keine der Nodes hat brauchbar geantwortet".into()));
            };
            let mut top = open.swap_remove(i);
            match self.defend(&mut top, &mut open, faults) {
                Ok(()) => return Ok(top),
                Err(Fault::Own(e)) => return Err(Fault::Own(e)),
                Err(e) => faults.push((top.source, e)),
            }
        }
    }

    fn check_tail(&mut self, claim: &mut Claim) -> Result<(), Fault> {
        let from = claim.tip.height.saturating_sub(TAIL);
        if let Some((height, id, work)) = self.known
            && height <= claim.tip.height
            && height > from
            && self.leaf(claim, height)? == (id, work)
        {
            if height < claim.tip.height {
                // Etwas früher beginnen, sonst fehlen die Vorgänger für die Uhrzeit.
                self.check_all(claim, height.saturating_sub(MEDIAN_WINDOW as u64))?;
            }
            // Bis `height` reichte schon die letzte Prüfung, und zwar weiter zurück als diese.
            claim.checked = claim.checked.min(from);
            return Ok(());
        }
        self.check(claim, from)
    }

    /// Zeitstempel eines Blocks der geprüften Kette.
    pub fn time_of(&mut self, claim: &mut Claim, height: u64) -> Result<u64, Fault> {
        let header = self.headers(claim.source, height, 1)?.remove(0);
        ensure(header.id() == self.leaf(claim, height)?.0, "Kopf passt nicht zum Verlauf")?;
        Ok(header.time)
    }

    /// Kennung des Blocks auf `height`, wie ihn der gemeinsame Block `at` auf Höhe `fork` festlegt. Was eine Node sonst
    /// über ihren Verlauf behauptet, spielt keine Rolle.
    pub fn id_below(&mut self, source: usize, (fork, at): (u64, Hash), height: u64) -> Result<Hash, Fault> {
        if height == fork {
            return Ok(at);
        }
        let header = self.headers(source, fork, 1)?.remove(0);
        ensure(header.id() == at, "falsche Köpfe")?;
        let proof = self.proof(source, &header, &Message::GetLeaf { tip: at, index: height })?;
        ensure(proof.index == height, "Beweis für einen anderen Block")?;
        Ok(proof.id)
    }

    /// Dieser Block selbst.
    pub fn block_below(&mut self, source: usize, fork: (u64, Hash), height: u64) -> Result<Block, Fault> {
        let id = self.id_below(source, fork, height)?;
        let Message::Block(block) = self.sources[source].ask(&Message::GetBlocks(vec![id]))? else {
            return Err(Fault::Gone("falsche Antwort".into()));
        };
        ensure(block.header.id() == id && Block::merkle_of(&block.txs) == block.header.merkle, "falsche Antwort")?;
        Ok(*block)
    }

    fn defend(&mut self, top: &mut Claim, others: &mut Vec<Claim>, faults: &mut Vec<(usize, Fault)>) -> Result<(), Fault> {
        self.check_tail(top)?;
        (top.rivals, top.twins) = (vec![], vec![]);
        let mut i = 0;
        while i < others.len() {
            if others[i].id != top.id {
                match self.fork(top, &mut others[i]) {
                    Ok(fork) => {
                        // Lange Zweige sind teuer zu prüfen. Vorher muss der andere zeigen,
                        // dass sein Widerspruch wenigstens am Ende echte Arbeit enthält.
                        let is_near = fork < others[i].tip.height && top.tip.height - fork <= NEAR;
                        if (is_near || top.tip.height - fork > FULL)
                            && let Err(e) = self.check_tail(&mut others[i])
                        {
                            if let Fault::Own(_) = e {
                                return Err(e);
                            }
                            faults.push((others[i].source, e));
                            others.swap_remove(i);
                            continue;
                        }
                        self.check(top, fork)?;
                        let Claim { source, id, ref tip, .. } = others[i];
                        if is_near || fork == tip.height {
                            let tip = tip.clone();
                            let fork = (fork, self.leaf(top, fork)?.0);
                            top.rivals.push(Rival { source, tip, id, fork });
                        }
                    }
                    Err((source, e)) if source == top.source => return Err(e),
                    Err((source, e)) => {
                        faults.push((source, e));
                        others.swap_remove(i);
                        continue;
                    }
                }
            } else {
                top.twins.push(others[i].source);
            }
            i += 1;
        }
        Ok(())
    }
}
