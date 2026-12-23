//! Kanäle aus den 24 Wörtern zurückholen.
//!
//! Zu jedem Kanal gehört etwas Zufälliges, das die Wörter nicht kennen. Deshalb bekommt
//! jeder Vermittler, bei dem wir einen Kanal haben, ein verschlüsseltes Päckchen mit den
//! Umrissen aller unserer Kanäle. Es liegt dort, bevor die Einzahlung hinausgeht. Lesen
//! kann es nur, wer die Wörter hat, und auch danach fragen kann nur er.
//!
//! Auf einem neuen Gerät fragt die Wallet die bekannten Vermittler danach. Den Stand selbst
//! schickt danach die Gegenseite oder ein Wächter, beide belegt mit unserer Unterschrift.
//!
//! Grenze: Mindestens ein Vermittler muss noch da und bekannt sein. Verschweigt die
//! Gegenseite den neuesten Stand, fällt das nur mit einem zweiten Vermittler auf.

use super::team::Seat;
use super::vault::Vault;
use super::{Bytes32, Entry, Fatal, MANY, Packet, Run, fund_packet, host, seal};
use crate::channel::Channel;
use crate::codec::Reader;
use crate::crypto::{Address, Hash, tagged_hash};
use crate::dial::Target;
use crate::params::Params;
use crate::wallet::Wallet;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const SAFE: &[u8] = b"marbles-safe-v1";
/// Seit 0.6.0, mit den Plätzen in Gruppen.
const SAFE2: &[u8] = b"marbles-safe-v2";
/// So viele Kanäle passen in ein Päckchen.
const MAX_KEPT: usize = 25;
pub const MAX_SAFE: usize = 14_000;
/// Antwort des Vermittlers, wenn er das Päckchen hat, aber nicht lesen kann. Leer hieße, er
/// hat keines, und die Suche nach alten Kanälen wäre zu Ende.
const UNREADABLE: &[u8] = b"?";
/// So lange nach dem Wiederherstellen fragen wir nach einem unlesbaren Päckchen noch einmal,
/// statt es zu ersetzen. Danach hält uns ein kaputter oder böser Vermittler nicht mehr auf.
const SEARCH_FOR: Duration = Duration::from_secs(7 * 24 * 3600);
/// So viele Blöcke suchen wir nach der Einzahlung eines zurückgeholten Kanals.
pub(super) const LOST_FOR: u64 = 10_000;

/// Unter dieser Nummer liegt unser Päckchen beim Vermittler mit dem Fingerabdruck `print`.
/// Für jeden eine andere, damit sie uns daran nicht gemeinsam wiedererkennen.
fn number(wallet: &Wallet, print: &Bytes32) -> Bytes32 {
    tagged_hash("marbles/safe-number", &[&wallet.safe_key()[..], print]).0
}

// -- Beim Vermittler -----------------------------------------------------

/// Wo die fremden Päckchen in der Ablage liegen. Jeder Kanal hat höchstens eines, und mit ihm verschwindet es.
#[derive(Default)]
pub struct Shelf {
    /// Zu jedem Kanal der Platz, und umgekehrt.
    owners: HashMap<String, String>,
    places: HashMap<String, String>,
}

/// In der Ablage steht die Nummer nur als Hash. Wer sie kennt, dürfte das Päckchen ersetzen.
fn place(number: &Bytes32) -> String {
    hex::encode(&tagged_hash("marbles/safe-place", &[number]).0[..16])
}

fn record(owner: &str, place: &str) -> String {
    format!("{owner}-{place}.safe")
}

impl Shelf {
    pub fn open(vault: &Vault) -> Result<Self, String> {
        let mut shelf = Shelf::default();
        for name in vault.names("safe")? {
            if let Some((owner, place)) = name.split_once('-') {
                shelf.owners.insert(owner.into(), place.into());
                shelf.places.insert(place.into(), owner.into());
            }
        }
        Ok(shelf)
    }

