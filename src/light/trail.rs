//! Eigene Kanäle auf der Kette verfolgen, ohne sie ganz zu laden.
//!
//! Ein Kanal liegt auf einer Adresse, die nicht im Adressbuch steht. Was dort liegt, beweist
//! uns eine Node wie bei den eigenen Adressen. Erst wenn die Einzahlung verschwindet, lesen wir
//! die Blöcke seitdem: Ihre Köpfe hängen aneinander und enden an der geprüften Spitze, ihr
//! Inhalt muss zu den Köpfen passen. Auch hier kann also niemand etwas erfinden oder weglassen.

use super::check::{Fault, Source};
use super::spots::{Spot, Spots, State};
use super::{Light, Remote};
use crate::chain::Utxo;
use crate::crypto::{Address, Hash};
use crate::ledger::now;
use crate::net::{MAX_HEADERS, Message};
use crate::signer::{self, Follow};
use crate::types::{Block, Header, OutPoint, Transaction};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

/// So viele Blöcke lesen wir je Anfrage, damit das Handy zwischendurch antwortet.
const STEP: u64 = 20;
/// Fragt länger (Sekunden) niemand nach einer Adresse, vergessen wir sie.
const KEEP: u64 = 600;
/// Nach einem gescheiterten Abgleich warten wir so viele Sekunden.
const PAUSE: u64 = 15;
/// So viele Blöcke lesen wir neu, wenn die Spitze nicht mehr auf den alten aufbaut.
const REWRITTEN: u64 = 20;
/// So lange lesen wir je Anfrage höchstens nach, was aus einem Guthaben wurde. Den Rest beim nächsten Mal.
const READING: Duration = Duration::from_secs(1);

/// So lange (Sekunden) behalten wir gelesene Blöcke, nach denen niemand mehr fragt.
const KEEP_BLOCKS: u64 = 3600;

/// Ein gelesener Block. Ihn ganz aufzuheben, wäre bei drei Tagen Wartezeit zu viel, und alles, was mit Kanälen zu tun hat, auch:
/// Wollen sehr viele zugleich aussteigen, ist das fast der ganze Block.
struct Seen {
    id: Hash,
    /// Merkmale aller Guthaben, die er ausgibt, sortiert.
    spent: Vec<u64>,
    /// Zahlungen aus unseren Kanälen mit ihrer Stelle im Block und ihrer Kennung.
    kept: BTreeMap<usize, (Hash, Transaction)>,
}

