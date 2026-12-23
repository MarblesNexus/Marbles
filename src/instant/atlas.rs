//! Wer ist Vermittler, und wer kommt zu wem?
//!
//! Die Nummer eines Vermittlers ist der Fingerabdruck eines Schlüssels aus seiner Wallet. Damit
//! beweist er zweierlei:
//!
//! - **Ausweis:** In jedem Kanal unterschreibt er dessen Adresse. In der stecken frische Schlüssel beider
//!   Seiten, deshalb lässt sich der Ausweis nirgendwo sonst vorzeigen.
//! - **Seite im Atlas:** eine unterschriebene Liste der Vermittler, mit denen er Kanäle hat. Ein Weg zwischen
//!   zweien zählt nur, wenn beide ihn nennen. Zu einem Vermittler, der ihn nicht kennt, kann also niemand
//!   einen Weg erfinden.
//!
//! Die Seiten reichen Vermittler untereinander weiter. Kunden bekommen nur, was dabei herauskommt.

use super::route::MAX_HOSTS;
use super::Bytes32;
use crate::codec::{DecodeError, Reader};
use crate::crypto::{Address, Hash, KeyPair, SCHEME_ML_DSA_65, key_sizes, tagged_hash, verify};
use crate::params::Params;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// So viele Nachbarn stehen auf einer Seite.
pub const MAX_NEAR: usize = 256;
/// So lange gilt eine Seite, in Sekunden, und so oft erneuern wir unsere.
const LIFETIME: u64 = 48 * 3600;
const RENEW: u64 = 12 * 3600;
/// So weit darf die Uhr eines anderen vorgehen.
const AHEAD: u64 = 3600;
/// Eine Seite ändert sich auf Dauer höchstens so oft, kurzzeitig öfter. Sonst beschäftigte einer mit
/// ständig neuen alle Vermittler der Welt.
const PACE: Duration = Duration::from_secs(60);
const OWN_BURST: u32 = 5;
/// Unterwegs kommen zwei manchmal dicht hintereinander an.
const BURST: u32 = 8;
/// So viele Seiten nehmen wir von einem Nachbarn, den wir selbst gewählt haben, und von einem Fremden.
/// Erfundene Vermittler füllen so nur seinen eigenen Teil.
const FROM_FRIEND: usize = 1_000;
const FROM_STRANGER: usize = 30;

fn number_of(key: &[u8]) -> Bytes32 {
    tagged_hash("marbles/host-number", &[key]).0
}

/// Unterschrift unter etwas, mit dem Schlüssel dazu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    key: Vec<u8>,
    sig: Vec<u8>,
}

impl Badge {
    fn new(key: &KeyPair, about: &Hash) -> Option<Self> {
        Some(Badge { key: key.public.clone(), sig: key.sign(about).ok()? })
    }

    /// Wer hat das unterschrieben?
    fn signer(&self, about: &Hash) -> Option<Bytes32> {
        verify(SCHEME_ML_DSA_65, &self.key, about, &self.sig).then(|| number_of(&self.key))
    }

    /// Worum es im Kanal mit dieser Adresse geht. `side`: 0 oder 1, von wem der Ausweis ist.
    fn channel(params: &Params, channel: &Address, side: usize) -> Hash {
        tagged_hash("marbles/host-badge", &[&params.network_id.to_le_bytes(), &channel.to_bytes(), &[side as u8]])
    }

    /// Nummer der Gegenseite, wenn sie sich damit im Kanal ausweist.
    pub fn number(&self, params: &Params, channel: &Address, side: usize) -> Option<Bytes32> {
        self.signer(&Self::channel(params, channel, side))
    }

    pub fn put(&self, b: &mut Vec<u8>) {
        b.extend(&self.key);
        b.extend(&self.sig);
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let (key, sig) = key_sizes(SCHEME_ML_DSA_65).expect("eigenes Verfahren");
        Ok(Badge { key: r.bytes(key)?.to_vec(), sig: r.bytes(sig)?.to_vec() })
    }
}

/// Mit wem ein Vermittler Kanäle hat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Zeit der Unterschrift. Die neuere Seite gilt.
    at: u64,
    /// Aufsteigend, keiner doppelt.
    near: Vec<Bytes32>,
    badge: Badge,
}

impl Page {
    fn about(params: &Params, at: u64, near: &[Bytes32]) -> Hash {
        tagged_hash("marbles/host-page", &[&params.network_id.to_le_bytes(), &at.to_le_bytes(), &near.concat()])
    }

