//! Was die Apps von den Kanälen sehen: ein Guthaben, Rechnungen und einen Verlauf.
//!
//! Der Dienst läuft in einem eigenen Thread in der App und behält dort den Schlüssel,
//! solange sie offen ist. Kleine Beträge gehen ohne Passwort hinaus, aber nur bis zu einer
//! Grenze. Danach braucht es das Passwort wieder. Die Grenze gilt hier und nicht in den
//! Oberflächen, damit keine sie vergessen kann.

use super::post::{Sender, post};
use super::vault::Vault;
use super::direct::{self, Click, Tag};
use super::{Entry, Event, HEADER, Run, Wallets, paid, seal, serve};
use crate::channel::{Channel, Locked};
use crate::codec::Reader;
use crate::dial::Links;
use crate::params::{COIN, Params};
use crate::wallet::Wallet;
use crate::words;
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub type Reply = Result<String, String>;

/// So viel geht ohne Passwort hinaus: einzeln, und zusammen seit der letzten Eingabe.
pub const FREE_EACH: u64 = COIN;
pub const FREE_SUM: u64 = 5 * COIN;
/// So viele Zahlungen bleiben im Verlauf.
const MAX_HISTORY: usize = 500;
/// Die Sperre einer Zahlung kann länger dauern. Dann weiß es der Verlauf.
const PATIENCE: Duration = Duration::from_secs(45);
const QUICK: Duration = Duration::from_secs(20);
const SOON: Duration = Duration::from_secs(8);
/// Antwort, wenn der Dienst zu lange schweigt. Vielleicht zahlt er noch.
const UNKNOWN: &str = "unknown";
/// Antwort, wenn nichts bezahlt wurde und der Weg über die Kette frei ist.
pub const USE_CHAIN: &str = "chain";

pub enum Ask {
    State,
    /// Rechnung über einen Betrag.
    Bill(u64),
    /// Käme eine Zahlung auf diese Rechnung gerade durch?
    Quote(String),
    Pay(String),
    /// Wie käme so viel an dieser Adresse an?
    Reach(String, u64),
    /// Aus diesem Fenster sofort an diese Adresse, sonst mit höchstens dieser Netzgebühr aus dem Tresor. `true`: auch wenn
    /// dorthin schon etwas läuft.
    Send(Tag, String, u64, bool, Option<u64>),
    /// Eine zurückgekommene Zahlung aus dem Tresor schicken, mit höchstens dieser Netzgebühr.
    SendAgain(String, u64),
    /// Was das kosten würde.
    ResendFee(String),
    /// Sie nicht mehr senden, oder: gelesen, dass sie ungeklärt ist.
    Drop(String),
    /// Soll Geld an die eigene Adresse sofort ankommen?
    Receiving(bool),
    /// Die lange Form dieser eigenen Adresse.
    Front(String),
    /// Bei diesen Vermittlern aufladen, siehe `pocket`.
    Keep(Vec<String>),
    /// So viel aufladen, oder auszahlen.
    Order(u64, bool),
    /// Von selbst nachladen?
    Auto(bool),
    /// Der Hinweis ist gelesen.
    Noted,
    /// Zurücknehmen, was nur vorgemerkt ist.
    Undo,
    /// Schließen, was gerade geht: Jemand braucht sein ganzes Guthaben.
    Collect,
    /// Alles auf die Kette zurück.
    TurnOff,
    /// Bei diesen Vermittlern nach Kanälen von früher fragen.
    Find(Vec<String>),
}

/// Eigene Zahlungen über Kanäle, neueste zuletzt.
pub(super) struct History {
    /// Zeit, eingehend?, Betrag, Gebühr. Bei einem Eingang steht statt der Gebühr, wie viele weitere darin stecken.
    list: Vec<(u64, bool, u64, u64)>,
}

/// Darunter ist ein Eingang klein.
const SMALL: u64 = COIN / 10;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

const HISTORY: &[u8] = b"marbles-history-v1";

