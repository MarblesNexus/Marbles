//! Verbindung zum Kern. Ein eigener Thread spricht mit ihm, das Fenster wartet nie.

use eframe::egui::Context;
use marbles_app::Session;
use marbles_app::trf;
use marbles_app::words::{self, Hint, Level, tr};
pub use marbles_app::words::{money, short};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

pub const COIN: u64 = 100_000_000;

pub type Answer = Result<String, String>;

pub enum Reply {
    /// Werte des Netzes, und ob es schon eine Wallet gibt.
    Hello { params: String, wallet: bool },
    Connected(Answer),
    View(Answer),
    NewWords(Answer),
    /// Eingetippte Wörter: gültig oder nicht.
    Words(Answer),
    Created(Answer),
    /// Geprüfter Empfänger und Betrag.
    Payment(Result<Payee, String>),
    /// Neue Rechnung über diesen Betrag.
    Bill(u64, Answer),
    /// Diese zurückgekommene Zahlung aus dem Tresor schicken, und was das kostet.
    Resend(Order, Answer),
    /// Befehl aus einem Fenster mit Passwort.
    Signed(Answer),
    /// Adressbuch: Adresse und Name.
    Contacts(Vec<(String, String)>),
    /// Neue Version eingesetzt oder nicht.
    Updated(Answer),
    /// Frische Adressen auf einmal, für die Zwischenablage.
    Addresses(Answer),
    /// Sonstiger Befehl, dazu die Meldung bei Erfolg.
    Done(Answer, &'static str),
}

/// Wohin eine Zahlung geht, wie viel, und was der Kern zum Weg sagt.
pub enum Payee {
    Address(Target),
    Bill(String, u64, Way),
}

pub struct Target {
    pub address: String,
    pub units: u64,
    pub way: Way,
    /// Geht es sofort: Wie käme es sonst an? `None`: gar nicht.
    pub vault: Option<Way>,
    /// Mit einer Rechnung ginge es sofort.
    pub bill: bool,
    /// Dorthin ist noch eine Zahlung offen.
    pub again: bool,
    /// Kennung dieser einen Zahlung, wenn es sofort geht. Der Kern bezahlt sie nur einmal.
    pub tag: String,
}

/// Den Weg wählt der Kern, siehe `marbles::instant::Desk`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Way {
    /// Sofort, mit dieser Gebühr.
    Instant(u64),
    Block,
    /// Mit dem nächsten Block und dieser Gebühr. `true`: höher als sonst, weil viel los ist.
    Fee(u64, bool),
    /// Erst alles zusammenlegen.
    Collect,
}

impl Way {
    fn parse(word: &str) -> Self {
        match word.split_once(':').and_then(|(kind, fee)| Some((kind, fee.parse().ok()?))) {
            Some((kind, fee)) => Way::Fee(fee, kind == "busy"),
            None if word == "collect" => Way::Collect,
            None => word.parse().map_or(Way::Block, Way::Instant),
        }
    }

    pub fn text(self) -> String {
        match self {
            Way::Instant(fee) => trf!("Kommt sofort an, über Marble Run. Maut: {} Marbles.", money(fee)),
            Way::Fee(fee, busy) => if busy { tr(words::BUSY) } else { tr(words::BY_BLOCK_FEE) }.replace("{}", &money(fee)),
            Way::Block => tr(words::BY_BLOCK).into(),
            Way::Collect => tr(words::COLLECT).into(),
        }
    }
}

