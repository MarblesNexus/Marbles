//! Für den Betreiber eines Vermittlers: Was über einer Grenze frei ist, geht einmal am Tag an seine eigene Wallet, und
//! auf Wunsch mint der Server seine ersten Marbles selbst.
//!
//! Das laufende Programm kann niemand fragen, deshalb liegen zwei Dateien neben den Kanälen: Den Wunsch schreibt nur
//! `marbles payout-…`, den Stand schreibt nur der Vermittler. Geld in Kanälen bleibt immer unberührt.
//!
//! Bevor etwas von selbst hinausgeht, kommt eine kleine Probe. Erst wenn der Betreiber sagt, welcher Betrag bei ihm
//! ankam, gilt die Adresse. So fällt eine falsche auf, bevor sie viel kostet.

use super::pocket::SPARE;
use super::{Run, now, random};
use crate::contacts::replace;
use crate::crypto::{Address, tagged_hash};
use crate::mailbox::Recipient;
use crate::ledger::format_amount;
use crate::miner::Mode;
use crate::params::{COIN, Params};
use crate::words::german;
use std::path::Path;

const WISH: &str = "payout.txt";
const STATE: &str = "payout-state.txt";
/// Weniger lohnt den Weg nicht. Auch die Probe wartet, bis so viel da ist.
pub const LEAST: u64 = 5 * COIN;
/// So viele Adressen gibt eine App auf einmal heraus, und so viele nehmen wir höchstens an.
pub const LIST: usize = 30;
const MAX_LIST: usize = 100;
/// Sind es weniger, bitten wir um neue.
const FEW: usize = 3;

/// So viel bleibt auf dem Server, wenn niemand etwas anderes sagt: Ab da legt ein Vermittler jedem Kunden den vollen
/// Betrag bei, siehe `host::matching`.
const USUAL: u64 = 400 * COIN;

/// Was der Betreiber will.
#[derive(Debug, Clone, PartialEq)]
pub struct Wish {
    /// So viel freies Guthaben bleibt auf dem Server.
    pub keep: u64,
    /// Hierhin geht der Rest, der Reihe nach. Die letzte Adresse bleibt, wenn keine mehr da ist.
    pub to: Vec<Address>,
    /// Dieser Betrag kam bei ihm an.
    pub seen: Option<u64>,
    /// Selbst minen, bis `keep` erreicht ist, und seit wann er das will.
    pub mine: Option<(Mode, usize, u64)>,
}

impl Default for Wish {
    fn default() -> Self {
        Wish { keep: USUAL, to: vec![], seen: None, mine: None }
    }
}

/// Was der Vermittler davon erledigt hat.
#[derive(Debug, Clone, Default, PartialEq)]
struct State {
    /// Zu diesen Adressen gehört der Rest.
    list: String,
    probe: Option<u64>,
    /// Die nächste Adresse in der Liste.
    next: usize,
    /// Höhe und Betrag der letzten Auszahlung.
    last: Option<(u64, u64)>,
    /// Wir haben den Miner für diesen Wunsch angestellt.
    mining: Option<u64>,
    /// Für diesen Wunsch ist genug gemint. Verleiht der Vermittler das Geld später, beginnt es nicht von vorn.
    mined: Option<u64>,
}

fn mode_name(mode: Mode) -> &'static str {
    if mode == Mode::Fast { "fast" } else { "light" }
}

impl Wish {
    pub fn read(dir: &Path, params: &Params) -> Option<Self> {
        Self::parse(&std::fs::read_to_string(dir.join("instant").join(WISH)).ok()?, params)
    }