    fn find(&self, vault: &Vault, number: &Bytes32) -> Vec<u8> {
        let place = place(number);
        let Some(owner) = self.places.get(&place) else { return vec![] };
        match vault.get(&record(owner, &place)) {
            Ok(Some(blob)) if !blob.is_empty() => blob,
            Ok(None) => vec![],
            _ => UNREADABLE.to_vec(),
        }
    }

    /// Jeder Kanal hat Platz für eines, und jede Nummer gibt es nur einmal.
    fn put(&mut self, vault: &mut Vault, owner: &str, number: &Bytes32, blob: Vec<u8>) {
        let place = place(number);
        let before = self.places.get(&place).cloned();
        [Some(owner.to_string()), before].iter().flatten().for_each(|o| self.drop(vault, o));
        vault.put(&record(owner, &place), blob);
        self.owners.insert(owner.into(), place.clone());
        self.places.insert(place, owner.into());
    }

    fn drop(&mut self, vault: &mut Vault, owner: &str) {
        if let Some(place) = self.owners.remove(owner) {
            vault.remove(&record(owner, &place));
            self.places.remove(&place);
        }
    }

    fn keep_only(&mut self, vault: &mut Vault, owners: &HashSet<String>) {
        let gone: Vec<_> = self.owners.keys().filter(|o| !owners.contains(*o)).cloned().collect();
        gone.iter().for_each(|o| self.drop(vault, o));
    }
}

// -- Beim Besitzer -------------------------------------------------------

/// Umriss eines Kanals: alles, was sich nie ändert.
fn outline(e: &Entry) -> Option<Vec<u8>> {
    let channel = e.channel.as_ref().filter(|_| !e.closed && !e.gone)?;
    let peer = e.peer.as_ref().map(Target::to_string).unwrap_or_default();
    let mut b = [&e.secret[..], &e.nonce, &e.payout.to_bytes(), &[e.met.into(), e.print.is_some().into()], &e.print.unwrap_or_default()].concat();
    b.extend((peer.len() as u32).to_le_bytes());
    b.extend(peer.as_bytes());
    channel.put_outline(&mut b);
    // Ohne Platz bleibt alles wie bis 0.5.6, dann liest es auch eine ältere Version.
    e.seat.iter().for_each(|s| s.put(&mut b));
    Some(b)
}

fn read_outline(r: &mut Reader, params: &Params, wallet: &Wallet) -> Option<Entry> {
    let (secret, nonce, payout) = (r.array().ok()?, r.array().ok()?, Address::from_bytes(r.array().ok()?));
    let [met, known] = r.array().ok()?.map(|b: u8| b == 1);
    let print = known.then_some(r.array().ok()?);
    let len = r.count(1).ok()?;
    let peer = match std::str::from_utf8(r.bytes(len).ok()?).ok()? {
        "" => None,
        text => Some(Target::parse(text, 0).ok()?),
    };
    let mut entry = Entry { met, print, ..Entry::new(secret, nonce, payout, peer, 0) };
    let channel = Channel::read_outline(params, entry.opening(wallet), r).ok()?;
    if channel.code().is_some() {
        entry.seat = Some(Seat::read(r).ok()?);
    }
    entry.channel = Some(channel);
    entry.alive = r.u64().ok()?;
    Some(entry)
}

fn unpack(blob: &[u8], params: &Params, wallet: &Wallet) -> Option<Vec<Entry>> {
    let raw = [SAFE, SAFE2].iter().find_map(|kind| seal::open(wallet, kind, blob))?;
    let mut r = Reader::new(&raw);
    let count = r.count(1).ok().filter(|n| *n <= MAX_KEPT)?;
    let found = (0..count).map(|_| read_outline(&mut r, params, wallet)).collect::<Option<Vec<_>>>()?;
    r.finish().ok().map(|()| found)
}

