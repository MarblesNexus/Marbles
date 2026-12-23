//! Alle offenen Guthaben und ihr Fingerabdruck.
//!
//! Der Fingerabdruck ist ein binärer Baum, sortiert nach Besitzer. Er hängt nur vom
//! Inhalt ab, nicht von der Reihenfolge der Änderungen. Weil alle Guthaben einer
//! Adresse in einem Teilbaum liegen, kann eine Node beweisen, dass sie nichts
//! weggelassen hat.

use crate::codec::{DecodeError, Reader};
use crate::crypto::{Address, Hash, tagged_hash};
use crate::params::MAX_MONEY;
use crate::state::CoinReader;
use crate::types::{OUTPUT_SIZE, OutPoint, TxOutput};
use std::cell::RefCell;
use std::collections::HashMap;

/// Eine noch nicht ausgegebene Zahlung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utxo {
    pub output: TxOutput,
    pub height: u64,
    /// Stand der ruhigen Uhr nach seinem Block.
    pub clock: u64,
    pub coinbase: bool,
}

/// Besitzer (32 Bytes) und Fundstelle (32 Bytes). Beides gehasht, damit niemand
/// den Baum mit ausgesuchten Adressen gezielt tief machen kann.
type Key = [u8; 64];
const OWNER_BITS: u16 = 256;
/// Bytes eines Guthabens in einem Beweis.
pub(crate) const COIN_SIZE: usize = 36 + OUTPUT_SIZE + 17;

fn owner_key(address: &Address) -> [u8; 32] {
    tagged_hash("marbles/coin-owner", &[&address.to_bytes()]).0
}

fn bit(key: &[u8], i: u16) -> usize {
    usize::from(key[usize::from(i / 8)] >> (7 - i % 8) & 1)
}

fn first_difference(a: &Key, b: &Key) -> Option<u16> {
    let i = a.iter().zip(b).position(|(x, y)| x != y)?;
    Some(i as u16 * 8 + (a[i] ^ b[i]).leading_zeros() as u16)
}

#[derive(Clone, Copy)]
struct Leaf {
    owner: [u8; 32],
    at: OutPoint,
    hash: Hash,
}

impl Leaf {
    fn new(at: &OutPoint, utxo: &Utxo) -> Self {
        let mut leaf = Leaf { owner: owner_key(&utxo.output.to), at: *at, hash: Hash::default() };
        leaf.hash = tagged_hash(
            "marbles/coin",
            &[
                &leaf.key(),
                &utxo.output.amount.to_le_bytes(),
                &utxo.height.to_le_bytes(),
                &utxo.clock.to_le_bytes(),
                &[u8::from(utxo.coinbase)],
            ],
        );
        leaf
    }

    fn key(&self) -> Key {
        let point = tagged_hash("marbles/coin-point", &[&self.at.txid.0, &self.at.index.to_le_bytes()]);
        let mut key = [0; 64];
        key[..32].copy_from_slice(&self.owner);
        key[32..].copy_from_slice(&point.0);
        key
    }
}

/// Name eines inneren Knotens: das erste Bit, in dem sich seine beiden Seiten
/// unterscheiden, und alle Bits davor. Benachbarte Knoten liegen so auch auf der
/// Platte beieinander.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Place {
    bit: u16,
    prefix: Key,
}

impl Place {
    fn new(key: &Key, bit: u16) -> Self {
        let mut prefix = [0; 64];
        let (full, rest) = (usize::from(bit / 8), bit % 8);
        prefix[..full].copy_from_slice(&key[..full]);
        if rest > 0 {
            prefix[full] = key[full] & !(0xff >> rest);
        }
        Place { bit, prefix }
    }

    fn encode(&self) -> Vec<u8> {
        let mut b = self.prefix[..usize::from(self.bit.div_ceil(8))].to_vec();
        b.extend(self.bit.to_be_bytes());
        b
    }

    fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let bit = u16::from_le_bytes(r.array()?);
        let mut prefix = [0; 64];
        let len = usize::from(bit.div_ceil(8));
        prefix.get_mut(..len).ok_or(DecodeError)?.copy_from_slice(r.bytes(len)?);
        Ok(Place { bit, prefix })
    }
}

#[derive(Clone, Copy, Default)]
enum Link {
    #[default]
    Empty,
    Leaf(Leaf),
    /// Der Hash fehlt, wenn sich darunter etwas geändert hat.
    Inner(Place, Option<Hash>),
}

type Kids = [Link; 2];
/// Besuchte Knoten von der Wurzel abwärts.
type Path = Vec<(Place, Link, Kids)>;

fn inner_hash(bit: u16, l: &Hash, r: &Hash) -> Hash {
    tagged_hash("marbles/coins-node", &[&bit.to_le_bytes(), &l.0, &r.0])
}

impl Link {
    fn write(&self, b: &mut Vec<u8>) {
        match self {
            Link::Empty => b.push(0),
            Link::Leaf(leaf) => {
                b.push(1);
                b.extend(leaf.owner);
                b.extend(point_bytes(&leaf.at));
                b.extend(leaf.hash.0);
            }
            Link::Inner(place, hash) => {
                b.push(2);
                b.extend(place.bit.to_le_bytes());
                b.extend(&place.prefix[..usize::from(place.bit.div_ceil(8))]);
                b.extend(hash.expect("vor dem Speichern berechnet").0);
            }
        }
    }

    fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(match r.u8()? {
            0 => Link::Empty,
            1 => Link::Leaf(Leaf { owner: r.array()?, at: read_point(r)?, hash: Hash(r.array()?) }),
            2 => Link::Inner(Place::read(r)?, Some(Hash(r.array()?))),
            _ => return Err(DecodeError),
        })
    }
}

pub(crate) fn point_bytes(at: &OutPoint) -> [u8; 36] {
    let mut b = [0; 36];
    b[..32].copy_from_slice(&at.txid.0);
    b[32..].copy_from_slice(&at.index.to_le_bytes());
    b
}

pub(crate) fn read_point(r: &mut Reader) -> Result<OutPoint, DecodeError> {
    Ok(OutPoint { txid: Hash(r.array()?), index: r.u32()? })
}

impl Utxo {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut b = self.output.amount.to_le_bytes().to_vec();
        b.extend(self.output.to.to_bytes());
        b.extend(self.height.to_le_bytes());
        b.extend(self.clock.to_le_bytes());
        b.push(u8::from(self.coinbase));
        b
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let output = TxOutput::read(r)?;
        let (height, clock, coinbase) = (r.u64()?, r.u64()?, r.u8()?);
        // Nur 0 und 1: Jedes Guthaben hat genau eine Schreibweise.
        if coinbase > 1 { Err(DecodeError) } else { Ok(Utxo { output, height, clock, coinbase: coinbase == 1 }) }
    }
}

/// Alle Guthaben. Im Speicher liegt nur, was sich seit dem letzten Sichern geändert
/// hat, der Rest kommt von der Platte. Ohne `disk` bleibt alles im Speicher.
#[derive(Default)]
pub struct Coins {
    /// `None`: ausgegeben, auf der Platte aber noch vorhanden.
    map: HashMap<OutPoint, Option<Utxo>>,
    nodes: HashMap<Place, Option<Kids>>,
    root: Link,
    count: u64,
    total: u64,
    disk: Option<CoinReader>,
    /// Lesefehler der Platte. Er sagt nichts über Blöcke aus, deshalb darf danach
    /// niemand mehr aus einem fehlenden Guthaben etwas schließen.
    failure: RefCell<Option<String>>,
}

/// Beweis über ALLE Guthaben einer Adresse, auch dass es keine gibt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoinsProof {
    /// Inhalt des Teilbaums, in dem die Adresse liegen müsste.
    pub coins: Vec<(OutPoint, Utxo)>,
    /// Bitnummer und Nachbar-Hash, von der Wurzel abwärts.
    pub path: Vec<(u16, Hash)>,
}

