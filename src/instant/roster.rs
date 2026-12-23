//! Alle Kanäle, und wie man einen darunter findet, ohne jeden anzusehen.
//!
//! Ein großer Vermittler hat Zehntausende, und in jeder Runde sind nur wenige davon beschäftigt. `Roster`
//! merkt sich, wo welcher Kanal steht und welche seit der letzten Runde jemand verändern konnte. Nur die sieht sich
//! `Round` an und weiß danach, wo gerade etwas los ist.

use super::route::Hint;
use super::{Bytes32, Entry, on_all_cores};
use crate::crypto::Hash;
use sha2::Sha256;
use std::collections::{BTreeSet, HashMap};
use std::ops::{Deref, DerefMut, Index, IndexMut};

/// Wer wissen will, was sich seit dem letzten Mal geändert haben kann.
#[derive(Clone, Copy)]
pub(super) enum Reader {
    Round,
    Store,
}

/// Was seitdem jemand zum Ändern in der Hand hatte.
#[derive(Default)]
struct Touched {
    all: bool,
    list: Vec<usize>,
    /// Steht der Platz schon in `list`?
    noted: Vec<bool>,
}

impl Touched {
    fn note(&mut self, i: usize) {
        if self.noted.len() <= i {
            self.noted.resize(i + 1, false);
        }
        if !std::mem::replace(&mut self.noted[i], true) {
            self.list.push(i);
        }
    }

    fn take(&mut self, count: usize) -> Vec<usize> {
        let mut list = std::mem::take(&mut self.list);
        list.iter().for_each(|i| self.noted[*i] = false);
        if std::mem::take(&mut self.all) {
            return (0..count).collect();
        }
        list.sort_unstable();
        list
    }
}

#[derive(Default)]
pub(super) struct Roster {
    list: Vec<Entry>,
    /// Geheimnis der Leitung, und das des Kanals, der dazugehört.
    secrets: HashMap<Bytes32, usize>,
    nexts: HashMap<Bytes32, usize>,
    /// Tür, an der sich der andere meldet.
    doors: HashMap<Bytes32, usize>,
    /// Zum schnellen Durchprobieren, siehe `recipients`.
    trails: Vec<(Sha256, Bytes32)>,
    /// Nummer der Verbindung. Kann veraltet sein, deshalb wird jeder Fund geprüft.
    links: HashMap<u64, usize>,
    /// Zählt, wie oft sich Plätze verschoben haben.
    pub moved: u64,
    /// Für jeden `Reader`.
    touched: [Touched; 2],
}

impl Deref for Roster {
    type Target = [Entry];

    fn deref(&self) -> &[Entry] {
        &self.list
    }
}

impl DerefMut for Roster {
    /// Wer alle zugleich bekommt, kann alle ändern.
    fn deref_mut(&mut self) -> &mut [Entry] {
        #[cfg(test)]
        tests::WHOLE.set(tests::WHOLE.get() + 1);
        self.touched.iter_mut().for_each(|t| t.all = true);
        &mut self.list
    }
}

impl Index<usize> for Roster {
    type Output = Entry;

    fn index(&self, i: usize) -> &Entry {
        &self.list[i]
    }
}

impl IndexMut<usize> for Roster {
    fn index_mut(&mut self, i: usize) -> &mut Entry {
        self.touched.iter_mut().for_each(|t| t.note(i));
        &mut self.list[i]
    }
}

impl From<Vec<Entry>> for Roster {
    fn from(list: Vec<Entry>) -> Self {
        let trails = list.iter().map(|e| (Hint::trail(&e.secret), e.secret)).collect();
        let mut roster = Roster { list, trails, ..Self::default() };
        roster.sort();
        roster
    }
}

