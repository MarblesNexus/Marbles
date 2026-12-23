//! Wächter: passen auf fremde Kanäle auf, während deren Besitzer offline sind.
//!
//! Der Besitzer schickt nach jeder Zahlung den neuesten Stand, verschlüsselt mit einem
//! Schlüssel aus dem Merkmal des Kanals: der Einzahlung, in einer Gruppe seiner Kennung. Lesen
//! kann ihn der Wächter erst, wenn jemand einen Stand einreicht, denn erst dann steht das in der
//! Kette.
//! Ist der eingereichte älter, ersetzt er ihn durch den neuesten. Umlenken kann er nichts.
//!
//! Beim Verbinden zeigt er, was er hat. So merkt auch der Besitzer, wenn seine eigene Datei
//! veraltet ist, selbst wenn die Gegenseite es ihm verschweigt.

use super::vault::Vault;
use super::{Entry, Fatal, LOOK_BACK, Packet, Run};
use crate::channel::Guard;
use crate::codec::Reader;
use crate::coins::point_bytes;
use crate::conditions::state_in;
use crate::crypto::{Hash, tagged_hash};
use crate::signer::read_tx;
use crate::types::OutPoint;
use crate::wallet::Funds;
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub type Place = [u8; 16];

/// So viele Kanäle bewachen wir je Verbindung.
pub const MAX_WATCHED: usize = 20;
/// Zwei Unterschriften, die Aufteilung und Verschlüsselung passen hinein.
pub const MAX_BLOB: usize = 22_000;
/// Höchstens so oft geht ein neuer Stand hinaus, sonst bremste er das Bezahlen.
const PUSH: Duration = Duration::from_secs(1);

/// Woran der Wächter einen Kanal erkennt. Verrät nicht, um welchen es geht.
fn place(mark: &[u8]) -> Place {
    tagged_hash("marbles/watch-place", &[mark]).0[..16].try_into().expect("16 Bytes")
}

fn cipher(mark: &[u8]) -> XChaCha20Poly1305 {
    let key = tagged_hash("marbles/watch-key", &[mark]);
    XChaCha20Poly1305::new_from_slice(&key.0).expect("32 Bytes")
}

fn hide(mark: &[u8], guard: &Guard) -> Result<Vec<u8>, String> {
    let mut nonce = [0; 24];
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let sealed = cipher(mark).encrypt(&nonce.into(), &guard.encode()[..]).map_err(|_| "Verschlüsselung fehlgeschlagen")?;
    Ok([&nonce[..], &sealed].concat())
}

fn reveal(mark: &[u8], blob: &[u8]) -> Option<Guard> {
    let (nonce, sealed) = blob.split_first_chunk::<24>()?;
    let raw = cipher(mark).decrypt(nonce.into(), sealed).ok()?;
    let mut r = Reader::new(&raw);
    let guard = Guard::read(&mut r).ok()?;
    r.finish().ok().map(|()| guard)
}

/// Ein bewachter Kanal. Liegt auf der Platte.
pub struct Watched {
    /// Verbindung, über die er kam.
    owner: String,
    place: Place,
    blob: Vec<u8>,
    /// Ab hier in der Kette suchen.
    from: u64,
    /// Eingereichte Stände, die gerade in der Kette stehen, und wie die ruhige Uhr beim ersten Hinsehen stand.
    shown: Vec<(OutPoint, u64)>,
}

impl Watched {
    fn record(&self) -> String {
        format!("{}-{}.watched", self.owner, hex::encode(self.place))
    }

    fn save(&self, vault: &mut Vault) {
        vault.put(&self.record(), [&self.from.to_le_bytes()[..], &self.blob].concat());
    }
}

/// Alle bewachten Kanäle. Ein großer Vermittler hat sehr viele, und ihre Besitzer melden sich ständig mit einem
/// neuen Stand. Deshalb findet man sie nach Besitzer und nach Kanal, ohne alle durchzugehen.
#[derive(Default)]
pub struct Watchlist {
    owners: HashMap<String, Vec<Watched>>,
    /// Zu einem Kanal können es mehrere sein: Seine Kennung kann sich jeder abschreiben.
    places: HashMap<Place, Vec<String>>,
}