impl Coins {
    /// Stand auf der Platte, `summary` stammt aus `summary()`.
    pub(crate) fn load(disk: CoinReader, summary: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(summary);
        let coins =
            Coins { count: r.u64()?, total: r.u64()?, root: Link::read(&mut r)?, disk: Some(disk), ..Self::default() };
        r.finish()?;
        Ok(coins)
    }

    /// Anzahl, Summe und Wurzel. Vorher muss `root` gerechnet haben.
    pub(crate) fn summary(&self) -> Vec<u8> {
        let mut b = self.count.to_le_bytes().to_vec();
        b.extend(self.total.to_le_bytes());
        self.root.write(&mut b);
        b
    }

    /// Änderungen seit dem letzten Sichern, `None` löscht.
    pub(crate) fn changed_coins(&self) -> impl Iterator<Item = ([u8; 36], Option<Vec<u8>>)> {
        self.map.iter().map(|(at, utxo)| (point_bytes(at), utxo.map(|u| u.encode())))
    }

    pub(crate) fn changed_nodes(&self) -> impl Iterator<Item = (Vec<u8>, Option<Vec<u8>>)> {
        self.nodes.iter().map(|(place, kids)| {
            let data = kids.map(|kids| {
                let mut b = vec![];
                kids.iter().for_each(|k| k.write(&mut b));
                b
            });
            (place.encode(), data)
        })
    }

    /// Alles ist gesichert, ab jetzt gilt der neue Stand der Platte.
    pub(crate) fn saved(&mut self, disk: CoinReader) {
        self.map = HashMap::new();
        self.nodes = HashMap::new();
        self.disk = Some(disk);
    }

    /// So viele Einträge warten auf das nächste Sichern.
    pub(crate) fn changes(&self) -> usize {
        self.map.len() + self.nodes.len()
    }

    /// Ist beim Lesen etwas schiefgegangen?
    pub fn failure(&self) -> Option<String> {
        self.failure.borrow().clone()
    }

    fn fail(&self, why: impl std::fmt::Display) {
        self.failure.borrow_mut().get_or_insert_with(|| format!("Guthaben nicht lesbar: {why}"));
    }

    pub fn get(&self, at: &OutPoint) -> Option<Utxo> {
        if let Some(known) = self.map.get(at) {
            return *known;
        }
        let read = |data: Vec<u8>| Utxo::read(&mut Reader::new(&data)).map_err(|e| e.to_string());
        self.disk.as_ref()?.coin(&point_bytes(at)).and_then(|d| d.map(read).transpose()).unwrap_or_else(|e| {
            self.fail(e);
            None
        })
    }

