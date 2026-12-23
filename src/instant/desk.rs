//! Senden und Empfangen für alle Oberflächen, sofort oder über die Kette.
//!
//! Terminal und Apps schicken hier dieselben Zeilen hinein. Ob es sofort geht, ob ein
//! Passwort nötig ist und ob das Geld reicht, entscheidet nur diese Datei. Für den Benutzer
//! gibt es ein einziges Guthaben.

use super::pocket::{BUSY, LIMIT, SPARE};
use super::service::{Reply, Service, Setup, USE_CHAIN};
use super::{Invoice, host, moves, paid, vault};
use crate::book::Book;
use crate::contacts::replace;
use crate::crypto::Address;
use crate::dial::{Cover, Links, Way};
use crate::ledger::parse_amount;
use crate::mempool::CALM;
use crate::params::{COIN, Params};
use crate::signer::Signer;
use crate::wallet::{NOT_ENOUGH, SEARCH, WalletFile, fee_for};
use crate::words::{self, mark};
use std::cell::Cell;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Wert einer Zeile wie `balance 5 0 0`.
fn value(text: &str, name: &str) -> String {
    text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.split(' ').next()).unwrap_or("0").into()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

type Ask = Arc<dyn Fn(&str) -> Reply + Send + Sync>;

pub struct Desk {
    dir: PathBuf,
    params: Params,
    links: Links,
    /// Öffentliche Adressen von Vermittlern, die der Nutzer selbst genannt hat.
    own_hosts: Vec<String>,
    /// Darf es auch ein mitgelieferter sein?
    built_in: bool,
    /// Schickt der Node einen Befehl.
    node: Ask,
    service: Mutex<Option<Arc<Service>>>,
    /// Passwort einer eben angelegten Wallet, bis die Node läuft.
    fresh: Mutex<Option<Zeroizing<String>>>,
    /// Die App wird beendet.
    ended: AtomicBool,
    /// Gebot, dessen Gebühr der Nutzer vor dem Senden zuletzt gesehen hat. Mehr zahlt er nicht.
    shown: Mutex<Option<u64>>,
}

/// Der Benutzer will keine Sofortzahlungen. Inhalt `DONE`: Es ist auch alles ausgezahlt.
const PAUSED: &str = "off";
const DONE: &str = "done";
const LOCKED: &str = "Entsperre zuerst deine Wallet";
/// Wie `pocket::show`, wenn kein Dienst läuft.
const NOTHING: &str = "0 0 up 0 0 0 -";
/// So lange warten wir auf den Block, der das ganze Guthaben zusammenlegt.
const COLLECT: Duration = Duration::from_secs(20 * 60);

/// Trennt Vermittler von den Nodes in einer Liste, wie sie die Apps kennen.
pub fn split_hosts(words: &str) -> (Vec<String>, String) {
    let (hosts, rest): (Vec<_>, Vec<_>) = words.split_whitespace().partition(|w| host::is_code(w));
    (hosts.into_iter().map(Into::into).collect(), rest.join(" "))
}

fn password(hex: &str) -> Result<Zeroizing<String>, String> {
    let raw = hex::decode(hex).map_err(|e| e.to_string())?;
    String::from_utf8(raw).map(Zeroizing::new).map_err(|_| "Passwort nicht lesbar".into())
}

fn plain(units: u64) -> String {
    format!("{}.{:08}", units / COIN, units % COIN)
}