impl History {
    pub fn open(vault: &Vault, wallet: &Wallet) -> Result<Self, String> {
        let Some(data) = vault.get("history")? else { return Ok(History { list: vec![] }) };
        let read = || {
            let raw = seal::open(wallet, HISTORY, data.strip_prefix(HEADER)?)?;
            let mut r = Reader::new(&raw);
            let count = r.count(25).ok()?;
            let one = |r: &mut Reader| Some((r.u64().ok()?, r.u8().ok()? == 1, r.u64().ok()?, r.u64().ok()?));
            let list = (0..count).map(|_| one(&mut r)).collect::<Option<_>>()?;
            r.finish().ok().map(|()| list)
        };
        // Nur zum Ansehen. Ein kaputter Verlauf darf niemanden von seinem Geld trennen.
        Ok(History { list: read().unwrap_or_default() })
    }

    pub fn add(&mut self, vault: &mut Vault, wallet: &Wallet, incoming: bool, amount: u64, fee: u64) {
        self.list.push((now(), incoming, amount, fee));
        self.save(vault, wallet);
    }

    /// Ein Eingang ohne Rechnung. Kleine vom selben Tag teilen sich eine Zeile, sonst verdrängte jemand mit Kleinstbeträgen alles
    /// andere aus dem Verlauf.
    pub fn add_small(&mut self, vault: &mut Vault, wallet: &Wallet, amount: u64) {
        const DAY: u64 = 86_400;
        let is_small = |amount: u64, more: u64| amount < SMALL * (more + 1);
        let today = |&&mut (time, incoming, sum, more): &&mut (u64, bool, u64, u64)| incoming && time / DAY == now() / DAY && is_small(sum, more);
        match self.list.iter_mut().rev().find(today).filter(|_| is_small(amount, 0)) {
            Some(line) => (line.0, line.2, line.3) = (now(), line.2 + amount, line.3 + 1),
            None => self.list.push((now(), true, amount, 0)),
        }
        // Die neueste steht hinten.
        self.list.sort_by_key(|l| l.0);
        self.save(vault, wallet);
    }

    fn save(&mut self, vault: &mut Vault, wallet: &Wallet) {
        self.list.drain(..self.list.len().saturating_sub(MAX_HISTORY));
        let mut b = (self.list.len() as u32).to_le_bytes().to_vec();
        for (time, incoming, amount, fee) in &self.list {
            b.extend(time.to_le_bytes());
            b.push((*incoming).into());
            b.extend(amount.to_le_bytes());
            b.extend(fee.to_le_bytes());
        }
        if let Ok(sealed) = seal::close(wallet, HISTORY, &b) {
            vault.put("history", [HEADER, &sealed].concat());
        }
    }
}

impl Entry {
    /// Was uns hier gehört. Auch was gerade umzieht, denn es kommt an oder zurück, und wofür wir den Code schon haben:
    /// Das kann uns niemand mehr nehmen.
    pub(super) fn own(&self) -> u64 {
        let Some(c) = &self.channel else { return 0 };
        let moves = |l: &&Locked| c.me() == 1 && l.from == 1 && Some(l.hash) == c.code();
        let known = |l: &&Locked| l.from != c.me() && c.secret(&l.hash).is_some();
        c.balance() + c.state().locked.iter().filter(|l| moves(l) || known(l)).map(|l| l.amount).sum::<u64>()
    }
}

