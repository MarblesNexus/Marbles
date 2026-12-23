//! Wallet-Oberfläche im Terminal: `marbles` ohne weiteren Befehl.
//!
//! `App` hält den Zustand und verarbeitet Tasten, `draw` zeichnet ihn. Läuft schon eine
//! Node, spricht die Oberfläche mit ihr, sonst startet sie selbst eine.

mod draw;
mod scene;

use crate::mailbox::Recipient;
use crate::dial::Links;
use crate::ledger::now;
use crate::miner::Mode;
use crate::node::{self, Config, Handle};
use crate::params::{COIN, Params};
use crate::pow::Pow;
use crate::release::Version;
use crate::helper::Helper;
use crate::instant::{Desk, USE_CHAIN};
use crate::passwords;
use crate::signer::Signer;
use crate::tor::Engine;
use crate::update::{self, Package};
use crate::wallet::WalletFile;
use crate::trf;
use crate::words::{self, Hint, Level, Mined, mark, reply, say, tr};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use ratatui::crossterm::execute;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

const REFRESH: Duration = Duration::from_millis(700);
/// So lange bleibt eine Meldung in der Fußzeile.
const NOTE_TIME: Duration = Duration::from_secs(6);
/// Abstand der Bilder, solange Murmeln rollen.
const FRAME: Duration = Duration::from_millis(60);
/// Länger kann auch in kleinen Netzen kein Block auf sich warten lassen.
const STALE: u64 = 3600;

pub struct Options {
    pub params: Params,
    pub dir: PathBuf,
    pub listen: Option<SocketAddr>,
    pub onion: Option<SocketAddr>,
    pub links: Links,
    /// Öffentliche Adressen von Vermittlern, und ob auch die mitgelieferten gelten.
    pub hosts: Vec<String>,
    pub built_in: bool,
    pub max_peers: usize,
    pub public: bool,
    pub mode: Mode,
    /// `None`: sparsamer Vorschlag der Oberfläche.
    pub threads: Option<usize>,
    pub mine: bool,
    pub prune: bool,
    pub make_pow: fn() -> Box<dyn Pow>,
    /// Befehl, der die Node als eigenen Prozess startet. Ohne ihn läuft sie in diesem mit.
    pub helper: Option<fn() -> io::Result<Command>>,
    /// Siehe `node::Config`.
    pub tor: Option<Engine>,
}