    fn kids(&self, place: &Place) -> Option<Kids> {
        let found = match self.nodes.get(place) {
            Some(known) => *known,
            None => self.disk.as_ref().and_then(|d| {
                let data = d.node(&place.encode()).map_err(|e| self.fail(e)).ok()??;
                let mut r = Reader::new(&data);
                Some([Link::read(&mut r).ok()?, Link::read(&mut r).ok()?])
            }),
        };
        if found.is_none() {
            self.fail("Knoten fehlt");
        }
        found
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Summe aller Guthaben.
    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn insert(&mut self, at: OutPoint, utxo: Utxo) {
        self.remove(&at);
        self.map.insert(at, Some(utxo));
        self.count += 1;
        self.total += utxo.output.amount;
        self.insert_leaf(Leaf::new(&at, &utxo));
    }

    pub fn remove(&mut self, at: &OutPoint) -> Option<Utxo> {
        let old = self.get(at)?;
        if self.disk.is_some() {
            self.map.insert(*at, None);
        } else {
            self.map.remove(at);
        }
        self.count -= 1;
        self.total -= old.output.amount;
        self.remove_leaf(&Leaf::new(at, &old).key());
        Some(old)
    }

    /// Weg von der Wurzel zu dem Blatt, das `key` am nächsten kommt.
    fn descend(&self, key: &Key) -> Option<(Path, Link)> {
        let (mut path, mut link) = (vec![], self.root);
        while let Link::Inner(place, _) = link {
            let kids = self.kids(&place)?;
            path.push((place, link, kids));
            link = kids[bit(key, place.bit)];
        }
        Some((path, link))
    }

    /// Hängt `link` unten an `path` und erneuert alle Knoten darüber.
    fn attach(&mut self, key: &Key, path: &[(Place, Link, Kids)], mut link: Link) {
        for (place, _, kids) in path.iter().rev() {
            let mut kids = *kids;
            kids[bit(key, place.bit)] = link;
            self.nodes.insert(*place, Some(kids));
            link = Link::Inner(*place, None);
        }
        self.root = link;
    }

    fn insert_leaf(&mut self, leaf: Leaf) {
        let key = leaf.key();
        let Some((path, end)) = self.descend(&key) else { return };
        let Link::Leaf(near) = end else {
            self.root = Link::Leaf(leaf);
            return;
        };
        let Some(split) = first_difference(&key, &near.key()) else {
            return self.attach(&key, &path, Link::Leaf(leaf));
        };
        // Der neue Knoten kommt vor den ersten, der erst später unterscheidet.
        let cut = path.partition_point(|(place, ..)| place.bit < split);
        let mut kids = [Link::Leaf(leaf); 2];
        kids[1 - bit(&key, split)] = path.get(cut).map_or(end, |(_, link, _)| *link);
        let place = Place::new(&key, split);
        self.nodes.insert(place, Some(kids));
        self.attach(&key, &path[..cut], Link::Inner(place, None));
    }

    fn remove_leaf(&mut self, key: &Key) {
        let Some((mut path, end)) = self.descend(key) else { return };
        if !matches!(end, Link::Leaf(leaf) if leaf.key() == *key) {
            return self.fail("Blatt fehlt");
        }
        let Some((place, _, kids)) = path.pop() else {
            self.root = Link::Empty;
            return;
        };
        if self.disk.is_some() {
            self.nodes.insert(place, None);
        } else {
            self.nodes.remove(&place);
        }
        self.attach(key, &path, kids[1 - bit(key, place.bit)]);
    }

    /// Fingerabdruck. Rechnet nur neu, was sich seit dem letzten Mal geändert hat.
    pub fn root(&mut self) -> Hash {
        let mut root = self.root;
        let hash = self.hash(&mut root);
        self.root = root;
        hash
    }

    fn hash(&mut self, link: &mut Link) -> Hash {
        match link {
            Link::Empty => Hash::default(),
            Link::Leaf(leaf) => leaf.hash,
            Link::Inner(_, Some(hash)) => *hash,
            Link::Inner(place, hash) => {
                let Some(mut kids) = self.kids(place) else { return Hash::default() };
                let [l, r] = [self.hash(&mut kids[0]), self.hash(&mut kids[1])];
                self.nodes.insert(*place, Some(kids));
                *hash.insert(inner_hash(place.bit, &l, &r))
            }
        }
    }

    /// Hört nach `max` Guthaben auf.
    fn collect(&self, link: &Link, max: usize, out: &mut Vec<(OutPoint, Utxo)>) {
        if out.len() >= max {
            return;
        }
        match link {
            Link::Empty => {}
            Link::Leaf(leaf) => match self.get(&leaf.at) {
                Some(utxo) => out.push((leaf.at, utxo)),
                None => self.fail("Guthaben fehlt"),
            },
            Link::Inner(place, _) => {
                self.kids(place).iter().flatten().for_each(|k| self.collect(k, max, out));
            }
        }
    }

    pub fn of(&self, address: Address) -> Vec<(OutPoint, Utxo)> {
        let owner = owner_key(&address);
        let mut link = self.root;
        while let Link::Inner(place, _) = link
            && place.bit < OWNER_BITS
        {
            let Some(kids) = self.kids(&place) else { return vec![] };
            link = kids[bit(&owner, place.bit)];
        }
        // Unter einem Teilbaum liegt nur ein Besitzer, das erspart fremdes Lesen.
        let mut found = vec![];
        match link {
            Link::Leaf(leaf) if leaf.owner != owner => {}
            Link::Inner(place, _) if place.prefix[..32] != owner => {}
            link => self.collect(&link, usize::MAX, &mut found),
        }
        found
    }

    /// `None`, wenn die Adresse mehr als `max` Guthaben hat.
    pub fn prove(&mut self, address: Address, max: usize) -> Option<CoinsProof> {
        let owner = owner_key(&address);
        self.root();
        let (mut path, mut link) = (vec![], self.root);
        while let Link::Inner(place, _) = link
            && place.bit < OWNER_BITS
        {
            let Some(mut kids) = self.kids(&place) else { break };
            let side = bit(&owner, place.bit);
            path.push((place.bit, self.hash(&mut kids[1 - side])));
            link = kids[side];
        }
        let mut coins = vec![];
        self.collect(&link, max.saturating_add(1), &mut coins);
        (coins.len() <= max).then_some(CoinsProof { coins, path })
    }
}

impl CoinsProof {
    pub(crate) fn write(&self, b: &mut Vec<u8>) {
        b.extend((self.coins.len() as u32).to_le_bytes());
        for (at, utxo) in &self.coins {
            b.extend(point_bytes(at));
            b.extend(utxo.encode());
        }
        b.extend((self.path.len() as u32).to_le_bytes());
        for (bit, side) in &self.path {
            b.extend(bit.to_le_bytes());
            b.extend(side.0);
        }
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let coins = (0..r.count(COIN_SIZE)?).map(|_| Ok((read_point(r)?, Utxo::read(r)?))).collect::<Result<_, _>>()?;
        let path = (0..r.count(34)?)
            .map(|_| Ok((u16::from_le_bytes(r.array()?), Hash(r.array()?))))
            .collect::<Result<_, _>>()?;
        Ok(CoinsProof { coins, path })
    }