impl Run<'_> {
    pub(super) fn asked(&mut self, ask: Ask, reply: SyncSender<Reply>) -> Result<(), String> {
        let answer = match ask {
            Ask::State => Ok(self.overview()),
            Ask::Bill(amount) => self.bill(amount),
            Ask::Quote(text) => self.quote(&text),
            Ask::Keep(hosts) => self.keep_filled(hosts),
            Ask::Collect => self.collect(),
            Ask::Order(amount, down) => self.order(amount, down)?,
            Ask::Auto(on) => self.set_auto(on).map(|()| Ok(String::new()))?,
            Ask::Noted => self.noted().map(|()| Ok(String::new()))?,
            Ask::Undo => self.undo()?,
            Ask::TurnOff => self.turn_off()?,
            Ask::Find(codes) => self.find(&codes).map(|new| if new { "new" } else { "" }.into()),
            Ask::Reach(to, amount) => self.reach(&to, amount),
            Ask::Send(tag, to, amount, again, vault) => match self.send_to(&to, amount, again, Click::new(Some(tag), vault, Some(reply.clone())))? {
                Ok(()) => return Ok(()),
                Err(why) => Err(why),
            },
            Ask::SendAgain(id, most) => self.send_by_chain(&id, most)?,
            Ask::ResendFee(id) => self.resend_fee(&id),
            Ask::Drop(id) => self.drop_sending(&id)?,
            Ask::Receiving(on) => Ok(self.switch_receiving(on)),
            Ask::Front(short) => self.front(&short)?,
            // Antwort kommt, wenn die Zahlung angekommen oder zurück ist.
            Ask::Pay(text) => match self.pay_invoice(&text, Some(reply.clone())) {
                Ok(()) => return Ok(()),
                Err(why) => Err(why),
            },
        };
        self.answers.push((reply, answer));
        Ok(())
    }

    /// Je Zeile ein Wort und seine Werte. Beträge in kleinsten Einheiten.
    pub(super) fn overview(&self) -> String {
        let live = || self.entries.iter().filter(|e| !e.closed && !e.gone);
        let mine = |fits: &dyn Fn(&Entry) -> bool| live().filter(|e| fits(e)).map(Entry::own).sum::<u64>();
        let opening = |e: &Entry| e.channel.as_ref().is_some_and(|c| c.is_started() && !c.is_closing()) && !e.funded && !e.spent && !e.leaving;
        // Ein Umzug in den nächsten Platz geht nicht über die Kette. Das Geld bleibt da, auch wenn dabei die Leitung abreißt.
        let stays = |e: &Entry| e.is_open() || e.is_moving();
        let ending = |e: &Entry| e.channel.as_ref().is_some_and(Channel::is_started) && !stays(e) && !opening(e) && e.over.is_none();
        let ready = live().any(Entry::is_ready);
        let state = match () {
            () if self.pocket.leaving.is_some() => if self.is_settled() { "off" } else { "closing" },
            () if ready => "ready",
            () if live().any(Entry::is_open) => "offline",
            () if live().any(Entry::is_lost) || self.seeking.iter().any(|s| s.unread || s.amount.is_none() && s.misses < 3) => "searching",
            // Wer sich mehrmals nicht meldet, soll niemanden aufhalten. Gesucht wird weiter, und das steht auch da:
            // Sonst hielte man Geld von früher für verloren.
            () if self.seeking.iter().any(|s| s.search && s.amount.is_none()) => "missing",
            () if self.seeking.iter().any(|s| s.amount.is_some()) || live().any(opening) => "opening",
            () => "empty",
        };
        let theirs: u64 = live().filter(|e| e.is_open()).filter_map(|e| e.channel.as_ref()).map(|c| c.state().balance[1 - c.me()]).max().unwrap_or(0);
        let mut text = format!(
            "state {state}\nbalance {}\nopening {}\nclosing {}\nreceive {theirs}\nnear {}\nsend {}",
            mine(&stays),
            mine(&|e| opening(e)),
            mine(&|e| ending(e)),
            mine(&Entry::is_ready),
            // Eine Zahlung geht durch einen einzigen Kanal.
            live().filter(|e| e.is_ready()).filter_map(|e| e.channel.as_ref()).map(Channel::balance).max().unwrap_or(0)
        );
        text += &format!("\nrun {}", self.show([mine(&|e| opening(e)), mine(&|e| ending(e))]));
        // Unsere Einzahlungen und Auszahlungen: Das Geld wechselt nur den Platz.
        for e in self.entries.iter() {
            let ends = e.channel.as_ref().and_then(Channel::finished).map(|tx| tx.txid());
            for id in e.deposit.iter().filter(|_| !e.gone).map(|d| d.txid()).chain(ends) {
                text += &format!("\nown {id}");
            }
        }
        // Eigene Zahlungen, die noch gesperrt sind und auf die gerade keine App wartet.
        for (amount, fee) in self.on_the_way() {
            text += &format!("\nheld {amount} {fee}");
        }
        text += &self.show_sends();
        text += &format!("\nreach {}", if self.direct.off { "off" } else { "on" });
        for (time, incoming, amount, fee) in self.history.list.iter().rev() {
            let (kind, fee, more) = if *incoming { ("in", 0, *fee) } else { ("out", *fee, 0) };
            text += &format!("\npayment {time} {kind} {amount} {fee} {}", more + 1);
        }
        text
    }

    /// `instant HOSTS` oder `chain`.
    fn quote(&self, text: &str) -> Reply {
        let invoice = self.read_invoice(text)?;
        paid::check(&self.dir, &invoice.hash)?;
        Ok(self.best_way(&invoice).map_or(USE_CHAIN.into(), |fee| format!("instant {fee}")))
    }
}