    pub fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.at.to_le_bytes());
        b.extend((self.near.len() as u32).to_le_bytes());
        self.near.iter().for_each(|n| b.extend(n));
        self.badge.put(b);
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let at = r.u64()?;
        let count = Some(r.count(32)?).filter(|n| *n <= MAX_NEAR).ok_or(DecodeError)?;
        let near = (0..count).map(|_| r.array()).collect::<Result<Vec<Bytes32>, _>>()?;
        if !near.is_sorted_by(|a, b| a < b) {
            return Err(DecodeError);
        }
        Ok(Page { at, near, badge: Badge::read(r)? })
    }
}

impl Page {
    pub fn at(&self) -> u64 {
        self.at
    }

    pub fn number(&self) -> Bytes32 {
        number_of(&self.badge.key)
    }
}

/// Lässt etwas kurzzeitig `burst` Male zu, auf Dauer einmal je `every`.
#[derive(Default)]
pub struct Pace(Option<Instant>);

impl Pace {
    pub fn allows(&mut self, burst: u32, every: Duration) -> bool {
        let now = Instant::now();
        let used = self.0.filter(|t| *t > now).unwrap_or(now);
        if used > now + every * (burst - 1) {
            return false;
        }
        self.0 = Some(used + every);
        true
    }
}

struct Kept {
    page: Arc<Page>,
    /// Von welchem Nachbarn sie zuerst kam.
    by: Bytes32,
    pace: Pace,
}

pub struct Atlas {
    key: KeyPair,
    /// Unsere eigene Nummer.
    pub id: Bytes32,
    pages: BTreeMap<Bytes32, Kept>,
    own: Option<Arc<Page>>,
    pace: Pace,
    /// Zeit der neuesten eigenen Seite, die jemand kennt. Nach einem Neustart erfahren wir es von den anderen.
    heard: u64,
    /// Zählt jede Änderung.
    pub version: u64,
}

impl Atlas {
    pub fn new(key: KeyPair) -> Self {
        let id = number_of(&key.public);
        Atlas { key, id, pages: BTreeMap::new(), own: None, pace: Pace::default(), heard: 0, version: 0 }
    }

    /// Ausweis für diesen Kanal, in dem wir die Seite `side` sind.
    pub fn badge(&self, params: &Params, channel: &Address, side: usize) -> Option<Badge> {
        Badge::new(&self.key, &Badge::channel(params, channel, side))
    }