impl Roster {
    fn sort(&mut self) {
        self.moved += 1;
        self.touched.iter_mut().for_each(|t| t.all = true);
        self.links.clear();
        // Rückwärts: Bei gleichen gilt der erste.
        let places = |of: fn(&Entry) -> Bytes32| self.list.iter().enumerate().rev().map(|(i, e)| (of(e), i)).collect();
        (self.secrets, self.nexts, self.doors) = (places(|e| e.secret), places(|e| e.next), places(|e| e.door));
    }

    pub fn push(&mut self, e: Entry) {
        let i = self.list.len();
        self.secrets.entry(e.secret).or_insert(i);
        self.nexts.entry(e.next).or_insert(i);
        self.doors.entry(e.door).or_insert(i);
        self.trails.push((Hint::trail(&e.secret), e.secret));
        self.touched.iter_mut().for_each(|t| t.note(i));
        self.list.push(e);
    }

    pub fn remove(&mut self, i: usize) -> Entry {
        let e = self.list.remove(i);
        self.trails.remove(i);
        self.sort();
        e
    }

    pub fn retain(&mut self, keep: impl FnMut(&Entry) -> bool) {
        let count = self.list.len();
        self.list.retain(keep);
        if self.list.len() != count {
            self.trails = self.list.iter().map(|e| (Hint::trail(&e.secret), e.secret)).collect();
            self.sort();
        }
    }

    pub fn by_door(&self, door: &Bytes32) -> Option<usize> {
        self.doors.get(door).copied()
    }

    /// Kanal mit diesem Geheimnis.
    pub fn find(&self, secret: &Bytes32) -> Option<usize> {
        self.secrets.get(secret).copied()
    }

    /// Kanal, zu dem der mit diesem Geheimnis gehört.
    pub fn parent(&self, secret: &Bytes32) -> Option<usize> {
        self.nexts.get(secret).copied()
    }

    /// Für wen sind diese Zahlungen? Der Empfänger nennt statt seines Kanals eine Zahl, die nur wir ihm zuordnen
    /// können, und dazu müssen wir jeden Kanal durchprobieren. Deshalb alle zusammen und auf allen Kernen.
    /// Hinein Hash und Zahl, heraus Zahl und Geheimnis der Leitung.
    pub fn recipients(&self, wanted: &[(Hash, Bytes32)]) -> Vec<(Bytes32, Bytes32)> {
        if wanted.is_empty() {
            return vec![];
        }
        // So viele Versuche lohnen einen eigenen Kern.
        let part = (4_000 / wanted.len()).max(100);
        let search = |part: &[(Sha256, Bytes32)]| {
            let fits = |(trail, secret): &(Sha256, Bytes32)| wanted.iter().filter(|(hash, alias)| Hint::follow(trail, hash) == *alias).map(|(_, alias)| (*alias, *secret)).collect::<Vec<_>>();
            part.iter().flat_map(fits).collect::<Vec<_>>()
        };
        on_all_cores(self.trails.chunks(part).collect(), search).concat()
    }

    /// Über welchen Kanal kam das? Verbindungen kommen und gehen, deshalb wird nachgesehen.
    pub fn by_link(&mut self, number: u64) -> Option<usize> {
        let fits = |e: &Entry| e.link.as_ref().is_some_and(|l| l.number == number);
        if let Some(i) = self.links.get(&number).filter(|i| self.list.get(**i).is_some_and(fits)) {
            return Some(*i);
        }
        let i = self.list.iter().position(fits);
        if self.links.len() > 2 * self.list.len() + 100 {
            self.links.clear();
        }
        self.links.extend(i.map(|i| (number, i)));
        i
    }

    /// Was sich geändert haben kann, seit derselbe zuletzt fragte, aufsteigend.
    pub fn touched(&mut self, reader: Reader) -> Vec<usize> {
        self.touched[reader as usize].take(self.list.len())
    }

    /// Was sich geändert haben kann, seit die Runde begann. `None`: womöglich alles.
    fn new_since_round(&self) -> Option<&[usize]> {
        let touched = &self.touched[Reader::Round as usize];
        (!touched.all).then_some(&touched.list)
    }