impl Watchlist {
    fn of(&self, owner: &str) -> &[Watched] {
        self.owners.get(owner).map_or(&[], |of| of)
    }

    fn at<'a>(&'a self, place: &'a Place) -> impl Iterator<Item = &'a Watched> {
        self.places.get(place).into_iter().flatten().filter_map(|owner| self.get(owner, place))
    }

    fn get(&self, owner: &str, place: &Place) -> Option<&Watched> {
        self.of(owner).iter().find(|w| w.place == *place)
    }

    fn get_mut(&mut self, owner: &str, place: &Place) -> Option<&mut Watched> {
        self.owners.get_mut(owner)?.iter_mut().find(|w| w.place == *place)
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Watched> {
        self.owners.values_mut().flatten()
    }

    fn put(&mut self, new: Watched) {
        self.remove(&new.owner, &new.place);
        self.places.entry(new.place).or_default().push(new.owner.clone());
        self.owners.entry(new.owner.clone()).or_default().push(new);
    }

    fn remove(&mut self, owner: &str, place: &Place) -> Option<Watched> {
        let of = self.owners.get_mut(owner)?;
        let gone = of.swap_remove(of.iter().position(|w| w.place == *place)?);
        if of.is_empty() {
            self.owners.remove(owner);
        }
        if let Some(at) = self.places.get_mut(place) {
            at.retain(|o| o != owner);
            if at.is_empty() {
                self.places.remove(place);
            }
        }
        Some(gone)
    }
}

pub fn load(vault: &Vault) -> Result<Watchlist, String> {
    let read = |name: &str, data: &[u8]| {
        let (owner, place) = name.split_once('-')?;
        let place = hex::decode(place).ok()?.try_into().ok()?;
        let (from, blob) = data.split_first_chunk::<8>()?;
        Some(Watched { owner: owner.into(), place, blob: blob.to_vec(), from: u64::from_le_bytes(*from), shown: vec![] })
    };
    let mut list = Watchlist::default();
    for (name, data) in vault.all("watched")? {
        list.put(read(&name, &data).ok_or(format!("Kanal-Datei beschädigt: {name}"))?);
    }
    Ok(list)
}

/// Letzter eingereichter Stand eines bewachten Kanals.
struct Seen {
    /// Wer ihn bewachen lässt.
    owner: String,
    mark: Vec<u8>,
    funding: OutPoint,
    number: u64,
    note: Hash,
    at: OutPoint,
    /// So viele Stände stehen schon in der Kette.
    states: u64,
}

impl Run<'_> {
    // -- Als Besitzer ----------------------------------------------------

    /// Schickt neue Stände an alle Wächter, die uns ihren Bestand schon gezeigt haben.
    pub(super) fn push_guards(&mut self) -> Result<(), String> {
        let mut todo = vec![];
        // Ein großer Vermittler hat selbst kaum einen Wächter.
        let guards = self.round.guards.iter().filter_map(|j| Some((*j, self.entries.get(*j)?)));
        let guards: Vec<_> = guards.filter(|(_, w)| w.guards && w.link.is_some()).collect();
        for (i, e) in self.entries.iter().enumerate().take_while(|_| !guards.is_empty()) {
            // Auch wenn auf der Kette schon etwas läuft: Vielleicht kennt der Wächter nur einen älteren Stand.
            let Some(c) = e.channel.as_ref().filter(|c| c.is_started() && (e.funded || e.spent) && !e.closed) else { continue };
            for (j, w) in &guards {
                let old = w.pushed.get(&c.mark());
                let due = old.is_none_or(|(n, t)| *n < c.state().number && t.elapsed() >= PUSH);
                if i != *j && due {
                    todo.push((*j, c.mark(), c.guard()));
                }
            }
        }
        for (j, mark, guard) in todo {
            let packet = Packet::Watch(place(&mark), hide(&mark, &guard)?);
            let first = !self.entries[j].pushed.contains_key(&mark);
            self.entries[j].pushed.insert(mark, (guard.number(), Instant::now()));
            self.entries[j].send(packet);
            if first {
                self.said.push(format!("Kanal {}: passt jetzt auf deine anderen Kanäle auf", self.entries[j].name()));
            }
        }
        Ok(())
    }

