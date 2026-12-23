use super::*;
use crate::pow::TestPow;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const PASSWORD: &str = "nur zum Testen";

struct Test {
    app: App,
    dir: PathBuf,
}
impl Drop for Test {
    fn drop(&mut self) {
        self.app.backend = Backend::None;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn start(name: &str) -> Test {
    let dir = std::env::temp_dir().join(format!("marbles-tui-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let app = App::new(Options {
        params: Params::regtest(),
        dir: dir.clone(),
        listen: None,
        onion: None, links: Links::default(), hosts: vec![], built_in: true, tor: None, max_peers: 64, public: false,
        mode: Mode::Light,
        threads: None,
        mine: false,
        prune: false,
        make_pow: || Box::new(TestPow),
            helper: None,
    });
    Test { app, dir }
}

impl Test {
    fn press(&mut self, code: KeyCode) {
        self.app.key(code.into());
        self.app.connect().unwrap();
        while self.app.sending.is_some() {
            self.shows("…");
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.app.tick();
        }
        if matches!(self.app.screen, Screen::Wallet) {
            self.app.refresh();
        }
        // Kein Schirm darf in irgendeiner Fenstergröße abstürzen.
        for (w, h) in [(80, 24), (120, 40), (40, 10), (3, 2), (1, 1)] {
            self.screen(w, h);
        }
    }
    fn enter(&mut self, text: &str) {
        self.app.paste(text);
        self.press(KeyCode::Enter);
    }
    fn screen(&self, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw::draw(f, &self.app)).unwrap();
        let cells: Vec<_> = t.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        cells.chunks(w.into()).map(|row| row.concat().trim_end().to_string() + "\n").collect()
    }
    fn shows(&self, text: &str) {
        let screen = self.screen(80, 24);
        assert!(screen.contains(text), "»{text}« fehlt auf:\n{screen}");
    }
    /// Legt eine Wallet an wie ein neuer Nutzer.
    fn set_up(&mut self) -> String {
        self.press(KeyCode::Enter);
        self.enter(PASSWORD);
        self.enter(PASSWORD);
        let Screen::ShowWords { words, .. } = &self.app.screen else { panic!("Wörter fehlen") };
        let words = words.to_string();
        self.press(KeyCode::Enter);
        for _ in 0..3 {
            let Screen::CheckWords { ask, done, .. } = &self.app.screen else { panic!("Abfrage fehlt") };
            let word = words.split(' ').nth(ask[*done]).unwrap().to_uppercase();
            self.enter(&word);
        }
        words
    }
}

#[test]
fn a_new_user_gets_a_wallet_only_with_a_checked_backup() {
    let mut t = start("new");
    t.shows("Neue Wallet anlegen");
    t.press(KeyCode::Enter);
    t.enter("kurz");
    t.enter("kurz");
    t.shows("Noch 6 Zeichen");
    t.enter(PASSWORD);
    t.enter("etwas anderes");
    t.shows("verschieden");
    t.enter(PASSWORD);
    assert!(!t.screen(80, 24).contains(PASSWORD), "Passwort sichtbar");
    t.enter(PASSWORD);
    let Screen::ShowWords { words, .. } = &t.app.screen else { panic!() };
    let words = words.clone();
    words.split(' ').for_each(|w| t.shows(w));
    t.press(KeyCode::Enter);
    t.enter("falsch");
    t.shows("Das stimmt nicht");
    assert!(!t.app.wallet_path.exists(), "noch keine Datei ohne geprüftes Backup");
    t.press(KeyCode::Esc);
    assert!(matches!(t.app.screen, Screen::ShowWords { .. }));
    t.press(KeyCode::Enter);
    for _ in 0..3 {
        let Screen::CheckWords { ask, done, .. } = &t.app.screen else { panic!() };
        let word = words.split(' ').nth(ask[*done]).unwrap().to_string();
        t.enter(&word);
    }
    assert!(t.app.wallet_path.exists());
    t.shows("Deine Wallet ist fertig");
}

#[test]
fn receive_send_speed_up_and_history() {
    let (mut a, mut b) = (start("pay-a"), start("pay-b"));
    a.set_up();
    let words = b.set_up();
    a.press(KeyCode::Char('5'));
    for _ in 0..8 {
        a.press(KeyCode::Char('m'));
    }
    a.press(KeyCode::Char('1'));
    a.shows("Gemint");
    assert!(a.app.view.balance[0] > 0);

    b.press(KeyCode::Char('e'));
    b.shows("▀▀▀"); // QR-Code passt in 80 x 24
    assert!(!b.screen(80, 24).contains("größer ziehen"));
    assert!(b.screen(60, 20).contains("größer ziehen"));
    let to = b.app.view.receive.clone();
    let squeezed: String = b.screen(80, 24).lines().filter_map(|l| l.split(['▀', ' ']).next_back()).collect();
    assert!(squeezed.contains(&to), "Adresse unvollständig:\n{to}\n{}", b.screen(80, 24));

    a.press(KeyCode::Char('s'));
    a.enter(&to[..to.len() - 1]);
    a.enter("1,5");
    a.shows("Adresse ist nicht gültig");
    a.app.form = SendForm::new();
    a.enter(&format!(" {to}\n"));
    for (bad, why) in [("", "Bitte einen Betrag"), ("abc", "Bitte einen Betrag"), ("0", "Bitte einen Betrag"), ("1.000,5", "ohne Trennzeichen"), ("1.000", "nicht eindeutig")] {
        a.app.form.fields[1].clear();
        a.enter(bad);
        a.shows(why);
    }
    a.app.form.fields[1].clear();
    a.enter("99999");
    a.shows("nicht verfügbar");
    a.app.form.fields[1].clear();
    a.enter("1,5");
    a.shows("Stimmt alles?");
    a.shows("1,50 Marbles");
    a.shows("Kommt aus dem Tresor");
    a.shows("nicht zurückholen");
    a.press(KeyCode::Tab);
    a.shows("Stimmt alles?");
    a.enter("falsch falsch");
    a.shows("Passwort falsch");
    a.enter(PASSWORD);
    a.shows("Unterwegs");
    a.shows("Wird gesendet");

    let fee = a.app.view.entries[0].fee;
    a.press(KeyCode::Char('b'));
    a.shows("Zahlung beschleunigen");
    a.enter(PASSWORD);
    a.shows("höherer Gebühr");
    assert!(a.app.view.entries[0].fee >= 2 * fee);
    a.press(KeyCode::Down);
    a.press(KeyCode::Char('b'));
    a.shows("nur bei eigenen Zahlungen");
    a.press(KeyCode::Esc);

    a.press(KeyCode::Char('5'));
    a.press(KeyCode::Char('m'));
    let sent = a.app.view.entries.iter().find(|e| e.kind == "out").unwrap().clone();
    assert_eq!((sent.amount, sent.block.unwrap().0), (150_000_000, 9));

    // Bob bekommt die Kette und stellt seine Wallet danach neu her.
    let mut c = start("pay-c");
    a.app.backend = Backend::None;
    crate::store::copy(&a.dir.join("blocks.dat"), &c.dir.join("blocks.dat")).unwrap();
    c.press(KeyCode::Down);
    c.press(KeyCode::Enter);
    c.enter("nur drei wörter");
    c.shows("Backup-Wörter ungültig");
    c.app.field().unwrap().clear();
    c.enter(&words);
    c.enter(PASSWORD);
    c.enter(PASSWORD);
    assert_eq!(c.app.view.balance, [150_000_000, 0, 0]);
    c.press(KeyCode::Esc);
    c.shows("Erhalten");
    assert_ne!(c.app.view.receive, to);
}

/// Tresor und Marble Run passen auf den kleinsten üblichen Schirm, und jede Taste erscheint nur, wenn sie etwas kann.
#[test]
fn vault_and_marble_run_in_the_terminal() {
    let mut a = start("quick");
    a.set_up();
    a.app.note = None;
    let base = "chain 9 900\nbalance 24230000000 0 0\nreceive x\npeers 1\n";
    let mut show = |lines: &str, code: Option<KeyCode>, wanted: &[&str]| {
        a.app.view = View::parse(&format!("{base}{lines}"));
        code.into_iter().for_each(|c| a.app.key(c.into()));
        wanted.iter().for_each(|w| a.shows(w));
        a.app.prompt = None;
        a.app.note = None;
    };
    let full = "instant ready 1200000000 0 0 5 0\nrun 24230000000 1200000000 0 up 0 0 0 - 1300000000\nsays Bezahlen und empfangen in Sekunden.\ngoal 24230000000 1200000000";
    show(full, None, &["Zusammen", "Tresor 242,30", "Marble Run 12,00", "in Sekunden", "aufladen", "auszahlen"]);
    show(full, Some(KeyCode::Char('o')), &["Marble Run aufladen", "höchstens 25", "Wie viele"]);
    show(full, Some(KeyCode::Char('p')), &["In den Tresor auszahlen", "Leer heißt alles"]);
    show("instant locked 0 0 0 0 0\nrun 24230000000 0 0 up 0 0 0 - 0\nsays x", Some(KeyCode::Char('i')), &["gehen kleine Beträge", "entsperren"]);
    let moving = "instant opening 0 5 0 0 0\nrun 24230000000 0 500000000 up 4 10 0 - 0\ngoal 24230000000 500000000\nclock Der Rest folgt in etwa 4 Minuten.\nsays Gleich kannst du damit bezahlen.\nnote failed 0 Das ging gerade nicht";
    show(moving, None, &["●", "Tresor 242,30", "Marble Run 5,00", "◷", "Der Rest folgt in etwa 4 Minuten", "Das ging gerade nicht", "verstanden"]);
    show(&format!("{moving}\nnext 200000000 up Danach werden 2,00 Marbles aufgeladen."), None, &["Danach werden 2,00 Marbles aufgeladen.", "zurücknehmen"]);
    // Aus der Menge wird ein Befehl, der nach dem Passwort fragt.
    let mut ask = |key: char, amount: &str| {
        a.app.view = View::parse(&format!("{base}{full}"));
        a.app.prompt = None;
        a.app.key(KeyCode::Char(key).into());
        a.app.paste(amount);
        a.app.key(KeyCode::Enter.into());
        match &a.app.prompt {
            Some((Prompt::Instant(line), _)) => line.clone(),
            _ => a.app.note.as_ref().map(|(_, text, _)| text.clone()).unwrap_or_default(),
        }
    };
    assert_eq!(ask('p', ""), "instant-unload all");
    assert_eq!(ask('p', "12"), "instant-unload all");
    assert_eq!(ask('p', "2,5"), "instant-unload 2.50000000");
    assert_eq!(ask('o', "5"), "instant-load 5.00000000 off");
    assert_eq!(ask('o', "50"), "Hier gehen bis zu 13,00 Marbles.");
}

#[test]
fn saved_names_replace_addresses() {
    let (mut a, mut b) = (start("names-a"), start("names-b"));
    a.set_up();
    b.set_up();
    let (first, to) = (b.app.view.receive.clone(), b.app.command("address new").unwrap());
    a.app.command("generate 6").unwrap();
    a.app.command(&format!("contact-add {to} Oma Erna")).unwrap();
    assert!(a.app.command(&format!("contact-add {} Oma", &to[1..])).is_err());
    assert_eq!(a.app.command("contacts").unwrap(), format!("{to} Oma Erna"));
    a.press(KeyCode::Char('s'));
    a.app.refresh();
    a.shows("Oma Erna");
    a.enter("oma erna");
    a.enter("1");
    a.shows("Stimmt alles?");
    a.shows("Oma Erna");
    a.shows("Erste Zahlung");
    assert_eq!(*a.app.form.fields[0].text, to);
    // Eine andere Adresse behält nicht den alten Namen.
    a.press(KeyCode::Esc);
    a.app.form.focus = 0;
    a.app.form.fields[0].clear();
    a.enter(&first);
    a.press(KeyCode::Enter);
    a.shows("Stimmt alles?");
    assert_eq!(a.app.form.name, None);
    a.enter(PASSWORD);
    a.shows("Unterwegs");
}

/// Eine zweite Oberfläche benutzt die Node der ersten mit.
#[test]
fn second_window_attaches_to_the_running_node() {
    let mut a = start("twice");
    a.set_up();
    let mut b = App::new(Options { params: Params::regtest(), dir: a.dir.clone(), onion: None, links: Links::default(), hosts: vec![], built_in: true, tor: None, max_peers: 64, public: false, ..a.copy_options() });
    b.connect().unwrap();
    assert!(matches!(b.backend, Backend::Other));
    b.command("generate 2").unwrap();
    b.refresh();
    a.app.refresh();
    assert_eq!((a.app.view.height, b.view.height), (2, 2));
    a.app.backend = Backend::None;
    b.refresh();
    assert!(b.view.hints.iter().any(|h| h.name == "trouble" && h.text.contains("beendet")));
}
impl Test {
    fn copy_options(&self) -> Options {
        let o = &self.app.options;
        Options { params: o.params.clone(), dir: o.dir.clone(), listen: None, onion: None, links: Links::default(), hosts: vec![], built_in: true, tor: None, max_peers: 64, public: false, mode: o.mode, threads: None, mine: false, prune: false, make_pow: o.make_pow, helper: None }
    }
}

#[test]
fn amounts_are_readable() {
    let coin = crate::params::COIN;
    for (units, text) in [(0, "0,00"), (1, "0,00000001"), (coin * 3 / 2, "1,50"), (1_234_567 * coin + 12_300_000, "1.234.567,1230")] {
        assert_eq!(draw::pretty(units), text);
    }
    assert_eq!(words::typed_amount(&plain(123)), Ok(123));
}

#[test]
fn locked_marbles_show_when_they_are_free() {
    let mut t = start("coming");
    t.set_up();
    t.press(KeyCode::Char('5'));
    t.press(KeyCode::Char('m'));
    t.press(KeyCode::Char('m'));
    t.press(KeyCode::Char('1'));
    // Im Spielnetz reifen Belohnungen 5 Blöcke, die erste ist also nach dreien frei.
    t.shows("+ 11,92 Marbles gemint, die ersten 5,96 in 3 Blöcken");
    t.shows("noch 3 Blöcke");
    for (blocks, text) in [(2, "die ersten 5,96 in 1 Block"), (1, "gemint, die ersten 5,96 in 1 Block")] {
        assert_eq!(t.app.view.balance[0], 0);
        t.app.command(&format!("generate {blocks}")).unwrap();
        t.app.refresh();
        t.shows(text);
    }
    assert!(t.app.view.balance[0] > 0, "die Anzeige muss zur Kette passen");
    assert_eq!([1, 59, 60, 94].map(draw::span), ["1 Min.", "59 Min.", "1 Std. 0 Min.", "1 Std. 34 Min."]);
}

#[test]
fn the_curve_follows_every_payment() {
    let view = |balance: &str, entries: &str| View::parse(&format!("balance {balance}\n{entries}"));
    let v = view("50 40 3", "run 45 1 1 up 1 2 0 - 0\nwait out 5 1 x\nentry self 9 900 70 2 d\nentry out 7 650 30 5 c\nentry in 6 700 30 0 b\nentry mined 5 500 100 0 a");
    let mut points = draw::holdings(&v);
    assert_eq!(points.pop().unwrap().1, 87, "was noch auf seinen Block wartet, ist gerade eben abgegangen");
    assert_eq!(points, [(500, 0), (500, 100), (700, 130), (700, 95), (900, 93)]);
    assert!(draw::holdings(&view("0 0 0", "")).is_empty());
}

#[test]
fn a_found_block_brings_a_golden_marble() {
    let mut t = start("golden");
    t.set_up();
    let before = t.app.scene.count();
    t.app.note = None;
    t.app.command("generate 1").unwrap();
    t.app.refresh();
    t.app.refresh();
    assert_eq!(t.app.scene.count(), before + 1, "genau eine je Block");
    t.shows("Block gefunden: + 5,96 Marbles");
    t.shows("+ 5,96 Marbles gemint, frei in 4 Blöcken");
}

#[test]
fn view_warns_after_a_rewrite() {
    let mut t = start("unrest");
    t.app.view = View::parse(&format!("chain 50 1\n{}\n{}", Hint::unrest(12).line(), Hint::low().line()));
    let shown: String = draw::alerts(&t.app, 200).iter().map(ToString::to_string).collect();
    assert!(shown.contains("12 Blöcke ersetzt") && shown.contains("auf zwei Haken") && shown.contains("marbles wallet-refill"), "{shown}");
    // Auch in einem schmalen Fenster geht nichts verloren.
    let narrow = draw::alerts(&t.app, 40);
    assert!(narrow.iter().all(|l| l.width() <= 40), "{narrow:?}");
    let words = |lines: &[ratatui::text::Line]| lines.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ").split_whitespace().map(String::from).collect::<Vec<_>>();
    assert_eq!(words(&narrow), words(&draw::alerts(&t.app, 200)));
}

/// Wörter, die nur in der deutschen Spalte vorkommen, dürfen im Englischen nirgends stehen.
/// Sofort an eine Adresse: Was ohne Passwort scheiterte, bleibt derselbe Befehl, sonst wären es zwei Zahlungen.
#[test]
fn an_address_is_paid_from_the_terminal() {
    let mut a = start("now");
    a.set_up();
    a.app.note = None;
    let quick = "instant ready 1200000000 0 0 900000000 100000000\nrun 24230000000 1200000000 0 up 0 0 0 - 1300000000\nsays x";
    let base = format!("chain 9 900\nbalance 24230000000 0 0\nreceive lang\nshort kurz\nreach on\npeers 1\n{quick}");
    a.app.view = View::parse(&format!("{base}\norder id1 back Zurück.\norder id2 unclear Unklar.\nnote offer 5 Aufladen?"));
    for text in ["Zurück.", "aus dem Tresor senden", "verwerfen", "Aufladen?", "nicht jetzt"] {
        a.shows(text);
    }
    // Der Vermittler läuft hier nicht, also gibt es keine Auskunft, und ohne sie fragt nichts nach dem Passwort.
    a.app.key(KeyCode::Char('t').into());
    assert!(a.app.prompt.is_none());
    a.app.note = None;
    a.app.prompt = Some((Prompt::Order("id1".into(), 40_000), Field::secret()));
    for text in ["Netzgebühr höchstens 0,0004", "Es kommt sicher nur einmal an"] {
        a.shows(text);
    }
    a.app.prompt = None;
    a.app.view = View::parse(&base);
    a.app.tab = Tab::Receive;
    for text in ["lang", "bis 9,00 Marbles", "Geld sofort empfangen", "Gib deshalb jedem Kontakt"] {
        a.shows(text);
    }
    a.app.key(KeyCode::Char('k').into());
    assert_eq!(a.app.shown_address(), "kurz");
    a.shows("ältere Version");
    a.shows("Sofort-Adresse");

    let form = &mut a.app.form;
    form.fields[0].insert("adr");
    form.amount = 50_000_000;
    form.read("address 50000000 25000 tag:cc vault:chain:700 again");
    (form.step, form.focus) = (SendStep::Confirm, 2);
    assert!(form.is_free(100_000_000) && !form.is_free(10_000_000));
    assert_eq!(form.line(), "send-now cc adr 0.50000000 again 700");
    a.app.tab = Tab::Send;
    for text in ["Kommt sofort an", "Netzgebühr dann höchstens", "eine zweite", "gleich aus dem Tresor"] {
        a.shows(text);
    }
    a.app.form.tried = true;
    a.app.sent(Ok("password".into()));
    assert_eq!(a.app.form.line(), "send-now cc adr 0.50000000 again 700");
    a.app.sent(Ok("fee 900".into()));
    for text in ["0,000009 Marbles Netzgebühr", "bestätige noch einmal"] {
        a.shows(text);
    }
    assert_eq!(a.app.form.line(), "send-now cc adr 0.50000000 again 900");
    a.app.key(KeyCode::F(3).into());
    assert!(a.app.form.is_instant() && !a.app.form.is_free(100_000_000), "danach gibt es keinen zweiten Weg");
    a.app.form.read("address 50000000 25000 vault:chain:700");
    a.app.key(KeyCode::F(3).into());
    assert_eq!(a.app.form.line(), "send adr 0.50000000");
    a.app.form.read("address 50000000 25000");
    a.shows("wird nichts gesendet");
    a.app.sent(Ok("vault 700".into()));
    a.shows("Das Geld kommt jetzt aus dem Tresor");
}

#[test]
fn nothing_german_is_left_in_the_english_interface() {
    use crate::words::{Lang, TABLE};
    let split = |text: &str| -> Vec<String> { text.split(|c: char| !c.is_alphabetic()).filter(|w| w.chars().count() > 2).map(str::to_lowercase).collect() };
    let mut german: std::collections::BTreeSet<_> = TABLE.iter().flat_map(|row| split(row[0])).collect();
    TABLE.iter().flat_map(|row| split(row[1])).for_each(|w| {
        german.remove(&w);
    });
    // „hat“ und „tag“ stehen auch in der englischen Liste der 24 Wörter.
    bip39::Language::English.word_list().iter().for_each(|w| {
        german.remove(*w);
    });
    assert!(german.len() > 500);
    let check = |t: &Test, what: &str| {
        for (w, h) in [(80, 24), (140, 50)] {
            let screen = t.screen(w, h);
            let left: Vec<_> = split(&screen).into_iter().filter(|w| german.contains(w)).collect();
            assert!(left.is_empty(), "{what}: {left:?} in\n{screen}");
            if std::env::var("MARBLES_SHOW").is_ok() {
                println!("--- {what} {w}x{h}\n{screen}");
            }
        }
    };
    let (mut a, mut b) = (start("english-a"), start("english-b"));
    a.shows("English");
    a.press(KeyCode::Char('l'));
    assert_eq!(words::lang(), Lang::En);
    check(&a, "welcome");
    a.press(KeyCode::Enter);
    a.enter("kurz");
    a.enter("kurz");
    check(&a, "password");
    a.app.screen = Screen::password(None);
    a.enter(PASSWORD);
    a.enter(PASSWORD);
    check(&a, "words");
    a.press(KeyCode::Enter);
    a.enter("falsch");
    a.app.field().unwrap().clear();
    check(&a, "wrong word");
    a.app.screen = Screen::Welcome { restore: false };
    a.app.note = None;
    a.set_up();
    a.shows("Your wallet is ready");
    b.set_up();
    let to = b.app.view.receive.clone();
    a.app.command(&format!("contact-add {to} Tim")).unwrap();
    for tab in ['1', '2', '3', '4', '5'] {
        a.press(KeyCode::Char(tab));
        check(&a, "empty");
        if tab == '3' {
            a.press(KeyCode::Esc);
        }
    }
    a.press(KeyCode::Char('5'));
    for _ in 0..8 {
        a.press(KeyCode::Char('m'));
    }
    check(&a, "mined");
    a.press(KeyCode::Char('1'));
    a.app.note = None;
    a.shows("Marbles mined, the first 5.96 in 1 block");
    check(&a, "overview");
    a.press(KeyCode::Char('s'));
    a.enter("nobody");
    for bad in ["", "1.000", "1,234.5", "99999"] {
        a.app.form.fields[1].clear();
        a.app.form.fields[0].clear();
        a.app.form.fields[0].insert("tim");
        a.app.form.focus = 1;
        a.enter(bad);
        check(&a, "send");
    }
    a.app.form.fields[1].clear();
    a.enter("1.5");
    a.shows("1.50 Marbles");
    a.shows("First payment to this contact");
    a.shows(" address."); // auch das Ende der Warnung ist zu sehen
    a.app.note = None;
    check(&a, "confirm");
    a.enter("falsch falsch");
    a.shows("Wrong password");
    a.enter(PASSWORD);
    a.shows("On its way!");
    check(&a, "history");
    a.press(KeyCode::Char('b'));
    check(&a, "speed up");
    a.press(KeyCode::Esc);
    a.press(KeyCode::Char('1'));
    a.app.note = None;
    a.shows("are briefly tied up");
    check(&a, "waiting");
    a.app.options.params.fixed_difficulty = false;
    a.press(KeyCode::Char('5'));
    check(&a, "mining");
    a.press(KeyCode::Char('l'));
    a.shows("Übersicht");
    let hints = [Hint::rival(12, 1), Hint::unrest(12), Hint::low(), Hint::trouble("Miner angehalten: Datenbank: x"), Hint::node("Nur eine Node hat dein Guthaben bestätigt. Sie könnte dir neue Blöcke verschweigen oder Guthaben erfinden. Verlass dich erst darauf, wenn mehrere es bestätigen")];
    words::set(Lang::En);
    let all = hints.map(|h| h.line()).join("\n");
    a.app.view = View::parse(&reply("view", Ok(format!("chain 50 1\n{all}"))).unwrap());
    a.app.tab = Tab::Overview;
    check(&a, "warnings");
}