    fn parse(text: &str, params: &Params) -> Option<Self> {
        let mut wish = Wish::default();
        for line in text.lines() {
            match line.split(' ').collect::<Vec<_>>()[..] {
                ["keep", units] => wish.keep = units.parse().ok()?,
                ["seen", units] => wish.seen = Some(units.parse().ok()?),
                // Eine Adresse aus einem anderen Netz gilt hier nicht. Lieber nichts auszahlen als an die falsche.
                ["to", address] => wish.to.push(Address::decode(address, params.address_prefix)?),
                ["mine", mode, threads, since] => {
                    let mode = if mode == "fast" { Mode::Fast } else { Mode::Light };
                    wish.mine = Some((mode, threads.parse().ok()?, since.parse().ok()?));
                }
                _ => return None,
            }
        }
        Some(wish)
    }

    fn text(&self, params: &Params) -> String {
        let mut text = format!("keep {}\n", self.keep);
        text.extend(self.to.iter().map(|a| format!("to {}\n", a.encode(params.address_prefix))));
        text.extend(self.seen.map(|units| format!("seen {units}\n")));
        text.extend(self.mine.map(|(mode, threads, since)| format!("mine {} {threads} {since}\n", mode_name(mode))));
        text
    }

    fn write(&self, dir: &Path, params: &Params) -> Result<(), String> {
        let folder = dir.join("instant");
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        replace(&folder.join(WISH), self.text(params).as_bytes()).map_err(|e| e.to_string())
    }

    fn list(&self) -> String {
        let all: Vec<_> = self.to.iter().flat_map(Address::to_bytes).collect();
        tagged_hash("marbles/payout-list", &[&all]).to_string()
    }
}

impl State {
    /// Fehlt die Datei oder ist sie beschädigt, beginnt es von vorn: mit einer neuen Probe.
    fn read(folder: &Path) -> Self {
        std::fs::read_to_string(folder.join(STATE)).ok().and_then(|text| Self::parse(&text)).unwrap_or_default()
    }

    fn parse(text: &str) -> Option<Self> {
        let mut state = State::default();
        for line in text.lines() {
            match line.split(' ').collect::<Vec<_>>()[..] {
                ["list", hash] => state.list = hash.into(),
                ["probe", units] => state.probe = Some(units.parse().ok()?),
                ["next", n] => state.next = n.parse().ok()?,
                ["last", height, units] => state.last = Some((height.parse().ok()?, units.parse().ok()?)),
                ["mining", since] => state.mining = Some(since.parse().ok()?),
                ["mined", since] => state.mined = Some(since.parse().ok()?),
                _ => return None,
            }
        }
        Some(state)
    }

    fn text(&self) -> String {
        let mut text = format!("list {}\nnext {}\n", self.list, self.next);
        text.extend(self.probe.map(|units| format!("probe {units}\n")));
        text.extend(self.last.map(|(height, units)| format!("last {height} {units}\n")));
        text.extend(self.mining.map(|since| format!("mining {since}\n")));
        text.extend(self.mined.map(|since| format!("mined {since}\n")));
        text
    }

    /// Neue Adressen brauchen eine neue Probe.
    fn suit(&mut self, wish: &Wish) {
        let list = wish.list();
        if self.list != list {
            (self.list, self.probe, self.next) = (list, None, 0);
        }
    }

    fn is_checked(&self, wish: &Wish) -> bool {
        self.probe.is_some() && self.probe == wish.seen
    }

    /// Was sagen wir dem Miner, und wie steht es danach? Einen, den der Betreiber selbst angestellt hat, lassen wir laufen.
    fn miner(&self, wish: &Wish, have: u64, runs: bool) -> (Option<String>, Self) {
        let mut after = self.clone();
        let open = wish.mine.filter(|(.., since)| self.mined != Some(*since));
        if let Some((_, _, since)) = open.filter(|_| have >= wish.keep) {
            after.mined = Some(since);
        } else if let Some((mode, threads, since)) = open {
            // Nach einem Neustart der Node läuft er nicht mehr, und geänderte Wünsche gelten sofort.
            let command = (!runs || self.mining.is_some_and(|m| m != since)).then(|| format!("mine {} {threads}", mode_name(mode)));
            if command.is_some() {
                after.mining = Some(since);
            }
            return (command, after);
        }
        after.mining = None;
        (self.mining.map(|_| "mine light 0".into()), after)
    }