    /// Mehrere Kanäle zugleich zum Bearbeiten. `which` muss aufsteigen.
    pub fn pick(&mut self, which: &[usize]) -> Vec<(usize, &mut Entry)> {
        self.touched.iter_mut().for_each(|t| which.iter().for_each(|i| t.note(*i)));
        self.pick_quietly(which)
    }

    /// Wie `pick`, nur erfährt es niemand. Nur für Änderungen, nach denen nichts zu tun ist.
    pub fn pick_quietly(&mut self, which: &[usize]) -> Vec<(usize, &mut Entry)> {
        let (mut rest, mut next) = (self.list.iter_mut(), 0);
        let mut found = vec![];
        for i in which {
            debug_assert!(*i >= next);
            found.extend(rest.nth(i - next).map(|e| (*i, e)));
            next = i + 1;
        }
        found
    }
}

/// Was in dieser Runde los ist.
#[derive(Default)]
pub(super) struct Round {
    /// Kanäle mit laufenden Zahlungen, Wünschen oder Geheimcodes.
    pub busy: Vec<usize>,
    /// Bei denen sich seit der letzten Runde etwas geändert haben kann.
    pub fresh: Vec<usize>,
    /// Wo ist diese Zahlung gerade gesperrt oder vorgemerkt?
    seen: HashMap<Hash, Vec<usize>>,
    /// Alle bekannten Geheimcodes.
    codes: HashMap<Hash, Bytes32>,
    /// So viele Zahlungen reichen wir gerade weiter.
    pub passing: usize,
    /// Kanäle zu anderen Vermittlern, die sich ausgewiesen haben.
    guides: BTreeSet<usize>,
    /// Unsere Plätze bei anderen Vermittlern.
    pub guests: BTreeSet<usize>,
    /// Wen wir selbst anrufen.
    pub callers: BTreeSet<usize>,
    /// Wer auf unsere anderen Kanäle aufpasst.
    pub guards: BTreeSet<usize>,
    /// Zum Räumungscode, den wir noch nicht kennen, der Platz des Kunden. Kann veraltet sein.
    seats: HashMap<Hash, usize>,
    /// Dafür standen die Kanäle so, siehe `Roster::moved`.
    moved: u64,
}

fn put(set: &mut BTreeSet<usize>, i: usize, belongs: bool) {
    if belongs {
        set.insert(i);
    } else {
        set.remove(&i);
    }
}

impl Round {
    /// Die Runde nach dieser.
    pub fn next(self, roster: &mut Roster) -> Self {
        let fresh = roster.touched(Reader::Round);
        let mut round = if self.moved == roster.moved { self } else { Round { moved: roster.moved, ..Round::default() } };
        (round.passing, round.codes, round.seen) = (0, HashMap::new(), HashMap::new());
        fresh.iter().for_each(|i| round.sort_in(*i, &roster[*i]));
        let mut maybe = [&std::mem::take(&mut round.busy)[..], &fresh].concat();
        maybe.sort_unstable();
        maybe.dedup();
        maybe.into_iter().for_each(|i| round.look_at(i, &roster[i]));
        round.fresh = fresh;
        round
    }

    /// Wozu gehört dieser Kanal?
    fn sort_in(&mut self, i: usize, e: &Entry) {
        let code = e.channel.as_ref().and_then(|c| Some((c.code()?, c)));
        put(&mut self.guides, i, e.host.is_some() && e.channel.is_some());
        put(&mut self.guests, i, code.is_some_and(|(_, c)| c.me() == 1));
        put(&mut self.callers, i, e.peer.is_some());
        put(&mut self.guards, i, e.guards);
        if let Some((code, _)) = code.filter(|(_, c)| c.me() == 0 && !e.closed && !c.is_cleared()) {
            self.seats.insert(code, i);
        }
    }