    /// Nimmt eine Seite von Nachbar `by` auf. `Ok(true)`: Sie ist neu und gilt.
    pub fn learn(&mut self, params: &Params, page: &Arc<Page>, by: Bytes32, is_friend: bool, now: u64) -> Result<bool, &'static str> {
        let number = page.number();
        if page.at > now + AHEAD || page.at + LIFETIME < now || self.pages.get(&number).is_some_and(|k| k.page.at >= page.at) {
            return Ok(false);
        }
        let most = if is_friend { FROM_FRIEND } else { FROM_STRANGER };
        let is_full = || self.pages.values().filter(|k| k.by == by).count() >= most;
        if number != self.id && !self.pages.contains_key(&number) && is_full() {
            return Ok(false);
        }
        if page.badge.signer(&Page::about(params, page.at, &page.near)).is_none() {
            return Err("Falsche Unterschrift auf einer Seite des Atlas");
        }
        if number == self.id {
            self.heard = self.heard.max(page.at);
            return Ok(false);
        }
        let kept = self.pages.entry(number).or_insert_with(|| Kept { page: page.clone(), by, pace: Pace::default() });
        if !kept.pace.allows(BURST, PACE) {
            return Ok(false);
        }
        kept.page = page.clone();
        self.version += 1;
        Ok(true)
    }

    /// Erneuert unsere Seite, wenn sich die Nachbarn geändert haben oder sie alt wird, und wirft weg, was
    /// abgelaufen ist.
    pub fn update(&mut self, params: &Params, near: &[Bytes32], now: u64) {
        let count = self.pages.len();
        self.pages.retain(|_, k| k.page.at + LIFETIME >= now);
        self.version += u64::from(self.pages.len() != count);
        let near: BTreeSet<_> = near.iter().take(MAX_NEAR).copied().collect();
        let near: Vec<_> = near.into_iter().collect();
        // Wer keine Nachbarn hat, braucht niemandem etwas zu sagen, außer sie halten ihn noch für einen.
        let is_good = self.own.as_ref().map_or(near.is_empty() && self.heard == 0, |p| p.near == near && p.at >= self.heard && p.at + RENEW > now);
        let old = self.own.as_ref().map_or(0, |p| p.at).max(self.heard);
        // Liefe unsere Uhr weit zurück, nähmen die anderen nichts Neues von uns an.
        let at = now.max(old + 1);
        if is_good || at > now + AHEAD || !self.pace.allows(OWN_BURST, PACE) {
            return;
        }
        if let Some(badge) = Badge::new(&self.key, &Page::about(params, at, &near)) {
            self.own = Some(Arc::new(Page { at, near, badge }));
            self.version += 1;
        }
    }

    /// Alle Seiten samt unserer, und von wem sie sind.
    pub fn pages(&self) -> impl Iterator<Item = (Bytes32, &Arc<Page>)> {
        self.own.iter().map(|p| (self.id, p)).chain(self.pages.iter().map(|(number, k)| (*number, &k.page)))
    }

    /// Was Nachbar `to` davon noch nicht hat, wenn er `has` schon kennt: Nummer und Zeit.
    pub fn news<'a>(&'a self, to: &'a Bytes32, has: &'a HashMap<Bytes32, u64>) -> impl Iterator<Item = (Bytes32, &'a Arc<Page>)> {
        self.pages().filter(move |(number, page)| number != to && has.get(number).is_none_or(|at| *at < page.at))
    }

    /// Wen erreicht Vermittler `from` ohne uns, und wie viele Schritte sind es?
    pub fn around(&self, from: &Bytes32) -> BTreeMap<Bytes32, u8> {
        let (mut found, mut edge) = (BTreeMap::from([(self.id, 0), (*from, 0)]), vec![*from]);
        for steps in 1..MAX_HOSTS {
            let mut next = vec![];
            for a in edge {
                for b in self.pages.get(&a).iter().flat_map(|k| &k.page.near) {
                    let both = || self.pages.get(b).is_some_and(|k| k.page.near.binary_search(&a).is_ok());
                    if !found.contains_key(b) && both() {
                        found.insert(*b, steps);
                        next.push(*b);
                    }
                }
            }
            edge = next;
        }
        found.retain(|_, steps| *steps > 0);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn atlas(n: u8) -> Atlas {
        Atlas::new(KeyPair::ml_dsa(&[n; 32]))
    }

    fn page(atlas: &Atlas, near: &[Bytes32], at: u64) -> Arc<Page> {
        let near: Vec<_> = near.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
        let badge = Badge::new(&atlas.key, &Page::about(&Params::regtest(), at, &near)).unwrap();
        Arc::new(Page { at, near, badge })
    }

    #[test]
    fn a_badge_works_in_one_channel_only() {
        let (params, host) = (Params::regtest(), atlas(1));
        let [here, there] = [1, 2].map(|n| Address { version: 1, hash: [n; 32] });
        let badge = host.badge(&params, &here, 1).unwrap();
        assert_eq!(badge.number(&params, &here, 1), Some(host.id));
        assert_eq!(badge.number(&params, &there, 1), None, "ein anderer Kanal");
        assert_eq!(badge.number(&params, &here, 0), None, "die andere Seite");
        assert_eq!(badge.number(&Params::testnet(), &here, 1), None, "ein anderes Netz");
        // Mit fremdem Schlüssel und eigener Unterschrift kommt niemand an dessen Nummer.
        let mut forged = atlas(2).badge(&params, &here, 1).unwrap();
        forged.key.clone_from(&badge.key);
        assert_eq!(forged.number(&params, &here, 1), None);
        let mut b = vec![];
        badge.put(&mut b);
        assert_eq!(Badge::read(&mut Reader::new(&b)), Ok(badge));
        assert!(Badge::read(&mut Reader::new(&b[1..])).is_err());
    }

    #[test]
    fn a_way_counts_only_if_both_ends_name_it() {
        let params = Params::regtest();
        let mut me = atlas(0);
        let [a, b, c, d, liar] = [1, 2, 3, 4, 5].map(atlas);
        let ours = me.id;
        let learn = |me: &mut Atlas, page: Arc<Page>| me.learn(&params, &page, a.id, true, NOW).unwrap();
        // wir - a - b - c - d, und ein Lügner, der sich neben d stellt.
        assert!(learn(&mut me, page(&a, &[ours, b.id, liar.id], NOW)));
        for p in [page(&b, &[a.id, c.id], NOW), page(&c, &[b.id, d.id], NOW), page(&d, &[c.id], NOW), page(&liar, &[a.id, d.id], NOW)] {
            assert!(learn(&mut me, p));
        }
        assert_eq!(me.around(&a.id), [(b.id, 1), (liar.id, 1), (c.id, 2), (d.id, 3)].into(), "d nicht über den Lügner");
        // Zurück über uns zählt nicht, und Unbekannte haben keine Nachbarn.
        assert_eq!(me.around(&b.id), [(a.id, 1), (c.id, 1), (liar.id, 2), (d.id, 2)].into());
        assert!(me.around(&[9; 32]).is_empty());
        // Nennt b den Weg nicht mehr, ist er zu.
        assert!(learn(&mut me, page(&b, &[a.id], NOW + 1)));
        assert_eq!(me.around(&a.id), [(b.id, 1), (liar.id, 1)].into());
    }

    #[test]
    fn only_fresh_and_genuine_pages_count() {
        let params = Params::regtest();
        let (mut me, a, by) = (atlas(0), atlas(1), [7; 32]);
        let good = page(&a, &[me.id], NOW);
        let mut b = vec![];
        good.put(&mut b);
        assert_eq!(Page::read(&mut Reader::new(&b)), Ok((*good).clone()));
        let forged = Arc::new(Page { near: vec![[3; 32]], ..(*good).clone() });
        assert!(me.learn(&params, &forged, by, true, NOW).is_err());
        assert!(me.learn(&Params::testnet(), &good, by, true, NOW).is_err(), "ein anderes Netz");
        assert_eq!(me.learn(&params, &good, by, true, NOW), Ok(true));
        assert_eq!(me.learn(&params, &good, by, true, NOW), Ok(false), "schon bekannt");
        assert_eq!(me.learn(&params, &page(&a, &[], NOW - 1), by, true, NOW), Ok(false), "älter");
        assert_eq!(me.learn(&params, &page(&a, &[], NOW + AHEAD + 1), by, true, NOW), Ok(false), "aus der Zukunft");
        // Ständig neue bremsen wir, und irgendwann läuft jede ab.
        let taken = (1..100).filter(|n| me.learn(&params, &page(&a, &[], NOW + n), by, true, NOW).unwrap()).count();
        assert_eq!(taken, BURST as usize - 1);
        me.update(&params, &[], NOW + 2 * LIFETIME);
        assert_eq!(me.pages().count(), 0);
        // Unsortiert oder doppelt gilt nicht.
        let mut b = vec![];
        Page { near: vec![[3; 32], [3; 32]], ..(*good).clone() }.put(&mut b);
        assert!(Page::read(&mut Reader::new(&b)).is_err());
    }

    #[test]
    fn invented_hosts_fill_only_their_own_share() {
        let params = Params::regtest();
        let (mut me, liar, friend) = (atlas(0), [7; 32], [8; 32]);
        let taken = (10..10 + FROM_STRANGER as u8 + 5).filter(|n| me.learn(&params, &page(&atlas(*n), &[liar], NOW), liar, false, NOW).unwrap()).count();
        assert_eq!(taken, FROM_STRANGER);
        assert_eq!(me.learn(&params, &page(&atlas(1), &[], NOW), friend, false, NOW), Ok(true));
        assert_eq!(me.learn(&params, &page(&atlas(10), &[], NOW + 1), liar, false, NOW), Ok(true), "Bekanntes darf neuer werden");
    }

    #[test]
    fn our_own_page_stays_current() {
        let params = Params::regtest();
        let near = [[1; 32], [2; 32]];
        let at = |me: &mut Atlas, near: &[Bytes32], now| {
            me.update(&params, near, now);
            me.own.as_ref().map(|p| p.at)
        };
        let mut me = atlas(0);
        assert_eq!(at(&mut me, &[], NOW), None, "noch niemand da");
        assert_eq!((at(&mut me, &near, NOW), at(&mut me, &near, NOW + 5)), (Some(NOW), Some(NOW)));
        assert_eq!(at(&mut me, &near, NOW + RENEW), Some(NOW + RENEW), "wird erneuert");
        assert_eq!(at(&mut me, &[], NOW + RENEW), Some(NOW + RENEW + 1), "der letzte ging, also neuer als die vorige");
        // Nach einem Neustart kennen die anderen noch eine neuere von uns.
        let mut again = atlas(0);
        assert_eq!(at(&mut again, &near, NOW), Some(NOW));
        let last = me.own.clone().unwrap();
        assert_eq!(again.learn(&params, &last, [1; 32], true, NOW + RENEW), Ok(false));
        assert_eq!(at(&mut again, &near, NOW + RENEW), Some(NOW + RENEW + 2));
    }

    #[test]
    fn neighbors_hear_everything_once() {
        let params = Params::regtest();
        let (mut me, a, b) = (atlas(0), atlas(1), atlas(2));
        me.update(&params, &[a.id, b.id], NOW);
        for host in [&a, &b] {
            me.learn(&params, &page(host, &[me.id], NOW), host.id, true, NOW).unwrap();
        }
        let mut has = HashMap::new();
        let news: Vec<_> = me.news(&a.id, &has).map(|(number, page)| (number, page.at())).collect();
        assert_eq!(news, [(me.id, NOW), (b.id, NOW)]);
        has.extend(news);
        assert_eq!(me.news(&a.id, &has).count(), 0);
        me.learn(&params, &page(&b, &[], NOW + 1), b.id, true, NOW).unwrap();
        assert_eq!(me.news(&a.id, &has).count(), 1);
    }
}