enum Backend {
    None,
    Own(Handle),
    /// Unsere eigene in einem eigenen Prozess, endet mit uns.
    Helper(#[allow(dead_code)] Helper),
    /// Eine schon laufende Node.
    Other,
}

/// Eine Eingabezeile.
#[derive(Default)]
struct Field {
    text: Zeroizing<String>,
    secret: bool,
}

impl Field {
    fn secret() -> Self {
        Field { secret: true, ..Field::default() }
    }
    fn insert(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control() || c.is_whitespace()) {
            // Der alte Speicher würde beim Wachsen nicht gelöscht.
            if self.text.len() + c.len_utf8() > self.text.capacity() {
                let mut bigger = Zeroizing::new(String::with_capacity((self.text.capacity() * 2).max(512)));
                bigger.push_str(&self.text);
                self.text = bigger;
            }
            self.text.push(if c.is_whitespace() { ' ' } else { c });
        }
    }
    fn clear(&mut self) {
        self.text.zeroize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Receive,
    Send,
    History,
    Mining,
}
const TABS: [(Tab, &str); 5] = [
    (Tab::Overview, mark("Übersicht")),
    (Tab::Receive, mark("Empfangen")),
    (Tab::Send, mark("Senden")),
    (Tab::History, mark("Verlauf")),
    (Tab::Mining, mark("Mining")),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendStep {
    Edit,
    Confirm,
}

struct SendForm {
    /// Empfänger, Betrag, Passwort.
    fields: [Field; 3],
    focus: usize,
    step: SendStep,
    amount: u64,
    /// Aus dem Adressbuch, wenn ein Name eingegeben wurde.
    name: Option<String>,
    /// Der Empfänger ist eine Rechnung.
    bill: bool,
    /// Was `Desk` zum Weg sagt: die Gebühr, wenn es sofort geht, sonst `chain` oder `collect`.
    way: String,
    /// Mit einer Rechnung ginge es sofort.
    faster: bool,
    /// Geht es an eine Adresse sofort: Wie käme es sonst an? `None`: gar nicht.
    vault: Option<String>,
    /// Kennung dieser einen Zahlung, wenn es sofort geht. Der Kern bezahlt sie nur einmal.
    tag: String,
    /// So viel Netzgebühr steht da. Ist sie noch nicht bekannt, fragt der Kern nach, bevor er etwas aus dem Tresor schickt.
    most: u64,
    /// Der Kern nannte eben eine höhere. Der nächste Druck stimmt ihr zu.
    raised: bool,
    /// Dorthin ist noch eine Zahlung offen.
    again: bool,
    /// Ohne Passwort ging es eben nicht.
    asks: bool,
    /// Es wurde schon einmal gesendet. Ein zweiter Weg daneben könnte zweimal zahlen.
    tried: bool,
}

/// Wofür das kleine Fenster gerade etwas wissen will.
#[derive(Clone, PartialEq, Eq)]
enum Prompt {
    /// Passwort zum Beschleunigen dieser Zahlung.
    SpeedUp(String),
    /// Passwort für diesen Befehl zu Marble Run.
    Instant(String),
    /// So viel aufladen oder auszahlen.
    Move { down: bool },
    /// Betrag für eine Rechnung.
    Request,
    /// Passwort für diese zurückgekommene Zahlung, und so viel Netzgebühr steht da.
    Order(String, u64),
}

/// Sofortzahlungen, siehe `Desk`.
#[derive(Default, Clone)]
struct Quick {
    state: String,
    balance: u64,
    /// So viel lässt sich gerade empfangen.
    room: u64,
    free: u64,
}

/// Tresor und Marble Run, siehe `sides` in `instant/desk.rs`.
#[derive(Default, Clone)]
struct Run {
    vault: u64,
    inside: u64,
    moving: u64,
    down: bool,
    /// So viel Prozent des Weges sind geschafft.
    done: usize,
    auto: bool,
    most: u64,
    /// Groß zu zeigen: Tresor und Marble Run, wenn alles angekommen ist.
    goal: [u64; 2],
    says: String,
    /// Name und Satz.
    note: Option<(String, String)>,
    /// Was hinter der Uhr steht. Leer: Alles ist frei.
    clock: Vec<String>,
    /// Was danach vorgemerkt ist.
    next: Option<String>,
}

impl Run {
    fn together(&self) -> u64 {
        self.vault + self.inside + self.moving
    }
}

impl SendForm {
    fn new() -> Self {
        let fields = [Field::default(), Field::default(), Field::secret()];
        SendForm { fields, focus: 0, step: SendStep::Edit, amount: 0, name: None, bill: false, way: String::new(), faster: false, vault: None, tag: String::new(), most: 0, raised: false, again: false, asks: false, tried: false }
    }
}

impl SendForm {
    /// Geht es sofort und ohne Passwort?
    fn is_free(&self, free: u64) -> bool {
        self.is_instant() && !self.asks && self.amount <= free
    }

    fn is_instant(&self) -> bool {
        self.way.parse::<u64>().is_ok()
    }

    /// Was nach `check-pay` für eine Adresse dasteht.
    fn read(&mut self, answer: &str) {
        let words: Vec<_> = answer.split(' ').skip(2).collect();
        self.way = words.first().unwrap_or(&"").to_string();
        self.vault = words.iter().find_map(|w| w.strip_prefix("vault:")).map(String::from);
        self.raised = false;
        self.tag = words.iter().find_map(|w| w.strip_prefix("tag:")).unwrap_or_default().into();
        self.most = self.vault.as_ref().and_then(|way| way.split_once(':')?.1.parse().ok()).unwrap_or(0);
        (self.faster, self.again, self.asks, self.tried) = (words.contains(&"bill"), words.contains(&"again"), false, false);
    }

    fn line(&self) -> String {
        let (to, amount) = (self.fields[0].text.trim(), plain(self.amount));
        match () {
            () if self.bill => format!("pay {to}"),
            () if self.is_instant() => format!("send-now {} {to} {amount} {} {}", self.tag, if self.again { "again" } else { "once" }, self.most),
            () => format!("send {to} {amount}"),
        }
    }
}

enum Screen {
    Welcome { restore: bool },
    /// Nur beim Wiederherstellen.
    EnterWords(Field),
    Password { words: Option<Zeroizing<String>>, fields: [Field; 2], focus: usize },
    ShowWords { words: Zeroizing<String>, password: Zeroizing<String> },
    /// Fragt drei Wörter ab, `ask` sind ihre Nummern ab 0.
    CheckWords { words: Zeroizing<String>, password: Zeroizing<String>, ask: [usize; 3], done: usize, field: Field },
    Wallet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    kind: String,
    /// `None`: wartet noch auf einen Block.
    block: Option<(u64, u64)>,
    amount: u64,
    fee: u64,
    txid: String,
    /// Wie sicher sie ist, in Worten des Kerns.
    state: (Level, String),
}

impl Entry {
    fn about(&self) -> &'static str {
        words::about(&self.kind, self.block.is_none(), &self.txid, self.state.0)
    }
}

/// Letzter Stand der Node.
#[derive(Default)]
struct View {
    height: u64,
    tip_time: u64,
    peers: usize,
    balance: [u64; 3],
    receive: String,
    /// Kommt an `receive` Geld sofort an, steht hier ihre kurze Form.
    short: Option<String>,
    /// Soll es sofort ankommen? `None`: Das ist hier nicht zu wählen.
    reach: Option<bool>,
    /// Zahlungen, bei denen der Nutzer etwas entscheiden kann: Kennung, Zustand und Satz.
    orders: Vec<[String; 3]>,
    /// Adressen aus dem Adressbuch, an die noch nie etwas ging.
    unpaid: Vec<String>,
    entries: Vec<Entry>,
    mined: Mined,
    /// Was das Guthaben veränderte: Zeit, Zugang, Abgang. Auch, was keine Zahlung ist.
    steps: Vec<(u64, u64, u64)>,
    shared: Vec<(String, String, u64)>,
    threads: usize,
    rate: u64,
    hints: Vec<Hint>,
    quick: Quick,
    run: Run,
    /// Bleibt die Internetadresse beim Bezahlen verborgen? `None`: Das ist hier nicht zu wählen.
    hidden: Option<bool>,
}

impl View {
    fn parse(text: &str) -> Self {
        let mut v = View::default();
        for line in text.lines() {
            let parts: Vec<_> = line.split(' ').collect();
            let n = |i: usize| parts.get(i).and_then(|w| w.parse::<u64>().ok()).unwrap_or(0);
            let s = |i: usize| parts.get(i).unwrap_or(&"").to_string();
            let state = |i: usize| (Level::parse(&s(i)), parts.get(i + 1..).unwrap_or_default().join(" "));
            // Eine Tageszeile fasst nur zusammen, was als `move` noch einmal genauer kommt.
            if matches!(parts[0], "entry" | "move") && words::mined_count(&s(6)).is_none() {
                v.steps.push(match parts.get(1) {
                    Some(&("mined" | "in")) => (n(3), n(4), 0),
                    Some(&"out") => (n(3), 0, n(4) + n(5)),
                    _ => (n(3), 0, n(5)),
                });
            }
            match parts[0] {
                "chain" => (v.height, v.tip_time) = (n(1), n(2)),
                "balance" => v.balance = [n(1), n(2), n(3)],
                "receive" => v.receive = s(1),
                "short" => v.short = Some(s(1)),
                "reach" => v.reach = Some(parts.get(1) == Some(&"on")),
                "order" => v.orders.push([s(1), s(2), parts.get(3..).unwrap_or_default().join(" ")]),
                "mined" => v.mined = Mined::parse(line),
                "unpaid" => v.unpaid.push(s(1)),
                "peers" => v.peers = n(1) as usize,
                "mining" => (v.threads, v.rate) = (n(1) as usize, n(2)),
                "instant" => v.quick = Quick { state: s(1), balance: n(2), room: n(5), free: n(6) },
                "run" => {
                    let done = 100 - (100 * n(5) / n(6).max(1)).min(100) as usize;
                    v.run = Run { vault: n(1), inside: n(2), moving: n(3), down: s(4) == "down", done, auto: n(7) == 1, most: n(9), ..Run::default() };
                }
                "says" => v.run.says = parts[1..].join(" "),
                "goal" => v.run.goal = [n(1), n(2)],
                "next" => v.run.next = Some(parts.get(3..).unwrap_or_default().join(" ")),
                "clock" => v.run.clock.push(parts[1..].join(" ")),
                "note" => v.run.note = Some((s(1), parts.get(3..).unwrap_or_default().join(" "))),
                "hint" => v.hints.extend(Hint::parse(line.split_once(' ').unwrap_or_default().1)),
                "tor" => v.hidden = Some(matches!(s(1).as_str(), "on" | "failed")),
                "wait" => v.entries.push(Entry { kind: s(1), block: None, amount: n(2), fee: n(3), txid: s(4), state: state(5) }),
                "entry" => v.entries.push(Entry {
                    kind: s(1),
                    block: Some((n(2), n(3))),
                    amount: n(4),
                    fee: n(5),
                    txid: s(6),
                    state: state(7),
                }),
                "shared" => v.shared.push((s(1), trf!("{} von {}", n(2), n(3)), n(4))),
                _ => {}
            }
        }
        v
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Good,
    Bad,
}

pub struct App {
    options: Options,
    wallet_path: PathBuf,
    backend: Backend,
    screen: Screen,
    tab: Tab,
    form: SendForm,
    /// Adressbuch: Adresse und Name.
    contacts: Vec<(String, String)>,
    /// Ausgewählte Zeile im Verlauf.
    selected: usize,
    /// Zeigt unter „Empfangen“ die kurze Adresse statt der für sofort.
    wants_short: bool,
    prompt: Option<(Prompt, Field)>,
    /// Nach dem Passwort für Sofortzahlungen fragen wir von selbst nur einmal.
    has_asked: bool,
    /// Betrag und Code der Rechnung, die unter Empfangen steht.
    bill: Option<(u64, String)>,
    desk: Arc<Desk>,
    /// Eine Zahlung ist unterwegs. Manche wartet erst auf einen Block.
    sending: Option<Receiver<Result<String, String>>>,
    view: View,
    updated: Option<Instant>,
    note: Option<(Tone, String, Instant)>,
    /// Holt gerade die neue Version. Danach startet `main` sie.
    updating: Option<Receiver<Result<Version, String>>>,
    restart: bool,
    /// Vorgeschlagene Mining-Threads.
    threads: usize,
    truecolor: bool,
    scene: scene::Scene,
    /// Sollen die Murmeln rollen?
    moving: bool,
    /// Höchster selbst geminter Block, sobald bekannt.
    mined: Option<u64>,
    quit: bool,
}

impl App {
    pub fn new(options: Options) -> Self {
        let wallet_path = options.dir.join("wallet.txt");
        let screen = if wallet_path.exists() { Screen::Wallet } else { Screen::Welcome { restore: false } };
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        // Zwei Threads bringen im kleinen Netz genauso viel und stören nicht.
        let threads = options.threads.unwrap_or(2).clamp(1, cores);
        let at = options.dir.clone();
        let node = Arc::new(move |line: &str| node::control::send(&at, line).unwrap_or(Err(mark("Die Node wurde beendet").into())));
        let desk = Arc::new(Desk::new(options.dir.clone(), options.params.clone(), options.links.clone(), options.hosts.clone(), options.built_in, node));
        App {
            options,
            wallet_path,
            backend: Backend::None,
            screen,
            tab: Tab::Overview,
            form: SendForm::new(),
            contacts: vec![],
            selected: 0,
            prompt: None,
            wants_short: false,
            has_asked: false,
            bill: None,
            desk,
            sending: None,
            view: View::default(),
            updated: None,
            note: None,
            updating: None,
            restart: false,
            threads,
            truecolor: std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit"),
            scene: scene::Scene::new(),
            moving: true,
            mined: None,
            quit: false,
        }
    }