/// Ohne eigene Einzahlung, Umriss, zuletzt gesehen.
type Outline = (bool, Vec<u8>, u64);

/// Kanäle mit eigener Einzahlung zuerst, falls es einmal zu viele sind. Dann mit Warnung.
fn choose(mut all: Vec<Outline>) -> (Vec<Outline>, Option<String>) {
    all.sort();
    // Anzahl, Höhen und Verschlüsselung kommen noch dazu.
    let mut size = 100;
    let fits = all.iter().take(MAX_KEPT).take_while(|(_, o, _)| (size += o.len() + 8, size <= MAX_SAFE).1).count();
    let rest = all.split_off(fits);
    let own = rest.iter().filter(|(foreign, ..)| !foreign).count();
    let warning = (!rest.is_empty()).then(|| {
        format!("ACHTUNG: Über die 24 Wörter sind nur {} Kanäle gesichert. Es fehlen {}, davon {own} mit deiner Einzahlung. Schließe Kanäle, die du nicht brauchst", all.len(), rest.len())
    });
    (all, warning)
}

impl Entry {
    /// Aus einem Päckchen zurück, aber noch ohne Stand.
    pub(super) fn is_lost(&self) -> bool {
        self.channel.as_ref().is_some_and(Channel::is_lost)
    }
}