/// Was im Tresor und in Marble Run liegt: `run TRESOR DRIN UNTERWEGS up|down REST DAUER NACHLADEN HINWEIS HÖCHSTENS`.
/// Das meiste sagt `pocket::show`. So viel lässt sich noch aufladen, steht am Ende. Tresor, drin und unterwegs ergeben
/// zusammen alles, was dem Nutzer gehört, auch was noch auf einen Block wartet. Nur Gemintes, das noch reift, fehlt.
fn sides(view: &str, first: &str, run: &str) -> String {
    let number = |text: &str| text.parse::<u64>().unwrap_or(0);
    let balance: Vec<_> = view.lines().find_map(|l| l.strip_prefix("balance ")).unwrap_or("0").split(' ').map(number).collect();
    // Bis zum nächsten Block hält die Node auch das noch für unseres, was gerade hinausgeht: `wait out BETRAG GEBÜHR`.
    let left = view.lines().filter(|l| l.starts_with("wait out ") || l.starts_with("wait self ")).map(|l| {
        let w: Vec<_> = l.split(' ').collect();
        let at = |n: usize| w.get(n).map_or(0, |w| number(w));
        at(3) + if w[1] == "out" { at(2) } else { 0 }
    });
    let free = balance[0];
    let words: Vec<_> = run.split(' ').collect();
    let (inside, moving) = (words.first().map_or(0, |w| number(w)), words.get(1).map_or(0, |w| number(w)));
    // Beim Tauschen gibt es alte und neue Kanäle nebeneinander. Was davon nicht bestellt war, zeigen wir im Tresor.
    // Frisch Gemintes zählt noch nicht.
    let all = (free + balance.get(2).unwrap_or(&0)).saturating_sub(left.sum()) + first.split(' ').skip(2).take(3).map(number).sum::<u64>();
    let most = if moving > 0 { 0 } else { LIMIT.saturating_sub(inside).min(free.saturating_sub(SPARE)) };
    format!("run {} {run} {most}", all.saturating_sub(inside + moving))
}

/// Dazu fertige Sätze, damit alle Apps dasselbe sagen: `says` steht unter Marble Run, `road` beschreibt, was unterwegs
/// ist, und `note NAME BETRAG` bietet an, so viel in den Tresor zu holen.
fn speak(run: &str, state: &str) -> Vec<String> {
    let w: Vec<_> = run.split(' ').collect();
    let number = |n: usize| w.get(n).and_then(|w| w.parse::<u64>().ok()).unwrap_or(0);
    let (inside, moving, down, left) = (number(2), number(3), w.get(4) == Some(&"down"), number(5));
    if state == "none" {
        return vec![];
    }
    let mut lines = vec![format!("says {}", words::run_says(state, inside, (moving > 0).then_some(down)))];
    if moving > 0 {
        lines.push(format!("road {}", words::run_road(moving, down, left)));
    }
    let name = w.get(8).copied().unwrap_or_default();
    lines.extend(words::run_note(name, inside).map(|(units, text)| format!("note {name} {units} {text}")));
    lines
}

/// Fügt der Antwort der Node `instant ZUSTAND GUTHABEN ENTSTEHT ENDET EMPFANGBAR FREI` und `run …`
/// hinzu und mischt die Sofortzahlungen unter die anderen. So muss keine Oberfläche
/// zwei Listen führen. Was für Sofortzahlungen hin- und herwandert, `own`, ist keine Zahlung:
/// Es heißt `move` statt `entry`, damit nur die Kurve des Guthabens davon weiß.
fn merge(view: &str, overview: &str, own: &[String]) -> String {
    let (first, more) = overview.split_once('\n').unwrap_or((overview, ""));
    let mut quick = more.lines().filter_map(|l| l.strip_prefix("payment ")).peekable();
    let tip = view.lines().find_map(|l| l.strip_prefix("chain ")?.split(' ').next()).unwrap_or("0");
    let time = |text: &str| text.split(' ').next().and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
    let entry = |(n, p): (usize, &str)| {
        let w: Vec<_> = p.split(' ').collect();
        let [when, kind, amount, fee] = w[..] else { return String::new() };
        format!("entry {kind} {tip} {when} {amount} {fee} quick-{when}-{n} good {}", words::done(kind))
    };
    let (mut lines, mut last, mut n) = (vec![], None, 0);
    for line in view.lines() {
        let words: Vec<_> = line.split(' ').collect();
        let (is_entry, id) = match words[0] {
            "entry" | "move" => (true, words.get(6)),
            "wait" => (false, words.get(4)),
            _ => {
                lines.push(line.to_string());
                continue;
            }
        };
        while is_entry && let Some(p) = quick.next_if(|p| time(p) >= words.get(3).map_or(0, |t| time(t))) {
            lines.push(entry((n, p)));
            n += 1;
        }
        match id {
            Some(id) if own.iter().any(|o| o == id) => {
                // Läuft der Dienst nicht, fehlt sein Guthaben in der Summe. Dann muss die Kurve
                // den vollen Betrag kennen, sonst nur die Gebühr.
                let kind = if value(first, "instant") == "locked" { words[1] } else { "self" };
                if is_entry {
                    lines.push(format!("move {kind} {}", words[2..7].join(" ")));
                }
            }
            _ => lines.push(line.into()),
        }
        last = Some(lines.len());
    }
    let rest: Vec<_> = quick.enumerate().map(|(i, p)| entry((n + i, p))).collect();
    let end = last.unwrap_or(lines.len());
    lines.splice(end..end, rest);
    // Was auf den Empfänger wartet, steht ganz oben, wie alles, was noch unterwegs ist.
    let top = lines.iter().position(|l| ["wait ", "entry ", "move "].iter().any(|w| l.starts_with(w))).unwrap_or(lines.len());
    let held = more.lines().filter_map(|l| l.strip_prefix("held ")).enumerate();
    let held: Vec<_> = held.map(|(n, p)| format!("wait out {p} held-{n} info {}", mark("wartet auf den Empfänger ✓"))).collect();
    lines.splice(top..top, held);
    // Die eigene Auszahlung ist keine Ankündigung, bei der man vorsichtig sein müsste.
    if own.iter().any(|id| view.lines().any(|l| l.starts_with("wait in ") && l.contains(id.as_str()))) && !lines.iter().any(|l| l.starts_with("wait in ")) {
        lines.retain(|l| !l.starts_with("hint info announced "));
    }
    lines.push(first.into());
    lines.push(sides(view, first, more.lines().find_map(|l| l.strip_prefix("run ")).unwrap_or(NOTHING)));
    lines.extend(speak(&lines[lines.len() - 1], &value(first, "instant")));
    lines.join("\n")
}

