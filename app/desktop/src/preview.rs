//! Zeichnet alle Schirme mit erfundenen Daten in Bilddateien: `--preview ORDNER`. So lässt
//! sich das Aussehen prüfen, ohne eine echte Wallet zu öffnen. Mit `--lang en` auf Englisch.

use crate::core::{Core, Snapshot, Target, Way, now};
use crate::window::{Move, Sheet, Stage, Tab, Window};
use marbles_app::words;
use eframe::egui::{ColorImage, Context, Event, Modifiers, PointerButton, RawInput, Theme, Ui, pos2};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Preview {
    window: Window,
    folder: PathBuf,
    saved: Arc<AtomicUsize>,
    /// Laufende Nummer des Bildes und gezeichnete Durchgänge.
    at: (usize, usize),
}

const NAMES: [&str; 29] =
    ["welcome", "password", "restore", "check", "send-full", "words", "overview", "receive", "send", "contacts", "mining", "sheet", "run-empty", "run-ready", "run-moving", "run-load", "run-unload", "run-note", "run-locked", "bill", "pay", "website", "payment", "tor", "now", "short", "offer", "order", "lost"];

impl Preview {
    pub fn new(ctx: &Context, folder: PathBuf) -> Self {
        let mut window = Window::new(ctx, Core::none(), &folder);
        window.view = demo();
        window.contacts = ["Bäckerei Süd", "Mama", "Oma Erna"].map(|n| (window.view.address.clone(), n.into())).to_vec();
        Preview { window, folder, saved: Arc::default(), at: (0, 0) }
    }
}