    /// Verbindet mit der Node oder startet eine. Dauert bei langer Kette etwas.
    fn connect(&mut self) -> io::Result<()> {
        if !matches!(self.screen, Screen::Wallet) || !matches!(self.backend, Backend::None) {
            return Ok(());
        }
        if node::control::send(&self.options.dir, "status").is_some() {
            self.backend = Backend::Other;
            return Ok(());
        }
        if let Some(helper) = self.options.helper {
            self.backend = Backend::Helper(Helper::start(helper()?).map_err(io::Error::other)?);
            return Ok(());
        }
        self.backend = Backend::Own(node::spawn(Config {
            params: self.options.params.clone(),
            dir: self.options.dir.clone(),
            listen: self.options.listen,
            onion: self.options.onion,
            links: self.options.links.clone(),
            max_peers: self.options.max_peers,
            public: self.options.public,
            mine: self.options.mine.then_some((self.options.mode, self.threads)),
            make_pow: self.options.make_pow,
            prune: self.options.prune,
            tor: self.options.tor.clone(),
            verbose: false,
        })?);
        Ok(())
    }

    fn command(&self, line: &str) -> Result<String, String> {
        if !matches!(self.backend, Backend::None)
            && let Some(answer) = self.desk.line(line)
        {
            return reply(line.split(' ').next().unwrap_or_default(), answer);
        }
        let mut node = |line: &str| self.ask(line);
        let mut signer = Signer { dir: &self.options.dir, params: &self.options.params, node: &mut node };
        let answer = signer.line(line).unwrap_or_else(|| self.ask(line));
        reply(line.split(' ').next().unwrap_or_default(), answer)
    }