impl Desk {
    /// `built_in`: auch mitgelieferte Vermittler benutzen, siehe `host::known`.
    pub fn new(dir: PathBuf, params: Params, mut links: Links, own_hosts: Vec<String>, built_in: bool, node: Ask) -> Self {
        if links.proxy.is_none() {
            // Die Node hält Tor am Laufen und kennt den Schalter des Nutzers.
            let asked = node.clone();
            links.cover = Some(Cover::new(move || Way::read(&asked("tor"))));
        }
        Desk { dir, params, links, own_hosts, built_in, node, service: Mutex::new(None), fresh: Mutex::new(None), ended: AtomicBool::new(false), shown: Mutex::new(None) }
    }

    /// `None`: gehört nicht hierher.
    pub fn line(&self, line: &str) -> Option<Reply> {
        let words: Vec<_> = line.split(' ').collect();
        Some(match words[..] {
            ["view"] => self.view(),
            // Entsperrt die Wallet für diese Sitzung.
            ["unlock", hex] => password(hex).and_then(|p| self.start(&p)).map(|()| String::new()),
            // Vom Tresor in Marble Run und zurück.
            ["instant-load", amount, auto @ ("on" | "off"), hex] => password(hex).and_then(|p| self.load(amount, auto == "on", &p)),
            ["instant-unload", "all", hex] => password(hex).and_then(|p| self.turn_off(&p)),
            ["instant-unload", amount, hex] => password(hex).and_then(|p| self.unload(amount, &p)),
            // Von selbst nachladen, mit dem Betrag vom letzten Mal, ohne jetzt etwas aufzuladen.
            ["instant-auto", on @ ("on" | "off")] => self.running().ok_or(LOCKED.into()).and_then(|s| s.auto(on == "on")),
            // Der Hinweis aus `run` ist gelesen.
            ["instant-noted"] => self.running().ok_or(LOCKED.into()).and_then(|s| s.noted()),
            ["bill", amount] => self.bill(amount),
            // Was steht im Empfängerfeld? `address BETRAG WEG` oder `bill BETRAG ADRESSE WEG`.
            // Der Weg ist die Gebühr, wenn es sofort geht, sonst `chain:GEBÜHR`, bei Andrang
            // `busy:GEBÜHR`, `chain`, wenn sie noch nicht feststeht, oder `collect`.
            ["check-pay", text] => self.check(text, "0"),
            ["check-pay", text, amount] => self.check(text, amount),
            ["send", to, amount, hex] => password(hex).and_then(|p| self.send(to, amount, &p)),
            ["pay", bill] => self.pay(bill, None),
            ["pay", bill, hex] => self.pay(bill, Some(hex)),
            _ => return None,
        })
    }

