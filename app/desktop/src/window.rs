//! Alle Schirme der App und was ihre Knöpfe tun.

use crate::core::{Answer, Core, Entry, Kind, Payee, Reply, Run, Snapshot, Target, Way, ago, money, now, plain, short};
use crate::look::{BLUE, GREEN, Icon, Look, ORANGE, RED, VIOLET, area, bold, card, colorful, curve, icon, input, notice, qr, strong, text, two_lines};
use crate::marbles::Marbles;
use eframe::egui::*;
use marbles_app::{COIN, Session};
use marbles_app::trf;
use marbles_app::words::{self, Level, mark, tr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const SIZE: [f32; 2] = [960.0, 680.0];

type Secret = Zeroizing<String>;

pub enum Stage {
    Loading,
    Welcome,
    Restore { words: Secret },
    /// Mit Wörtern beim Wiederherstellen.
    Password { words: Option<Secret>, fields: [Secret; 2] },
    ShowWords { words: Secret, password: Secret },
    /// Fragt aus jedem Drittel ein Wort ab.
    CheckWords { words: Secret, password: Secret, asked: [usize; 3], typed: [Secret; 3], wrong: bool },
    Wallet,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Receive,
    Send,
    Contacts,
    Mining,
}
const TABS: [(Tab, &str, Icon); 5] = [
    (Tab::Overview, mark("Übersicht"), Icon::Overview),
    (Tab::Receive, mark("Empfangen"), Icon::Down),
    (Tab::Send, mark("Senden"), Icon::Up),
    (Tab::Contacts, mark("Kontakte"), Icon::People),
    (Tab::Mining, mark("Mining"), Icon::Hammer),
];

enum Goal {
    /// Danach die Adresse unter diesem Namen speichern.
    Payment { address: String, save: Option<String> },
    /// Rechnung, sofort oder über die Kette.
    Bill,
    SpeedUp,
    Refill,
    /// Eine zurückgekommene Zahlung aus dem Tresor.
    Order,
    /// Marble Run entsperren, aufladen oder auszahlen.
    Instant,
}

/// Fenster, das nach dem Passwort fragt.
pub struct Sheet {
    title: String,
    text: String,
    address: Option<String>,
    /// Wie schnell es geht und was es kostet.
    about: String,
    action: &'static str,
    line: String,
    /// So viel Netzgebühr hat der Nutzer gesehen. Steht im Befehl vor dem Passwort. `None`: Der Befehl braucht das nicht.
    most: Option<u64>,
    goal: Goal,
    password: Secret,
    /// Kleine Beträge gehen sofort ohne Passwort.
    asks: bool,
    /// Statt sofort gleich aus dem Tresor: der Befehl und was dann dasteht.
    other: Option<(String, String)>,
    problem: Option<String>,
    busy: bool,
}

impl Sheet {
    fn new(title: String, text: &str, action: &'static str, line: String, goal: Goal) -> Self {
        let password = Secret::default();
        Sheet { title, text: text.into(), address: None, about: String::new(), action, line, most: None, goal, password, asks: true, other: None, problem: None, busy: false }
    }

    /// `free`: So viel darf ohne Passwort hinaus.
    pub fn payment(to: &Target, free: u64, name: Option<String>, save: Option<String>) -> Self {
        let Target { address, units, way, .. } = to;
        let title = trf!("{} Marbles senden?", money(*units));
        let text = name.map_or(tr("An diese Adresse:").into(), |n| trf!("An {}:", n));
        let mut line = format!("send {address} {}", plain(*units));
        let goal = Goal::Payment { address: address.into(), save };
        let mut about = vec![way.text()];
        let again = || to.again.then(|| tr(words::AGAIN).into());
        let (mut asks, mut other, mut most) = (true, None, None);
        if let Way::Instant(_) = way {
            about.push(match to.vault {
                Some(Way::Fee(fee, _)) => words::fill(words::OR_VAULT, &[&money(fee)]),
                Some(_) => tr(words::OR_VAULT_ANY).into(),
                None => tr(words::OR_NOTHING).into(),
            });
            let now = format!("send-now {} {address} {} {}", to.tag, plain(*units), if to.again { "again" } else { "once" });
            let slow = std::mem::replace(&mut line, now);
            other = to.vault.map(|way| (slow, [way.text()].into_iter().chain(again()).collect::<Vec<_>>().join("\n\n")));
            // Ist die Gebühr noch nicht bekannt, fragt der Kern nach, bevor er etwas aus dem Tresor schickt.
            most = Some(if let Some(Way::Fee(fee, _)) = to.vault { fee } else { 0 });
            asks = *units > free;
        }
        about.extend(to.bill.then(|| tr(words::ASK_BILL).into()));
        about.extend(again());
        Sheet { address: Some(address.into()), about: about.join("\n\n"), asks, other, most, ..Sheet::new(title, &text, tr("Jetzt senden"), line, goal) }
    }

    fn unlock() -> Self {
        Sheet::new("Marble Run".into(), tr(words::INSTANT_OPEN), tr("Entsperren"), "unlock".into(), Goal::Instant)
    }

    /// `free`: So viel darf ohne Passwort hinaus.
    pub fn bill(bill: &str, units: u64, way: Way, free: u64) -> Self {
        let title = trf!("{} Marbles senden?", money(units));
        let sheet = Sheet::new(title, &way.text(), tr("Jetzt senden"), format!("pay {bill}"), Goal::Bill);
        Sheet { asks: !matches!(way, Way::Instant(_)) || units > free, ..sheet }
    }
}

struct Note {
    text: String,
    good: bool,
    until: Instant,
}

#[derive(Default)]
pub struct SendForm {
    pub to: String,
    pub amount: String,
    pub save: bool,
    name: String,
    problem: Option<String>,
}

/// Aufladen oder auszahlen, aufgeklappt unter den beiden Beträgen.
pub struct Move {
    down: bool,
    amount: String,
    auto: bool,
}

impl Move {
    pub fn new(down: bool, units: u64, auto: bool) -> Self {
        Move { down, amount: money(units), auto }
    }
}

/// Nach dem Beenden startet `main` das neue Programm.
pub static RESTART: AtomicBool = AtomicBool::new(false);

pub struct Window {
    look: Look,
    core: Core,
    /// Hier merkt sich `words::choose` die Sprache.
    dir: PathBuf,
    pub stage: Stage,
    pub tab: Tab,
    pub view: Snapshot,
    pub contacts: Vec<(String, String)>,
    pub sheet: Option<Sheet>,
    pub marbles: Marbles,
    /// Abstand zwischen zwei Bildern der Murmeln.
    pub pause: Duration,
    note: Option<Note>,
    pub send: SendForm,
    /// Neuer Kontakt: Name und Adresse.
    new_contact: [String; 2],
    /// Dieser Kontakt soll gelöscht werden, nach einer Rückfrage.
    removing: Option<String>,
    threads: usize,
    cores: usize,
    maturity: u64,
    network: &'static str,
    last_mined: Option<u64>,
    last_height: u64,
    alone_since: Option<Instant>,
    code: Option<(String, Option<TextureHandle>)>,
    /// Betrag, den wir anfordern wollen, und die Rechnung darüber.
    request: String,
    /// Nach dem Passwort für Sofortzahlungen fragen wir von selbst nur einmal.
    has_asked: bool,
    pub bill: Option<(u64, String)>,
    pub shift: Option<Move>,
    /// Ist die Uhr aufgeklappt?
    pub clock: bool,
    /// Zeigt unter „Empfangen“ die kurze Adresse statt der für sofort.
    pub wants_short: bool,
    /// Hier steht die Murmel zwischen Tresor und Marble Run, solange etwas unterwegs ist.
    rolled: Option<(bool, f32)>,
    /// Das Kreuz wurde geklickt, während das Mining läuft.
    closing: bool,
    busy: bool,
    /// Holt gerade die neue Version, und ob das schon einmal scheiterte.
    updating: bool,
    update_failed: bool,
}

fn hex(password: &str) -> Secret {
    hex::encode(password).into()
}

impl Window {
    pub fn open(ctx: &Context, net: &str, dir: &Path, peers: &str) -> Self {
        // GNOME nennt sein Aussehen den Fenstern nicht immer.
        ctx.options_mut(|o| o.fallback_theme = system_theme());
        let Some(mut session) = Session::open(net, dir, peers) else {
            let mut window = Self::new(ctx, Core::none(), dir);
            window.stage = Stage::Failed(trf!("Der Ordner {} lässt sich nicht öffnen", dir.display()));
            return window;
        };
        session.helper = Some(crate::helper);
        let window = Self::new(ctx, Core::start(session, ctx.clone()), dir);
        window.hello();
        window
    }

    pub fn new(ctx: &Context, core: Core, dir: &Path) -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Window {
            look: Look::new(ctx),
            core,
            dir: dir.into(),
            stage: Stage::Loading,
            tab: Tab::Overview,
            view: Snapshot::default(),
            contacts: vec![],
            sheet: None,
            marbles: Marbles::new(),
            pause: Duration::from_millis(16),
            note: None,
            send: SendForm::default(),
            new_contact: Default::default(),
            removing: None,
            threads: cores.min(2),
            cores,
            maturity: 100,
            network: mark("Testnetz"),
            last_mined: None,
            last_height: 0,
            alone_since: None,
            code: None,
            request: String::new(),
            has_asked: false,
            bill: None,
            shift: None,
            clock: false,
            wants_short: false,
            rolled: None,
            closing: false,
            busy: false,
            updating: false,
            update_failed: false,
        }
    }

    fn hello(&self) {
        self.core.run(|s| Reply::Hello {
            params: s.call("params").unwrap_or_default(),
            wallet: s.call("wallet-exists").is_ok_and(|a| a == "yes"),
        });
    }

    fn connect(&mut self) {
        self.stage = Stage::Loading;
        self.core.run(|s| Reply::Connected(s.call("connect")));
    }

    /// Einfacher Befehl, `good` ist die Meldung bei Erfolg.
    fn command(&self, line: String, good: &'static str) {
        self.core.run(move |s| Reply::Done(s.call(&line), good));
    }

    fn say(&mut self, text: impl Into<String>, good: bool) {
        let text = text.into();
        let until = Instant::now() + Duration::from_secs(4 + text.len() as u64 / 20);
        self.note = Some(Note { text, good, until });
    }

    fn mine(&self, threads: usize) {
        self.command(format!("mine fast {threads}"), "");
    }

    fn receive(&mut self, reply: Reply) {
        match reply {
            Reply::Hello { params, wallet } => {
                if let [maturity, _, prefix] = params.split(' ').collect::<Vec<_>>()[..] {
                    self.maturity = maturity.parse().unwrap_or(100);
                    self.network = match prefix {
                        "tmarble" => mark("Testnetz"),
                        "rmarble" => mark("Spielnetz"),
                        _ => mark("Marbles-Netz"),
                    };
                }
                if wallet { self.connect() } else { self.stage = Stage::Welcome }
            }
            Reply::Connected(Ok(_)) => self.stage = Stage::Wallet,
            Reply::Connected(Err(e)) => self.stage = Stage::Failed(e),
            Reply::View(Ok(text)) => {
                self.view = Snapshot::parse(&text);
                if self.view.instant.state == "locked" && self.sheet.is_none() && !std::mem::replace(&mut self.has_asked, true) {
                    self.sheet = Some(Sheet::unlock());
                }
                self.alone_since = if self.view.peers > 0 { None } else { self.alone_since.or(Some(Instant::now())) };
                self.celebrate();
            }
            Reply::View(Err(e)) => self.view.fail(&e),
            Reply::Contacts(all) => self.contacts = all,
            Reply::NewWords(answer) => {
                self.busy = false;
                let stage = std::mem::replace(&mut self.stage, Stage::Welcome);
                match (answer, stage) {
                    (Ok(words), Stage::Password { fields: [password, _], .. }) => {
                        self.stage = Stage::ShowWords { words: words.into(), password };
                    }
                    (Err(e), stage) => {
                        self.stage = stage;
                        self.say(e, false);
                    }
                    (_, stage) => self.stage = stage,
                }
            }
            Reply::Words(answer) => {
                let stage = std::mem::replace(&mut self.stage, Stage::Welcome);
                self.stage = match (answer, stage) {
                    (Ok(_), Stage::Restore { words }) => Stage::Password { words: Some(words), fields: Default::default() },
                    (Err(e), stage) => {
                        self.say(e, false);
                        stage
                    }
                    (_, stage) => stage,
                };
            }
            Reply::Created(answer) => {
                self.busy = false;
                match answer {
                    Ok(_) => {
                        self.connect();
                        self.say(tr(words::READY), true);
                    }
                    Err(e) => self.say(e, false),
                }
            }
            Reply::Payment(Ok(Payee::Bill(bill, units, way))) => self.sheet = Some(Sheet::bill(&bill, units, way, self.view.instant.free)),
            Reply::Bill(units, Ok(bill)) => (self.bill, self.request) = (Some((units, bill)), String::new()),
            Reply::Bill(_, Err(e)) => self.say(e, false),
            Reply::Addresses(list) => list.err().into_iter().for_each(|e| self.say(e, false)),
            Reply::Payment(Ok(Payee::Address(to))) => {
                let name = self.contacts.iter().find(|(a, _)| *a == to.address).map(|(_, n)| n.clone());
                let typed = self.send.name.trim();
                let save = (self.send.save && name.is_none() && !typed.is_empty()).then(|| typed.to_string());
                let mut sheet = Sheet::payment(&to, self.view.instant.free, name, save);
                if self.view.unpaid.contains(&to.address) {
                    sheet.text += &format!(" {}", tr(words::FIRST_PAYMENT));
                }
                self.sheet = Some(sheet);
            }
            Reply::Payment(Err(e)) => self.send.problem = Some(e),
            Reply::Resend(order, Ok(fee)) => {
                let fee = fee.parse().unwrap_or(0);
                let sheet = Sheet::new(tr("Aus dem Tresor senden").into(), &order.text, tr("Jetzt senden"), format!("order-send {}", order.id), Goal::Order);
                self.sheet = Some(Sheet { about: words::fill(words::RESEND, &[&money(fee)]), most: Some(fee), ..sheet });
            }
            Reply::Resend(_, Err(e)) => self.say(e, false),
            Reply::Signed(answer) => self.signed(answer),
            Reply::Updated(Ok(_)) => RESTART.store(true, Ordering::Relaxed),
            Reply::Updated(Err(e)) => {
                (self.updating, self.update_failed) = (false, true);
                self.say(e, false);
            }
            Reply::Done(Ok(_), "") => {}
            Reply::Done(Ok(_), good) => {
                self.say(good, true);
            }
            Reply::Done(Err(e), _) => self.say(e, false),
        }
    }

    fn signed(&mut self, answer: Answer) {
        let Some(sheet) = &mut self.sheet else { return };
        sheet.busy = false;
        let done = match answer {
            // Es ist nichts bezahlt, mit Passwort geht es über die Kette.
            Ok(done) if done == "password" => {
                (sheet.asks, sheet.problem) = (true, Some(tr(words::NOT_INSTANT).into()));
                return;
            }
            // Auch hier ist nichts bezahlt. Das Fenster nennt die Gebühr, der nächste Druck stimmt ihr zu.
            Ok(done) if let Some(fee) = done.strip_prefix("fee ").and_then(|fee| fee.parse().ok()) => {
                (sheet.most, sheet.problem) = (Some(fee), Some(words::fill(words::FEE_NOW, &[&money(fee)])));
                return;
            }
            Ok(done) => done,
            Err(e) => {
                sheet.problem = Some(e);
                return;
            }
        };
        match self.sheet.take().map(|s| s.goal) {
            Some(Goal::Payment { address, save }) => {
                self.send = SendForm::default();
                self.tab = Tab::Overview;
                let (text, good) = words::sent(&done);
                self.say(text, good);
                if let Some(name) = save {
                    self.command(format!("contact-add {address} {name}"), "");
                }
            }
            Some(Goal::Bill) => {
                self.send = SendForm::default();
                self.tab = Tab::Overview;
                self.say(tr(words::paid(&done)), true);
            }
            Some(Goal::Order) => {
                let (text, good) = words::sent(&done);
                self.say(text, good);
            }
            Some(Goal::Instant) => self.shift = None,
            Some(Goal::SpeedUp) => self.say(tr(words::SPED_UP), true),
            Some(Goal::Refill) => self.say(tr(words::REFILLED), true),
            None => {}
        }
    }

    /// Für jeden neuen Block fällt auf der Mining-Seite eine Murmel, für einen eigenen eine goldene.
    fn celebrate(&mut self) {
        let newest = self.view.mined.newest;
        let is_own = self.last_mined.is_some_and(|last| newest.0 > last);
        let height = self.view.height;
        if is_own || self.last_height > 0 && height > self.last_height {
            // Von mehreren auf einmal fallen nur die letzten, der eigene zuletzt.
            let more = height.saturating_sub(self.last_height + 1).min(3);
            (0..more).for_each(|_| self.marbles.block(false));
            self.marbles.block(is_own);
        }
        self.last_height = height;
        if is_own {
            self.say(trf!("Block gefunden: + {} Marbles", short(newest.1)), true);
        }
        self.last_mined = Some(newest.0);
    }

    fn duration(&self, seconds: u64) -> String {
        let minutes = seconds.div_ceil(60).max(1);
        if minutes < 60 { trf!("{} Min.", minutes) } else { trf!("{} Std. {} Min.", minutes / 60, minutes % 60) }
    }

    // MARK: Erster Start

    fn setup(&mut self, ui: &mut Ui) {
        let width = 560f32.min(ui.available_width() - 60.0);
        let side = (ui.available_width() - width) / 2.0;
        let top = match self.stage {
            Stage::Welcome | Stage::Loading | Stage::Failed(_) => (ui.available_height() - 440.0) / 2.0,
            _ => (ui.available_height() - 420.0) / 2.0,
        };
        let frame = Frame::new().outer_margin(Margin { left: side as i8, right: 0, top: top.clamp(20.0, 120.0) as i8, bottom: 0 });
        ScrollArea::vertical().show(ui, |ui| {
            // `Margin` reicht nur bis 127, der Rest kommt als Einzug.
            ui.horizontal(|ui| {
                ui.add_space((side - f32::from(side as i8)).max(0.0));
                frame.show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        self.setup_page(ui);
                    });
                });
            });
        });
    }

    fn setup_page(&mut self, ui: &mut Ui) {
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        let mut next = None;
        let look = &self.look;
        match &mut self.stage {
            Stage::Loading => {
                ui.vertical_centered(|ui| {
                    ui.add_space(90.0);
                    look.logo(ui, 96.0);
                    ui.add_space(12.0);
                    ui.spinner();
                    ui.weak(tr("Kette wird geladen …"));
                });
            }
            Stage::Failed(why) => {
                ui.vertical_centered(|ui| {
                    ui.add_space(70.0);
                    look.logo(ui, 96.0);
                    ui.add_space(12.0);
                    ui.label(bold(tr("Das hat nicht geklappt"), 22.0));
                    ui.weak(why.as_str());
                    ui.add_space(10.0);
                    if look.button(ui, tr("Noch einmal versuchen"), true).clicked() {
                        next = Some(Stage::Loading);
                    }
                });
                if next.is_some() {
                    self.hello();
                }
            }
            Stage::Welcome => {
                ui.vertical_centered(|ui| {
                    look.logo(ui, 176.0);
                    ui.add_space(26.0);
                    ui.label(bold(tr("Willkommen bei Marbles"), 30.0));
                    ui.label(text(tr(words::SLOGAN), 17.0).weak());
                    ui.add_space(26.0);
                    if look.wide_button(ui, tr("Neue Wallet anlegen"), true, 300.0).clicked() || enter {
                        next = Some(Stage::Password { words: None, fields: Default::default() });
                    }
                    ui.add_space(6.0);
                    if ui.link(tr("Aus 24 Wörtern wiederherstellen")).clicked() {
                        next = Some(Stage::Restore { words: Secret::default() });
                    }
                    ui.add_space(26.0);
                    language(ui, &self.dir);
                });
            }
            Stage::Restore { words } => {
                title(ui, tr("Deine 24 Wörter"), tr(words::RESTORE));
                area(ui, "wörter", TextEdit::multiline(&mut **words).desired_rows(5).desired_width(f32::INFINITY));
                let count = words.split_whitespace().count();
                ui.weak(trf!("{} von 24 Wörtern", count));
                ui.add_space(6.0);
                if look.button(ui, tr("Weiter"), count == 24).clicked() {
                    let line = Zeroizing::new(words.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase());
                    self.core.run(move |s| Reply::Words(s.call(&format!("check-words {}", *line))));
                }
                if back(ui) {
                    next = Some(Stage::Welcome);
                }
            }
            Stage::Password { words, fields } => {
                title(ui, tr("Wähle ein Passwort"), tr(words::PASSWORD));
                for (field, hint) in fields.iter_mut().zip([tr("Passwort"), tr("Noch einmal")]) {
                    input(ui, hint, TextEdit::singleline(&mut **field).password(true).hint_text(hint).desired_width(340.0));
                }
                let problem = Session::password_problem(&fields[0]);
                let hint = match () {
                    () if fields[0].is_empty() => " ".to_string(),
                    () if problem.is_some() => problem.unwrap_or_default(),
                    () if fields[1].is_empty() => tr("Bitte zur Sicherheit noch einmal eingeben").into(),
                    () if fields[0] != fields[1] => tr("Die beiden Eingaben sind verschieden").into(),
                    () => tr("Passt").into(),
                };
                ui.weak(&hint);
                ui.add_space(6.0);
                let ready = hint == tr("Passt") && !self.busy;
                if look.button(ui, tr("Weiter"), ready).clicked() || enter && ready {
                    self.busy = true;
                    match words {
                        None => self.core.run(|s| Reply::NewWords(s.call("new-words"))),
                        Some(words) => create(&self.core, words, &fields[0]),
                    }
                }
                if back(ui) {
                    next = Some(Stage::Welcome);
                }
            }
            Stage::ShowWords { words, password } => {
                title(ui, tr("Schreib diese 24 Wörter auf Papier"), tr(words::WORDS));
                let list: Vec<&str> = words.split(' ').collect();
                let frame = Frame::new().fill(ui.visuals().faint_bg_color).stroke(Stroke::new(1.5, VIOLET)).corner_radius(14).inner_margin(20);
                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.columns(4, |columns| {
                        // Spaltenweise, so wie man es abschreibt.
                        for (c, ui) in columns.iter_mut().enumerate() {
                            for (i, word) in list.iter().enumerate().skip(c * 6).take(6) {
                                ui.horizontal(|ui| {
                                    ui.add_sized([20.0, 18.0], Label::new(text((i + 1).to_string(), 13.0).weak()));
                                    ui.add(Label::new(strong(*word, 15.0)).selectable(false));
                                });
                            }
                        }
                    });
                });
                ui.add_space(10.0);
                if look.button(ui, tr("Ich habe sie aufgeschrieben"), true).clicked() {
                    // Ein Hash mit zufälligem Schlüssel genügt, um drei Wörter auszusuchen.
                    use std::hash::{BuildHasher, RandomState};
                    let pick = RandomState::new().hash_one(0);
                    let asked = [0, 1, 2].map(|i| i * 8 + (pick >> (i * 8)) as usize % 8);
                    let (words, password) = (words.clone(), password.clone());
                    next = Some(Stage::CheckWords { words, password, asked, typed: Default::default(), wrong: false });
                }
                if back(ui) {
                    next = Some(Stage::Welcome);
                }
            }
            Stage::CheckWords { words, password, asked, typed, wrong } => {
                title(ui, tr("Kurz prüfen"), tr(words::CHECK_WORDS));
                for (number, field) in asked.iter().zip(typed.iter_mut()) {
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(vec2(64.0, 40.0), Layout::left_to_right(Align::Center), |ui| {
                            ui.set_min_width(64.0);
                            ui.label(trf!("Wort {}", number + 1));
                        });
                        input(ui, &format!("wort {number}"), TextEdit::singleline(&mut **field).desired_width(220.0));
                    });
                }
                if *wrong {
                    notice(ui, tr("Das stimmt nicht. Mit „Zurück“ siehst du die Wörter noch einmal"), ORANGE);
                }
                ui.add_space(6.0);
                let ready = typed.iter().all(|t| !t.is_empty()) && !self.busy;
                if look.button(ui, tr("Wallet anlegen"), ready).clicked() || enter && ready {
                    let list: Vec<&str> = words.split(' ').collect();
                    *wrong = !asked.iter().zip(typed.iter()).all(|(n, t)| list[*n] == t.trim().to_lowercase());
                    if !*wrong {
                        self.busy = true;
                        create(&self.core, words, password);
                    }
                }
                if back(ui) {
                    next = Some(Stage::ShowWords { words: words.clone(), password: password.clone() });
                }
            }
            Stage::Wallet => {}
        }
        if let Some(stage) = next {
            self.stage = stage;
        }
    }

    // MARK: Wallet

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            self.look.logo(ui, 30.0);
            ui.label(bold("Marbles", 18.0));
        });
        ui.add_space(16.0);
        ui.spacing_mut().item_spacing.y = 4.0;
        for (tab, name, sign) in TABS {
            let name = tr(name);
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
            let selected = self.tab == tab;
            response.widget_info(|| WidgetInfo::selected(Role::Tab, true, selected, name));
            let v = ui.visuals();
            let color = if selected { Color32::WHITE } else { v.text_color() };
            if selected {
                self.look.fill(ui.painter(), rect, 9.0, 1.0);
            } else if response.hovered() || response.has_focus() {
                ui.painter().rect_filled(rect, 9, v.widgets.inactive.weak_bg_fill);
            }
            icon(ui.painter(), rect.left_center() + vec2(20.0, 0.0), sign, color);
            let label = WidgetText::from(if selected { strong(name, 14.0) } else { text(name, 14.0) }.color(color));
            let label = label.into_galley(ui, Some(TextWrapMode::Extend), 200.0, TextStyle::Body);
            ui.painter().galley(rect.left_center() + vec2(38.0, -label.size().y / 2.0), label, color);
            if tab == Tab::Mining && self.view.threads > 0 {
                ui.painter().circle_filled(rect.right_center() - vec2(14.0, 0.0), 3.5, GREEN);
            }
            if response.clicked() {
                self.tab = tab;
            }
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(17.0);
                language(ui, &self.dir);
            });
            let v = &self.view;
            ui.label(text(format!("      {}", trf!("Block {} · {}", v.height, tr(self.network))), 12.0).weak());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                ui.painter().circle_filled(rect.center(), 4.0, if v.peers > 0 { GREEN } else { ORANGE });
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(text(
                    match v.peers {
                        0 => tr("Suche das Netz …").into(),
                        1 => tr("Mit 1 Node verbunden").into(),
                        n => trf!("Mit {} Nodes verbunden", n),
                    },
                    12.0,
                ));
            });
        });
    }

    fn warnings(&mut self, ui: &mut Ui) {
        if self.alone_since.is_some_and(|t| t.elapsed() > Duration::from_secs(15)) {
            notice(ui, tr("Keine Verbindung zu anderen Nodes. Prüfe dein Netzwerk. Fragt deine Firewall nach Marbles, erlaube es."), ORANGE);
        }
        // Für frisch Gemintes gibt es einen Balken, siehe `coming`.
        for h in self.view.hints.iter().filter(|h| h.name != "maturing") {
            match h.level {
                Level::Bad => notice(ui, &h.text, RED),
                Level::Warn => notice(ui, &h.text, ORANGE),
                Level::Info | Level::Good => drop(ui.weak(&h.text)),
            }
            if h.name == "update" {
                ui.horizontal(|ui| {
                    if self.updating {
                        ui.spinner();
                        ui.weak(tr(words::UPDATING));
                        return;
                    }
                    if ui.button(tr("Jetzt aktualisieren")).clicked() {
                        self.updating = true;
                        self.core.run_aside(|s| Reply::Updated(s.call("update")));
                    }
                    if self.update_failed && ui.button(tr("Herunterladen")).clicked() {
                        ui.ctx().open_url(OpenUrl::new_tab(words::SITE));
                    }
                });
            }
            // Nie von selbst: Der Nutzer entscheidet, ob es ohne geht.
            if h.name == "tor" && ui.button(tr("Direkt senden")).clicked() {
                self.core.run(|s| Reply::Done(s.call("tor-open"), ""));
            }
            if h.name == "low" && ui.button(tr("Auffüllen")).clicked() {
                self.sheet = Some(Sheet::new(tr("Adressvorrat auffüllen").into(), tr(words::REFILL), tr("Auffüllen"), "wallet-refill".into(), Goal::Refill));
            }
        }
    }

    fn overview(&mut self, ui: &mut Ui) {
        let v = self.view.clone();
        self.orders(ui);
        self.run_note(ui);
        card(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(230.0);
                    ui.weak(tr("Zusammen"));
                    let amount = short(v.together());
                    let size = if amount.len() > 9 { 30.0 } else { 42.0 };
                    colorful(ui, &amount, size).on_hover_text(format!("{} Marbles", money(v.together())));
                    ui.label(strong("Marbles", 15.0));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if self.look.button(ui, tr("Senden"), v.spendable() > 0).clicked() {
                            self.tab = Tab::Send;
                        }
                        if ui.button(tr("Empfangen")).clicked() {
                            self.tab = Tab::Receive;
                        }
                    });
                });
                let history = v.history();
                if history.len() > 2 {
                    ui.vertical(|ui| curve(ui, &history, now(), short, ago));
                }
            });
            if v.has_run() {
                ui.add_space(14.0);
                self.sides(ui);
            }
        });
        if v.maturing > 0 {
            card(ui, |ui| self.coming(ui));
        }
        ui.label(bold(tr("Letzte Zahlungen"), 17.0));
        if v.entries.is_empty() {
            ui.weak(tr("Noch leer. Lass dir Marbles schicken oder starte dein eigenes Mining."));
        }
        for e in v.entries.iter().take(200) {
            if row(ui, e, v.height) {
                let text = tr(words::SPEEDUP);
                let line = format!("speedup {}", e.txid);
                self.sheet = Some(Sheet::new(tr("Zahlung beschleunigen").into(), text, tr("Beschleunigen"), line, Goal::SpeedUp));
            }
            ui.separator();
        }
    }

    /// Tresor, Marble Run und dazwischen die Murmel. Groß steht nur, was sich jetzt ausgeben lässt. Der Rest steht an der Uhr.
    fn sides(&mut self, ui: &mut Ui) {
        const GAP: f32 = 130.0;
        let run = self.view.run.clone();
        let locked = self.view.is_locked();
        let width = ((ui.available_width() - GAP) / 2.0 - 1.0).max(120.0);
        let pot = |ui: &mut Ui, title: &str, amount: String, says: &str| {
            Frame::new().fill(ui.visuals().panel_fill).stroke(ui.visuals().widgets.noninteractive.bg_stroke).corner_radius(12).inner_margin(12).show(ui, |ui| {
                ui.set_width(width - 26.0);
                ui.set_min_height(92.0);
                ui.vertical(|ui| {
                    ui.label(strong(title, 15.0));
                    ui.label(bold(amount, 24.0));
                    ui.label(text(says, 12.5).weak());
                });
            });
        };
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            pot(ui, tr("Tresor"), short(self.view.available), tr(words::VAULT));
            let (track, _) = ui.allocate_exact_size(vec2(GAP, 118.0), Sense::hover());
            self.track(ui, track.shrink2(vec2(12.0, 0.0)), &run);
            if !run.clock.is_empty() {
                self.clock_button(ui, track);
            }
            pot(ui, "Marble Run", if locked { "–".into() } else { short(self.view.instant.balance) }, &run.says);
        });
        ui.add_space(6.0);
        if self.clock {
            for line in &run.clock {
                ui.label(line);
            }
        } else if !run.road.is_empty() {
            ui.weak(&run.road);
        }
        ui.horizontal(|ui| {
            if locked {
                if self.look.button(ui, tr("Entsperren"), true).clicked() {
                    self.sheet = Some(Sheet::unlock());
                }
                return;
            }
            let idle = run.moving == 0;
            if self.look.button(ui, tr("Aufladen"), idle && run.most >= COIN).clicked() {
                self.shift = Some(Move::new(false, run.most.min(10 * COIN), run.auto));
            }
            if ui.add_enabled(idle && run.inside > 0, Button::new(tr("Auszahlen"))).clicked() {
                self.shift = Some(Move::new(true, run.inside, false));
            }
        });
        self.shift_panel(ui, &run);
    }

    /// Die Uhr unter der Murmel: So viel ist gebunden. Ein Klick zeigt darunter, wie lange noch und was am Ende wo liegt.
    fn clock_button(&mut self, ui: &mut Ui, track: Rect) {
        let tied = self.view.tied();
        let color = ui.visuals().text_color();
        let amount = if tied > 0 { short(tied) } else { String::new() };
        let label = ui.painter().layout_no_wrap(amount.clone(), FontId::proportional(13.0), color);
        let gap = if tied > 0 { 6.0 } else { 0.0 };
        let size = vec2(16.0 + gap + label.size().x + 16.0, 26.0);
        let rect = Rect::from_center_size(track.center() + vec2(0.0, 36.0), size);
        let response = ui.interact(rect, ui.scope_id().with("uhr"), Sense::click()).on_hover_text(tr(words::RUN_CLOCK));
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{} {amount}", tr(words::RUN_CLOCK))));
        let style = if self.clock { ui.visuals().widgets.active } else { *ui.style().interact(&response) };
        ui.painter().rect(rect, 13, style.weak_bg_fill, style.bg_stroke, StrokeKind::Inside);
        icon(ui.painter(), rect.left_center() + vec2(16.0, 0.0), Icon::Clock, style.text_color());
        ui.painter().galley_with_override_text_color(pos2(rect.left() + 24.0 + gap, rect.center().y - label.size().y / 2.0), label, style.text_color());
        if response.clicked() {
            self.clock = !self.clock;
        }
    }

    /// Die Murmel ist so weit gerollt, wie der Weg wirklich geschafft ist.
    fn track(&mut self, ui: &Ui, area: Rect, run: &Run) {
        const R: f32 = 12.0;
        let y = area.center().y;
        ui.painter().hline(area.x_range(), y + R, Stroke::new(2.0, ui.visuals().widgets.noninteractive.bg_stroke.color));
        if run.moving == 0 {
            self.rolled = None;
            return;
        }
        let goal = if run.down { 1.0 - run.part } else { run.part };
        let start = if run.down { 1.0 } else { 0.0 };
        let at = self.rolled.filter(|(down, _)| *down == run.down).map_or(start, |(_, at)| at);
        // Gemächlich: für den ganzen Weg drei Sekunden.
        let step = ui.input(|i| i.stable_dt).min(0.1) / 3.0;
        let at = at + (goal - at).clamp(-step, step);
        self.rolled = Some((run.down, at));
        if at != goal {
            ui.ctx().request_repaint();
        }
        let way = area.width() - 2.0 * R;
        let center = pos2(area.left() + R + way * at, y);
        self.look.ball(ui, center, R, way * at / R);
    }

    fn shift_panel(&mut self, ui: &mut Ui, run: &Run) {
        let Some(mut m) = self.shift.take() else { return };
        let most = if m.down { run.inside } else { run.most };
        // Ein Auftrag läuft, oder es gibt nichts mehr zu verschieben.
        if run.moving > 0 || most == 0 {
            return;
        }
        ui.separator();
        ui.label(strong(if m.down { tr("In den Tresor auszahlen") } else { tr("Marble Run aufladen") }, 15.0));
        ui.horizontal_wrapped(|ui| {
            ui.add(TextEdit::singleline(&mut m.amount).desired_width(110.0).font(FontId::proportional(17.0)));
            ui.label("Marbles");
            for units in [5, 10, 20].map(|n| n * COIN).into_iter().filter(|u| *u < most) {
                if ui.button((units / COIN).to_string()).clicked() {
                    m.amount = money(units);
                }
            }
            if ui.button(if m.down { tr("Alles") } else { tr("So viel wie geht") }).clicked() {
                m.amount = money(most);
            }
        });
        let units = words::typed_amount(&m.amount).ok();
        let fits = units.is_some_and(|u| u <= most && (m.down || u >= COIN));
        let about = match (m.down, fits) {
            (_, false) => trf!("Hier gehen bis zu {} Marbles.", money(most)),
            (false, _) => tr(words::LOAD).into(),
            _ if self.view.instant.state == "offline" => tr(words::UNLOAD_ALONE).into(),
            _ if units == Some(most) => tr(words::UNLOAD).into(),
            _ => tr(words::UNLOAD_PART).into(),
        };
        ui.weak(&about);
        if !m.down {
            ui.checkbox(&mut m.auto, tr(words::LOAD_AUTO));
        }
        let mut open = true;
        ui.horizontal(|ui| {
            let action = if m.down { tr("Auszahlen") } else { tr("Aufladen") };
            if self.look.button(ui, action, fits).clicked() {
                let units = units.unwrap_or(0);
                let line = match m.down {
                    true if units == most => "instant-unload all".into(),
                    true => format!("instant-unload {}", plain(units)),
                    false => format!("instant-load {} {}", plain(units), if m.auto { "on" } else { "off" }),
                };
                let title = if m.down { trf!("{} Marbles in den Tresor?", money(units)) } else { trf!("{} Marbles aufladen?", money(units)) };
                self.sheet = Some(Sheet::new(title, &about, action, line, Goal::Instant));
            }
            if !m.down && m.auto != run.auto && matches!(self.view.instant.state.as_str(), "ready" | "offline") && ui.button(tr("Nur das Nachladen ändern")).clicked() {
                self.command(format!("instant-auto {}", if m.auto { "on" } else { "off" }), "");
                open = false;
            }
            open &= !ui.button(tr("Abbrechen")).clicked();
        });
        if open {
            self.shift = Some(m);
        }
    }

    /// Zahlungen an eine Adresse, die nicht einfach ankamen. Was daraus wird, entscheidet der Nutzer.
    fn orders(&mut self, ui: &mut Ui) {
        for order in self.view.orders.clone() {
            card(ui, |ui| {
                ui.label(&order.text);
                ui.horizontal(|ui| {
                    let may_send = order.state != "unclear";
                    if may_send && ui.button(tr("Aus dem Tresor senden")).clicked() {
                        let order = order.clone();
                        self.core.run(move |s| {
                            let fee = s.call(&format!("order-fee {}", order.id));
                            Reply::Resend(order, fee)
                        });
                    }
                    let drop = if may_send { tr("Verwerfen") } else { tr("Verstanden") };
                    if order.state != "stuck" && ui.button(drop).clicked() {
                        self.view.orders.retain(|o| o.id != order.id);
                        self.command(format!("order-drop {}", order.id), "");
                    }
                });
            });
        }
    }

    /// Ein Hinweis zu Marble Run: aufladen, zu viel, nicht erreichbar oder gescheitert.
    fn run_note(&mut self, ui: &mut Ui) {
        let Some((name, units, about)) = self.view.run.note.clone() else { return };
        card(ui, |ui| {
            ui.label(&about);
            ui.horizontal(|ui| {
                let is_offer = name == "offer";
                let go = if is_offer { tr("Aufladen") } else { tr("In den Tresor holen") };
                if units > 0 && ui.button(go).clicked() {
                    self.shift = Some(Move::new(!is_offer, units, false));
                }
                let done = match name.as_str() {
                    "much" => tr("So lassen"),
                    "away" => tr("Noch warten"),
                    "offer" => tr("Nicht jetzt"),
                    _ => tr("Verstanden"),
                };
                if ui.button(done).clicked() {
                    self.view.run.note = None;
                    self.command(if is_offer { "instant-later" } else { "instant-noted" }.into(), "");
                }
            });
        });
    }

    /// Soll Geld an die eigene Adresse sofort ankommen?
    fn reach_switch(&mut self, ui: &mut Ui) {
        let Some(mut is_on) = self.view.reach else { return };
        ui.add_space(6.0);
        if ui.checkbox(&mut is_on, tr("Geld sofort empfangen")).changed() {
            self.view.reach = Some(is_on);
            self.command(format!("instant-receive {}", if is_on { "on" } else { "off" }), "");
        }
        ui.weak(tr(words::RECEIVE_SWITCH));
        ui.add_space(6.0);
    }

    fn hide_switch(&mut self, ui: &mut Ui) {
        let Some(mut is_on) = self.view.hidden else { return };
        ui.add_space(14.0);
        if ui.checkbox(&mut is_on, tr("Internetadresse verbergen")).changed() {
            // Gleich zeigen, die Node bestätigt es mit der nächsten Antwort.
            self.view.hidden = Some(is_on);
            self.command(if is_on { "tor-on" } else { "tor-off" }.into(), "");
        }
        ui.weak(tr(words::HIDDEN));
    }

    fn coming(&self, ui: &mut Ui) {
        let v = &self.view;
        if v.maturing > 0 {
            let next = v.mined.next(v.height, self.maturity);
            ui.horizontal(|ui| {
                ui.label(strong(trf!("+ {} Marbles gemint", short(v.maturing)), 15.0));
                if let Some((blocks, amount)) = next {
                    let when = if v.mined.wait > 0 {
                        trf!("etwa {}", self.duration(v.mined.wait))
                    } else if blocks == 1 {
                        tr("1 Block").into()
                    } else {
                        trf!("{} Blöcken", blocks)
                    };
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.weak(trf!("die ersten {} in {}", short(amount), when));
                    });
                }
            });
            if let Some((blocks, _)) = next {
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                ui.painter().rect_filled(rect, 3, ui.visuals().widgets.inactive.weak_bg_fill);
                let part = 1.0 - blocks as f32 / self.maturity.max(1) as f32;
                let done = Rect::from_min_size(rect.min, vec2((rect.width() * part).max(6.0), 6.0));
                self.look.fill(ui.painter(), done, 3.0, 1.0);
                ui.label(text(trf!("Jede Belohnung wird nach {} Blöcken frei, auch wenn dein Mining aus ist.", self.maturity), 12.0).weak());
            }
        }
    }

    fn receive_page(&mut self, ui: &mut Ui) {
        let bill = self.bill.clone();
        let short_one = self.view.short.clone().filter(|_| bill.is_none());
        let is_now = short_one.is_some() && !self.wants_short;
        ui.weak(match () {
            () if bill.is_some() => tr(words::BILL).into(),
            () if is_now => words::fill(words::RECEIVE_NOW, &[&short(self.view.instant.room)]),
            () if short_one.is_some() => tr(words::RECEIVE_SHORT).into(),
            () => tr(words::RECEIVE).to_string(),
        });
        ui.add_space(6.0);
        let address = match (&bill, &short_one) {
            (Some((_, code)), _) => code.clone(),
            (_, Some(brief)) if !is_now => brief.clone(),
            _ => self.view.address.clone(),
        };
        if self.code.as_ref().is_none_or(|(a, _)| *a != address) {
            self.code = Some((address.clone(), qr(ui.ctx(), &address)));
        }
        let mut copied = false;
        card(ui, |ui| {
            ui.vertical_centered(|ui| {
                if let Some((_, Some(code))) = &self.code {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(254.0), Sense::hover());
                    ui.painter().rect_filled(rect, 14, Color32::WHITE);
                    ui.put(rect.shrink(16.0), Image::new((code.id(), Vec2::splat(222.0))).alt_text(tr("QR-Code deiner Adresse")));
                }
                ui.add_space(20.0);
                match &bill {
                    Some((units, _)) => ui.label(bold(trf!("Rechnung über {} Marbles", money(*units)), 18.0)),
                    None => ui.label(text(two_lines(&address), 14.0)),
                };
                ui.add_space(8.0);
                let width = if short_one.is_some() { 440.0 } else { 320.0 };
                ui.allocate_ui(vec2(width, 38.0), |ui| {
                    ui.horizontal(|ui| {
                        let copy = if bill.is_some() { tr("Rechnung kopieren") } else { tr("Adresse kopieren") };
                        if self.look.button(ui, copy, true).clicked() {
                            ui.ctx().copy_text(address.clone());
                            copied = true;
                        }
                        if bill.is_some() {
                            if ui.button(tr("Zurück zur Adresse")).clicked() {
                                self.bill = None;
                            }
                        } else if ui.button(tr("Neue Adresse")).clicked() {
                            self.command("address new".into(), tr("Neue Adresse. Die alte gehört weiter dir"));
                        }
                        if short_one.is_some() && ui.link(if is_now { tr("Kurze Adresse") } else { tr("Sofort-Adresse") }).clicked() {
                            self.wants_short = is_now;
                        }
                    });
                });
            });
        });
        if self.view.has_run() && !self.view.is_instant() {
            ui.weak(tr(words::NO_ROOM));
        }
        if self.view.is_instant() && bill.is_none() {
            if short_one.is_none() {
                ui.weak(words::fill(words::ROOM, &[&short(self.view.instant.room)]));
            }
            card(ui, |ui| {
                ui.label(strong(tr("Bestimmten Betrag anfordern"), 14.0));
                ui.horizontal(|ui| {
                    let edit = TextEdit::singleline(&mut self.request).hint_text(text(tr("0,00"), 20.0)).font(FontId::proportional(20.0)).desired_width(180.0);
                    let field = input(ui, "anfordern", edit);
                    ui.label("Marbles");
                    let ready = !self.request.trim().is_empty();
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if (self.look.button(ui, tr("Rechnung"), ready).clicked() || enter) && ready {
                        let amount = self.request.clone();
                        self.core.run(move |s| match s.call(&format!("parse-amount {amount}")).map(|u| u.parse().unwrap_or(0)) {
                            Ok(units) => Reply::Bill(units, s.call(&format!("bill {}", plain(units)))),
                            Err(e) => Reply::Bill(0, Err(e)),
                        });
                    }
                });
            });
        }
        if bill.is_none() {
            self.reach_switch(ui);
        }
        if bill.is_none() && ui.link(tr("Für deinen Vermittler: 30 Adressen kopieren")).clicked() {
            self.core.run(|s| Reply::Addresses(s.call("address list")));
        }
        if copied {
            self.say(if bill.is_some() { tr("Rechnung kopiert") } else { tr("Adresse kopiert") }, true);
        }
    }

    fn send_page(&mut self, ui: &mut Ui) {
        let mut check = false;
        card(ui, |ui| {
            let form = &mut self.send;
            ui.label(strong(tr("Empfänger"), 14.0));
            if !self.contacts.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for (address, name) in &self.contacts {
                        let chosen = form.to == *address;
                        let label = if chosen { strong(name, 13.0).color(Color32::WHITE) } else { text(name, 13.0) };
                        let mut button = Button::new(label).corner_radius(20);
                        if chosen {
                            button = button.fill(BLUE);
                        }
                        if ui.add(button).clicked() {
                            form.to = address.clone();
                        }
                    }
                });
            }
            input(ui, "empfänger", TextEdit::multiline(&mut form.to).hint_text(tr("Adresse oder Rechnung")).font(FontId::proportional(13.0)).desired_rows(1).desired_width(f32::INFINITY));
            let typed: String = form.to.split_whitespace().collect();
            let is_bill = typed.starts_with("marbles-pay-");
            if !typed.is_empty() && !is_bill && !self.contacts.iter().any(|(a, _)| *a == typed) {
                ui.horizontal(|ui| {
                    if form.save {
                        ui.set_min_height(40.0);
                    }
                    ui.checkbox(&mut form.save, tr("In den Kontakten speichern"));
                    if form.save {
                        input(ui, "name", TextEdit::singleline(&mut form.name).hint_text(tr("Name")).desired_width(200.0));
                    }
                });
            }
            ui.add_space(8.0);
            // In einer Rechnung steht der Betrag schon.
            if !is_bill {
                ui.label(strong(tr("Betrag"), 14.0));
                ui.horizontal(|ui| {
                    let edit = TextEdit::singleline(&mut form.amount).hint_text(text(tr("0,00"), 20.0)).font(FontId::proportional(20.0)).desired_width(180.0);
                    let field = input(ui, "betrag", edit);
                    check |= field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    ui.label("Marbles");
                });
                ui.label(text(trf!("Verfügbar: {}", money(self.view.spendable())), 12.0).weak());
            }
            if let Some(problem) = &form.problem {
                notice(ui, problem, ORANGE);
            }
            ui.add_space(6.0);
            let ready = !typed.is_empty() && (is_bill || !form.amount.trim().is_empty());
            check |= self.look.button(ui, tr("Weiter"), ready).clicked();
            if check && ready {
                form.problem = None;
                let amount = form.amount.clone();
                self.core.run(move |s| Reply::Payment(Payee::read(s, typed, &amount)));
            }
        });
        ui.weak(tr(words::FINAL));
        self.hide_switch(ui);
    }

    fn contacts_page(&mut self, ui: &mut Ui) {
        ui.weak(tr(words::CONTACTS));
        ui.add_space(6.0);
        card(ui, |ui| {
            ui.label(strong(tr("Neuer Kontakt"), 14.0));
            let mut line = None;
            let [name, address] = &mut self.new_contact;
            input(ui, "neuer name", TextEdit::singleline(name).hint_text(tr("Name")).desired_width(260.0));
            input(ui, "neue adresse", TextEdit::multiline(address).hint_text(tr("Adresse")).font(FontId::proportional(13.0)).desired_rows(1).desired_width(f32::INFINITY));
            let ready = !name.trim().is_empty() && !address.trim().is_empty();
            if self.look.button(ui, tr("Speichern"), ready).clicked() {
                let address: String = address.split_whitespace().collect();
                line = Some(format!("contact-add {address} {}", name.trim()));
            }
            if let Some(line) = line {
                self.command(line, tr("Kontakt gespeichert"));
            }
        });
        // Erst leeren, wenn der Kontakt wirklich in der Liste steht.
        let typed: String = self.new_contact[1].split_whitespace().collect();
        let wanted = self.new_contact[0].split_whitespace().collect::<Vec<_>>().join(" ");
        if !typed.is_empty() && self.contacts.iter().any(|(a, n)| *a == typed && *n == wanted) {
            self.new_contact = Default::default();
        }
        let mut copied = false;
        for (address, name) in self.contacts.clone() {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                self.look.fill(ui.painter(), rect, 18.0, 1.0);
                let first = name.chars().next().unwrap_or(' ').to_uppercase().to_string();
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, first, FontId::proportional(16.0), Color32::WHITE);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(strong(&name, 14.0));
                    let brief = format!("{} … {}", &address[..14.min(address.len())], &address[address.len().saturating_sub(8)..]);
                    ui.label(text(brief, 12.0).weak()).on_hover_text(two_lines(&address));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.removing.as_ref() == Some(&address) {
                        if ui.button(tr("Behalten")).clicked() {
                            self.removing = None;
                        }
                        if ui.button(strong(tr("Wirklich löschen"), 14.0).color(RED)).clicked() {
                            self.command(format!("contact-remove {address}"), tr("Kontakt gelöscht"));
                            self.removing = None;
                        }
                        return;
                    }
                    if ui.button(tr("Löschen")).clicked() {
                        self.removing = Some(address.clone());
                    }
                    if ui.button(tr("Kopieren")).clicked() {
                        ui.ctx().copy_text(address.clone());
                        copied = true;
                    }
                    if self.look.button(ui, tr("Senden"), true).clicked() {
                        self.send.to = address.clone();
                        self.tab = Tab::Send;
                    }
                });
            });
            ui.separator();
        }
        if copied {
            self.say(tr("Adresse kopiert"), true);
        }
    }

    fn mining_page(&mut self, ui: &mut Ui) {
        let running = self.view.threads > 0;
        let v = ui.visuals();
        let frame = Frame::new().fill(v.faint_bg_color).stroke(v.widgets.noninteractive.bg_stroke).corner_radius(16);
        frame.show(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 150.0), Sense::hover());
            if ui.is_rect_visible(rect) {
                let seconds = ui.input(|i| i.unstable_dt);
                self.marbles.advance(seconds, running);
                self.marbles.paint(ui, rect.shrink(1.0));
                if !ui.input(|i| i.viewport().minimized.unwrap_or(false)) {
                    ui.ctx().request_repaint_after(self.pause);
                }
            }
            Frame::new().inner_margin(20).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        let (title, text) = match (running, self.view.rate) {
                            (false, _) => (tr("Mining ist aus"), tr("Hilf dem Netz und verdiene Marbles.")),
                            (true, 0) => (tr("Speicher wird gefüllt …"), tr("Das dauert einen Moment.")),
                            (true, _) => (tr("Mining läuft"), tr("Du kannst das Fenster minimieren, es mint weiter.")),
                        };
                        ui.label(bold(title, 18.0));
                        ui.weak(text);
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.look.button(ui, if running { tr("Anhalten") } else { tr("Mining starten") }, true).clicked() {
                            self.mine(if running { 0 } else { self.threads });
                        }
                    });
                });
            });
        });
        ui.add_space(8.0);
        let words::Mined { count, sum, .. } = self.view.mined;
        let rate = if running { self.view.rate.to_string() } else { "–".into() };
        let earned = short(sum);
        let blocks = if count == 1 { tr("Block") } else { tr("Blöcke") };
        ui.columns(3, |columns| {
            let count = count.to_string();
            for (ui, (name, value, unit)) in columns.iter_mut().zip([
                (tr("Tempo"), &rate, tr("Hashes pro Sekunde")),
                (tr("Gefunden"), &count, blocks),
                (tr("Verdient"), &earned, "Marbles"),
            ]) {
                card(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.weak(name);
                    ui.label(bold(value, 20.0));
                    ui.label(text(unit, 12.0).weak());
                });
            }
        });
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong(tr("Leistung"), 14.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.weak(trf!("{} von {} Kernen", self.threads, self.cores));
                });
            });
            ui.spacing_mut().slider_width = ui.available_width();
            let slider = ui.add(Slider::new(&mut self.threads, 1..=self.cores.max(2)).show_value(false).trailing_fill(true));
            if running && (slider.drag_stopped() || slider.changed() && !slider.dragged()) {
                self.mine(self.threads);
            }
            ui.label(text(tr("Mehr Kerne finden öfter Blöcke, brauchen aber mehr Strom und machen das Gerät wärmer. Dazu kommen etwa 2,6 GB Arbeitsspeicher."), 12.0).weak());
        });
    }

    fn wallet(&mut self, ui: &mut Ui) {
        let side = Frame::new().fill(ui.visuals().faint_bg_color).inner_margin(12);
        Panel::left("bereiche").exact_size(204.0).resizable(false).frame(side).show(ui, |ui| self.sidebar(ui));
        let tab = self.tab;
        CentralPanel::no_frame().show(ui, |ui| {
            ScrollArea::vertical().id_salt(tab as u8).auto_shrink(false).show(ui, |ui| {
                Frame::new().inner_margin(Margin { left: 28, right: 28, top: 24, bottom: 28 }).show(ui, |ui| {
                    ui.set_width(ui.available_width().min(860.0));
                    let name = TABS.iter().find(|t| t.0 == tab).map_or("", |t| tr(t.1));
                    ui.label(bold(name, 28.0));
                    ui.add_space(6.0);
                    self.warnings(ui);
                    match tab {
                        Tab::Overview => self.overview(ui),
                        Tab::Receive => self.receive_page(ui),
                        Tab::Send => self.send_page(ui),
                        Tab::Contacts => self.contacts_page(ui),
                        Tab::Mining => self.mining_page(ui),
                    }
                });
            });
        });
    }

    fn password_sheet(&mut self, ctx: &Context) {
        let Some(sheet) = &mut self.sheet else { return };
        let mut close = false;
        // Je Fenster eine eigene Kennung, sonst erbt ein kleines die Höhe des großen davor.
        let modal = Modal::new(Id::unique("passwort").with(&sheet.line)).frame(sheet_frame(ctx)).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.add_space(4.0);
            ui.label(bold(&sheet.title, 20.0));
            ui.weak(&sheet.text);
            if let Some(address) = &sheet.address {
                ui.label(two_lines(address));
            }
            if !sheet.about.is_empty() {
                ui.weak(&sheet.about);
            }
            if let Goal::Payment { save: Some(name), .. } = &sheet.goal {
                ui.label(text(trf!("Wird als „{}“ in den Kontakten gespeichert.", name), 12.0).weak());
            }
            ui.add_space(6.0);
            let mut enter = false;
            if sheet.asks {
                let edit = input(ui, "freigabe", TextEdit::singleline(&mut *sheet.password).password(true).hint_text(tr("Passwort")).desired_width(f32::INFINITY));
                if !sheet.busy && sheet.password.is_empty() && ui.memory(|m| m.focused().is_none()) {
                    edit.request_focus();
                }
                enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            }
            if let Some(problem) = &sheet.problem {
                notice(ui, problem, ORANGE);
            }
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ready = (!sheet.asks || !sheet.password.is_empty()) && !sheet.busy;
                if self.look.button(ui, sheet.action, ready).clicked() || enter && ready {
                    // Ein zweiter Weg daneben könnte zweimal zahlen.
                    (sheet.busy, sheet.problem, sheet.other) = (true, None, None);
                    let most = sheet.most.map_or(String::new(), |fee| format!(" {fee}"));
                    let line = Zeroizing::new(if sheet.asks { format!("{}{most} {}", sheet.line, *hex(&sheet.password)) } else { format!("{}{most}", sheet.line) });
                    sheet.password = Secret::default();
                    let job = move |s: &Session| Reply::Signed(s.call(&line));
                    match sheet.goal {
                        Goal::Payment { .. } | Goal::Bill | Goal::Order | Goal::Instant => self.core.run_aside(job),
                        _ => self.core.run(job),
                    }
                }
                if ui.add_enabled(!sheet.busy, Button::new(tr("Abbrechen"))).clicked() {
                    close = true;
                }
                if !sheet.busy && let Some((line, about)) = &sheet.other && ui.link(tr("Lieber gleich aus dem Tresor")).clicked() {
                    // Dafür braucht es immer das Passwort.
                    (sheet.line, sheet.about, sheet.asks, sheet.most) = (line.clone(), about.clone(), true, None);
                    (sheet.other, sheet.problem) = (None, None);
                }
                if sheet.busy {
                    ui.spinner();
                }
            });
        });
        // Während die Zahlung läuft, bleibt das Fenster offen: Sonst wäre unklar, ob sie raus ist.
        if close || modal.should_close() && !sheet.busy {
            self.sheet = None;
        }
    }

    fn closing_sheet(&mut self, ctx: &Context) {
        let modal = Modal::new(Id::unique("beenden")).frame(sheet_frame(ctx)).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(bold(tr("Das Mining läuft noch"), 20.0));
            ui.weak(tr("Beendest du Marbles, hört auch das Mining auf. Minimiert läuft es weiter."));
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.look.button(ui, tr("Minimieren"), true).clicked() {
                    self.closing = false;
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
                if ui.button(tr("Beenden")).clicked() {
                    self.view.threads = 0;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            });
        });
        if modal.should_close() {
            self.closing = false;
        }
    }

    fn show_note(&mut self, ctx: &Context) {
        let Some(note) = &self.note else { return };
        let Some(left) = note.until.checked_duration_since(Instant::now()) else {
            self.note = None;
            return;
        };
        ctx.request_repaint_after(left);
        Area::new(Id::unique("meldung")).order(Order::Tooltip).anchor(Align2::CENTER_BOTTOM, [0.0, -22.0]).interactable(false).show(ctx, |ui| {
            let frame = Frame::popup(ui.style()).corner_radius(20).inner_margin(Margin::symmetric(18, 10));
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 5.0, if note.good { GREEN } else { ORANGE });
                    ui.add(Label::new(&note.text).extend());
                });
            });
        });
    }
}