impl Run<'_> {
    /// Fragt den Vermittler an dieser Leitung nach unserem Päckchen.
    pub(super) fn ask_safe(&mut self, i: usize) {
        if let Some(print) = self.entries[i].print {
            let packet = Packet::AskSafe(number(&self.wallet, &print));
            self.entries[i].send(packet);
        }
    }

    /// Bringt das Päckchen beim Vermittler an Leitung `i` auf den neuesten Stand. Erst nach
    /// seiner Antwort auf `AskSafe`, sonst überschriebe ein neues Gerät das alte Päckchen.
    pub(super) fn push_safe(&mut self, i: usize) -> Fatal {
        let e = &self.entries[i];
        let Some(print) = e.print.filter(|_| e.link.is_some() && e.shown && e.channel.is_some()) else { return Ok(()) };
        let (kept, warning) = choose(self.entries.iter().filter_map(|e| Some((e.deposit.is_none(), outline(e)?, e.alive))).collect());
        let list: Vec<_> = kept.iter().map(|(_, o, _)| &o[..]).collect();
        let state = tagged_hash("marbles/safe-state", &list);
        if kept.is_empty() || e.stowed == Some(state) {
            return Ok(());
        }
        warning.into_iter().for_each(|text| self.said.push(text));
        let mut raw = (kept.len() as u32).to_le_bytes().to_vec();
        for (_, outline, alive) in &kept {
            raw.extend(outline);
            raw.extend(alive.to_le_bytes());
        }
        let seats = self.entries.iter().any(|e| e.seat.is_some());
        let blob = seal::close(&self.wallet, if seats { SAFE2 } else { SAFE }, &raw)?;
        let packet = Packet::Keep(number(&self.wallet, &print), blob);
        self.entries[i].stowed = Some(state);
        self.entries[i].send(packet);
        Ok(())
    }

    /// Hält die Päckchen aktuell. In jedem stehen alle Kanäle, deshalb vergleicht ein großer Vermittler sie nicht
    /// in jeder Runde.
    pub(super) fn tend_safes(&mut self) -> Fatal {
        const SOON: Duration = Duration::from_secs(2);
        if self.entries.len() > MANY && self.safes_pushed.is_some_and(|t| t.elapsed() < SOON) {
            return Ok(());
        }
        self.safes_pushed = Some(Instant::now());
        self.push_safes()
    }

    pub(super) fn push_safes(&mut self) -> Fatal {
        (0..self.entries.len()).try_for_each(|i| self.push_safe(i))
    }

    /// Der Vermittler zeigt, was er von uns hat. Leer: nichts.
    pub(super) fn kept(&mut self, i: usize, blob: &[u8]) -> Result<Result<(), String>, String> {
        let e = &mut self.entries[i];
        if e.print.is_none() || e.shown {
            return Ok(Err("Päckchen ohne Frage".into()));
        }
        let (print, number) = (e.print, e.link.as_ref().map(|l| l.number));
        let known = if blob.is_empty() { Some(vec![]) } else { unpack(blob, self.params, &self.wallet) };
        if known.is_none() && self.ask_again(i) {
            return Ok(Ok(()));
        }
        // Unlesbares stammt nicht von uns. Es darf uns nicht davon abhalten, es zu ersetzen.
        let mut found = known.unwrap_or_default();
        found.retain(|new| self.entries.iter().all(|e| e.secret != new.secret));
        let count = found.len();
        for entry in found {
            if entry.peer.is_none() {
                self.doors.open(entry.secret);
            }
            self.entries.push(entry);
            self.save(self.entries.len() - 1)?;
        }
        if count > 0 {
            self.said.push(format!("Kanäle vom Vermittler zurückgeholt: {count}. Der Stand folgt"));
        }
        self.seeking.iter_mut().filter(|s| Some(s.print) == print).for_each(|s| (s.search, s.unread) = (false, false));
        self.entries.iter_mut().filter(|e| e.print == print).for_each(|e| e.shown = true);
        self.search_ends();
        let e = &mut self.entries[i];
        match &e.channel {
            // Nur nachgefragt, oder es gibt schon Kanäle. Dann braucht es keinen neuen.
            None if e.plan.is_none() || count > 0 => {
                self.seeking.retain(|s| Some(s.print) != print);
                self.entries.retain(|e| e.link.as_ref().map(|l| l.number) != number);
            }
            None => e.send(Packet::AskCard),
            Some(c) if !c.is_started() && !c.is_lost() => self.ask_fund(i)?,
            Some(_) => {}
        }
        Ok(Ok(()))
    }

    /// Suchen wir hier noch nach alten Kanälen, ist ein unlesbares Päckchen keine Antwort. Bis es
    /// wieder lesbar ist, legen wir dort auch nichts Neues darüber.
    fn ask_again(&mut self, i: usize) -> bool {
        let print = self.entries[i].print;
        let age = std::fs::metadata(self.dir.join(crate::wallet::SEARCH)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        let Some(s) = self.seeking.iter_mut().find(|s| s.search && Some(s.print) == print).filter(|_| age.unwrap_or_default() < SEARCH_FOR) else {
            return false;
        };
        if !std::mem::replace(&mut s.unread, true) {
            self.said.push("Der Vermittler kann das Päckchen mit deinen alten Kanälen gerade nicht lesen. Marbles fragt später noch einmal".into());
        }
        s.wait();
        if self.entries[i].channel.is_none() {
            self.entries.remove(i);
        }
        true
    }

    /// Erst liegt das Päckchen beim Vermittler, dann bitten wir um seine Unterschrift. Ohne
    /// sie geht keine Einzahlung hinaus.
    pub(super) fn ask_fund(&mut self, i: usize) -> Fatal {
        self.push_safe(i)?;
        let packet = fund_packet(&self.entries[i]);
        packet.into_iter().for_each(|p| self.entries[i].send(p));
        Ok(())
    }

    /// Nach dem Wiederherstellen: Hat einer dieser Vermittler noch Kanäle von uns? Liefert,
    /// ob die Suche jetzt erst beginnt.
    pub(super) fn find(&mut self, codes: &[String]) -> Result<bool, String> {
        if std::mem::replace(&mut self.searching, true) {
            return Ok(false);
        }
        for code in codes {
            let (peer, print) = host::read(self.params, code).ok_or("Diese Adresse ist nicht vollständig oder für ein anderes Netz")?;
            if self.seeking.iter().all(|s| s.print != print) {
                self.seeking.push(host::Seeking::new(peer, print, None, true));
            }
        }
        Ok(true)
    }

    /// Haben alle geantwortet, muss auch der nächste Start nicht mehr suchen.
    fn search_ends(&mut self) {
        if self.searching && self.seeking.iter().all(|s| !s.search) {
            let _ = std::fs::remove_file(self.dir.join(crate::wallet::SEARCH));
        }
    }

    // -- Als Vermittler --------------------------------------------------

    pub(super) fn show_safe(&mut self, i: usize, number: &Bytes32) {
        let blob = self.shelf.find(&self.vault, number);
        if blob == UNREADABLE {
            self.said.push(format!("ACHTUNG: Kanal {}: Das Päckchen dieses Kunden ist nicht lesbar. Prüfe die Festplatte", self.entries[i].name()));
        }
        self.entries[i].send(Packet::Safe(blob));
    }

    /// Vor der ersten Unterschrift nur merken: Erst mit einem Kanal bekommt man einen Platz.
    pub(super) fn accept_safe(&mut self, i: usize, number: Bytes32, blob: Vec<u8>) -> Fatal {
        self.entries[i].parcel = Some((number, blob));
        if self.entries[i].channel.is_some() {
            self.stow(i);
        }
        Ok(())
    }

    pub(super) fn stow(&mut self, i: usize) {
        if let Some((number, blob)) = self.entries[i].parcel.take() {
            self.shelf.put(&mut self.vault, &self.entries[i].id(), &number, blob);
        }
    }

    /// Wirft weg, was zu keinem laufenden Kanal mehr gehört.
    pub(super) fn tidy_shelf(&mut self) {
        if self.shelf.owners.is_empty() {
            return;
        }
        let alive: HashSet<_> = self.entries.iter().filter(|e| e.channel.is_some() && !e.closed).map(|e| e.secret).collect();
        let used = |e: &&Entry| alive.contains(&e.secret) || Self::kin(&e.secret)[1..].iter().any(|k| alive.contains(k));
        let owners: HashSet<_> = self.entries.iter().filter(used).map(Entry::id).collect();
        self.shelf.keep_only(&mut self.vault, &owners);
    }
}