    /// Wie viel geht jetzt hinaus? `day` in Blöcken.
    fn due(&self, wish: &Wish, free: u64, height: u64, day: u64) -> Option<u64> {
        if wish.to.is_empty() || free < LEAST {
            return None;
        }
        if self.probe.is_none() {
            return Some(0);
        }
        // Beginnt das Testnetz neu, liegt die letzte Auszahlung in der Zukunft. Dann gilt sie nicht mehr.
        let waits = self.last.is_some_and(|(at, _)| at <= height && height < at + day);
        let over = free.saturating_sub(wish.keep).saturating_sub(SPARE);
        (self.is_checked(wish) && !waits && over >= LEAST).then_some(over)
    }
}

/// 1,11 bis 1,99 Marbles: Zwei Stellen zeigt jede App, und raten hilft nicht.
fn probe() -> Result<u64, String> {
    Ok(COIN + (11 + u64::from(random()?[0]) % 89) * (COIN / 100))
}

// -- Für den Betreiber ---------------------------------------------------

/// Liest, was der Betreiber eingefügt hat: eine Adresse oder die ganze Liste aus der App.
fn read_list(text: &str, params: &Params) -> Result<Vec<Address>, String> {
    let words: Vec<_> = text.split([' ', ',', '\n', '\r', '\t']).filter(|w| !w.is_empty()).collect();
    if words.len() >= 12 && words.iter().all(|w| w.bytes().all(|b| b.is_ascii_alphabetic())) {
        return Err("Das sieht nach deinen 24 Wörtern aus. Gib sie nie auf einem Server ein. Gebraucht wird nur deine Adresse".into());
    }
    let mut list = vec![];
    for word in words {
        let address = Recipient::decode(word, params.address_prefix).map(|to| to.address).ok_or("Das ist keine gültige Adresse für dieses Netz. Kopiere sie in deiner App unter „Empfangen“")?;
        if !list.contains(&address) {
            list.push(address);
        }
    }
    if list.len() > MAX_LIST {
        return Err(format!("Höchstens {MAX_LIST} Adressen"));
    }
    Ok(list)
}

/// `payout-set`: Grenze und Adressen. `own` erkennt die Adressen des Servers selbst.
pub fn set(dir: &Path, params: &Params, keep: u64, typed: &str, own: impl Fn(&Address) -> bool) -> Result<String, String> {
    let to = read_list(typed, params)?;
    if to.iter().any(own) {
        return Err("Das ist die Adresse dieses Servers. Gebraucht wird die deiner eigenen Wallet".into());
    }
    let old = Wish::read(dir, params).unwrap_or_default();
    // Dieselben Adressen sind schon geprüft, dann ändert sich nur die Grenze.
    let seen = old.seen.filter(|_| old.to == to);
    let count = to.len();
    Wish { keep, to, seen, mine: old.mine }.write(dir, params)?;
    Ok(match count {
        0 => "Alles bleibt auf diesem Server".into(),
        1 => "Adresse gespeichert".into(),
        n => format!("{n} Adressen gespeichert"),
    })
}

/// `payout-mine`: `None` hört auf.
pub fn mine(dir: &Path, params: &Params, how: Option<(Mode, usize)>) -> Result<String, String> {
    let mut wish = Wish::read(dir, params).unwrap_or_default();
    wish.mine = how.map(|(mode, threads)| (mode, threads.max(1), now()));
    wish.write(dir, params)?;
    Ok(if how.is_some() { "Der Server mint seine ersten Marbles selbst" } else { "Der Server mint nicht" }.into())
}