    /// Ist darin gerade etwas los?
    fn look_at(&mut self, i: usize, e: &Entry) {
        let codes = e.channel.as_ref().map(|c| c.secrets());
        if e.tasks.is_empty() && e.wishes.is_empty() && !e.passing && codes.is_none_or(|c| c.is_empty()) && e.locks().next().is_none() {
            return;
        }
        self.busy.push(i);
        self.passing += e.passed();
        self.codes.extend(codes.into_iter().flatten());
        for hash in e.locks().map(|l| l.hash).chain(e.wishes.iter().filter_map(|w| w.hash())) {
            self.notes(hash, i);
        }
    }

    fn notes(&mut self, hash: Hash, i: usize) {
        let at = self.seen.entry(hash).or_default();
        if !at.contains(&i) {
            at.push(i);
        }
    }

    /// Diese Zahlung soll jetzt auch durch Kanal `i`.
    pub fn enters(&mut self, hash: Hash, i: usize) {
        self.notes(hash, i);
        if !self.busy.contains(&i) {
            self.busy.push(i);
        }
    }

    pub fn learns(&mut self, hash: Hash, code: Bytes32) {
        self.codes.insert(hash, code);
    }

    pub fn code(&self, hash: &Hash) -> Option<Bytes32> {
        self.codes.get(hash).copied()
    }

    /// Ist diese Zahlung irgendwo, nur nicht in Kanal `i`?
    pub fn elsewhere(&self, hash: &Hash, i: usize) -> bool {
        self.seen.get(hash).is_some_and(|at| at.iter().any(|j| *j != i))
    }

    pub fn guides(&self, roster: &Roster) -> Vec<usize> {
        if self.moved == roster.moved { self.guides.iter().copied().collect() } else { (0..roster.len()).collect() }
    }