impl eframe::App for Window {
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        while let Ok(reply) = self.core.replies.try_recv() {
            match reply {
                Reply::Addresses(Ok(list)) => {
                    ctx.copy_text(list);
                    self.say(tr("30 Adressen kopiert. Füge sie auf deinem Server ein"), true);
                }
                reply => self.receive(reply),
            }
        }
        if RESTART.load(Ordering::Relaxed) {
            return ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.view.threads > 0 && matches!(self.stage, Stage::Wallet) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.closing = true;
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        CentralPanel::no_frame().frame(Frame::new().fill(ui.visuals().panel_fill)).show(ui, |ui| {
            if matches!(self.stage, Stage::Wallet) { self.wallet(ui) } else { self.setup(ui) }
        });
        self.password_sheet(&ctx);
        if self.closing {
            self.closing_sheet(&ctx);
        }
        self.show_note(&ctx);
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.core.stop();
    }
}

fn create(core: &Core, words: &Secret, password: &Secret) {
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let line = Zeroizing::new(format!("create {} {}", *hex(password), *Zeroizing::new(words)));
    core.run(move |s| Reply::Created(s.call(&line)));
}

fn sheet_frame(ctx: &Context) -> Frame {
    let v = ctx.global_style().visuals.clone();
    Frame::new().fill(v.window_fill).stroke(v.window_stroke).corner_radius(16).inner_margin(24).shadow(v.window_shadow)
}