/// Fingerabdruck des letzten Päckchens, das wir abgegeben haben.
pub type Stowed = Option<Hash>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Own;
    use crate::channel::{Channel, Opening};
    use crate::params::COIN;
    use crate::types::OutPoint;

    fn entry(params: &Params, wallet: &Wallet, n: u8) -> Entry {
        let peer = Target::parse(&format!("{}.onion:17557", "a".repeat(56)), 1).unwrap();
        let mut e = Entry { met: true, print: Some([9; 32]), ..Entry::new([n; 32], [n + 100; 32], wallet.address_at(Own::short(1)), Some(peer), 77) };
        let cards = [e.opening(wallet).card(), Opening::new(&[n; 32], wallet.address_at(Own::short(2))).card()];
        let at = OutPoint { txid: Hash([n; 32]), index: 1 };
        e.channel = Some(Channel::new(params, 24, e.opening(wallet), 0, cards, COIN, at).unwrap().0);
        e
    }

    fn pack(wallet: &Wallet, entries: &[Entry]) -> Vec<u8> {
        let mut raw = (entries.len() as u32).to_le_bytes().to_vec();
        for e in entries {
            raw.extend(outline(e).unwrap());
            raw.extend(e.alive.to_le_bytes());
        }
        seal::close(wallet, SAFE, &raw).unwrap()
    }

    #[test]
    fn only_the_right_words_open_a_package() {
        let params = Params::regtest();
        let [own, other] = [1, 2].map(|n| Wallet::from_seed(&[n; 32]));
        let entries: Vec<_> = (0..MAX_KEPT as u8).map(|n| entry(&params, &own, n)).collect();
        let blob = pack(&own, &entries);
        assert!(blob.len() <= MAX_SAFE, "{} Bytes", blob.len());
        let found = unpack(&blob, &params, &own).unwrap();
        assert_eq!(found.len(), MAX_KEPT);
        for (new, old) in found.iter().zip(&entries) {
            assert!(new.is_lost() && !old.is_lost());
            assert_eq!((outline(new), new.alive), (outline(old), 77));
        }
        assert!(unpack(&blob, &params, &other).is_none());
        assert!(unpack(&blob, &Params::testnet(), &own).is_none(), "anderes Netz");
        for i in (0..blob.len()).step_by(501) {
            let mut bad = blob.clone();
            bad[i] ^= 1;
            assert!(unpack(&bad, &params, &own).is_none() && unpack(&blob[..i], &params, &own).is_none());
        }
    }

    #[test]
    fn too_many_channels_are_not_dropped_in_silence() {
        let all = |own: u8, foreign: u8| (0..own + foreign).rev().map(|n| (n >= own, vec![n], 0)).collect::<Vec<_>>();
        let (kept, warning) = choose(all(5, 20));
        assert_eq!((kept.len(), warning), (MAX_KEPT, None));
        let (kept, warning) = choose(all(5, 21));
        assert_eq!((kept.len(), kept.iter().filter(|k| !k.0).count()), (MAX_KEPT, 5), "eigenes Geld geht vor");
        assert!(warning.unwrap().contains("Es fehlen 1, davon 0 mit"));
        assert!(choose(all(27, 3)).1.unwrap().contains("Es fehlen 5, davon 2 mit"));
    }

    /// Zwei Vermittler erkennen am Päckchen nicht, dass es dieselbe Wallet ist.
    #[test]
    fn every_host_sees_another_number() {
        let wallet = Wallet::from_seed(&[1; 32]);
        assert_ne!(number(&wallet, &[1; 32]), number(&wallet, &[2; 32]));
        assert_ne!(number(&wallet, &[1; 32]), number(&Wallet::from_seed(&[2; 32]), &[1; 32]));
    }

    #[test]
    fn a_shelf_holds_one_package_for_each_channel() {
        let dir = std::env::temp_dir().join(format!("marbles-shelf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut vault = Vault::open(&dir).unwrap();
        let v = &mut vault;
        let mut shelf = Shelf::open(v).unwrap();
        shelf.put(v, "aa", &[1; 32], b"alt".to_vec());
        shelf.put(v, "aa", &[1; 32], b"neu".to_vec());
        shelf.put(v, "bb", &[2; 32], b"anderes".to_vec());
        assert_eq!((shelf.find(v, &[1; 32]), shelf.find(v, &[3; 32])), (b"neu".to_vec(), vec![]));
        // Dieselbe Wallet mit einem neuen Kanal, dann ein Kanal mit neuer Nummer.
        shelf.put(v, "cc", &[1; 32], b"neuer".to_vec());
        shelf.put(v, "bb", &[4; 32], b"viertes".to_vec());
        v.commit().unwrap();
        let shelf = &mut Shelf::open(v).unwrap();
        assert_eq!((shelf.owners.len(), shelf.places.len()), (2, 2));
        assert_eq!([1, 2, 4].map(|n| shelf.find(v, &[n; 32])), [b"neuer".to_vec(), vec![], b"viertes".to_vec()]);
        // Weg ist etwas anderes als unlesbar.
        let name = record("cc", &place(&[1; 32]));
        v.remove(&name);
        assert!(shelf.find(v, &[1; 32]).is_empty());
        v.put(&name, vec![]);
        assert_eq!(shelf.find(v, &[1; 32]), UNREADABLE);
        v.put(&name, b"neuer".to_vec());
        shelf.keep_only(v, &HashSet::from(["cc".to_string()]));
        v.commit().unwrap();
        assert_eq!(v.names("safe").unwrap().len(), 1);
        drop(vault);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