impl eframe::App for Preview {
    /// Klickt für „payment“ auf die oberste Zahlung und danach wieder weg.
    fn raw_input_hook(&mut self, _: &Context, input: &mut RawInput) {
        let (picture, pass) = self.at;
        let click = |x: f32, pressed| Event::PointerButton { pos: pos2(x, 355.0), button: PointerButton::Primary, pressed, modifiers: Modifiers::default() };
        match (NAMES.get(picture % NAMES.len()), pass) {
            (Some(&"payment"), 8) => input.events.extend([Event::PointerMoved(pos2(480.0, 355.0)), click(480.0, true)]),
            (Some(&"payment"), 9) => input.events.push(click(480.0, false)),
            (Some(&"payment"), 32) => input.events.extend([Event::PointerMoved(pos2(100.0, 355.0)), click(100.0, true)]),
            (Some(&"payment"), 33) => input.events.extend([click(100.0, false), Event::PointerGone]),
            _ => {}
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let (picture, pass) = self.at;
        if picture == NAMES.len() * 2 {
            if self.saved.load(Ordering::Relaxed) == picture {
                std::process::exit(0);
            }
            ctx.request_repaint();
            return;
        }
        let (name, dark) = (NAMES[picture % NAMES.len()], picture >= NAMES.len());
        let w = &mut self.window;
        w.sheet = None;
        let full = name == "send-full";
        w.send.to = if full { format!("tmarble101{}a1b2c3d5", "3fa94c07".repeat(8)) } else { String::new() };
        w.send.save = full;
        w.send.amount = if full { "12,50".into() } else { String::new() };
        w.stage = match name {
            "welcome" => Stage::Welcome,
            "password" => Stage::Password { words: None, fields: Default::default() },
            "restore" => Stage::Restore { words: "abandon ability able about".to_string().into() },
            "check" => Stage::CheckWords { words: String::new().into(), password: String::new().into(), asked: [2, 11, 19], typed: ["able".to_string().into(), Default::default(), Default::default()], wrong: false },
            "words" => {
                let words = "abandon ability able about above absent absorb abstract absurd abuse access accident account accuse achieve acid acoustic acquire across act action actor actress actual";
                Stage::ShowWords { words: words.to_string().into(), password: String::new().into() }
            }
            _ => Stage::Wallet,
        };
        w.tab = match name {
            "receive" | "bill" | "short" => Tab::Receive,
            "send" | "send-full" | "sheet" | "pay" | "now" => Tab::Send,
            "contacts" => Tab::Contacts,
            "mining" => Tab::Mining,
            _ => Tab::Overview,
        };
        if name == "sheet" {
            let to = Target { address: w.view.address.clone(), units: 12_50000000, way: Way::Fee(40000, false), vault: None, bill: true, again: false, tag: String::new() };
            w.sheet = Some(Sheet::payment(&to, 0, Some("Oma Erna".into()), None));
        }
        if name == "now" {
            let to = Target { address: long(), units: 80000000, way: Way::Instant(40000), vault: Some(Way::Fee(40000, false)), bill: false, again: true, tag: "aa".into() };
            w.sheet = Some(Sheet::payment(&to, 100000000, Some("Oma Erna".into()), None));
        }
        w.wants_short = name == "short";
        if matches!(name, "website" | "payment") && pass == 0 {
            w.view = showcase(name == "payment");
            w.contacts = vec![];
        } else if pass == 0 {
            w.view = demo();
        }
        let bill = format!("marbles-pay-{}", "3fa94c07".repeat(35));
        let state = match name {
            "run-empty" | "offer" => "off",
            "run-locked" => "locked",
            "run-moving" => "opening",
            "overview" | "tor" => "none",
            _ => "ready",
        };
        if pass == 0 {
            let (inside, moving) = match name {
                "run-empty" | "run-locked" | "offer" => (0, 0),
                "run-moving" => (0, 9_50000000),
                "website" | "payment" => (10_00000000, 0),
                _ => (9_50000000, 0),
            };
            let vault = w.view.available - moving;
            let says = words::run_says(state, inside, (moving > 0).then_some(false));
            let mut text = format!("instant {state} {inside} 0 0 1200000000 100000000\nrun {vault} {inside} {moving} up 4 10 0 - 1550000000\nsays {says}");
            text += &format!("\ngoal {vault} {}", inside + moving);
            if moving > 0 {
                text += &words::run_clock(vault, inside, [4, 4]).iter().map(|line| format!("\nclock {line}")).collect::<String>();
                text += &format!("\nnext 500000000 up {}", words::run_next(5_00000000, false));
            }
            if let Some((units, about)) = words::run_note("manual", inside).filter(|_| name == "run-note") {
                text += &format!("\nnote manual {units} {about}");
            }
            match name {
                "offer" => text += &format!("\nnote offer 1000000000 {}", words::offer(10_00000000)),
                "order" => text += &["back", "stuck", "unclear"].map(|s| format!("\norder aa {s} {}", words::order(s, 15_00000000, "Oma Erna").unwrap_or_default())).concat(),
                "receive" | "short" => text += &format!("\nreceive {}\nshort {}\nreach on", long(), w.view.address),
                _ => {}
            }
            let run = Snapshot::parse(&words::reply("view", Ok(text)).unwrap_or_default());
            (w.view.instant, w.view.run, w.view.orders, w.view.short, w.view.reach) = (run.instant, run.run, run.orders, run.short, run.reach);
            if w.view.short.is_some() {
                w.view.address = run.address;
            }
            if name.starts_with("run-") || matches!(name, "offer" | "order") {
                w.view.hints.clear();
            }
            w.clock = name == "run-moving";
            w.shift = match name {
                "run-load" => Some(Move::new(false, 10_00000000, false)),
                "run-unload" => Some(Move::new(true, inside, false)),
                _ => None,
            };
        }
        w.view.hidden = Some(true);
        if name == "tor" && pass == 0 {
            let line = marbles_app::words::Hint::tor().line();
            w.view.hints = Snapshot::parse(&marbles_app::words::reply("view", Ok(line)).unwrap_or_default()).hints;
        }
        w.bill = (name == "bill").then(|| (3_50000000, bill.clone()));
        if name == "pay" {
            w.sheet = Some(Sheet::bill(&bill, 80000000, Way::Instant(40000), 100000000));
        }
        if pass == 0 {
            ctx.set_theme(if dark { Theme::Dark } else { Theme::Light });
        }
        if name == "mining" && pass == 1 {
            // Ein eigener Block, danach schwebt schon die nächste Murmel.
            for i in 0..420 {
                if i == 120 || i == 240 {
                    w.marbles.block(i == 120);
                }
                w.marbles.advance(1.0 / 60.0, true);
            }
        }
        eframe::App::ui(w, ui, frame);
        ctx.request_repaint();
        self.at.1 += 1;
        if pass == 30 {
            let path = self.folder.join(format!("{name}-{}.ppm", if dark { "dunkel" } else { "hell" }));
            let saved = self.saved.clone();
            ctx.request_screenshot(move |image| {
                if let Err(e) = write(&path, &image) {
                    eprintln!("{}: {e}", path.display());
                }
                saved.fetch_add(1, Ordering::Relaxed);
            });
        }
        if pass == 34 {
            self.at = (picture + 1, 0);
        }
    }
}

fn write(path: &std::path::Path, image: &ColorImage) -> std::io::Result<()> {
    let mut data = format!("P6 {} {} 255\n", image.width(), image.height()).into_bytes();
    data.extend(image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]));
    std::fs::write(path, data)
}