    /// Prüft den Beweis und liefert die Guthaben der Adresse. `None` heißt gelogen.
    pub fn verify(&self, root: &Hash, address: Address) -> Option<Vec<(OutPoint, Utxo)>> {
        // Die Beträge hat ein Fremder geschrieben, ihre Summe könnte überlaufen.
        let sum = self.coins.iter().try_fold(0u64, |sum, (_, u)| sum.checked_add(u.output.amount));
        if sum.is_none_or(|sum| sum > MAX_MONEY) {
            return None;
        }
        let mut tree = Coins::default();
        for (at, utxo) in &self.coins {
            tree.insert(*at, *utxo);
        }
        let owner = owner_key(&address);
        let ordered = self.path.windows(2).all(|w| w[0].0 < w[1].0);
        if !ordered || self.path.last().is_some_and(|(b, _)| *b >= OWNER_BITS) {
            return None;
        }
        let mut at = tree.root();
        for (b, side) in self.path.iter().rev() {
            at = if bit(&owner, *b) == 0 { inner_hash(*b, &at, side) } else { inner_hash(*b, side, &at) };
        }
        // Ein ehrlicher Teilbaum gehört genau einer Adresse: der gesuchten oder,
        // wenn sie nichts besitzt, irgendeiner anderen.
        let first = self.coins.first().map(|(_, u)| u.output.to);
        let single = self.coins.iter().all(|(_, u)| Some(u.output.to) == first);
        let mut points: Vec<_> = self.coins.iter().map(|(p, _)| (p.txid, p.index)).collect();
        points.sort_unstable();
        points.dedup();
        if at != *root || !single || points.len() != self.coins.len() {
            return None;
        }
        Some(if first == Some(address) { self.coins.clone() } else { vec![] })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conditions::ADDRESS_VERSION;

    fn address(n: u64) -> Address {
        Address { version: ADDRESS_VERSION, hash: tagged_hash("test", &[&n.to_le_bytes()]).0 }
    }
    fn coin(n: u64, owners: u64) -> (OutPoint, Utxo) {
        let at = OutPoint { txid: tagged_hash("tx", &[&(n / 3).to_le_bytes()]), index: (n % 3) as u32 };
        (at, Utxo { output: TxOutput { amount: n + 1, to: address(n % owners) }, height: n, clock: n, coinbase: n.is_multiple_of(2) })
    }
    fn fresh(coins: impl Iterator<Item = (OutPoint, Utxo)>) -> Hash {
        let mut c = Coins::default();
        coins.for_each(|(p, u)| c.insert(p, u));
        c.root()
    }

    /// Zufällige Änderungen: Der laufend gepflegte Baum muss immer dem entsprechen,
    /// der aus demselben Inhalt frisch entsteht.
    #[test]
    fn root_depends_only_on_content() {
        let (mut c, mut x) = (Coins::default(), 1u64);
        let mut have = std::collections::BTreeMap::new();
        for step in 0..3000 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let n = (x >> 33) % 200;
            let (at, utxo) = coin(n, 40);
            if have.remove(&n).is_some() {
                assert_eq!(c.remove(&at), Some(utxo));
            } else {
                have.insert(n, ());
                c.insert(at, utxo);
            }
            if step % 7 == 0 {
                assert_eq!(c.root(), fresh(have.keys().rev().map(|n| coin(*n, 40))));
            }
        }
        for n in have.into_keys() {
            c.remove(&coin(n, 40).0);
        }
        assert_eq!((c.root(), c.len()), (Hash::default(), 0));
    }