    fn ask(&self, line: &str) -> Result<String, String> {
        match &self.backend {
            Backend::Own(handle) => handle.command(line),
            Backend::Other | Backend::Helper(_) => {
                node::control::send(&self.options.dir, line).unwrap_or(Err(mark("Die Node wurde beendet").into()))
            }
            _ => Err(mark("Noch nicht verbunden").into()),
        }
    }

    fn with_password(&self, line: &str, password: &str) -> Result<String, String> {
        if password.is_empty() {
            return Err(tr("Bitte das Passwort eingeben").into());
        }
        let hex = Zeroizing::new(hex::encode(password));
        self.command(&Zeroizing::new(format!("{line} {}", *hex)))
    }

    fn refresh(&mut self) {
        self.updated = Some(Instant::now());
        match self.command("view") {
            Ok(text) => {
                self.view = View::parse(&text);
                if self.view.quick.state == "locked" && self.prompt.is_none() && !std::mem::replace(&mut self.has_asked, true) {
                    self.prompt = Some((Prompt::Instant("unlock".into()), Field::secret()));
                }
                self.selected = self.selected.min(self.view.entries.len().saturating_sub(1));
                self.celebrate();
            }
            Err(e) => {
                self.view.hints.retain(|h| h.name != "trouble");
                self.view.hints.push(Hint::trouble(&e));
            }
        }
        if self.tab == Tab::Send
            && let Ok(text) = self.command("contacts")
        {
            self.contacts = text.lines().filter_map(|l| l.split_once(' ')).map(|(a, n)| (a.into(), n.into())).collect();
        }
    }

    /// Für jeden neuen eigenen Block fällt eine goldene Murmel ins Bild.
    fn celebrate(&mut self) {
        let (height, amount) = self.view.mined.newest;
        if self.mined.is_some_and(|old| height > old) {
            self.scene.reward();
            if self.note.is_none() {
                self.say(Tone::Good, trf!("Block gefunden: + {} Marbles", draw::short(amount)));
            }
        }
        self.mined = Some(height);
    }

    /// Zur nächsten Sprache, auch für das nächste Mal.
    fn language(&mut self) {
        words::choose(&self.options.dir, words::lang().next());
        self.updated = None;
    }

    fn say(&mut self, tone: Tone, text: impl Into<String>) {
        self.note = Some((tone, text.into(), Instant::now()));
    }

    fn report(&mut self, result: Result<String, String>) {
        match result {
            Ok(text) => self.say(Tone::Good, text),
            Err(text) => self.say(Tone::Bad, text),
        }
    }

    /// Gibt es eine neue Version, die sich hier auf Tastendruck einsetzen lässt?
    fn can_update(&self) -> bool {
        self.updating.is_none() && Package::here(true).is_some() && self.view.hints.iter().any(|h| h.name == "update")
    }

    fn update(&mut self) {
        let (out, inbox) = channel();
        let (params, proxy) = (self.options.params.clone(), self.options.links.proxy);
        std::thread::spawn(move || {
            let package = Package::here(true).expect("geprüft in can_update");
            let _ = out.send(update::installed().and_then(|at| update::install(&params, proxy, package, &at)));
        });
        self.updating = Some(inbox);
    }

    fn tick(&mut self) {
        if let Some(answer) = self.sending.as_ref().and_then(|s| s.try_recv().ok()) {
            self.sent(answer);
        }
        match self.updating.as_ref().map(|u| u.try_recv()) {
            Some(Ok(Ok(_))) => (self.restart, self.quit) = (true, true),
            Some(Ok(Err(e))) => {
                self.updating = None;
                self.say(Tone::Bad, say(&e));
            }
            _ => {}
        }
        if self.note.as_ref().is_some_and(|(_, _, since)| since.elapsed() > NOTE_TIME) {
            self.note = None;
        }
        if matches!(self.screen, Screen::Wallet) && self.updated.is_none_or(|t| t.elapsed() > REFRESH) {
            self.refresh();
        }
    }

    // -- Eingaben ----------------------------------------------------------

    /// Das Feld, in das gerade getippt wird.
    fn field(&mut self) -> Option<&mut Field> {
        match &mut self.screen {
            Screen::EnterWords(field) | Screen::CheckWords { field, .. } => Some(field),
            Screen::Password { fields, focus, .. } => Some(&mut fields[*focus]),
            Screen::Wallet if self.prompt.is_some() => self.prompt.as_mut().map(|(_, f)| f),
            Screen::Wallet if self.tab == Tab::Send => Some(&mut self.form.fields[self.form.focus]),
            _ => None,
        }
    }