/// Eine ruhige Übersicht für die Webseite, siehe `website/wallet-*.png`. `fresh`: Eben kam
/// noch eine Zahlung an.
fn showcase(fresh: bool) -> Snapshot {
    let now = now();
    let mut text = format!("chain 18204 {} 60\nbalance 13850000000 0 0\nreceive tmarble101{}\npeers 8\nmining 0 0", now - 20, "0".repeat(72));
    let day = 24 * 60;
    let list = [("out", 12, 3_50000000u64), ("in", 190, 25_00000000), ("out", day + 45, 80000000), ("mined", day + 300, 5_96046447), ("out", 2 * day + 90, 14_20000000), ("in", 3 * day, 40_00000000), ("mined", 4 * day + 700, 5_96046447), ("in", 6 * day, 60_00000000)];
    let first = fresh.then_some(("in", 3, 50_00000000));
    for (i, (kind, ago, amount)) in first.into_iter().chain(list).enumerate() {
        let height = 18204 - ago;
        text += &format!("\nentry {kind} {height} {} {amount} 0 e{i} {}", now - 60 * ago, marbles_app::words::Judge { tip: 18204, safe: 11, unrest: false, maturity: 100, pace: Some(60), target: 60 }.standing(kind, height as u64));
    }
    Snapshot::parse(&marbles_app::words::reply("view", Ok(text)).unwrap_or_default())
}

/// Eine Adresse, an der Geld sofort ankommt.
fn long() -> String {
    format!("tmarble101{}", "3fa94c07".repeat(21))
}

fn demo() -> Snapshot {
    let now = now();
    let address = format!("tmarble101{}a1b2c3d4", "3fa94c07".repeat(8));
    let mut text = format!(
        "chain 137 {} 240\nbalance 24230000000 59604644700 0\nreceive {address}\npeers 3\nmining 2 1390\nhint info update Version 0.5.0 ist da. Deine Wallet bleibt beim Aktualisieren erhalten.\nhint warn low Der Adressvorrat wird knapp.\nhint info pending 2,50 Marbles sind kurz gebunden und mit dem nächsten Block wieder verfügbar.\nwait out 250000000 4100 w info unterwegs ✓",
        now - 20
    );
    for i in 0..60 {
        let judge = marbles_app::words::Judge { tip: 137, safe: 11, unrest: false, maturity: 100, pace: Some(240), target: 60 };
        let (height, time) = (137 - i as u64, now - 60 * i - 20);
        if i == 0 {
            text += &format!("\nmined 58 34570693926 137 596046447 78 596046447 3840\nentry mined 137 {time} 34570693926 0 mined-58-1 {}", judge.mined(137, 58));
        }
        if i == 3 {
            text += &format!("\nwait out 1500000000 500000 lock-aa info {}\nentry out {height} {time} 200000000 100000 lost-aa warn {}", words::locked(6), words::mark("ungeklärt, frag den Empfänger"));
        }
        text += &match i {
            7 => format!("\nentry out {height} {time} 1550000000 0 e7 {}", judge.standing("out", height)),
            19 => format!("\nentry in {height} {time} 4200000000 0 e19 {}", judge.standing("in", height)),
            _ => format!("\nmove mined {height} {time} 596046447 0 -"),
        };
    }
    Snapshot::parse(&marbles_app::words::reply("view", Ok(text)).unwrap_or_default())
}