    #[test]
    fn root_covers_every_field() {
        let base = coin(5, 40);
        let root = fresh([base].into_iter());
        let edits: [fn(&mut (OutPoint, Utxo)); 6] = [
            |c| c.0.index += 1,
            |c| c.0.txid.0[31] ^= 1,
            |c| c.1.output.amount += 1,
            |c| c.1.output.to.hash[0] ^= 1,
            |c| c.1.height += 1,
            |c| c.1.coinbase ^= true,
        ];
        for edit in edits {
            let mut other = base;
            edit(&mut other);
            assert_ne!(fresh([other].into_iter()), root);
        }
    }

    #[test]
    fn proofs_are_complete_and_cannot_hide_coins() {
        for total in [0, 1, 2, 3, 50, 400] {
            let mut c = Coins::default();
            (0..total).map(|n| coin(n, 40)).for_each(|(p, u)| c.insert(p, u));
            let root = c.root();
            for who in 0..60 {
                let a = address(who);
                let proof = c.prove(a, usize::MAX).unwrap();
                let mut data = vec![];
                proof.write(&mut data);
                assert_eq!(CoinsProof::read(&mut Reader::new(&data)), Ok(proof.clone()));
                let count = proof.coins.len();
                assert_eq!(c.prove(a, count), Some(proof.clone()));
                assert!(count == 0 || c.prove(a, count - 1).is_none());
                let mut got = proof.verify(&root, a).expect("ehrlicher Beweis");
                got.sort_by_key(|(_, u)| u.height);
                let want: Vec<_> = (0..total).filter(|n| n % 40 == who).map(|n| coin(n, 40)).collect();
                assert_eq!(got, want);

                for i in 0..proof.coins.len() {
                    let mut hidden = proof.clone();
                    hidden.coins.remove(i);
                    assert_eq!(hidden.verify(&root, a), None, "weggelassen");
                    let mut richer = proof.clone();
                    richer.coins[i].1.output.amount += 1;
                    assert_eq!(richer.verify(&root, a), None, "Betrag geändert");
                    let mut twice = proof.clone();
                    twice.coins.push(twice.coins[i]);
                    assert_eq!(twice.verify(&root, a), None, "doppelt gezeigt");
                }
                // Der Beweis einer anderen Adresse belegt nicht, dass wir nichts haben.
                if !want.is_empty() {
                    for other in (0..60).filter(|o| *o != who) {
                        let foreign = c.prove(address(other), usize::MAX).unwrap().verify(&root, a);
                        assert!(foreign.is_none_or(|f| !f.is_empty()), "Guthaben verschwiegen");
                    }
                }
            }
        }
    }
}