impl Payee {
    /// Prüft, was im Empfängerfeld steht. Bei einer Rechnung steht der Betrag schon fest.
    pub fn read(s: &Session, to: String, amount: &str) -> Result<Self, String> {
        let bad = || tr("Betrag nicht lesbar").to_string();
        let units = |text: &str| text.parse::<u64>().map_err(|_| bad());
        let line = if to.starts_with("marbles-pay-") {
            format!("check-pay {to}")
        } else {
            format!("check-pay {to} {}", plain(units(&s.call(&format!("parse-amount {amount}"))?)?))
        };
        let answer = s.call(&line)?;
        match answer.split(' ').collect::<Vec<_>>()[..] {
            ["bill", amount, _, way] => Ok(Payee::Bill(to, units(amount)?, Way::parse(way))),
            ["address", amount, way, ref more @ ..] => Ok(Payee::Address(Target {
                address: to,
                units: units(amount)?,
                way: Way::parse(way),
                vault: more.iter().find_map(|w| w.strip_prefix("vault:")).map(Way::parse),
                bill: more.contains(&"bill"),
                again: more.contains(&"again"),
                tag: more.iter().find_map(|w| w.strip_prefix("tag:")).unwrap_or_default().into(),
            })),
            _ => Err(bad()),
        }
    }
}

type Job = Box<dyn FnOnce(&Session) -> Reply + Send>;

enum Task {
    /// Der Reihe nach.
    Next(Job),
    /// Kann auf andere warten, soll also nichts aufhalten.
    Aside(Job),
}

pub struct Core {
    jobs: Option<Sender<Task>>,
    pub replies: Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
    session: Option<Arc<Session>>,
}

impl Core {
    pub fn start(session: Session, ctx: Context) -> Self {
        let (jobs, inbox) = channel::<Task>();
        let (out, replies) = channel();
        let session = Arc::new(session);
        let own = session.clone();
        let thread = std::thread::spawn(move || {
            let mut live = false;
            let mut aside: Vec<JoinHandle<()>> = vec![];
            loop {
                match inbox.recv_timeout(Duration::from_secs(1)) {
                    Ok(Task::Aside(job)) => {
                        let (session, out, ctx) = (session.clone(), out.clone(), ctx.clone());
                        aside.retain(|t| !t.is_finished());
                        aside.push(std::thread::spawn(move || {
                            let _ = out.send(job(&session));
                            ctx.request_repaint();
                        }));
                    }
                    Ok(Task::Next(job)) => {
                        let reply = job(&session);
                        live |= matches!(reply, Reply::Connected(Ok(_)));
                        if out.send(reply).is_err() {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if live {
                    let view = session.call("view");
                    if view.is_err() {
                        // Eine fremde Node wurde beendet: selbst weitermachen.
                        let _ = session.call("connect");
                    }
                    let _ = out.send(Reply::View(view));
                    if let Ok(text) = session.call("contacts") {
                        let all = text.lines().filter_map(|l| l.split_once(' ')).map(|(a, n)| (a.into(), n.into()));
                        let _ = out.send(Reply::Contacts(all.collect()));
                    }
                }
                ctx.request_repaint();
            }
            aside.into_iter().for_each(|t| drop(t.join()));
            // Mit `session` endet auch die eigene Node.
        });
        Core { jobs: Some(jobs), replies, thread: Some(thread), session: Some(own) }
    }

    /// Ohne Kern, für die Vorschau.
    pub fn none() -> Self {
        Core { jobs: None, replies: channel().1, thread: None, session: None }
    }

    pub fn run(&self, job: impl FnOnce(&Session) -> Reply + Send + 'static) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Task::Next(Box::new(job)));
        }
    }

    /// Für Zahlungen: Die Anzeige läuft weiter, während sie auf Antwort warten.
    pub fn run_aside(&self, job: impl FnOnce(&Session) -> Reply + Send + 'static) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Task::Aside(Box::new(job)));
        }
    }

    /// Wartet, bis die Node alles gespeichert hat.
    pub fn stop(&mut self) {
        // Was gerade wartet, soll das Beenden nicht aufhalten. Danach gehört die Sitzung nur
        // noch dem Thread, mit ihr endet die Node.
        if let Some(session) = self.session.take() {
            let _ = session.call("leave");
        }
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Mined,
    Received,
    Sent,
    Own,
}

/// Eine Zahlung im Verlauf. Ohne Höhe wartet sie noch auf einen Block.
#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    pub kind: Kind,
    pub block: Option<(u64, i64)>,
    pub amount: u64,
    pub fee: u64,
    pub txid: String,
    /// Wie sicher sie ist, in Worten des Kerns.
    pub state: (Level, String),
}

impl Entry {
    fn word(&self) -> &'static str {
        match self.kind {
            Kind::Mined => "mined",
            Kind::Received => "in",
            Kind::Sent => "out",
            Kind::Own => "self",
        }
    }