/// `payout-check`: Dieser Betrag kam beim Betreiber an.
pub fn check(dir: &Path, params: &Params, units: u64) -> Result<String, String> {
    let mut wish = Wish::read(dir, params).unwrap_or_default();
    let mut state = State::read(&dir.join("instant"));
    state.suit(&wish);
    let sent = state.probe.ok_or("Es ist noch keine Probe unterwegs")?;
    if sent != units {
        return Err("Diesen Betrag haben wir nicht geschickt. Kam in deiner App nichts an, stimmt die Adresse nicht. Dann nenne eine neue".into());
    }
    wish.seen = Some(units);
    wish.write(dir, params)?;
    Ok("Stimmt. Ab jetzt zahlt der Server einmal am Tag von selbst aus".into())
}

/// `payout`: Wie steht es?
pub fn show(dir: &Path, params: &Params) -> String {
    let wish = Wish::read(dir, params).unwrap_or_default();
    let mut state = State::read(&dir.join("instant"));
    state.suit(&wish);
    let mut lines = vec![];
    if wish.to.is_empty() {
        lines.push("Alle Einnahmen bleiben auf diesem Server. Er kennt noch keine Adresse von dir".to_string());
    } else if state.probe.is_none() {
        lines.push(format!("Sobald {} Marbles frei sind, geht eine kleine Probe an deine Adresse", german(LEAST)));
    } else if !state.is_checked(&wish) {
        lines.push("Eine Probe ist unterwegs zu deiner Adresse. Welcher Betrag kam in deiner App an?".into());
    } else {
        lines.push(format!("Was über {} Marbles frei ist, geht einmal am Tag an deine Adresse", german(wish.keep)));
        let left = wish.to.len().saturating_sub(state.next);
        if wish.to.len() > 1 && left <= FEW {
            lines.push(format!("Unbenutzte Adressen: {left}. Kopiere in deiner App bald neue"));
        }
    }
    if let Some((_, units)) = state.last {
        lines.push(format!("Zuletzt ausgezahlt: {} Marbles", german(units)));
    }
    if wish.mine.is_some_and(|(.., since)| state.mined != Some(since)) {
        lines.push(format!("Der Server mint, bis er {} Marbles hat", german(wish.keep)));
    }
    lines.join("\n")
}

/// Wartet eine Probe auf die Antwort des Betreibers?
pub fn asks(dir: &Path, params: &Params) -> bool {
    let Some(wish) = Wish::read(dir, params) else { return false };
    let mut state = State::read(&dir.join("instant"));
    state.suit(&wish);
    state.probe.is_some() && !state.is_checked(&wish)
}

// -- Im laufenden Vermittler ---------------------------------------------