fn title(ui: &mut Ui, title: &str, explanation: &str) {
    ui.label(bold(title, 28.0));
    ui.add_space(4.0);
    ui.weak(explanation);
    ui.add_space(12.0);
}

/// Umschalter mit dem Namen der anderen Sprache. Wirkt sofort und bleibt gemerkt.
fn language(ui: &mut Ui, dir: &Path) {
    let other = words::lang().next();
    if ui.link(text(other.name(), 12.0)).clicked() {
        words::choose(dir, other);
    }
}

fn back(ui: &mut Ui) -> bool {
    ui.add_space(4.0);
    ui.link(tr("Zurück")).clicked()
}

/// Eine Zeile im Verlauf, `tip` ist der neueste Block. Ein Klick erklärt sie. Wahr, wenn sie
/// beschleunigt werden soll.
fn row(ui: &mut Ui, e: &Entry, tip: u64) -> bool {
    let mined = words::mined(&e.txid);
    let (sign, name, color, mark) = match e.kind {
        Kind::Mined => (Icon::Hammer, mined.as_str(), VIOLET, "+"),
        Kind::Received if e.block.is_none() => (Icon::Down, tr("Kommt gerade an"), GREEN, "+"),
        Kind::Sent if e.block.is_none() => (Icon::Up, tr("Wird gesendet"), ORANGE, "−"),
        Kind::Received => (Icon::Down, tr("Erhalten"), GREEN, "+"),
        Kind::Sent => (Icon::Up, tr("Gesendet"), ORANGE, "−"),
        Kind::Own => (Icon::Loop, tr("An dich selbst"), ui.visuals().weak_text_color(), ""),
    };
    let (rect, whole) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let whole = whole.on_hover_cursor(CursorIcon::PointingHand);
    let circle = rect.left_center() + vec2(17.0, 0.0);
    ui.painter().circle_filled(circle, 16.0, color.gamma_multiply(0.15));
    icon(ui.painter(), circle, sign, color);
    let weak = ui.visuals().weak_text_color();
    let normal = ui.visuals().text_color();
    let when = e.block.map_or(tr(words::waits_for(&e.txid)).into(), |(_, time)| ago(time));
    let when = if e.is_quick() { format!("{when} · Marble Run") } else { when };
    let when = text(when, 12.0).color(weak);
    let (words, checks, more) = words::split_state(&e.state.1);
    let tone = if matches!(e.state.0, Level::Warn | Level::Bad) { ORANGE } else { weak };
    let write = |line: RichText, left: Option<f32>, top: f32| {
        let galley = WidgetText::from(line).into_galley(ui, Some(TextWrapMode::Extend), f32::INFINITY, TextStyle::Body);
        // Negativ: Abstand vom rechten Rand.
        let x = left.filter(|x| *x >= 0.0).unwrap_or(rect.right() + left.unwrap_or(0.0) - galley.size().x);
        let place = Rect::from_min_size(pos2(x, rect.top() + top), galley.size());
        ui.painter().galley(place.min, galley, normal);
        place
    };
    write(strong(name, 14.0).color(normal), Some(rect.left() + 46.0), 2.0);
    write(when, Some(rect.left() + 46.0), 20.0);
    let amount = write(strong(format!("{mark}{}", short(e.amount)), 14.0).color(normal), None, 2.0);
    // Ein Haken ist grau, zwei sind violett. Die Worte davor bleiben ruhig.
    let is_done = e.state.0 == Level::Good;
    let place = write(strong(checks, 12.0).color(if is_done { VIOLET } else { tone }), Some(if is_done { -0.01 } else { -17.0 }), 20.0);
    let gap = if checks.is_empty() { 0.0 } else { 4.0 };
    write(text(words, 12.0).color(tone), Some(place.left() - gap - rect.right() - 0.01), 20.0);
    if !is_done {
        // Rechts daneben das kleine i: Hier gibt es mehr zu lesen.
        let sign = pos2(rect.right() - 6.0, rect.top() + 28.0);
        ui.painter().circle_stroke(sign, 5.5, Stroke::new(1.0, weak));
        ui.painter().text(sign, Align2::CENTER_CENTER, "i", FontId::proportional(9.0), weak);
    }
    ui.interact(amount, ui.scope_id().with(&e.txid).with(e.kind as u8), Sense::hover()).on_hover_text(format!("{} Marbles", money(e.amount)));
    Popup::from_toggle_button_response(&whole).align(RectAlign::BOTTOM_END).width(320.0).show(|ui| {
        ui.set_width(320.0);
        ui.add_space(4.0);
        ui.label(strong(format!("{} Marbles", money(e.amount)), 15.0));
        ui.label(tr(e.about()));
        if !more.is_empty() {
            ui.label(more);
        }
        if let Some((height, _)) = e.block.filter(|_| !e.is_quick() && words::mined_count(&e.txid).is_none()) {
            ui.weak(match words::confirmations(height, tip) {
                1 => trf!("1 Bestätigung, Block {}", height),
                n => trf!("{} Bestätigungen, Block {}", n, height),
            });
        }
        ui.add_space(4.0);
    });
    if !e.can_speed_up() {
        return false;
    }
    let button = Rect::from_center_size(rect.right_center() - vec2(260.0, 0.0), vec2(130.0, 30.0));
    ui.put(button, Button::new(text(tr("Beschleunigen"), 13.0)).wrap_mode(TextWrapMode::Extend)).clicked()
}

/// Hell oder dunkel, wenn das System es dem Fenster nicht selbst sagt.
fn system_theme() -> Theme {
    #[cfg(target_os = "linux")]
    {
        let ask = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "color-scheme"]).output();
        if ask.is_ok_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).contains("dark")) {
            return Theme::Light;
        }
    }
    Theme::Dark
}