    /// Ein Wächter zeigt, was er hat. Ist es neuer als unser Stand, war unsere Datei alt.
    pub(super) fn held(&mut self, place_of: &Place, blob: &[u8]) -> Fatal {
        let Some(i) = self.entries.iter().position(|e| !e.closed && e.channel.as_ref().is_some_and(|c| place(&c.mark()) == *place_of)) else {
            return Ok(());
        };
        let channel = self.entries[i].channel.as_mut().expect("eben gefunden");
        let Some(guard) = reveal(&channel.mark(), blob).filter(|g| g.number() > channel.state().number) else { return Ok(()) };
        // Prüft beide Unterschriften. Die Antwort wäre für die Gegenseite, nicht für den Wächter.
        let had = channel.state().number;
        if channel.handle(guard.newest()).is_err() {
            return Ok(());
        }
        let is_aged = channel.state().number > had + 1;
        // Genau wie bei `Newest` von der Gegenseite, sonst hielte `finish_tasks` ihre Zahlungen für zurückgekommen.
        self.lose_track(i)?;
        if is_aged {
            self.is_aged(true);
        }
        self.save(i)?;
        // Mit der Gegenseite von vorn abgleichen.
        self.entries[i].unlink();
        self.said.push(format!("Kanal {}: Stand vom Wächter wiederhergestellt", self.entries[i].name()));
        Ok(())
    }

    // -- Als Wächter -----------------------------------------------------

    pub(super) fn show_watched(&mut self, i: usize) {
        if !self.hosting {
            return;
        }
        let held: Vec<_> = self.watched.of(&self.entries[i].id()).iter().map(|w| Packet::Held(w.place, w.blob.clone())).collect();
        held.into_iter().for_each(|p| self.entries[i].send(p));
    }

    /// Wir bewachen nur, wen wir eingeladen haben und wer bei uns Geld in einem Kanal hat. Fremde
    /// könnten uns sonst umsonst die Platte füllen.
    pub(super) fn offer_guard(&mut self) {
        let waits = |e: &Entry| e.link.is_some() && !e.guarded && (!e.met || e.is_open());
        let new: Vec<_> = self.round.fresh.iter().copied().filter(|i| self.hosting && self.entries.get(*i).is_some_and(waits)).collect();
        for (_, e) in self.entries.pick(&new) {
            e.guarded = true;
            e.send(Packet::Guards);
        }
    }

    pub(super) fn accept_watch(&mut self, i: usize, place: Place, blob: Vec<u8>) -> Result<Result<(), String>, String> {
        if !self.entries[i].guarded {
            return Ok(Err("Ohne offenen Kanal bewachen wir nichts".into()));
        }
        let owner = self.entries[i].id();
        if let Some(w) = self.watched.get_mut(&owner, &place) {
            w.blob = blob;
            // Steht schon ein Stand in der Kette, müssen wir ihn weiter finden.
            if w.shown.is_empty() {
                w.from = self.height;
            }
            w.save(&mut self.vault);
            return Ok(Ok(()));
        }
        if self.watched.of(&owner).len() >= MAX_WATCHED {
            return Ok(Err("Zu viele Kanäle zum Bewachen".into()));
        }
        let w = Watched { owner, place, blob, from: self.height, shown: vec![] };
        w.save(&mut self.vault);
        self.watched.put(w);
        Ok(Ok(()))
    }