    fn paste(&mut self, text: &str) {
        if let Some(field) = self.field() {
            field.insert(text.trim());
        }
    }

    fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match (key.code, self.field()) {
                (KeyCode::Char('c' | 'q'), _) => self.quit = true,
                (KeyCode::Char('u'), Some(field)) => field.clear(),
                _ => {}
            }
            return;
        }
        match (key.code, self.field()) {
            (KeyCode::Char(c), Some(field)) => return field.insert(c.encode_utf8(&mut [0; 4])),
            (KeyCode::Backspace, Some(field)) => {
                field.text.pop();
                return;
            }
            _ => {}
        }
        if matches!(self.screen, Screen::Wallet) { self.wallet_key(key.code) } else { self.setup_key(key.code) }
    }

    fn setup_key(&mut self, code: KeyCode) {
        // Schirm herausnehmen, dann neu setzen: So wandern Geheimnisse ohne Kopie weiter.
        let screen = std::mem::replace(&mut self.screen, Screen::Welcome { restore: false });
        self.screen = match (screen, code) {
            (Screen::Welcome { .. }, KeyCode::Char('q') | KeyCode::Esc) => {
                self.quit = true;
                return;
            }
            (Screen::Welcome { restore }, KeyCode::Char('l')) => {
                self.language();
                Screen::Welcome { restore }
            }
            (Screen::Welcome { restore }, KeyCode::Up | KeyCode::Down | KeyCode::Tab) => {
                Screen::Welcome { restore: !restore }
            }
            (Screen::Welcome { restore: true }, KeyCode::Enter) => Screen::EnterWords(Field::default()),
            (Screen::Welcome { restore: false }, KeyCode::Enter) => Screen::password(None),
            (Screen::EnterWords(field), KeyCode::Enter) => match WalletFile::check_words(&field.text) {
                Ok(()) => Screen::password(Some(field.text)),
                Err(e) => {
                    self.say(Tone::Bad, say(&e.to_string()));
                    Screen::EnterWords(field)
                }
            },
            (Screen::Password { words, fields, focus: 0 }, KeyCode::Enter | KeyCode::Tab | KeyCode::Down) => {
                Screen::Password { words, fields, focus: 1 }
            }
            (Screen::Password { words, fields, .. }, KeyCode::Up | KeyCode::Tab | KeyCode::BackTab) => {
                Screen::Password { words, fields, focus: 0 }
            }
            (Screen::Password { words, fields, .. }, KeyCode::Enter) => self.password_done(words, fields),
            (Screen::ShowWords { words, password }, KeyCode::Enter) => {
                Screen::CheckWords { words, password, ask: pick_three(), done: 0, field: Field::default() }
            }
            (Screen::CheckWords { words, password, ask, done, field }, KeyCode::Enter) => {
                let right = words.split(' ').nth(ask[done]) == Some(field.text.trim().to_lowercase().as_str());
                match (right, done) {
                    (false, _) => {
                        self.say(Tone::Bad, tr("Das stimmt nicht. Mit Esc siehst du die Wörter noch einmal"));
                        Screen::CheckWords { words, password, ask, done, field: Field::default() }
                    }
                    (true, 2) => self.create(words, password),
                    (true, _) => Screen::CheckWords { words, password, ask, done: done + 1, field: Field::default() },
                }
            }
            (Screen::CheckWords { words, password, .. }, KeyCode::Esc) => Screen::ShowWords { words, password },
            (_, KeyCode::Esc) => Screen::Welcome { restore: false },
            (screen, _) => screen,
        };
    }

    fn password_done(&mut self, words: Option<Zeroizing<String>>, fields: [Field; 2]) -> Screen {
        let problem = if let Err(why) = passwords::check(&fields[0].text) {
            say(&why)
        } else if fields[0].text != fields[1].text {
            tr("Die beiden Eingaben sind verschieden").into()
        } else {
            let [password, _] = fields;
            return match words {
                Some(words) => self.create(words, password.text),
                None => match WalletFile::new_words() {
                    Ok(words) => Screen::ShowWords { words, password: password.text },
                    Err(e) => {
                        self.say(Tone::Bad, say(&e.to_string()));
                        Screen::Welcome { restore: false }
                    }
                },
            };
        };
        self.say(Tone::Bad, problem);
        Screen::password(words)
    }

    /// Erst jetzt entsteht die Datei: Es gibt keine Wallet ohne geprüftes Backup.
    fn create(&mut self, words: Zeroizing<String>, password: Zeroizing<String>) -> Screen {
        match WalletFile::restore(&self.wallet_path, &words, &password) {
            Ok(_) => {
                self.desk.is_fresh(&password);
                self.say(Tone::Good, tr(words::READY));
                Screen::Wallet
            }
            Err(e) => {
                self.say(Tone::Bad, say(&e.to_string()));
                Screen::Welcome { restore: false }
            }
        }
    }