    fn view(&self) -> Reply {
        self.start_fresh();
        let mut overview = self.overview();
        for _ in 0..3 {
            let text = (self.node)("view")?;
            let before = std::mem::replace(&mut overview, self.overview());
            // Wechselte dazwischen Geld seinen Platz, zählte es doppelt oder gar nicht.
            if before.lines().next() == overview.lines().next() {
                return Ok(merge(&text, &overview, &self.moves(&overview)));
            }
        }
        Ok(merge(&(self.node)("view")?, &overview, &self.moves(&overview)))
    }

    /// Was gerade in Frage kommt, hängt davon ab, ob wir unsere Internetadresse verbergen.
    fn hosts(&self) -> Vec<String> {
        match self.built_in {
            true => host::known(self.own_hosts.clone(), &self.links, &self.params),
            false => self.own_hosts.clone(),
        }
    }

    fn running(&self) -> Option<Arc<Service>> {
        lock(&self.service).clone()
    }

    fn take(&self) -> Option<Arc<Service>> {
        lock(&self.service).take()
    }

    /// Zeile `instant …`, dann `payment` und `own` aus dem Dienst.
    fn overview(&self) -> String {
        let idle = |state: &str| format!("instant {state} 0 0 0 0 0");
        // Unlesbar zählt hier wie ausgeschaltet, aber noch nicht ausgezahlt.
        let (paused, readable) = self.paused().map_or((Some(String::new()), false), |p| (p, true));
        let Some(service) = self.running() else {
            let used = vault::in_use(&self.dir.join("instant")) || self.may_have_lost();
            return idle(match () {
                () if self.params.channel_delay == 0 => "none",
                () if paused.as_deref() == Some(DONE) => "off",
                () if used => "locked",
                () if self.hosts().is_empty() => "none",
                // Wer hier nichts hat, den fragt die App beim Öffnen auch nicht nach dem Passwort.
                () => "off",
            });
        };
        let Ok(state) = service.state() else {
            // Beim nächsten Einschalten zeigt sich der Grund.
            if service.is_broken() {
                drop(self.take());
            }
            return idle("locked");
        };
        if readable && value(&state, "state") == "off" && paused.is_some_and(|text| text != DONE) {
            let _ = replace(&self.dir.join("instant").join(PAUSED), DONE.as_bytes());
        }
        let values = ["state", "balance", "opening", "closing", "receive", "free"].map(|name| value(&state, name));
        let mut text = format!("instant {}", values.join(" "));
        for line in state.lines().filter(|l| ["run ", "payment ", "own ", "held "].iter().any(|w| l.starts_with(w))) {
            text += &format!("\n{line}");
        }
        text
    }

    /// Alle eigenen Ein- und Auszahlungen für Sofortzahlungen. Ohne Passwort weiß der Dienst
    /// nichts, deshalb stehen sie auch in einer Datei.
    fn moves(&self, overview: &str) -> Vec<String> {
        let dir = self.dir.join("instant");
        let own: Vec<String> = overview.lines().filter_map(|l| l.strip_prefix("own ")).map(Into::into).collect();
        // Hier nur für die Anzeige. Klappt es nicht, beim nächsten Mal.
        let _ = moves::note(&dir, &own);
        let known = moves::all(&dir).unwrap_or_default();
        known.into_iter().chain(own).collect()
    }