    /// Schaut nach jedem Block, ob jemand einen alten Stand eingereicht hat.
    pub(super) fn guard_others(&mut self) -> Result<(), String> {
        if self.guarded_at != self.height {
            self.tidy_watched();
        }
        let Some(oldest) = self.watched.all().map(|w| w.from).min().filter(|_| self.guarded_at != self.height) else { return Ok(()) };
        let mut from = oldest.saturating_sub(LOOK_BACK);
        let mut seen: Vec<Seen> = vec![];
        while from <= self.height {
            let text = (self.node)(&format!("updates {from}"))?;
            let mut lines = text.lines();
            let next = lines.next().and_then(|n| n.parse().ok()).filter(|n| *n > from).ok_or("Die Node antwortet unverständlich")?;
            for line in lines {
                let tx = read_tx(line)?;
                let (Some(input), Some((id, number, note))) = (tx.inputs.first(), tx.unlocks.first().and_then(|u| state_in(u))) else { continue };
                let at = OutPoint { txid: tx.txid(), index: 0 };
                // Zu einem Kanal können viele etwas abgegeben haben, auch Unsinn. Alle rücken weiter.
                let mut follows = false;
                for s in seen.iter_mut().filter(|s| s.at == *input) {
                    (s.number, s.note, s.at, s.states, follows) = (number, note, at, s.states + 1, true);
                }
                for (mark, is_seat) in [(point_bytes(input).to_vec(), false), (id.0.to_vec(), !follows)] {
                    let start = place(&mark);
                    for w in self.watched.at(&start) {
                        // Die Kennung kann sich jeder abschreiben, die Unterschriften nicht.
                        let real = || reveal(&mark, &w.blob).is_some_and(|g| g.is_submitted(&tx));
                        if mark.len() == 36 || is_seat && real() {
                            seen.push(Seen { owner: w.owner.clone(), mark: mark.clone(), funding: *input, number, note, at, states: 1 });
                        }
                    }
                }
            }
            from = next;
        }
        self.guarded_at = self.height;
        // Wo sich nichts tat, reicht nächstes Mal der jüngste Teil der Kette.
        let busy: HashSet<_> = seen.iter().map(|s| (&s.owner, place(&s.mark))).collect();
        self.watched.all().filter(|w| !busy.contains(&(&w.owner, w.place))).for_each(|w| w.from = self.height);
        let mut tips: HashMap<(&str, Place, bool), Vec<OutPoint>> = HashMap::new();
        seen.iter().for_each(|s| tips.entry((&s.owner, place(&s.mark), s.mark.len() == 36)).or_default().push(s.at));
        // Nach der doppelten Wartezeit ist an einem Stand nichts mehr zu retten. Ging er aus der Einzahlung selbst hervor,
        // ist der Kanal vorbei. Bei einem Platz in einer Gruppe wissen wir das nicht: Dort kann auch jemand eigenes Geld
        // genommen haben, damit wir den Kanal für erledigt halten. Deshalb suchen wir dann nur ab hier weiter.
        let mut over = vec![];
        let late = 2 * u64::from(self.params.channel_delay) + LOOK_BACK;
        for ((owner, place, is_deposit), tips) in tips {
            let Some(w) = self.watched.get_mut(owner, &place) else { continue };
            let since = |at: &OutPoint| w.shown.iter().find(|(known, _)| known == at).map_or(self.clock, |(_, since)| *since);
            w.shown = tips.iter().map(|at| (*at, since(at))).collect();
            if w.shown.iter().any(|(_, since)| self.clock <= since + late) {
                continue;
            }
            if is_deposit {
                over.push((owner.to_string(), place));
            } else {
                (w.shown, w.from) = (vec![], self.height);
                w.save(&mut self.vault);
            }
        }
        let (mut done, mut trouble) = (vec![], Ok(()));
        let mut found: Vec<_> = seen.into_iter().filter_map(|s| Some((reveal(&s.mark, &self.watched.get(&s.owner, &place(&s.mark))?.blob)?, s))).collect();
        found.sort_by_key(|(guard, _)| std::cmp::Reverse(guard.number()));
        for (guard, s) in found {
            // Klappt es bei einem Kanal nicht, dürfen die anderen nicht darunter leiden.
            if let Err(why) = self.put_right(&guard, &s, &mut done) {
                trouble = Err(why);
            }
        }
        over.iter().for_each(|(owner, place)| self.stop_watching(owner, place));
        trouble
    }