    /// Was man über sie wissen sollte.
    pub fn about(&self) -> &'static str {
        words::about(self.word(), self.block.is_none(), &self.txid, self.state.0)
    }

    pub fn can_speed_up(&self) -> bool {
        words::can_speed_up(self.word(), self.block.is_none(), &self.txid)
    }

    /// Ging sie über Marble Run?
    pub fn is_quick(&self) -> bool {
        words::is_quick(&self.txid)
    }
}

/// Sofortzahlungen, siehe `marbles::instant::Desk`.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Instant {
    /// `none`, `off`, `locked`, `searching`, `opening`, `offline`, `empty`, `ready` oder `closing`.
    pub state: String,
    pub balance: u64,
    /// So viel lässt sich gerade empfangen.
    pub room: u64,
    /// So viel geht je Zahlung ohne Passwort.
    pub free: u64,
}

/// Tresor und Marble Run, siehe `sides` in `marbles::instant::desk`.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Run {
    pub vault: u64,
    pub inside: u64,
    pub moving: u64,
    /// Zurück in den Tresor?
    pub down: bool,
    /// Anteil des Weges, der schon geschafft ist.
    pub part: f32,
    /// Lädt Marbles von selbst nach?
    pub auto: bool,
    /// So viel lässt sich noch aufladen.
    pub most: u64,
    /// Groß zu zeigen: Tresor und Marble Run, wenn alles angekommen ist.
    pub goal: [u64; 2],
    /// Fertige Sätze: unter Marble Run und ein Hinweis mit Namen und Betrag für den Tresor.
    pub says: String,
    pub note: Option<(String, u64, String)>,
    /// Was hinter der Uhr steht. Leer: Alles ist schon frei.
    pub clock: Vec<String>,
    /// Was danach vorgemerkt ist.
    pub next: Option<String>,
}

/// Eine Zahlung, bei der der Nutzer etwas entscheiden kann.
#[derive(Clone, PartialEq, Debug)]
pub struct Order {
    pub id: String,
    /// `back`, `stuck` oder `unclear`.
    pub state: String,
    pub text: String,
}

/// Stand der Node, aus der Antwort auf `view`.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Snapshot {
    pub height: u64,
    pub peers: usize,
    pub available: u64,
    pub maturing: u64,
    pub pending: u64,
    pub address: String,
    /// Kommt an `address` Geld sofort an, steht hier ihre kurze Form.
    pub short: Option<String>,
    /// Soll es sofort ankommen? `None`: Das ist hier nicht zu wählen.
    pub reach: Option<bool>,
    pub orders: Vec<Order>,
    /// Adressen aus dem Adressbuch, an die noch nie etwas ging.
    pub unpaid: Vec<String>,
    pub entries: Vec<Entry>,
    /// Alles je Geminte. Unter `entries` steht davon eine Zeile je Tag.
    pub mined: words::Mined,
    /// Was das Guthaben veränderte: Zeit, Zugang, Abgang. Auch, was keine Zahlung ist.
    pub steps: Vec<(i64, u64, u64)>,
    pub threads: usize,
    pub rate: u64,
    pub hints: Vec<Hint>,
    pub instant: Instant,
    pub run: Run,
    /// Bleibt die Internetadresse beim Bezahlen verborgen? `None`: Das ist hier nicht zu wählen.
    pub hidden: Option<bool>,
}