/// Alles, was der Dienst zum Starten braucht.
pub struct Setup {
    pub dir: PathBuf,
    pub params: Params,
    pub links: Links,
    /// Schickt der Node einen Befehl.
    pub node: Box<dyn FnMut(&str) -> Reply + Send>,
}

/// Laufende Kanäle einer App. Mit dem letzten Verweis endet der Dienst.
pub struct Service {
    events: Sender,
    /// Ohne Passwort noch erlaubt.
    free: Mutex<u64>,
    /// Woran der Dienst scheiterte.
    broken: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Service {
    /// Kehrt zurück, wenn die Wallet entsperrt ist und die Kanäle geladen sind.
    pub fn start(setup: Setup, password: &str) -> Result<Self, String> {
        let (events, inbox) = post(64);
        let (ready, started) = sync_channel(1);
        let (password, own, broken) = (Zeroizing::new(password.to_string()), events.clone(), Arc::new(Mutex::new(None)));
        let trouble = broken.clone();
        let thread = std::thread::spawn(move || {
            let Setup { dir, params, links, mut node } = setup;
            let wallets = Wallets { dir: &dir, params: &params, node: &mut *node, tell: &mut |_| {}, links, hosting: false, holding: false };
            let up = ready.clone();
            let end = serve(wallets, &password, None, own, &inbox, || drop(up.send(Ok(()))));
            if let Err(why) = end {
                *lock(&trouble) = Some(why.clone());
                let _ = ready.try_send(Err(why));
            }
        });
        let service = Service { events, free: Mutex::new(FREE_SUM), broken, thread: Some(thread) };
        started.recv().map_err(|_| "interner Fehler")??;
        Ok(service)
    }

    fn ask(&self, ask: Ask, patience: Duration) -> Result<Reply, RecvTimeoutError> {
        let (reply, answer) = sync_channel(1);
        let _ = self.events.send(Event::Ask(ask, reply));
        answer.recv_timeout(patience)
    }

    fn quick(&self, ask: Ask) -> Reply {
        self.ask(ask, QUICK).unwrap_or_else(|_| Err(lock(&self.broken).clone().unwrap_or("Die Node antwortet nicht".into())))
    }

    pub fn state(&self) -> Reply {
        Ok(format!("{}\nfree {}", self.quick(Ask::State)?, self.free()))
    }

    /// So viel geht gerade ohne Passwort.
    pub fn free(&self) -> u64 {
        FREE_EACH.min(*lock(&self.free))
    }

    /// Das Passwort wurde eben geprüft, die Grenze beginnt von vorn.
    pub fn approve(&self) {
        *lock(&self.free) = FREE_SUM;
    }

    /// Hat sich der Dienst selbst beendet?
    pub fn is_broken(&self) -> bool {
        lock(&self.broken).is_some()
    }

    pub fn bill(&self, amount: u64) -> Reply {
        self.quick(Ask::Bill(amount))
    }

    pub fn quote(&self, bill: &str) -> Reply {
        self.quick(Ask::Quote(bill.into()))
    }

    pub fn keep(&self, hosts: &[String]) -> Reply {
        self.quick(Ask::Keep(hosts.into()))
    }

    /// Wie viel Geld gleich auf der Kette frei wird.
    pub fn collect(&self) -> Result<u64, String> {
        self.quick(Ask::Collect).map(|sum| sum.parse().unwrap_or(0))
    }

    pub fn turn_off(&self) -> Reply {
        self.quick(Ask::TurnOff)
    }

    /// Lädt so viel auf. Höchstens `pocket::LIMIT` insgesamt.
    pub fn load(&self, amount: u64) -> Reply {
        self.quick(Ask::Order(amount, false))
    }

    /// Zahlt so viel aus. Antwort `all`: Es bliebe zu wenig übrig, nichts ist geschehen.
    pub fn unload(&self, amount: u64) -> Reply {
        self.quick(Ask::Order(amount, true))
    }

    pub fn auto(&self, on: bool) -> Reply {
        self.quick(Ask::Auto(on))
    }

    pub fn noted(&self) -> Reply {
        self.quick(Ask::Noted)
    }

    pub fn undo(&self) -> Reply {
        self.quick(Ask::Undo)
    }

    /// Liefert, ob die Suche jetzt erst beginnt.
    pub fn find(&self, codes: &[String]) -> Result<bool, String> {
        self.quick(Ask::Find(codes.into())).map(|text| text == "new")
    }

    /// `instant GEBÜHR` oder `chain`, siehe `Run::reach`. Startete die Wallet eben erst, wartet das ein paar Sekunden.
    pub fn reach(&self, to: &str, amount: u64) -> Reply {
        let start = Instant::now();
        loop {
            let way = self.quick(Ask::Reach(to.into(), amount))?;
            match way.strip_prefix("soon") {
                Some(rest) if start.elapsed() > SOON => return Ok(format!("{USE_CHAIN}{rest}")),
                Some(_) => std::thread::sleep(Duration::from_millis(200)),
                None => return Ok(way),
            }
        }
    }

    /// Zahlt so viel an eine Adresse, für jede Kennung `tag` nur einmal. `vault`: Das Passwort ist geprüft, und bis zu dieser
    /// Netzgebühr darf es auch aus dem Tresor gehen. Antwort `paid`, `vault GEBÜHR`, `waits`, `back`, `unclear` oder
    /// `unknown`. Bei `password` und `fee GEBÜHR` ist nichts bezahlt, und mit derselben Kennung geht es weiter.
    pub fn send(&self, tag: Tag, to: &str, amount: u64, again: bool, vault: Option<u64>) -> Reply {
        self.spend(amount, vault.is_some())?;
        let sent = self.ask(Ask::Send(tag, to.into(), amount, again, vault), direct::PATIENCE + QUICK);
        if vault.is_none() && matches!(&sent, Ok(Err(_))) || matches!(&sent, Ok(Ok(text)) if text == "password") {
            self.give_back(amount);
        }
        sent.unwrap_or_else(|_| Ok(UNKNOWN.into()))
    }

    pub fn resend_fee(&self, id: &str) -> Reply {
        self.quick(Ask::ResendFee(id.into()))
    }

    pub fn send_again(&self, id: &str, most: u64) -> Reply {
        self.quick(Ask::SendAgain(id.into(), most))
    }

    pub fn drop_sending(&self, id: &str) -> Reply {
        self.quick(Ask::Drop(id.into()))
    }

    pub fn receive(&self, on: bool) -> Reply {
        self.quick(Ask::Receiving(on))
    }

    pub fn front(&self, short: &str) -> Reply {
        self.quick(Ask::Front(short.into()))
    }

    /// Ohne Passwort nur bis zur Grenze.
    fn spend(&self, amount: u64, approved: bool) -> Result<(), String> {
        let mut free = lock(&self.free);
        if approved {
            *free = FREE_SUM;
        } else if amount > FREE_EACH.min(*free) {
            return Err("Für diesen Betrag ist das Passwort nötig".into());
        } else {
            *free -= amount;
        }
        Ok(())
    }

    fn give_back(&self, amount: u64) {
        let mut free = lock(&self.free);
        *free = (*free + amount).min(FREE_SUM);
    }

    /// Bezahlt eine Rechnung über `amount`. `approved`: Das Passwort wurde eben geprüft.
    /// Antwort `paid`, `waits` oder `USE_CHAIN`, dann ist nichts bezahlt.
    pub fn pay(&self, bill: &str, amount: u64, approved: bool) -> Reply {
        self.spend(amount, approved)?;
        let paid = self.ask(Ask::Pay(bill.into()), PATIENCE);
        // Nur was sicher nicht hinausging, zählt nicht mit.
        if !approved && matches!(&paid, Ok(Err(_))) || !approved && matches!(&paid, Ok(Ok(text)) if text == USE_CHAIN) {
            self.give_back(amount);
        }
        paid.unwrap_or_else(|_| Err(words::UNKNOWN.into()))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.events.send(Event::End);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