    fn wallet_key(&mut self, code: KeyCode) {
        if let Some((prompt, field)) = self.prompt.take() {
            match code {
                KeyCode::Enter => self.answer(prompt, field),
                KeyCode::Esc => {}
                _ => self.prompt = Some((prompt, field)),
            }
            return;
        }
        if let (Tab::Send, KeyCode::F(2), Some(hidden)) = (self.tab, code, self.view.hidden) {
            return self.switch(if hidden { "tor-off" } else { "tor-on" });
        }
        if let (Tab::Receive, KeyCode::F(2), Some(on)) = (self.tab, code, self.view.reach) {
            return self.switch(if on { "instant-receive off" } else { "instant-receive on" });
        }
        if self.tab == Tab::Send && self.send_key(code) {
            return;
        }
        let at = TABS.iter().position(|(t, _)| *t == self.tab).expect("steht in der Liste");
        let count = TABS.len();
        match code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc if self.tab == Tab::Receive && self.bill.is_some() => self.bill = None,
            KeyCode::Esc => self.tab = Tab::Overview,
            KeyCode::Char('u') if self.can_update() => self.update(),
            KeyCode::Char('d') if self.view.hints.iter().any(|h| h.name == "tor") => self.switch("tor-open"),
            KeyCode::Char(c @ ('i' | 'o' | 'p' | 'v' | 't' | 'w' | 'z')) if draw::moves(self).iter().any(|(key, _)| key.starts_with(c)) => match c {
                'i' => self.prompt = Some((Prompt::Instant("unlock".into()), Field::secret())),
                'v' if self.view.run.note.as_ref().is_some_and(|(name, _)| name == "offer") => self.switch("instant-later"),
                'v' => self.switch("instant-noted"),
                'z' => self.switch("instant-undo"),
                't' => self.ask_order(),
                'w' => self.switch(&format!("order-drop {}", self.view.orders[0][0])),
                _ => self.prompt = Some((Prompt::Move { down: c == 'p' }, Field::default())),
            },
            KeyCode::Char('r') if self.tab == Tab::Receive && self.view.quick.state == "ready" => {
                self.prompt = Some((Prompt::Request, Field::default()));
            }
            KeyCode::Char('a') => self.moving = !self.moving,
            KeyCode::Char('l') => self.language(),
            KeyCode::Right | KeyCode::Tab => self.tab = TABS[(at + 1) % count].0,
            KeyCode::Left | KeyCode::BackTab => self.tab = TABS[(at + count - 1) % count].0,
            KeyCode::Char(c @ '1'..='5') => self.tab = TABS[c as usize - '1' as usize].0,
            KeyCode::Char('e') => self.tab = Tab::Receive,
            KeyCode::Char('s') => self.tab = Tab::Send,
            KeyCode::Char('k') if self.tab == Tab::Receive && self.view.short.is_some() => self.wants_short = !self.wants_short,
            KeyCode::Char('c') if self.tab == Tab::Receive => {
                let bill = self.bill.as_ref().map(|(_, code)| code.as_str());
                let done = copy(bill.unwrap_or(self.shown_address()));
                let text = if bill.is_some() { tr("Rechnung kopiert") } else { tr("Adresse kopiert") };
                self.report(done.map(|()| text.into()));
            }
            KeyCode::Char('n') if self.tab == Tab::Receive => {
                let result = self.command("address new");
                self.report(result.map(|_| tr("Neue Adresse. Die alte gehört weiter dir").into()));
                self.refresh();
            }
            KeyCode::Char('v') if self.tab == Tab::Receive => {
                let result = self.command("address list").and_then(|list| copy(&list));
                self.report(result.map(|()| tr("30 Adressen kopiert. Füge sie auf deinem Server ein").into()));
            }
            KeyCode::Up if self.tab == Tab::History => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down if self.tab == Tab::History => {
                self.selected = (self.selected + 1).min(self.view.entries.len().saturating_sub(1));
            }
            KeyCode::Char('b') if self.tab == Tab::History => match self.view.entries.get(self.selected) {
                Some(e) if words::can_speed_up(&e.kind, e.block.is_none(), &e.txid) => {
                    self.prompt = Some((Prompt::SpeedUp(e.txid.clone()), Field::secret()));
                }
                _ => self.say(Tone::Bad, tr("Das geht nur bei eigenen Zahlungen, die noch warten")),
            },
            _ if self.tab == Tab::Mining => self.mining_key(code),
            _ => {}
        }
    }

    /// Verbergen ein- und ausschalten oder für dieses Mal darauf verzichten.
    fn switch(&mut self, line: &str) {
        if let Err(e) = self.command(line) {
            self.say(Tone::Bad, e);
        }
        self.refresh();
    }

    /// Eine Eingabe im kleinen Fenster ist fertig.
    fn answer(&mut self, prompt: Prompt, field: Field) {
        match prompt {
            Prompt::SpeedUp(txid) => {
                let result = self.with_password(&format!("speedup {txid}"), &field.text);
                self.report(result.map(|_| tr(words::SPED_UP).into()));
            }
            Prompt::Order(id, most) => match reply("send", self.with_password(&format!("order-send {id} {most}"), &field.text)) {
                Ok(done) if let Some(fee) = raised(&done) => {
                    self.say(Tone::Bad, words::fill(words::FEE_NOW, &[&words::money(fee)]));
                    self.prompt = Some((Prompt::Order(id, fee), Field::secret()));
                }
                Ok(done) => self.tell(words::sent(&done)),
                Err(e) => self.say(Tone::Bad, e),
            },
            Prompt::Instant(line) => {
                if let Err(e) = self.with_password(&line, &field.text) {
                    self.say(Tone::Bad, e);
                }
            }
            Prompt::Move { down } => {
                let run = &self.view.run;
                let units = words::typed_amount(&field.text);
                let all = down && (field.text.trim().is_empty() || units.as_ref().is_ok_and(|u| *u >= run.goal[1]));
                let line = match units {
                    _ if all => Ok("instant-unload all".into()),
                    Ok(units) if down => Ok(format!("instant-unload {}", plain(units))),
                    Ok(units) if units > run.most => Err(trf!("Hier gehen bis zu {} Marbles.", words::money(run.most))),
                    Ok(units) => Ok(format!("instant-load {} {}", plain(units), if run.auto { "on" } else { "off" })),
                    Err(why) => Err(say(&why)),
                };
                match line {
                    Ok(line) => self.prompt = Some((Prompt::Instant(line), Field::secret())),
                    Err(why) => self.say(Tone::Bad, why),
                }
            }
            Prompt::Request => match words::typed_amount(&field.text) {
                Ok(units) => match self.command(&format!("bill {}", plain(units))) {
                    Ok(code) => self.bill = Some((units, code)),
                    Err(e) => self.say(Tone::Bad, e),
                },
                Err(why) => self.say(Tone::Bad, say(&why)),
            },
        }
        self.refresh();
    }

    /// Eine zurückgekommene Zahlung aus dem Tresor senden: Vorher steht da, was das kostet.
    fn ask_order(&mut self) {
        let id = self.view.orders[0][0].clone();
        match self.command(&format!("order-fee {id}")) {
            Ok(fee) => self.prompt = Some((Prompt::Order(id, fee.parse().unwrap_or(0)), Field::secret())),
            Err(e) => self.say(Tone::Bad, e),
        }
    }

    fn tell(&mut self, (text, good): (String, bool)) {
        self.say(if good { Tone::Good } else { Tone::Bad }, text);
    }

    /// Die Adresse unter „Empfangen“, lang oder auf Wunsch kurz.
    fn shown_address(&self) -> &str {
        self.view.short.as_ref().filter(|_| self.wants_short).unwrap_or(&self.view.receive)
    }

    fn mining_key(&mut self, code: KeyCode) {
        if self.options.params.fixed_difficulty {
            if code == KeyCode::Char('m') || code == KeyCode::Enter {
                let result = self.command("generate 1");
                self.report(result.map(|h| trf!("Neuer Block: {}", h)));
                self.refresh();
            }
            return;
        }
        let running = self.view.threads > 0;
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        match code {
            KeyCode::Char('m') | KeyCode::Enter => self.mine(if running { 0 } else { self.threads }),
            KeyCode::Char('+') | KeyCode::Char('-') => {
                let up = code == KeyCode::Char('+');
                let new = if up { self.threads + 1 } else { self.threads - 1 }.clamp(1, cores);
                if new != self.threads {
                    self.threads = new;
                    if running {
                        self.mine(new);
                    }
                }
            }
            _ => {}
        }
    }

    fn mine(&mut self, threads: usize) {
        let mode = if self.options.mode == Mode::Fast { "fast" } else { "light" };
        if let Err(e) = self.command(&format!("mine {mode} {threads}")) {
            self.say(Tone::Bad, e);
        }
        self.refresh();
    }

    /// Im Hintergrund, damit die Anzeige weiterläuft. Die Antwort liest `tick`.
    fn send(&mut self, line: Zeroizing<String>) {
        let (out, inbox) = channel();
        let desk = self.desk.clone();
        std::thread::spawn(move || {
            let answer = desk.line(&line).unwrap_or(Err(mark("unbekannter Befehl").into()));
            let _ = out.send(answer);
        });
        self.sending = Some(inbox);
    }

    fn sent(&mut self, answer: Result<String, String>) {
        self.sending = None;
        match reply("send", answer).as_deref() {
            // Nichts ist bezahlt. Mit Passwort geht es über die Kette.
            Ok("password") => {
                // Eine Adresse behält ihren Befehl: Nur so bleibt es ein und derselbe Auftrag.
                self.form.asks = true;
                if self.form.bill {
                    self.form.way = USE_CHAIN.into();
                }
                self.say(Tone::Bad, tr(words::NOT_INSTANT));
            }
            Ok(done) if let Some(fee) = raised(done) => {
                // Der ganze Satz steht im Fenster, unten wäre er abgeschnitten.
                (self.form.asks, self.form.raised, self.form.most) = (true, true, fee);
                self.note = None;
            }
            Ok(done) => {
                self.tell(if self.form.bill { (tr(words::paid(done)).into(), true) } else { words::sent(done) });
                self.form = SendForm::new();
                self.tab = Tab::History;
                self.selected = 0;
            }
            Err(e) => self.say(Tone::Bad, e),
        }
        self.refresh();
    }

    /// `true`, wenn die Taste zum Formular gehört.
    fn send_key(&mut self, code: KeyCode) -> bool {
        if self.sending.is_some() {
            // Wer jetzt beendet, bricht ab, was noch auf einen Block wartet.
            return code != KeyCode::Char('q');
        }
        let form = &mut self.form;
        match (form.step, code) {
            (SendStep::Edit, KeyCode::Up) => form.focus = 0,
            (SendStep::Edit, KeyCode::Down) => form.focus = 1,
            // In einer Rechnung steht alles, was wir wissen müssen.
            (SendStep::Edit, KeyCode::Enter) if form.fields[0].text.trim().starts_with("marbles-pay-") => {
                let bill = form.fields[0].text.trim().to_string();
                match self.command(&format!("check-pay {bill}")) {
                    Ok(text) => {
                        let words: Vec<_> = text.split(' ').collect();
                        let amount = words.get(1).and_then(|w| w.parse().ok()).unwrap_or(0);
                        let form = &mut self.form;
                        (form.bill, form.amount, form.way, form.faster) = (true, amount, words.last().unwrap_or(&"").to_string(), false);
                        (form.vault, form.again, form.asks) = (None, false, false);
                        (form.step, form.focus) = (SendStep::Confirm, 2);
                    }
                    Err(e) => self.say(Tone::Bad, e),
                }
            }
            (SendStep::Edit, KeyCode::Enter) if form.focus == 0 => form.focus = 1,
            (SendStep::Edit, KeyCode::Enter) => {
                let prefix = self.options.params.address_prefix;
                let mut to = form.fields[0].text.trim().to_string();
                let typed = to.to_lowercase();
                let known = self.contacts.iter().find(|(a, n)| *a == to || n.to_lowercase() == typed).cloned();
                let name = known.map(|(address, name)| {
                    to = address;
                    name
                });
                let amount = words::typed_amount(&form.fields[1].text);
                if Recipient::decode(&to, prefix).is_none() {
                    form.focus = 0;
                    self.say(Tone::Bad, tr("Diese Adresse ist nicht gültig, und im Adressbuch steht sie auch nicht"));
                } else {
                    let way = |amount| self.command(&format!("check-pay {to} {}", plain(amount)));
                    match amount.map_err(|why| say(&why)).and_then(|a| way(a).map(|w| (a, w))) {
                        Err(why) => self.say(Tone::Bad, why),
                        Ok((amount, answer)) => {
                            let form = &mut self.form;
                            form.read(&answer);
                            form.amount = amount;
                            form.fields[0].text = to.into();
                            form.name = name;
                            (form.step, form.focus) = (SendStep::Confirm, 2);
                        }
                    }
                }
            }
            (SendStep::Confirm, KeyCode::Esc) => {
                form.fields[2].clear();
                form.focus = usize::from(!form.bill);
                (form.step, form.bill) = (SendStep::Edit, false);
            }
            // Lieber gleich aus dem Tresor.
            (SendStep::Confirm, KeyCode::F(3)) if form.vault.is_some() && !form.tried => form.way = form.vault.take().unwrap_or_default(),
            (SendStep::Confirm, KeyCode::Enter) => {
                let line = form.line();
                let password = std::mem::take(&mut form.fields[2].text);
                form.tried |= form.is_free(self.view.quick.free) || !password.is_empty();
                if form.is_free(self.view.quick.free) && password.is_empty() {
                    self.send(line.into());
                } else if password.is_empty() {
                    self.say(Tone::Bad, tr("Bitte das Passwort eingeben"));
                } else {
                    let hex = Zeroizing::new(hex::encode(password));
                    self.send(Zeroizing::new(format!("{line} {}", *hex)));
                }
            }
            // Beim Bestätigen nicht versehentlich wegspringen.
            (SendStep::Confirm, _) => {}
            _ => return false,
        }
        true
    }
}