impl Snapshot {
    pub fn parse(text: &str) -> Self {
        let mut s = Snapshot::default();
        for line in text.lines() {
            let w: Vec<&str> = line.split(' ').collect();
            let word = |i: usize| w.get(i).copied().unwrap_or_default();
            let int = |i: usize| word(i).parse::<u64>().unwrap_or(0);
            let state = |i: usize| (Level::parse(word(i)), w.get(i + 1..).unwrap_or_default().join(" "));
            let kind = match word(1) {
                "mined" => Some(Kind::Mined),
                "in" => Some(Kind::Received),
                "out" => Some(Kind::Sent),
                "self" => Some(Kind::Own),
                _ => None,
            };
            // Eine Tageszeile fasst nur zusammen, was als `move` noch einmal genauer kommt.
            if let ("entry" | "move", Some(kind)) = (w[0], kind) && words::mined_count(word(6)).is_none() {
                s.steps.push(match kind {
                    Kind::Mined | Kind::Received => (int(3) as i64, int(4), 0),
                    Kind::Sent => (int(3) as i64, 0, int(4) + int(5)),
                    Kind::Own => (int(3) as i64, 0, int(5)),
                });
            }
            match (w[0], kind) {
                ("chain", _) => s.height = int(1),
                ("balance", _) => (s.available, s.maturing, s.pending) = (int(1), int(2), int(3)),
                ("receive", _) => s.address = word(1).into(),
                ("short", _) => s.short = Some(word(1).into()),
                ("reach", _) => s.reach = Some(word(1) == "on"),
                ("order", _) => s.orders.push(Order { id: word(1).into(), state: word(2).into(), text: w.get(3..).unwrap_or_default().join(" ") }),
                ("mined", _) => s.mined = words::Mined::parse(line),
                ("unpaid", _) => s.unpaid.push(word(1).into()),
                ("peers", _) => s.peers = int(1) as usize,
                ("mining", _) => (s.threads, s.rate) = (int(1) as usize, int(2)),
                ("instant", _) => s.instant = Instant { state: word(1).into(), balance: int(2), room: int(5), free: int(6) },
                ("run", _) => {
                    let part = 1.0 - int(5) as f32 / int(6).max(1) as f32;
                    s.run = Run { vault: int(1), inside: int(2), moving: int(3), down: word(4) == "down", part: part.clamp(0.0, 1.0), auto: int(7) == 1, most: int(9), ..Run::default() };
                }
                ("says", _) => s.run.says = w[1..].join(" "),
                ("goal", _) => s.run.goal = [int(1), int(2)],
                ("next", _) => s.run.next = Some(w.get(3..).unwrap_or_default().join(" ")),
                ("clock", _) => s.run.clock.push(w[1..].join(" ")),
                ("note", _) => s.run.note = Some((word(1).into(), int(2), w.get(3..).unwrap_or_default().join(" "))),
                ("tor", _) => s.hidden = Some(["on", "failed"].contains(&word(1))),
                ("hint", _) => s.hints.extend(Hint::parse(&w[1..].join(" "))),
                ("wait", Some(kind)) => {
                    s.entries.push(Entry { kind, block: None, amount: int(2), fee: int(3), txid: word(4).into(), state: state(5) });
                }
                ("entry", Some(kind)) => {
                    let block = Some((int(2), int(3) as i64));
                    s.entries.push(Entry { kind, block, amount: int(4), fee: int(5), txid: word(6).into(), state: state(7) });
                }
                _ => {}
            }
        }
        s
    }

    /// Der Kern antwortet nicht mehr.
    pub fn fail(&mut self, why: &str) {
        self.hints.retain(|h| h.name != "trouble");
        self.hints.push(Hint::trouble(why));
    }

    pub fn total(&self) -> u64 {
        self.together() + self.maturing
    }

    /// Tresor, Marble Run und was dazwischen unterwegs ist.
    pub fn together(&self) -> u64 {
        self.run.vault + self.run.inside + self.run.moving
    }

    /// Alles, was sich gerade ausgeben lässt, sofort oder über die Kette.
    pub fn spendable(&self) -> u64 {
        self.available + self.instant.balance
    }

    /// Gibt es in diesem Netz Marble Run?
    pub fn has_run(&self) -> bool {
        !matches!(self.instant.state.as_str(), "" | "none")
    }

    /// Erst nach dem Passwort wissen wir, was in Marble Run liegt.
    pub fn is_locked(&self) -> bool {
        self.instant.state == "locked"
    }