impl Run<'_> {
    /// Einmal je Block. Klappt etwas nicht, dann beim nächsten.
    pub(super) fn tend_payout(&mut self) {
        if !self.hosting || std::mem::replace(&mut self.paid_at, self.height) == self.height {
            return;
        }
        let Some(wish) = Wish::read(self.wallet_dir, self.params) else { return };
        let mut state = State::read(&self.dir);
        let before = state.clone();
        state.suit(&wish);
        self.mine_first(&wish, &mut state);
        // Was gerade jemandem zugesagt ist, geht nicht weg.
        let is_promised = |e: &super::Entry| !e.channel.as_ref().is_some_and(|c| c.is_started()) && e.offered.is_some_and(|t| t.elapsed() < super::host::HOLD);
        if !self.entries.iter().any(is_promised)
            && let Some(free) = self.free_money()
            && let Some(units) = state.due(&wish, free, self.height, u64::from(self.params.channel_delay) / 3)
        {
            self.pay_owner(&wish, &mut state, units);
        }
        if state != before {
            // Geht das Aufschreiben schief, fehlt das Geld beim nächsten Blick trotzdem nicht: Es ist schon ausgegeben.
            let _ = replace(&self.dir.join(STATE), state.text().as_bytes());
        }
    }

    /// `units` ist 0 für die Probe.
    fn pay_owner(&mut self, wish: &Wish, state: &mut State, units: u64) {
        let Some(to) = wish.to.get(state.next).or(wish.to.last()).copied() else { return };
        // Aus sehr vielen kleinen Beträgen passt nicht alles in eine Zahlung.
        let tries = if units == 0 { probe().into_iter().collect() } else { [1, 2, 4, 8].map(|n| units / n).to_vec() };
        for amount in tries {
            let sent = self.own_payment(to, amount).and_then(|tx| self.submit(&tx));
            if sent.is_err() {
                continue;
            }
            state.next = (state.next + 1).min(wish.to.len());
            if units == 0 {
                state.probe = Some(amount);
            } else {
                state.last = Some((self.height, amount));
            }
            self.said.push(format!("An den Betreiber ausgezahlt: {}", format_amount(amount)));
            return;
        }
    }

    /// Mint, bis der gewünschte Betrag da ist. Auch was in Kanälen steckt, zählt mit.
    fn mine_first(&mut self, wish: &Wish, state: &mut State) {
        if wish.mine.is_none() && state.mining.is_none() {
            return;
        }
        let Ok(view) = (self.node)("view") else { return };
        let line = |name: &str| view.lines().find_map(|l| l.strip_prefix(name)).unwrap_or_default().split(' ').filter_map(|w| w.parse::<u64>().ok()).collect::<Vec<_>>();
        let have = line("balance ").iter().sum::<u64>() + self.lent();
        let runs = line("mining ").first().is_some_and(|threads| *threads > 0);
        let (command, after) = state.miner(wish, have, runs);
        if command.is_none_or(|c| (self.node)(&c).is_ok()) {
            *state = after;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Own;
    use crate::wallet::Wallet;

    fn addresses(n: u32) -> Vec<Address> {
        let wallet = Wallet::from_seed(&[7; 32]);
        (0..n).map(|i| wallet.address_at(Own::short(i))).collect()
    }

    #[test]
    fn wishes_and_state_survive_a_restart() {
        let params = Params::regtest();
        let wish = Wish { keep: 5, to: addresses(3), seen: Some(9), mine: Some((Mode::Light, 2, 77)) };
        assert_eq!(Wish::parse(&wish.text(&params), &params), Some(wish.clone()));
        assert_eq!(Wish::parse(&wish.text(&params), &Params::testnet()), None, "anderes Netz");
        let state = State { list: wish.list(), probe: Some(3), next: 2, last: Some((8, 9)), mining: Some(77), mined: Some(5) };
        assert_eq!(State::parse(&state.text()), Some(state));
        assert_eq!(State::parse("next x"), None);
    }

    #[test]
    fn nothing_leaves_before_the_owner_saw_the_probe() {
        let mut wish = Wish { keep: 100 * COIN, to: addresses(2), ..Wish::default() };
        let mut state = State::default();
        state.suit(&wish);
        assert_eq!(state.due(&wish, LEAST - 1, 10, 3), None, "zu wenig für eine Probe");
        assert_eq!(state.due(&wish, LEAST, 10, 3), Some(0), "die Probe darf unter die Grenze gehen");
        state.probe = Some(120);
        assert_eq!(state.due(&wish, 500 * COIN, 10, 3), None);
        wish.seen = Some(121);
        assert_eq!(state.due(&wish, 500 * COIN, 10, 3), None, "falscher Betrag");
        wish.seen = Some(120);
        assert_eq!(state.due(&wish, 500 * COIN, 10, 3), Some(400 * COIN - SPARE));
        assert_eq!(state.due(&wish, 105 * COIN, 10, 3), None, "lohnt noch nicht");
        state.last = Some((10, 5));
        assert_eq!([10, 12, 13, 9].map(|h| state.due(&wish, 500 * COIN, h, 3).is_some()), [false, false, true, true]);
        // Eine neue Liste beginnt mit einer neuen Probe.
        wish.to = addresses(1);
        state.suit(&wish);
        assert_eq!((state.probe, state.next, state.due(&wish, 500 * COIN, 20, 3)), (None, 0, Some(0)));
        assert_eq!(state.due(&Wish::default(), 500 * COIN, 20, 3), None, "ohne Adresse bleibt alles hier");
    }

    #[test]
    fn the_owner_is_kept_from_typical_mistakes() {
        let params = Params::regtest();
        let dir = std::env::temp_dir().join(format!("marbles-payout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let all: Vec<_> = addresses(3).iter().map(|a| a.encode(params.address_prefix)).collect();
        let set = |keep, text: &str| set(&dir, &params, keep, text, |a| *a == addresses(4)[3]);
        assert!(set(1, &"wort ".repeat(24)).unwrap_err().contains("24 Wörter"));
        assert!(set(1, "tmarble1abc").is_err());
        assert!(set(1, &addresses(4)[3].encode(params.address_prefix)).unwrap_err().contains("dieses Servers"));
        assert!(!dir.exists(), "ein Fehler ändert nichts");
        assert!(set(9, &format!("{}\n{} {}", all[0], all[1], all[0])).unwrap().starts_with('2'));
        assert!(check(&dir, &params, 5).is_err(), "es gab noch keine Probe");
        let wish = Wish::read(&dir, &params).unwrap();
        let state = State { list: wish.list(), probe: Some(125 * COIN / 100), next: 1, ..State::default() };
        std::fs::write(dir.join("instant").join(STATE), state.text()).unwrap();
        assert!(asks(&dir, &params) && check(&dir, &params, COIN).is_err());
        check(&dir, &params, 125 * COIN / 100).unwrap();
        assert!(!asks(&dir, &params));
        // Nur die Grenze geändert: Die Adressen bleiben geprüft. Neue nicht.
        set(8, &all[..2].join(" ")).unwrap();
        assert!(Wish::read(&dir, &params).unwrap().seen.is_some());
        set(8, &all[2]).unwrap();
        assert!(Wish::read(&dir, &params).unwrap().seen.is_none());
        mine(&dir, &params, Some((Mode::Light, 0))).unwrap();
        assert!(show(&dir, &params).lines().count() == 2 && Wish::read(&dir, &params).unwrap().to.len() == 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mining_ends_when_there_is_enough_and_does_not_come_back() {
        let wish = |since| Wish { keep: 10, mine: Some((Mode::Light, 2, since)), ..Wish::default() };
        let (command, state) = State::default().miner(&wish(1), 3, false);
        assert_eq!((command.as_deref(), state.mining), (Some("mine light 2"), Some(1)));
        assert_eq!(state.miner(&wish(1), 3, true).0, None, "läuft schon");
        assert!(state.miner(&wish(1), 3, false).0.is_some(), "die Node wurde neu gestartet");
        let (command, state) = state.miner(&wish(1), 10, true);
        assert_eq!((command.as_deref(), state.mining, state.mined), (Some("mine light 0"), None, Some(1)));
        assert_eq!(state.miner(&wish(1), 0, false).0, None, "verliehen ist nicht verloren");
        assert!(state.miner(&wish(2), 0, false).0.is_some(), "der Betreiber will es noch einmal");
        // Nicht mehr gewünscht: Unserer hört auf, ein fremder läuft weiter.
        assert_eq!(State { mining: Some(2), ..state.clone() }.miner(&Wish::default(), 0, true).0.as_deref(), Some("mine light 0"));
        assert_eq!(state.miner(&Wish::default(), 0, true).0, None);
    }

    #[test]
    fn every_app_shows_the_whole_probe() {
        for _ in 0..50 {
            let units = probe().unwrap();
            assert!(units.is_multiple_of(COIN / 100) && (111..200).contains(&(units / (COIN / 100))));
        }
    }
}