impl Screen {
    fn password(words: Option<Zeroizing<String>>) -> Self {
        Screen::Password { words, fields: [Field::secret(), Field::secret()], focus: 0 }
    }
}

/// Der Kern sandte nichts, weil die Netzgebühr höher wäre als angezeigt. So hoch ist sie jetzt.
fn raised(answer: &str) -> Option<u64> {
    answer.strip_prefix("fee ")?.parse().ok()
}

/// Exakter Betrag für Befehle.
fn plain(units: u64) -> String {
    let coin = crate::params::COIN;
    format!("{}.{:08}", units / coin, units % coin)
}

/// Drei verschiedene Nummern von 0 bis 23, aus jedem Drittel eine.
fn pick_three() -> [usize; 3] {
    let mut raw = [0u8; 3];
    // Ohne Zufall wird eben immer dasselbe abgefragt, das schadet nicht.
    let _ = getrandom::fill(&mut raw);
    [0, 1, 2].map(|i| i * 8 + usize::from(raw[i] % 8))
}

/// Kopiert in die Zwischenablage.
fn copy(text: &str) -> Result<(), String> {
    let tools: [(&str, &[&str]); 3] = [("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("pbcopy", &[])];
    for (tool, args) in tools {
        let child = Command::new(tool).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        let Ok(mut child) = child else { continue };
        let written = child.stdin.take().is_some_and(|mut pipe| pipe.write_all(text.as_bytes()).is_ok());
        if written && child.wait().is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }
    Err(tr("Keine Zwischenablage gefunden. Bitte die Adresse mit der Maus markieren").into())
}

/// Öffnet die Oberfläche und kehrt zurück, wenn der Nutzer sie beendet.
/// Liefert, ob das Programm neu starten soll, weil es sich aktualisiert hat.
pub fn run(options: Options) -> io::Result<bool> {
    let mut app = App::new(options);
    let mut terminal = ratatui::init();
    let _ = execute!(io::stdout(), EnableBracketedPaste);
    let mut last = Instant::now();
    let result = (|| {
        while !app.quit {
            if matches!(app.screen, Screen::Wallet) && matches!(app.backend, Backend::None) {
                terminal.draw(|f| draw::loading(f, app.truecolor))?;
                app.connect()?;
            }
            app.tick();
            let size = terminal.size()?;
            let stage = draw::stage(&app, ratatui::layout::Rect::new(0, 0, size.width, size.height));
            let since = std::mem::replace(&mut last, Instant::now()).elapsed();
            if let Some(area) = stage.filter(|_| app.moving) {
                app.scene.step(since.as_secs_f32(), area, app.view.threads > 0);
            }
            let wait = if stage.is_some() && app.moving { FRAME } else { Duration::from_millis(200) };
            terminal.draw(|f| draw::draw(f, &app))?;
            if event::poll(wait)? {
                match event::read()? {
                    Event::Key(key) => app.key(key),
                    Event::Paste(text) => app.paste(&Zeroizing::new(text)),
                    _ => {}
                }
            }
        }
        Ok(())
    })();
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    update::stop();
    app.desk.stop();
    result.map(|()| app.restart)
}

fn age(time: u64) -> String {
    match now().saturating_sub(time) {
        0..60 => tr("gerade eben").into(),
        s @ 60..3600 => trf!("vor {} Min.", s / 60),
        s @ 3600..86400 => trf!("vor {} Std.", s / 3600),
        s @ 86400..172_800 => trf!("vor {} Tag", s / 86400),
        s => trf!("vor {} Tagen", s / 86400),
    }
}

#[cfg(test)]
mod tests;