    /// Platz, zu dem dieser Räumungscode gehört.
    pub fn seat(&self, roster: &Roster, hash: &Hash) -> Option<usize> {
        let fits = |e: &Entry| !e.closed && e.channel.as_ref().is_some_and(|c| c.me() == 0 && c.code() == Some(*hash) && !c.is_cleared());
        let Some(new) = roster.new_since_round().filter(|_| self.moved == roster.moved) else { return roster.iter().position(fits) };
        // Vielleicht wurde der Platz erst nach Beginn der Runde fertig.
        self.seats.get(hash).into_iter().chain(new).copied().find(|i| fits(&roster[*i]))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::crypto::{Address, sha256};
    use std::cell::Cell;

    thread_local! {
        /// So oft hatte in diesem Thread jemand alle Kanäle zugleich in der Hand.
        pub static WHOLE: Cell<u64> = const { Cell::new(0) };
    }

    fn entry(n: u32) -> Entry {
        Entry::new(sha256(&n.to_le_bytes()).0, [0; 32], Address { version: 1, hash: [0; 32] }, None, 0)
    }

    #[test]
    fn everyone_is_found_after_every_change() {
        let mut roster = Roster::from((0..5).map(entry).collect::<Vec<_>>());
        (5..10).for_each(|n| roster.push(entry(n)));
        let check = |roster: &Roster, there: &[u32]| {
            for n in 0..10 {
                let (e, at) = (entry(n), there.iter().position(|t| *t == n));
                assert_eq!((roster.find(&e.secret), roster.parent(&e.next), roster.by_door(&e.door)), (at, at, at), "{n}");
                let hash = sha256(b"pay");
                let alias = Hint::alias(&e.secret, &hash);
                let found = roster.recipients(&[(hash, [1; 32]), (hash, alias), (sha256(b"other"), alias)]);
                assert_eq!(found, at.map(|_| (alias, e.secret)).into_iter().collect::<Vec<_>>());
            }
        };
        check(&roster, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(roster.remove(3).secret, entry(3).secret);
        check(&roster, &[0, 1, 2, 4, 5, 6, 7, 8, 9]);
        let last = entry(9).secret;
        roster.retain(|e| e.secret != last);
        roster.remove(0);
        roster.push(entry(3));
        check(&roster, &[1, 2, 4, 5, 6, 7, 8, 3]);
        let picked: Vec<_> = roster.pick(&[0, 3, 7]).into_iter().map(|(i, e)| (i, e.secret)).collect();
        assert_eq!(picked, [(0, entry(1).secret), (3, entry(5).secret), (7, entry(3).secret)]);
    }

    /// Übersieht die Runde eine Änderung, bliebe Geld liegen.
    #[test]
    fn whatever_could_have_changed_is_looked_at() {
        let mut roster = Roster::from((0..6).map(entry).collect::<Vec<_>>());
        let both = |roster: &mut Roster| [Reader::Round, Reader::Store].map(|r| roster.touched(r));
        let twice = |list: &[usize]| [list.to_vec(), list.to_vec()];
        assert_eq!(both(&mut roster), twice(&[0, 1, 2, 3, 4, 5]), "am Anfang alle");
        assert_eq!(both(&mut roster), twice(&[]));
        assert!(roster[1].wishes.is_empty() && roster.iter().all(|e| e.wishes.is_empty()), "nur gelesen");
        assert_eq!(both(&mut roster), twice(&[]));
        roster[4].met = true;
        roster[2].met = true;
        roster[4].met = false;
        assert_eq!(roster.touched(Reader::Store), [2, 4]);
        roster.pick(&[1, 2]);
        assert_eq!(both(&mut roster), [vec![1, 2, 4], vec![1, 2]], "jeder erfährt es für sich");
        roster.pick_quietly(&[3]);
        roster.push(entry(6));
        assert_eq!(both(&mut roster), twice(&[6]));
        roster.iter_mut().for_each(|e| e.met = true);
        assert_eq!(both(&mut roster), twice(&[0, 1, 2, 3, 4, 5, 6]));
        roster[5].met = true;
        roster.remove(0);
        assert_eq!(both(&mut roster), twice(&[0, 1, 2, 3, 4, 5]), "danach stehen alle anders");
        assert_eq!(both(&mut roster), twice(&[]));
    }

    #[test]
    fn a_round_remembers_who_is_busy() {
        let mut roster = Roster::from((0..5).map(entry).collect::<Vec<_>>());
        let mut round = Round::default().next(&mut roster);
        assert!(round.busy.is_empty() && round.fresh.len() == 5);
        roster[3].wishes.push_back(super::super::Wish::Close);
        round = round.next(&mut roster);
        assert_eq!((&round.busy[..], &round.fresh[..]), (&[3][..], &[3][..]));
        round.enters(sha256(b"pay"), 1);
        assert_eq!(round.busy, [3, 1]);
        // Niemand hat ihn angefasst, aber sein Wunsch steht noch da. Der andere hat doch keinen.
        round = round.next(&mut roster);
        assert_eq!((&round.busy[..], &round.fresh[..]), (&[3][..], &[][..]));
        assert!(!round.elsewhere(&sha256(b"pay"), 3));
        roster.remove(0);
        round = round.next(&mut roster);
        assert_eq!((&round.busy[..], round.fresh.len()), (&[2][..], 4));
        roster[2].wishes.clear();
        assert!(round.next(&mut roster).busy.is_empty());
    }

    /// Dieselbe Zahl, egal ob mit oder ohne Vorarbeit gerechnet, und für jede Zahlung eine andere.
    #[test]
    fn a_trail_leads_to_the_alias() {
        let (link, a, b) = ([7; 32], sha256(b"a"), sha256(b"b"));
        assert_eq!(Hint::alias(&link, &a), crate::crypto::tagged_hash("marbles/alias", &[&link, &[0; 18], &a.0]).0);
        assert_ne!(Hint::alias(&link, &a), Hint::alias(&link, &b));
    }

    #[test]
    fn all_cores_keep_the_order() {
        for count in [0, 1, 2, 1000] {
            assert_eq!(on_all_cores((0..count).collect(), |n: u32| n * 2), (0..count).map(|n| n * 2).collect::<Vec<_>>());
        }
    }
}