    /// Lässt sich sofort bezahlen und empfangen?
    pub fn is_instant(&self) -> bool {
        self.instant.state == "ready"
    }

    /// Guthaben samt gesperrter Beträge nach jeder bestätigten Zahlung, rückwärts gerechnet.
    pub fn history(&self) -> Vec<(i64, u64)> {
        let mut total = self.total();
        let mut points = Vec::new();
        // Was noch auf seinen Block wartet, ist schon abgezogen, war vorher aber da.
        let leaving: u64 = self.entries.iter().filter(|e| e.block.is_none()).map(|e| match e.kind {
            Kind::Sent => e.amount + e.fee,
            Kind::Own => e.fee,
            _ => 0,
        }).sum();
        if leaving > 0 && !self.steps.is_empty() {
            points.push((now(), total));
            total += leaving;
        }
        for (time, gain, loss) in &self.steps {
            points.push((*time, total));
            total = (total + loss).saturating_sub(*gain);
        }
        if let Some(&(first, _)) = points.last() {
            points.push((first, total));
        }
        points.reverse();
        // Zeitstempel dürfen in der Kette ein wenig zurückspringen.
        for i in 1..points.len() {
            points[i].0 = points[i].0.max(points[i - 1].0);
        }
        points
    }
}

/// Exakt, für Befehle an den Kern.
pub fn plain(units: u64) -> String {
    format!("{}.{:08}", units / COIN, units % COIN)
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn ago(time: i64) -> String {
    let seconds = (now() - time).max(0);
    match seconds {
        0..60 => tr("gerade eben").into(),
        60..3600 => trf!("vor {} Min.", seconds / 60),
        3600..86400 => trf!("vor {} Std.", seconds / 3600),
        86400..172_800 => tr("gestern").into(),
        _ => trf!("vor {} Tagen", seconds / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eine ganze Zahlung durch die Brücke, wie sie das Fenster ausführt.
    #[test]
    fn payment_from_start_to_confirmation() {
        let base = std::env::temp_dir().join(format!("marbles-desktop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let open = |name: &str| {
            let s = Session::open("regtest", &base.join(name), "").unwrap();
            let words = s.call("new-words").unwrap();
            s.call(&format!("create {} {words}", hex::encode("nur ein Test"))).unwrap();
            s.call("connect").unwrap();
            s
        };
        let view = |s: &Session| Snapshot::parse(&s.call("view").unwrap());
        let (a, b) = (open("a"), open("b"));
        a.call("generate 1").unwrap();
        assert_eq!(view(&a).mined.next(1, 5).unwrap().0, 4);
        a.call("generate 5").unwrap();
        let before = view(&a);
        assert_eq!((before.history()[0].1, before.history().last().unwrap().1), (0, before.total()));
        let line = format!("send {} {} {}", view(&b).address, plain(150_000_001), hex::encode("nur ein Test"));
        a.call(&line).unwrap();
        let waiting = view(&a);
        assert_eq!((waiting.entries[0].kind, waiting.entries[0].block), (Kind::Sent, None));
        assert_eq!(waiting.total(), before.total() - 150_000_001 - waiting.entries[0].fee, "sofort abgezogen");
        let points = waiting.history();
        assert_eq!((points[points.len() - 2].1, points[points.len() - 1].1), (before.total(), waiting.total()), "die Kurve fällt erst jetzt");
        a.call("generate 1").unwrap();
        let after = view(&a);
        let find = |kind| after.entries.iter().find(|e| e.kind == kind).unwrap();
        assert_eq!(after.total(), before.total() + (after.mined.sum - before.mined.sum) - 150_000_001 - find(Kind::Sent).fee);
        assert_eq!((after.mined.count, find(Kind::Mined).amount), (7, after.mined.sum));
        assert_eq!(after.history().last().unwrap().1, after.total());
        assert_eq!(after.history()[0].1, 0, "die Kurve kennt jeden Block");
        drop((a, b));
        std::fs::remove_dir_all(&base).unwrap();
    }
}