    /// Ersetzt den eingereichten Stand `s`, falls `guard` neuer ist. `done`: Darum haben wir uns schon gekümmert.
    fn put_right(&mut self, guard: &Guard, s: &Seen, done: &mut Vec<OutPoint>) -> Result<(), String> {
        // Für einen Kanal reicht eine Zahlung, auch wenn ihn beide bewachen lassen.
        let coins = self.signer().utxos(&[s.at])?;
        let Some(coin) = coins.utxo(&s.at).filter(|_| !done.contains(&s.at)) else { return Ok(()) };
        // Jeder kann uns Unsinn zu einem fremden Kanal geben. Er darf dem echten Stand
        // nicht den Platz nehmen.
        if !guard.fits(self.params, &coin.output, s.number, &s.note) {
            return Ok(());
        }
        // Der neueste gültige zählt. Klappt es mit ihm nicht, dann mit einem älteren erst recht nicht.
        done.push(s.at);
        self.push(s.at);
        let waited = self.push(s.funding).max(s.states);
        let money = self.fee_coin(s.at)?;
        let rival = self.rival(s.at, guard.number(), false);
        let tx = guard.replace_against(self.params, (s.at, coin.output), s.number, s.note, &money.purse(waited), rival)?;
        self.sent(&tx);
        if self.insist(&tx).is_ok() {
            self.said.push("Wächter: Alten Stand eines fremden Kanals ersetzt".into());
        }
        Ok(())
    }

    /// Ohne seinen Kanal bei uns ist niemand mehr Kunde. Läuft gerade etwas, bleibt es liegen.
    fn tidy_watched(&mut self) {
        let owners: HashSet<_> = self.entries.iter().filter(|e| !e.met || e.channel.is_some() && !e.closed).map(Entry::id).collect();
        let gone: Vec<_> = self.watched.all().filter(|w| w.shown.is_empty() && !owners.contains(&w.owner)).map(|w| (w.owner.clone(), w.place)).collect();
        gone.iter().for_each(|(owner, place)| self.stop_watching(owner, place));
    }

    /// Der Kanal ist geschlossen, niemand muss ihn mehr bewachen.
    pub(super) fn unwatch(&mut self, i: usize) {
        let Some(mark) = self.entries[i].channel.as_ref().map(crate::channel::Channel::mark) else { return };
        for e in self.entries.iter_mut().filter(|e| e.pushed.contains_key(&mark)) {
            e.pushed.remove(&mark);
            e.send(Packet::Unwatch(place(&mark)));
        }
    }

    pub(super) fn drop_watched(&mut self, i: usize, place: &Place) {
        self.stop_watching(&self.entries[i].id(), place);
    }

    fn stop_watching(&mut self, owner: &str, place: &Place) {
        if let Some(gone) = self.watched.remove(owner, place) {
            self.vault.remove(&gone.record());
        }
    }
}

impl Entry {
    /// Nach dem Trennen muss der Wächter seinen Bestand erst wieder zeigen.
    pub(super) fn forget_guard(&mut self) {
        (self.guards, self.guarded, self.host, self.badged, self.told, self.paged) = (false, false, None, false, None, 0);
        self.pushed.clear();
        self.reach.clear();
        self.pages.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Die Kennung eines Kanals kann sich jeder abschreiben. Trotzdem behält jeder Besitzer seinen eigenen Stand.
    #[test]
    fn everyone_keeps_their_own_copy_of_a_watched_channel() {
        let new = |owner: &str, n: u8, blob: u8| Watched { owner: owner.into(), place: [n; 16], blob: vec![blob], from: 0, shown: vec![] };
        let mut list = Watchlist::default();
        [new("a", 1, 1), new("b", 1, 2), new("a", 2, 3), new("a", 1, 4)].into_iter().for_each(|w| list.put(w));
        let blobs = |list: &Watchlist, n: u8| {
            let mut blobs: Vec<_> = list.at(&[n; 16]).map(|w| w.blob[0]).collect();
            blobs.sort_unstable();
            blobs
        };
        assert_eq!((blobs(&list, 1), blobs(&list, 2), blobs(&list, 3)), (vec![2, 4], vec![3], vec![]));
        assert_eq!((list.of("a").len(), list.of("b").len(), list.of("c").len(), list.all().count()), (2, 1, 0, 3));
        list.get_mut("b", &[1; 16]).unwrap().blob = vec![9];
        assert_eq!(list.remove("a", &[1; 16]).unwrap().blob, [4]);
        assert!(list.remove("a", &[1; 16]).is_none() && list.remove("b", &[2; 16]).is_none());
        assert_eq!((blobs(&list, 1), blobs(&list, 2)), (vec![9], vec![3]));
        [("b", 1), ("a", 2)].iter().for_each(|(o, n)| drop(list.remove(o, &[*n; 16])));
        assert!(list.owners.is_empty() && list.places.is_empty(), "nichts bleibt liegen");
    }
}