    /// `None`: eingeschaltet. Ein Lesefehler heißt nicht, dass jemand eingeschaltet hat.
    fn paused(&self) -> io::Result<Option<String>> {
        match std::fs::read_to_string(self.dir.join("instant").join(PAUSED)) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Die App legte eben eine Wallet an. Das Passwort soll sie nicht gleich noch einmal
    /// erfragen, aber ohne Node geht es noch nicht los.
    pub fn is_fresh(&self, password: &str) {
        if !self.hosts().is_empty() {
            *lock(&self.fresh) = Some(Zeroizing::new(password.into()));
        }
    }

    fn start_fresh(&self) {
        let fresh = lock(&self.fresh).take();
        if let Some(password) = fresh {
            // Klappt es nicht, fragt die App später danach.
            let _ = self.start(&password);
        }
    }

    /// Die App wird beendet und wartet auf nichts mehr.
    pub fn stop(&self) {
        self.ended.store(true, Ordering::Relaxed);
    }

    /// Ab hier laufen die Kanäle, siehe `pocket`.
    fn start(&self, password: &str) -> Result<(), String> {
        let service = match self.running() {
            Some(service) => {
                self.unlock(password)?;
                service.approve();
                return Ok(());
            }
            None => {
                let node = self.node.clone();
                let setup = Setup { dir: self.dir.clone(), params: self.params.clone(), links: self.links.clone(), node: Box::new(move |line| node(line)) };
                let service = Arc::new(Service::start(setup, password)?);
                *lock(&self.service) = Some(service.clone());
                service
            }
        };
        // Nach dem Wiederherstellen erst fragen, was bei den Vermittlern noch liegt.
        if self.may_have_lost() {
            service.find(&self.hosts())?;
        }
        match self.paused() {
            Ok(Some(_)) => service.turn_off(),
            Ok(None) => service.keep(&self.shuffled()),
            // Was offen ist, bewacht der Dienst schon. Aber von selbst zahlt er nichts ein.
            Err(e) => Err(format!("Die Einstellung zu Marble Run ist nicht lesbar: {e}")),
        }
        .map(drop)
    }

    /// Nicht immer derselbe Vermittler: Keiner soll sich darauf verlassen können.
    fn shuffled(&self) -> Vec<String> {
        let mut hosts = self.hosts();
        crate::dial::shuffle(&mut hosts);
        hosts
    }

    fn load(&self, amount: &str, auto: bool, password: &str) -> Reply {
        let units = parse_amount(amount).ok_or("ungültiger Betrag")?;
        self.has_host()?;
        self.start(password)?;
        let service = self.running().ok_or("interner Fehler")?;
        let paused = |e: io::Error| format!("Marble Run lässt sich gerade nicht aufladen: {e}");
        if self.paused().map_err(paused)?.is_some() {
            // Erst muss alles ausgezahlt sein.
            if value(&service.state()?, "state") != "off" {
                return Err(BUSY.into());
            }
            // Bliebe die Datei liegen, käme nach dem nächsten Start alles wieder zurück.
            std::fs::remove_file(self.dir.join("instant").join(PAUSED)).map_err(paused)?;
            service.keep(&self.shuffled())?;
        }
        service.load(units)?;
        service.auto(auto)
    }

    /// Gibt es einen Vermittler, dessen Adresse in dieses Netz gehört? Beginnt das Testnetz neu, passt eine von Hand
    /// eingetragene nicht mehr.
    fn has_host(&self) -> Result<(), String> {
        if self.hosts().iter().any(|h| host::read(&self.params, h).is_some()) {
            return Ok(());
        }
        Err(if self.own_hosts.is_empty() { "Es ist noch kein Vermittler bekannt" } else { "Die eingetragene Vermittler-Adresse gehört zu einem anderen Netz oder ist nicht vollständig" }.into())
    }

    fn unload(&self, amount: &str, password: &str) -> Reply {
        let units = parse_amount(amount).filter(|u| *u > 0).ok_or("ungültiger Betrag")?;
        self.start(password)?;
        match self.running().ok_or("interner Fehler")?.unload(units)?.as_str() {
            "all" => self.turn_off(password),
            _ => Ok(String::new()),
        }
    }

    fn turn_off(&self, password: &str) -> Reply {
        self.unlock(password)?;
        // Zuerst merken: Auch nach einem Absturz soll nichts Neues entstehen.
        let dir = self.dir.join("instant");
        std::fs::create_dir_all(&dir).and_then(|()| replace(&dir.join(PAUSED), b"")).map_err(|e| e.to_string())?;
        self.start(password)?;
        self.running().ok_or("interner Fehler")?.turn_off()
    }

    /// Kommt diese Wallet aus 24 Wörtern, und haben noch nicht alle Vermittler geantwortet?
    fn may_have_lost(&self) -> bool {
        !self.hosts().is_empty() && self.dir.join("instant").join(SEARCH).try_exists().unwrap_or(true)
    }

    fn unlock(&self, password: &str) -> Result<(), String> {
        let file = WalletFile::open(&self.dir.join("wallet.txt")).map_err(|e| e.to_string())?;
        file.unlock(password).map(drop).map_err(|e| e.to_string())
    }

    fn bill(&self, amount: &str) -> Reply {
        let units = parse_amount(amount).filter(|u| *u > 0).ok_or("ungültiger Betrag")?;
        self.running().ok_or(LOCKED)?.bill(units)
    }

    fn read(&self, bill: &str) -> Result<Invoice, String> {
        Invoice::decode(&self.params, bill).ok_or("Diese Rechnung ist nicht vollständig oder für ein anderes Netz".into())
    }

    fn check(&self, text: &str, amount: &str) -> Reply {
        if !Invoice::is(text) {
            if Address::decode(text, self.params.address_prefix).is_none() {
                return Err("Diese Adresse ist nicht gültig. Bitte vollständig kopieren".into());
            }
            let units = parse_amount(amount).ok_or("ungültiger Betrag")?;
            return Ok(format!("address {units} {}", self.chain_way(units)?));
        }
        let invoice = self.read(text)?;
        paid::check(&self.dir.join("instant"), &invoice.hash)?;
        let quote = self.running().map_or(Ok(USE_CHAIN.into()), |s| s.quote(text))?;
        let way = match quote.strip_prefix("instant ") {
            Some(fee) => fee.into(),
            None => self.chain_way(invoice.amount)?,
        };
        Ok(format!("bill {} {} {way}", invoice.amount, invoice.address.encode(self.params.address_prefix)))
    }

    /// Verfügbar auf der Kette.
    fn on_chain(&self) -> Result<u64, String> {
        Ok(value(&(self.node)("view")?, "balance").parse().unwrap_or(0))
    }

    /// `collect`: Es reicht nur, wenn das Portemonnaie dazukommt.
    fn chain_way(&self, units: u64) -> Reply {
        let free = self.on_chain()?;
        *lock(&self.shown) = None;
        if units <= free {
            match self.chain_fee(units) {
                Ok((rate, fee)) => {
                    *lock(&self.shown) = Some(rate);
                    return Ok(format!("{}:{fee}", if rate > CALM { "busy" } else { USE_CHAIN }));
                }
                // Der Betrag ginge, die Gebühr dazu nicht mehr.
                Err(why) if why == NOT_ENOUGH => {}
                Err(_) => return Ok(USE_CHAIN.into()),
            }
        }
        let near = self.running().and_then(|s| s.state().ok()).map_or(0, |state| value(&state, "near").parse().unwrap_or(0));
        if near > 0 && units <= free + near { Ok("collect".into()) } else { Err(words::TOO_MUCH.into()) }
    }

    /// Gebot und Gebühr einer Zahlung über die Kette, nach dem Stand von eben.
    fn chain_fee(&self, units: u64) -> Result<(u64, u64), String> {
        let mut node = |line: &str| (self.node)(line);
        let purse = Signer { dir: &self.dir, params: &self.params, node: &mut node }.coins("funds-now")?;
        let book = Book::open(&self.dir.join("wallet.txt")).map_err(|e| e.to_string())?;
        Ok((purse.rate, fee_for(&purse, book.addresses(), units)?))
    }

    /// Über die Kette. Reicht es dort nicht, kommt zuerst das Portemonnaie dazu. Das dauert
    /// einen Block, so lange kehrt der Aufruf nicht zurück.
    fn send(&self, to: &str, amount: &str, password: &str) -> Reply {
        self.send_with(&*self.node, to, amount, password)
    }

    fn send_with(&self, node: &dyn Fn(&str) -> Reply, to: &str, amount: &str, password: &str) -> Reply {
        let units = parse_amount(amount).filter(|u| *u > 0).ok_or("ungültiger Betrag")?;
        let most = lock(&self.shown).unwrap_or(u64::MAX).to_string();
        let send = || {
            let mut node = |line: &str| node(line);
            Signer { dir: &self.dir, params: &self.params, node: &mut node }.run(&["send", to, amount, &most], password)
        };
        let short = |why: &String| why == NOT_ENOUGH;
        let mut sent = send();
        if sent.as_ref().is_err_and(short)
            && let Some(service) = self.running()
            && service.collect()? > 0
        {
            let start = Instant::now();
            let mut had = self.on_chain()?;
            while sent.as_ref().is_err_and(short) {
                if self.ended.load(Ordering::Relaxed) || start.elapsed() > COLLECT {
                    return Err("Dein Guthaben ist noch unterwegs. Es ist nichts bezahlt, versuch es später noch einmal".into());
                }
                std::thread::sleep(Duration::from_millis(500));
                let now = self.on_chain().unwrap_or(had);
                // Das Prüfen des Passworts dauert, also nur, wenn wirklich etwas dazukam.
                if now > had && now >= units {
                    sent = send();
                }
                had = now;
            }
        }
        let sent = sent?;
        // Wer sein Passwort eben eingegeben hat, soll es nicht extra zum Entsperren tun.
        match self.running() {
            Some(service) => service.approve(),
            None if !self.hosts().is_empty() && matches!(self.paused(), Ok(None)) => drop(self.start(password)),
            None => {}
        }
        Ok(sent)
    }

    /// `paid`: sofort bezahlt. `waits`: kommt an, sobald der Empfänger da ist. `sent`: über die Kette unterwegs. `password`: Nichts ist
    /// bezahlt, mit Passwort geht es.
    fn pay(&self, bill: &str, hex: Option<&str>) -> Reply {
        let invoice = self.read(bill)?;
        let known = self.dir.join("instant");
        paid::check(&known, &invoice.hash)?;
        let password = hex.map(password).transpose()?;
        if let Some(password) = &password {
            self.unlock(password)?;
        }
        if let Some(service) = self.running() {
            if password.is_none() && invoice.amount > service.free() {
                return Ok("password".into());
            }
            // Ein Fehler hier heißt: Vielleicht ist sie unterwegs. Dann nie noch einmal zahlen.
            // `paid`, oder `waits`: Sie wartet beim Vermittler auf den Empfänger.
            let done = service.pay(bill, invoice.amount, password.is_some())?;
            if done != USE_CHAIN {
                return Ok(done);
            }
        }
        let Some(password) = password else { return Ok("password".into()) };
        paid::claim(&known, &invoice.hash)?;
        let submitted = Cell::new(false);
        let node = |line: &str| {
            submitted.set(submitted.get() || line.starts_with("submit "));
            (self.node)(line)
        };
        let sent = self.send_with(&node, &invoice.address.encode(self.params.address_prefix), &plain(invoice.amount), &password);
        // Ging etwas an die Node, ist es trotz Fehler vielleicht unterwegs. Dann bleibt sie gesperrt.
        if sent.is_err() && !submitted.get() {
            paid::release(&known, &invoice.hash);
        }
        sent.map(|_| "sent".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sofortzahlungen stehen der Zeit nach zwischen den anderen, und nichts geht verloren.
    #[test]
    fn quick_payments_mix_into_the_list() {
        let view = "chain 9 900\nbalance 5 0 0\nwait out 1 2 aa warn wartet auf den nächsten Block\n\
                    entry out 8 800 7 1 bb good x\nentry mined 3 300 7 0 cc good x\nunpaid zz";
        let node: Ask = Arc::new(move |_: &str| Ok(view.into()));
        let desk = Desk::new("/gibt/es/nicht".into(), Params::regtest(), Links::default(), vec![], true, node);
        let plain = desk.line("view").unwrap().unwrap();
        assert_eq!(plain, format!("{view}\ninstant none 0 0 0 0 0\nrun 2 0 0 up 0 0 0 - 0"));
        assert!(desk.line("send a b").is_none());
        let merged = merge(view, "instant ready 5 0 0 0 0\npayment 850 in 4 0\npayment 500 out 3 1\npayment 100 in 2 0", &["bb".into(), "aa".into()]);
        let kinds: Vec<_> = merged.lines().filter(|l| l.starts_with("entry") || l.starts_with("wait")).map(|l| l.split(' ').take(4).collect::<Vec<_>>().join(" ")).collect();
        assert_eq!(kinds, ["entry in 9 850", "entry out 9 500", "entry mined 3 300", "entry in 9 100"]);
        assert!(merged.contains("\nmove self 8 800 7 1 bb\n") && !merged.contains(" aa"), "{merged}");
        assert!(merge(view, "instant locked 0 0 0 0 0", &["bb".into()]).contains("\nmove out 8 800 7 1 bb\n"));
        let paid_out = "chain 9 900\nwait in 5 0 dd warn x\nhint info announced 5 Marbles";
        assert_eq!(merge(paid_out, "instant ready 5 0 0 0 0", &["dd".into()]), "chain 9 900\ninstant ready 5 0 0 0 0\nrun 5 0 0 up 0 0 0 - 0\nsays Lade auf, dann bezahlst du in Sekunden.");
        assert!(merge(paid_out, "instant ready 5 0 0 0 0", &[]).contains("hint info announced"));
        assert!(merged.contains("unpaid zz\ninstant ready 5 0 0 0 0\nrun "));
        assert_eq!(merge("chain 9 900", "instant ready 5 0 0 0 0\npayment 1 in 4 0", &[]).lines().count(), 5);
    }

    /// Eine Adresse aus dem vorigen Testnetz ist ein anderer Fall als gar keine.
    #[test]
    fn an_outdated_host_is_named_as_such() {
        let load = |hosts: &[&str]| {
            let links = Links { only_peers: true, proxy: Some(crate::dial::TOR), ..Links::default() };
            let node: Ask = Arc::new(|_: &str| Err("nicht gefragt".into()));
            let desk = Desk::new("/gibt/es/nicht".into(), Params::by_name("testnet3").unwrap(), links, hosts.iter().map(|h| h.to_string()).collect(), true, node);
            desk.line(&format!("instant-load 5 off {}", hex::encode("egal"))).unwrap().unwrap_err()
        };
        assert_eq!(load(&[]), "Es ist noch kein Vermittler bekannt");
        let now = Params::by_name("testnet3").unwrap().hosts[0];
        let old = format!("{}c3872e9d", &now[..now.len() - 8]);
        assert!(load(&[&old]).starts_with("Die eingetragene Vermittler-Adresse gehört zu einem anderen Netz"));
        assert!(!load(&[&old, now]).contains("Vermittler"), "eine gültige genügt");
    }

    /// Während eines Auftrags liegen alte und neue Kanäle nebeneinander. Zu sehen ist nur, was bestellt wurde.
    #[test]
    fn both_sides_add_up() {
        let run = |free: u64, instant: &str, run: &str| sides(&format!("balance {} 0 0", free * COIN), &format!("instant ready {instant} 0 0"), run);
        let c = |n: u64| (n * COIN).to_string();
        // 5 liegen drin, 10 kommen dazu: Der neue Kanal hat 15, der alte ist noch offen.
        let text = run(30, &format!("{} {} 0", c(5), c(15)), &format!("{} {} up 4 10 0 -", c(5), c(10)));
        assert_eq!(text, format!("run {} {} {} up 4 10 0 - 0", c(35), c(5), c(10)));
        // Die Einzahlung wartet auf ihren Block: Kein Marble zählt doppelt.
        let waits = sides(&format!("balance {} 0 {}\nwait out {} 100 id info x", c(20), c(10), c(3)), &format!("instant opening 0 {} 0 0 0", c(3)), &format!("0 {} up 10 10 0 -", c(3)));
        assert!(waits.starts_with(&format!("run {} 0 {} ", 27 * COIN - 100, c(3))), "{waits}");
        // In Ruhe: bis zur Grenze, aber etwas bleibt immer im Tresor.
        assert!(run(30, &format!("{} 0 0", c(5)), &format!("{} 0 up 0 0 0 -", c(5))).ends_with(&format!(" - {}", c(20))));
        assert!(run(2, "0 0 0", NOTHING).ends_with(&format!(" - {}", 2 * COIN - SPARE)));
    }

    #[test]
    fn hosts_are_told_apart_from_nodes() {
        assert_eq!(split_hosts("1.2.3.4 a.b:5+ff tor"), (vec!["a.b:5+ff".into()], "1.2.3.4 tor".into()));
    }
}