/// Kurzes Merkmal eines Guthabens. Fallen zwei zusammen, lesen wir nur einen Block zu viel.
fn mark(at: &OutPoint) -> u64 {
    u64::from_le_bytes(*at.txid.0.first_chunk().expect("32 Bytes")).wrapping_add(u64::from(at.index).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

impl Seen {
    fn new(block: &Block, id: Hash) -> Self {
        let mut spent: Vec<_> = block.txs.iter().flat_map(|tx| &tx.inputs).map(mark).collect();
        spent.sort_unstable();
        Seen { id, spent, kept: BTreeMap::new() }
    }

    fn spends(&self, at: &OutPoint) -> bool {
        self.spent.binary_search(&mark(at)).is_ok()
    }

    /// Rückt `follow` um diesen Block weiter. `None`: Darin steht etwas dazu, das wir nicht aufgehoben haben.
    fn pass(&self, follow: &Follow) -> Option<Follow> {
        let mut follow = follow.clone();
        let txs = || self.kept.values().map(|(_, tx)| tx);
        txs().for_each(|tx| _ = follow.takes(tx));
        let is_known = |at: &OutPoint| !self.spends(at) || txs().any(|tx| tx.inputs.contains(at));
        let is_whole = follow.points().all(is_known);
        is_whole.then_some(follow)
    }

    /// Hebt aus dem Block auf, was zu `follow` gehört.
    fn keep(&mut self, block: Block, follow: &Follow) -> Follow {
        let mut follow = follow.clone();
        for (place, tx) in block.txs.into_iter().enumerate().filter(|(_, tx)| follow.takes(tx)) {
            self.kept.entry(place).or_insert_with(|| (tx.txid(), tx));
        }
        follow
    }
}

#[derive(Default)]
pub(super) struct Trail {
    /// Fremde Adressen und wann zuletzt jemand nach ihnen fragte.
    wanted: HashMap<Address, u64>,
    /// Was beim letzten Abgleich nachweislich auf ihnen lag.
    proven: HashMap<Address, Vec<(OutPoint, Utxo)>>,
    /// Hier liegt zu viel für einen Beweis.
    crowded: HashSet<Address>,
    /// Was wir über die einzelnen Guthaben wissen, siehe `spots`.
    pub spots: Spots,
    failed: u64,
    /// Geprüfte Köpfe bis zur Spitze.
    chain: BTreeMap<u64, Header>,
    blocks: BTreeMap<u64, Seen>,
    /// Ab welchem Block jemand Kanäle verfolgt hat, und wann zuletzt.
    lows: BTreeMap<u64, u64>,
}

impl Trail {
    pub fn new(spots: Spots) -> Self {
        Trail { spots, ..Trail::default() }
    }

    /// Adressen für den nächsten Abgleich.
    pub fn addresses(&mut self) -> Vec<Address> {
        self.wanted.retain(|_, at| *at + KEEP > now());
        self.wanted.keys().copied().collect()
    }

    pub fn adopt(&mut self, proven: HashMap<Address, Vec<(OutPoint, Utxo)>>, crowded: Vec<Address>) {
        (self.proven, self.crowded) = (proven, crowded.into_iter().collect());
    }

    pub fn utxo(&self, at: &OutPoint, tip: (u64, Hash)) -> Option<Utxo> {
        let proven = self.proven.values().flatten().find(|(p, _)| p == at).map(|(_, u)| *u);
        proven.or_else(|| match self.spots.get(at)?.at(tip) {
            State::There(utxo) => Some(utxo),
            _ => None,
        })
    }

    /// Ausgang einer Zahlung, die beim Verfolgen eines Kanals in einem geprüften Block stand, solange ihn dort keine andere
    /// ausgibt. Damit verschickt der Kanal seinen nächsten Schritt, ohne dass jemand nach der Adresse fragen muss.
    pub fn output(&self, at: &OutPoint) -> Option<Utxo> {
        let blocks = || self.blocks.iter().filter(|(height, seen)| self.chain.get(height).is_some_and(|h| h.id() == seen.id));
        let (height, tx) = blocks().find_map(|(height, seen)| Some((*height, &seen.kept.values().find(|(id, _)| *id == at.txid)?.1)))?;
        if blocks().any(|(_, seen)| seen.spends(at)) {
            return None;
        }
        Some(Utxo { output: *tx.outputs.get(at.index as usize)?, height, clock: self.chain[&height].clock, coinbase: false })
    }

    /// Jemand verfolgt einen Kanal ab `from`. Ältere Blöcke, die lange niemand brauchte, fallen weg.
    fn forget(&mut self, from: u64) {
        self.lows.insert(from, now());
        self.lows.retain(|_, at| *at + KEEP_BLOCKS > now());
        let low = self.lows.first_key_value().map_or(from, |(low, _)| *low);
        self.blocks = self.blocks.split_off(&low);
    }

    fn is_known(&self, address: &Address) -> bool {
        self.proven.contains_key(address) || self.crowded.contains(address)
    }

    /// Hängt diese Köpfe an, wenn sie lückenlos zur Spitze führen.
    fn extend(&mut self, from: u64, headers: Vec<Header>, tip: Hash) -> bool {
        let fits = |a: &Header, b: &Header| b.height == a.height + 1 && b.prev == a.id();
        let whole = headers.first().is_some_and(|h| h.height == from)
            && headers.windows(2).all(|w| fits(&w[0], &w[1]))
            && headers.last().is_some_and(|h| h.id() == tip);
        let good = whole && self.chain.range(..from).next_back().is_none_or(|(_, before)| fits(before, &headers[0]));
        if good {
            self.chain.split_off(&from);
            self.chain.extend(headers.into_iter().map(|h| (h.height, h)));
        }
        good
    }

    /// Sorgt für geprüfte Köpfe von `from` bis zur Spitze.
    fn line_up(&mut self, node: &mut Remote, from: u64, (height, tip): (u64, Hash)) -> Result<(), Fault> {
        let is_current = self.chain.last_key_value().is_some_and(|(_, h)| h.id() == tip);
        if is_current && self.chain.contains_key(&from) {
            return Ok(());
        }
        // Meist fehlen nur die neuesten Köpfe.
        let last = self.chain.last_key_value().map(|(h, _)| *h).filter(|last| *last < height && self.chain.contains_key(&from));
        let tries = [last.map(|l| l + 1), last.map(|l| l.saturating_sub(REWRITTEN).max(from + 1)), Some(from)];
        for start in tries.into_iter().flatten() {
            if start == from {
                self.chain.clear();
            }
            let new = headers(node, start, height)?;
            if self.extend(start, new, tip) {
                return Ok(());
            }
        }
        Err(Fault::Gone("Kette hat sich geändert".into()))
    }

    /// Lädt den Block auf dieser Höhe. Seinen Kopf haben wir schon geprüft.
    fn block(&self, node: &mut Remote, height: u64) -> Result<Block, Fault> {
        let header = self.chain.get(&height).ok_or(Fault::Gone("Kette hat sich geändert".into()))?;
        let Message::Block(block) = node.ask(&Message::GetBlocks(vec![header.id()]))? else {
            return Err(Fault::Gone("falsche Antwort".into()));
        };
        if Block::merkle_of(&block.txs) != header.merkle {
            return Err(Fault::Lie("falscher Inhalt eines Blocks"));
        }
        Ok(Block { header: header.clone(), txs: block.txs })
    }

    /// Von diesem Block an müssen wir lesen, um zu wissen, was aus dem Guthaben wurde.
    fn start(&mut self, node: &mut Remote, at: &OutPoint, spot: &mut Spot, from: u64, tip: (u64, Hash)) -> Result<u64, Fault> {
        while let Some((height, id)) = spot.last() {
            if height <= tip.0 {
                self.line_up(node, height, tip)?;
                if self.chain[&height].id() == id {
                    return Ok(height + 1);
                }
            }
            spot.back();
        }
        // Was am Kanal hängt, haben wir vielleicht eben erst gelesen.
        let seen = self.blocks.iter().find(|(_, seen)| seen.kept.values().any(|(id, _)| *id == at.txid)).map(|(height, _)| *height);
        Ok(seen.unwrap_or(from).max(1))
    }
}

fn headers(node: &mut Remote, from: u64, to: u64) -> Result<Vec<Header>, Fault> {
    let mut found: Vec<Header> = vec![];
    while from + (found.len() as u64) <= to {
        let at = from + found.len() as u64;
        let count = (to + 1 - at).min(MAX_HEADERS as u64);
        match node.ask(&Message::GetRange { from: at, count: count as u32 })? {
            Message::Headers(h) if !h.is_empty() && h.len() as u64 <= count => found.extend(h),
            _ => return Err(Fault::Gone("falsche Köpfe".into())),
        }
    }
    Ok(found)
}

impl Light {
    /// Punkte wie bei der Node, dazu nach `:` die Adresse, auf der sie liegen müssten, und ab welchem Block wir suchen
    /// sollen, falls sich das nicht beweisen lässt. Worüber wir nichts wissen, steht in der Antwort extra: Nie „nichts
    /// da“ sagen, wenn wir es nur nicht wissen.
    pub(super) fn utxos(&mut self, points: &[&str]) -> Result<String, String> {
        let places = signer::read_places(points)?;
        let foreign: Vec<_> = places.iter().filter_map(|(at, p)| Some((*at, (*p)?))).filter(|(_, (a, _))| self.book.find(a).is_none()).collect();
        self.trail.wanted.extend(foreign.iter().map(|(_, (a, _))| (*a, now())));
        let is_ready = |light: &Self| foreign.iter().all(|(_, (a, _))| light.trail.is_known(a));
        if !is_ready(self) && self.trail.failed + PAUSE <= now() {
            self.sync().inspect_err(|_| self.trail.failed = now())?;
            if !is_ready(self) {
                self.trail.failed = now();
            }
        }
        let tip = (self.memory.height, self.memory.tip);
        let is_open = |at: &OutPoint, a: &Address| self.trail.crowded.contains(a) && self.trail.spots.get(at).and_then(Spot::last) != Some(tip);
        let open: Vec<_> = foreign.iter().filter(|(at, (a, _))| is_open(at, a)).map(|(at, (_, from))| (*at, *from)).collect();
        if !open.is_empty() && self.trail.failed + PAUSE <= now() && self.settle(&open).is_err() {
            self.trail.failed = now();
        }
        // Beim Nachlesen kann ein neuer Block dazugekommen sein.
        let tip = (self.memory.height, self.memory.tip);
        let before = self.trail.spots.clone();
        for (at, (address, _)) in &foreign {
            if let Some(coins) = self.trail.proven.get(address) {
                let state = coins.iter().find(|(p, _)| p == at).map_or(State::Absent, |(_, u)| State::There(*u));
                self.trail.spots.entry(*at).or_default().note(tip, state);
            }
        }
        if self.trail.spots != before {
            self.save_spots();
        }
        let is_unclear = |at: &OutPoint| self.trail.spots.get(at).is_none_or(|spot| spot.at(tip) == State::Unsure);
        let unclear: Vec<_> = foreign.iter().map(|(at, _)| *at).filter(is_unclear).collect();
        let coins = places.iter().filter_map(|(at, _)| Some((*at, self.any_utxo(at)?)));
        Ok(signer::write_coins(self.tip(), coins) + &signer::write_unclear(&unclear))
    }

    /// Liest nach, was aus diesen Guthaben wurde. Dahinter steht jeweils, ab welchem Block wir sonst suchen.
    fn settle(&mut self, points: &[(OutPoint, u64)]) -> Result<(), String> {
        self.with_node(|light, node| {
            let mut spots = std::mem::take(&mut light.trail.spots);
            let result = light.settle_from(node, &mut spots, points);
            light.trail.spots = spots;
            light.save_spots();
            result
        })
    }

    fn settle_from(&mut self, node: &mut Remote, spots: &mut Spots, points: &[(OutPoint, u64)]) -> Result<(), Fault> {
        let (trail, tip) = (&mut self.trail, (self.memory.height, self.memory.tip));
        let mut open = vec![];
        for (at, from) in points {
            open.push((trail.start(node, at, spots.entry(*at).or_default(), *from, tip)?, *at));
        }
        let first = open.iter().map(|(next, _)| *next).min().unwrap_or(u64::MAX);
        if first > tip.0 {
            return Ok(());
        }
        trail.line_up(node, first, tip)?;
        let started = Instant::now();
        for height in first..=tip.0 {
            let block = match &self.latest {
                Some(latest) if latest.header.id() == trail.chain[&height].id() => latest.clone(),
                _ => trail.block(node, height)?,
            };
            let ids: Vec<_> = block.txs.iter().map(Transaction::txid).collect();
            for (_, at) in open.iter().filter(|(next, _)| *next <= height) {
                spots.get_mut(at).expect("eben angelegt").read(at, &block, &ids);
            }
            if started.elapsed() > READING {
                break;
            }
        }
        Ok(())
    }

    /// Wie `Ledger::spends`.
    pub(super) fn spends(&mut self, from: &str, points: &[&str]) -> Result<String, String> {
        let follow = Follow::new(points)?;
        let from: u64 = from.parse().map_err(|_| "unlesbare Anfrage")?;
        let end = (self.memory.height + 1).min(from.saturating_add(STEP));
        self.trail.forget(from);
        let mut text = end.max(from).to_string();
        if from < end {
            self.with_node(|light, node| light.trace_blocks(node, from, end, &follow))?;
        }
        let mut follow = follow;
        for (height, seen) in self.trail.blocks.range(from..end.max(from)) {
            let header = self.trail.chain.get(height).ok_or("Kette hat sich geändert")?;
            text.extend(seen.kept.values().map(|(_, tx)| tx).filter(|tx| follow.takes(tx)).map(|tx| signer::write_found(tx, header)));
        }
        Ok(text)
    }

    /// Versucht es mit einer Node nach der anderen.
    fn with_node(&mut self, mut work: impl FnMut(&mut Self, &mut Remote) -> Result<(), Fault>) -> Result<(), String> {
        let mut nodes = self.take_nodes();
        if nodes.is_empty() {
            self.sync()?;
            nodes = self.take_nodes();
        }
        let mut why = "Keine Node erreichbar.".to_string();
        // Nicht jede Node hat noch alle alten Blöcke, und wer lügt, wird übergangen.
        while !nodes.is_empty() {
            match work(self, &mut nodes[0]) {
                Ok(()) => {
                    (self.nodes, self.used) = (nodes, now());
                    return Ok(());
                }
                Err(Fault::Own(e) | Fault::Gone(e)) => why = e,
                Err(Fault::Lie(e)) => why = e.into(),
            }
            nodes.remove(0);
        }
        Err(why)
    }

    /// Sorgt dafür, dass wir aus den Blöcken von `from` bis vor `end` alles aufgehoben haben, was zu `follow` gehört.
    fn trace_blocks(&mut self, node: &mut Remote, from: u64, end: u64, follow: &Follow) -> Result<(), Fault> {
        let trail = &mut self.trail;
        trail.line_up(node, from, (self.memory.height, self.memory.tip))?;
        let mut follow = follow.clone();
        for at in from..end {
            let id = trail.chain.get(&at).ok_or(Fault::Gone("Kette hat sich geändert".into()))?.id();
            if trail.blocks.get(&at).is_some_and(|seen| seen.id != id) {
                // Was auf einem ersetzten Block aufbaute, gilt nicht mehr.
                trail.blocks.split_off(&at);
            }
            if let Some(next) = trail.blocks.get(&at).and_then(|seen| seen.pass(&follow)) {
                follow = next;
                continue;
            }
            let block = trail.block(node, at)?;
            follow = trail.blocks.entry(at).or_insert_with(|| Seen::new(&block, id)).keep(block, &follow);
        }
        Ok(())
    }

    /// Eigenes Guthaben oder eines auf einer verfolgten Adresse.
    pub(super) fn any_utxo(&self, at: &OutPoint) -> Option<Utxo> {
        self.own_utxo(at).or_else(|| self.trail.utxo(at, (self.memory.height, self.memory.tip)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Params;

    fn chain(from: &Header, n: u64, nonce: u64) -> Vec<Header> {
        let mut all = vec![];
        let mut last = from.clone();
        for _ in 0..n {
            last = Header { prev: last.id(), height: last.height + 1, clock: last.clock + 1, nonce, ..last };
            all.push(last.clone());
        }
        all
    }

    /// Von einem Block bleibt nur, was zu unseren Kanälen gehört. Fragt danach jemand nach einem anderen, fällt auf, dass
    /// etwas fehlt.
    #[test]
    fn a_read_block_keeps_only_our_channels() {
        let at = |n: u8, index| OutPoint { txid: Hash([n; 32]), index };
        let tx = |inputs: Vec<OutPoint>, n: u64| Transaction { version: 1, height: n, inputs, outputs: vec![], unlocks: vec![] };
        let txs = vec![tx(vec![], 0), tx(vec![at(1, 0)], 1), tx(vec![at(2, 0)], 2), tx(vec![at(3, 0), at(4, 7)], 3)];
        let block = Block { header: Block::genesis(&Params::regtest()).header, txs };
        let follow = |at: OutPoint| Follow::new(&[&hex::encode(crate::coins::point_bytes(&at))]).unwrap();
        let mut seen = Seen::new(&block, Hash([0; 32]));
        assert!(seen.pass(&follow(at(9, 0))).is_some() && seen.pass(&follow(at(4, 6))).is_some(), "steht nicht darin");
        assert!(seen.pass(&follow(at(2, 0))).is_none());
        seen.keep(block.clone(), &follow(at(2, 0)));
        assert_eq!(seen.kept.keys().collect::<Vec<_>>(), [&2]);
        assert!(seen.pass(&follow(at(2, 0))).is_some());
        assert!(seen.pass(&follow(at(4, 7))).is_none(), "ein anderer Kanal, auch an zweiter Stelle");
        seen.keep(block, &follow(at(4, 7)));
        assert_eq!(seen.kept.keys().collect::<Vec<_>>(), [&2, &3]);
        assert!(seen.pass(&follow(at(4, 7))).is_some() && seen.pass(&follow(at(1, 0))).is_none());
    }

    /// Alte Blöcke fallen weg, aber nicht, solange noch jemand so weit zurück fragt.
    #[test]
    fn old_blocks_are_forgotten() {
        let mut t = Trail::default();
        let block = Block::genesis(&Params::regtest());
        (0..100).for_each(|n| _ = t.blocks.insert(n, Seen::new(&block, Hash([0; 32]))));
        t.forget(40);
        t.forget(60);
        assert_eq!((t.blocks.len(), t.blocks.first_key_value().map(|(n, _)| *n)), (60, Some(40)));
        t.lows.insert(40, 0);
        t.forget(60);
        assert_eq!(t.blocks.len(), 40);
    }

    /// Nur eine lückenlose Kette bis zur geprüften Spitze zählt.
    #[test]
    fn headers_must_lead_to_the_tip() {
        let genesis = Block::genesis(&Params::regtest()).header;
        let good = chain(&genesis, 9, 1);
        let tip = good[8].id();
        let mut t = Trail::default();
        assert!(!t.extend(1, good[..8].to_vec(), tip), "zu kurz");
        assert!(!t.extend(2, good.clone(), tip), "falsche Höhe");
        assert!(!t.extend(1, [&good[..3], &good[4..]].concat(), tip), "Lücke");
        assert!(!t.extend(1, vec![], tip));
        assert!(t.chain.is_empty());
        assert!(t.extend(1, good.clone(), tip));
        // Ein anderer Zweig passt erst ab der Gabelung.
        let other = chain(&good[4], 6, 2);
        let new = other[5].id();
        assert!(!t.extend(8, other[2..].to_vec(), new));
        assert_eq!(t.chain[&9].id(), tip, "Gescheitertes ändert nichts");
        assert!(t.extend(6, other, new));
        assert_eq!((t.chain[&11].id(), t.chain[&5].id()), (new, good[4].id()));
    }
}
