//! Zeichnet den Zustand von `App`. Ausgelegt auf mindestens 80 x 24 Zeichen.

use super::*;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::symbols::Marker;
use ratatui::widgets::canvas::{Canvas, Line as Stroke};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

pub(super) const BACK: Color = Color::Rgb(16, 18, 28);
const INK: Color = Color::Rgb(12, 16, 26);
/// Farben des Logos, aufgehellt für dunklen Grund.
const ACCENT: Color = Color::Rgb(96, 180, 255);
const VIOLET: Color = Color::Rgb(192, 140, 255);
const TEXT: Color = Color::Rgb(226, 232, 240);
const DIM: Color = Color::Rgb(120, 134, 156);
pub(super) const LINE: Color = Color::Rgb(58, 70, 92);
const GOOD: Color = Color::Rgb(110, 220, 140);
const BAD: Color = Color::Rgb(255, 122, 122);
const WARN: Color = Color::Rgb(250, 200, 100);

/// Betrag zum Lesen: Tausenderpunkte, Komma, mindestens zwei Nachkommastellen.
pub(super) use crate::words::{money as pretty, short};

pub(super) fn blend(a: Color, b: Color, t: f32) -> Color {
    let (Color::Rgb(r, g, x), Color::Rgb(s, h, y)) = (a, b) else { return a };
    let mix = |p: u8, q: u8| (f32::from(p) + (f32::from(q) - f32::from(p)) * t) as u8;
    Color::Rgb(mix(r, s), mix(g, h), mix(x, y))
}

/// Text mit Farbverlauf.
fn gradient(text: &str) -> Vec<Span<'static>> {
    let n = text.chars().count().max(2) - 1;
    let color = |i: usize| blend(ACCENT, VIOLET, i as f32 / n as f32);
    text.chars().enumerate().map(|(i, c)| Span::from(c.to_string()).fg(color(i)).bold()).collect()
}

/// Ziffern aus 3 x 6 halben Zeichen, je Zeile ein Bitmuster.
fn glyph(c: char) -> &'static [&'static str; 3] {
    match c {
        '0' => &["█▀█", "█ █", "▀▀▀"],
        '1' => &["▀█ ", " █ ", "▀▀▀"],
        '2' => &["▀▀█", "█▀▀", "▀▀▀"],
        '3' => &["▀▀█", " ▀█", "▀▀▀"],
        '4' => &["█ █", "▀▀█", "  ▀"],
        '5' => &["█▀▀", "▀▀█", "▀▀▀"],
        '6' => &["█▀▀", "█▀█", "▀▀▀"],
        '7' => &["▀▀█", "  █", "  ▀"],
        '8' => &["█▀█", "█▀█", "▀▀▀"],
        '9' => &["█▀█", "▀▀█", "▀▀▀"],
        ',' => &[" ", " ", "█"],
        '.' => &[" ", " ", "▀"],
        _ => &[" ", " ", " "],
    }
}

fn big(text: &str) -> Vec<Line<'static>> {
    (0..3)
        .map(|row| {
            let line: Vec<_> = text.chars().map(|c| glyph(c)[row]).collect();
            Line::from(gradient(&line.join(" ")))
        })
        .collect()
}

pub(super) fn loading(f: &mut Frame, truecolor: bool) {
    let area = center(f.area(), 40, 3);
    let lines = vec![Line::from(gradient("◉ Marbles")), Line::from(""), Line::from(tr("Kette wird geladen …").fg(DIM))];
    f.render_widget(Paragraph::new(lines).alignment(Alignment::Center), area);
    paint(f, truecolor);
}

fn center(area: Rect, width: u16, height: u16) -> Rect {
    let (w, h) = (width.min(area.width), height.min(area.height));
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

fn card(title: &str, color: Color) -> Block<'static> {
    Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(color)).title(
        if title.is_empty() { Line::default() } else { Line::from(format!(" {title} ").fg(TEXT).bold()) },
    )
}

/// Beschriftung der Taste, die umschaltet.
fn other() -> &'static str {
    words::lang().next().name()
}

fn hints(items: &[(&str, &str)]) -> Line<'static> {
    let mut spans = vec![Span::from(" ")];
    for (key, what) in items {
        spans.push(format!(" {key} ").fg(ACCENT).bold());
        spans.push(format!("{what}  ").fg(DIM));
    }
    Line::from(spans)
}

pub(super) fn draw(f: &mut Frame, app: &App) {
    let [head, body, foot] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(f.area());
    let stage = stage(app, f.area());
    let footer = if matches!(app.screen, Screen::Wallet) {
        header(f, head, app);
        wallet(f, body.inner(Margin::new(2, 1)), app)
    } else {
        setup(f, body, app)
    };
    if let Some(area) = stage.filter(|_| app.prompt.is_none()) {
        app.scene.draw(f.buffer_mut(), area);
    }
    let line = match &app.note {
        Some((tone, text, _)) => {
            let (mark, color) = if *tone == Tone::Good { ("✓", GOOD) } else { ("✗", BAD) };
            Line::from(format!("  {mark} {}", text.replace('\n', "  ")).fg(color).bold())
        }
        None => footer,
    };
    f.render_widget(line, foot);
    paint(f, app.truecolor);
}

/// Eigener Hintergrund, damit auch helle Terminals lesbar bleiben. Wer keine
/// 16 Millionen Farben kann, bekommt die nächstliegenden der 256er-Palette.
fn paint(f: &mut Frame, truecolor: bool) {
    let nearest = |c: Color| match c {
        Color::Rgb(r, g, b) if !truecolor => {
            let step = |v: u8| if v < 48 { 0 } else { (v.max(75) - 35) / 40 };
            let (min, max) = (r.min(g).min(b), r.max(g).max(b));
            Color::Indexed(match max {
                // Dunkle Grautöne fehlen im Farbwürfel.
                0..40 => 234,
                40..110 if max - min < 45 => 239,
                _ => 16 + 36 * step(r) + 6 * step(g) + step(b),
            })
        }
        c => c,
    };
    for cell in &mut f.buffer_mut().content {
        cell.fg = nearest(if cell.fg == Color::Reset { TEXT } else { cell.fg });
        cell.bg = nearest(if cell.bg == Color::Reset { BACK } else { cell.bg });
    }
}

fn header(f: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![Span::from(" ")];
    spans.extend(gradient("◉ Marbles"));
    spans.push("  ".into());
    for (tab, name) in TABS {
        let name = tr(name);
        let style = if tab == app.tab {
            Style::new().fg(INK).bg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(DIM)
        };
        spans.push(Span::styled(format!(" {name} "), style));
    }
    f.render_widget(Line::from(spans), area);
    let v = &app.view;
    let (dot, state) = if app.options.params.fixed_difficulty {
        (VIOLET, trf!("Spielnetz · {}", v.height))
    } else if v.peers == 0 {
        (WARN, trf!("allein · {}", v.height))
    } else if now().saturating_sub(v.tip_time) > STALE {
        (WARN, trf!("lädt · {}", v.height))
    } else {
        (GOOD, format!("{} {} · {}", v.peers, if v.peers == 1 { tr("Node") } else { tr("Nodes") }, v.height))
    };
    let line = Line::from(vec!["● ".fg(dot), state.fg(DIM), " ".into()]).right_aligned();
    let width = (line.width() as u16).min(area.width);
    f.render_widget(line, Rect::new(area.right() - width, area.y, width, 1));
}

/// Wo die Murmeln rollen, wenn auf diesem Schirm Platz dafür ist.
pub(super) fn stage(app: &App, screen: Rect) -> Option<Rect> {
    let body = Rect { y: screen.y + 1, height: screen.height.saturating_sub(2), ..screen };
    let area = body.inner(Margin::new(2, 1));
    let place = match app.screen {
        Screen::Wallet if app.tab == Tab::Mining => {
            // Beim Umbruch an Wörtern bleibt etwas Platz übrig, daher eine Zeile Reserve.
            let rows = |l: &Line| if l.width() <= area.width.into() { 1 } else { l.width() / usize::from(area.width.max(1)) + 2 };
            let text = mining_text(app).iter().map(rows).sum::<usize>().min(100) as u16;
            let height = area.height.saturating_sub(text + 1).min(8);
            Rect { y: area.bottom() - height, height, ..area }
        }
        _ => return None,
    };
    (place.width >= 20 && place.height >= 4 && body.intersection(place) == place).then_some(place)
}

// -- Wallet ------------------------------------------------------------------

fn wallet(f: &mut Frame, area: Rect, app: &App) -> Line<'static> {
    let footer = match app.tab {
        Tab::Overview => overview(f, area, app),
        Tab::Receive => receive(f, area, app),
        Tab::Send => send(f, area, app),
        Tab::History => history(f, area, app),
        Tab::Mining => mining(f, area, app),
    };
    if let Some((prompt, field)) = &app.prompt {
        let resend;
        let (title, info, input, action) = match prompt {
            Prompt::SpeedUp(_) => (tr("Zahlung beschleunigen"), tr(words::SPEEDUP), tr("Passwort"), tr("beschleunigen")),
            Prompt::Instant(line) => {
                let action = match line.split(' ').next() {
                    Some("instant-load") => tr("aufladen"),
                    Some("instant-unload") => tr("auszahlen"),
                    _ => tr("entsperren"),
                };
                let (all, alone) = (line.ends_with(" all"), app.view.quick.state == "offline");
                let text = match () {
                    () if line.starts_with("instant-load") => tr(words::LOAD),
                    () if line == "unlock" => tr(words::INSTANT_OPEN),
                    () if alone => tr(words::UNLOAD_ALONE),
                    () if all => tr(words::UNLOAD),
                    () => tr(words::UNLOAD_PART),
                };
                ("Marble Run", text, tr("Passwort"), action)
            }
            Prompt::Move { down: true } => (tr("In den Tresor auszahlen"), tr("So viel wieder auf die Blockchain. Leer heißt alles."), tr("Wie viele Marbles?"), tr("weiter")),
            Prompt::Move { down: false } => (tr("Marble Run aufladen"), tr("So viel soll sofort bezahlbar werden, höchstens 25 Marbles insgesamt."), tr("Wie viele Marbles?"), tr("weiter")),
            Prompt::Order(_, fee) => {
                resend = words::fill(words::RESEND, &[&words::money(*fee)]);
                (tr("Aus dem Tresor senden"), resend.as_str(), tr("Passwort"), tr("jetzt senden"))
            }
            Prompt::Request => (tr("Rechnung"), tr("Bestimmten Betrag anfordern"), tr("Wie viele Marbles?"), tr("weiter")),
        };
        let rows = wrap(info, 54).len().max(2) as u16;
        let popup = center(f.area(), 58, 5 + rows);
        f.render_widget(Clear, popup);
        let block = card(title, ACCENT);
        let inner = block.inner(popup).inner(Margin::new(1, 0));
        f.render_widget(block, popup);
        let [text, place] = Layout::vertical([Constraint::Length(rows), Constraint::Length(3)]).areas(inner);
        f.render_widget(Paragraph::new(info).fg(DIM).wrap(Wrap { trim: true }), text);
        self::field(f, place, input, field, true);
        return hints(&[("Enter", action), ("Esc", tr("abbrechen"))]);
    }
    footer
}

/// Bricht einen Satz an Leerzeichen um.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let line = lines.last_mut().expect("nie leer");
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(word.into());
        } else {
            *line += if line.is_empty() { "" } else { " " };
            *line += word;
        }
    }
    lines
}

/// Tresor, Marble Run und dazwischen die Murmel: So weit sie ist, so weit ist es wirklich. Beide Zahlen lassen sich jetzt
/// ausgeben, was gebunden ist, steht hinter der Uhr und darunter.
fn sides(app: &App) -> Vec<Line<'static>> {
    const WAY: usize = 14;
    let (q, run) = (&app.view.quick, &app.view.run);
    if matches!(q.state.as_str(), "" | "none") {
        return vec![];
    }
    let inside = if q.state == "locked" { "–".into() } else { short(q.balance) };
    let mut line = vec![format!("{} ", tr("Tresor")).fg(DIM), short(app.view.balance[0]).fg(TEXT).bold(), "  ".into()];
    let part = run.done * (WAY - 1) / 100;
    let at = if run.down { WAY - 1 - part } else { part };
    line.push("─".repeat(if run.moving > 0 { at } else { WAY }).fg(LINE));
    if run.moving > 0 {
        line.extend(gradient("●"));
        line.push("─".repeat(WAY - 1 - at).fg(LINE));
    }
    line.extend(["  Marble Run ".fg(DIM), inside.fg(TEXT).bold()]);
    let tied = run.together().saturating_sub(app.view.balance[0] + q.balance);
    if !run.clock.is_empty() && tied > 0 {
        line.push(format!("  ◷ {}", short(tied)).fg(WARN));
    }
    let about = if run.road.is_empty() { &run.says } else { &run.road };
    [Line::from(line), Line::from(about.clone().fg(DIM))].into_iter().chain(run.clock.iter().map(|text| Line::from(text.clone().fg(DIM)))).collect()
}

/// Was sich mit Marble Run gerade tun lässt, als Tasten.
pub(super) fn moves(app: &App) -> Vec<(&'static str, &'static str)> {
    let (v, mut keys) = (&app.view, vec![]);
    if app.tab == Tab::Overview && let Some([_, state, _]) = v.orders.first() {
        if state != "unclear" {
            keys.push(("t", tr("aus dem Tresor senden")));
        }
        if state != "stuck" {
            keys.push(("w", if state == "back" { tr("verwerfen") } else { tr("verstanden") }));
        }
    }
    if app.tab != Tab::Overview || matches!(v.quick.state.as_str(), "" | "none") {
        return keys;
    }
    if v.quick.state == "locked" {
        keys.push(("i", tr("entsperren")));
        return keys;
    }
    if v.run.moving == 0 && v.run.most >= COIN {
        keys.push(("o", tr("aufladen")));
    }
    if v.run.moving == 0 && v.run.inside > 0 {
        keys.push(("p", tr("auszahlen")));
    }
    if let Some((name, _)) = &v.run.note {
        keys.push(("v", if name == "offer" { tr("nicht jetzt") } else { tr("verstanden") }));
    }
    keys
}

/// Hinweise stehen auf der Übersicht, bevor man etwas annimmt.
pub(super) fn alerts(app: &App, width: u16) -> Vec<Line<'static>> {
    let mut lines = vec![];
    // Für frisch Gemintes zeigt `coming` einen Balken.
    for h in app.view.hints.iter().filter(|h| h.name != "maturing") {
        let (mark, color) = match h.level {
            Level::Bad => ("⚠", BAD),
            Level::Warn => ("⚠", WARN),
            Level::Info | Level::Good => ("·", DIM),
        };
        let mut text = h.text.clone();
        if h.name == "low" {
            text = format!("{text} {}", tr("Auffüllen mit: marbles wallet-refill"));
        }
        if h.name == "tor" {
            text = format!("{text} [d] {}", tr("Direkt senden"));
        }
        if h.name == "update" && app.updating.is_some() {
            text = tr(words::UPDATING).into();
        } else if h.name == "update" && app.can_update() {
            text = format!("{text} [u] {}", tr("Jetzt aktualisieren"));
        } else if h.name == "update" {
            text = format!("{text} {}", words::SITE);
        }
        // Das Einzige hier, was sich lohnt und nicht drängt.
        let color = if h.name == "update" && h.level != Level::Bad { ACCENT } else { color };
        for (i, part) in wrap(&text, usize::from(width.min(100)).saturating_sub(2)).into_iter().enumerate() {
            lines.push(Line::from(format!("{} {part}", if i == 0 { mark } else { " " }).fg(color)));
        }
    }
    // Die Tasten gelten für den ersten Auftrag, die anderen kommen danach dran.
    let order = app.view.orders.first().map(|[_, _, text]| (text, ["t", "w"]));
    for (note, own) in order.into_iter().chain(app.view.run.note.as_ref().map(|(_, text)| (text, ["v", "v"]))) {
        let keys: Vec<_> = moves(app).into_iter().filter(|(key, _)| own.contains(key)).map(|(key, what)| format!("[{key}] {what}")).collect();
        for (i, part) in wrap(&format!("{note} {}", keys.join("  ")), usize::from(width.min(100)).saturating_sub(2)).into_iter().enumerate() {
            lines.push(Line::from(format!("{} {part}", if i == 0 { "›" } else { " " }).fg(ACCENT)));
        }
    }
    lines
}

fn overview(f: &mut Frame, area: Rect, app: &App) -> Line<'static> {
    let v = &app.view;
    let alerts = alerts(app, area.width);
    let coming = coming(app);
    let shared = if v.shared.is_empty() { 0 } else { v.shared.len().min(3) as u16 + 1 };
    let [money, warn, accounts, list] = Layout::vertical([
        Constraint::Length(7 + coming.len() as u16),
        Constraint::Length(alerts.len() as u16),
        Constraint::Length(shared),
        Constraint::Min(0),
    ])
    .areas(area);
    let mut lines = vec![Line::from(tr("Zusammen").fg(DIM)), Line::from("")];
    let amount = pretty(v.run.together());
    // Der Betrag muss immer ganz zu sehen sein, notfalls kleiner.
    if big(&amount)[0].width() <= usize::from(area.width) {
        lines.extend(big(&amount));
    } else {
        lines.push(Line::from(gradient(&amount)));
    }
    lines.push(Line::from("Marbles".fg(TEXT).bold()));
    lines.extend(coming);
    let used = lines.iter().take(6).map(Line::width).max().unwrap_or(0) as u16 + 5;
    f.render_widget(Paragraph::new(lines), money);
    let room = Rect { x: money.x + used, width: money.width.saturating_sub(used).min(56), height: 6, ..money };
    if room.width >= 26 && money.height >= 6 && area.width > used {
        curve(f, room, app);
    }
    f.render_widget(Paragraph::new(alerts), warn);
    if shared > 0 {
        let mut lines = vec![Line::from(tr("Gemeinsame Konten").fg(DIM))];
        lines.extend(v.shared.iter().take(3).map(|(address, rule, amount)| {
            Line::from(vec![format!("  {rule}  ").fg(VIOLET), pretty(*amount).fg(TEXT).bold(), format!("  {}…", &address[..address.len().min(20)]).fg(DIM)])
        }));
        f.render_widget(Paragraph::new(lines), accounts);
    }
    if v.entries.is_empty() {
        let hint = if app.options.params.fixed_difficulty {
            tr("Noch leer. Erzeuge unter Mining (5) ein paar Blöcke, nach fünf weiteren sind die ersten Marbles frei.")
        } else {
            tr("Noch leer. Lass dir Marbles schicken (e) oder starte unter Mining (5) dein eigenes Mining.")
        };
        f.render_widget(Paragraph::new(hint).fg(DIM).wrap(Wrap { trim: true }), list);
    } else {
        entries(f, list, app, None);
    }
    let mut keys = vec![("e", tr("empfangen")), ("s", tr("senden")), ("←→", tr("wechseln"))];
    // Was zu einem Hinweis gehört, steht schon bei ihm.
    keys.extend(moves(app).into_iter().filter(|(key, _)| !["t", "w", "v"].contains(key)));
    keys.extend([("l", other()), ("q", tr("beenden"))]);
    hints(&keys)
}

/// Verlauf des eigenen Guthabens samt gesperrter Beträge, als Zeit und Betrag nach jeder
/// bestätigten Zahlung. Rückwärts vom heutigen Stand gerechnet.
pub(super) fn holdings(v: &View) -> Vec<(u64, u64)> {
    let mut total: u64 = v.run.together() + v.balance[1];
    let mut points = vec![];
    // Was noch auf seinen Block wartet, ist schon abgezogen, war vorher aber da.
    let leaving: u64 = v.entries.iter().filter(|e| e.block.is_none()).map(|e| match &e.kind[..] {
        "out" => e.amount + e.fee,
        "self" => e.fee,
        _ => 0,
    }).sum();
    if leaving > 0 && !v.steps.is_empty() {
        points.push((now(), total));
        total += leaving;
    }
    for (time, gain, loss) in &v.steps {
        points.push((*time, total));
        total = (total + loss).saturating_sub(*gain);
    }
    if let Some((time, _)) = points.last().copied() {
        points.push((time, total));
    }
    points.reverse();
    // Zeitstempel dürfen in der Kette ein wenig zurückspringen.
    for i in 1..points.len() {
        points[i].0 = points[i].0.max(points[i - 1].0);
    }
    points
}

fn curve(f: &mut Frame, area: Rect, app: &App) {
    let mut points = holdings(&app.view);
    // Anfangswert, erste und mindestens eine weitere Zahlung.
    let (Some(&(start, _)), Some(&(_, total)), true) = (points.first(), points.last(), points.len() > 2) else { return };
    let end = now().max(points.last().expect("eben geprüft").0).max(start + 1);
    points.push((end, total));
    let [title, plot, axis] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(4), Constraint::Length(1)]).areas(area);
    f.render_widget(Line::from(vec![format!("{}  ", tr("Gesamt")).fg(DIM), short(total).fg(TEXT).bold()]), title);
    let (low, high) = points.iter().fold((u64::MAX, 0), |(l, h), p| (l.min(p.1), h.max(p.1)));
    let at = |p: &(u64, u64)| ((p.0 - start) as f64, p.1 as f64);
    let canvas = Canvas::default()
        .marker(Marker::Braille)
        .x_bounds([0.0, (end - start) as f64])
        .y_bounds([low as f64, high.max(low + 1) as f64])
        .paint(|c| {
            for pair in points.windows(2) {
                let ((x, y), (next, then)) = (at(&pair[0]), at(&pair[1]));
                // Zwischen zwei Zahlungen ändert sich nichts, daher Stufen statt Schrägen.
                c.draw(&Stroke { x1: x, y1: y, x2: next, y2: y, color: ACCENT });
                c.draw(&Stroke { x1: next, y1: y, x2: next, y2: then, color: ACCENT });
            }
        });
    f.render_widget(canvas, plot);
    f.render_widget(Line::from(age(start).fg(DIM)), axis);
    f.render_widget(Line::from(tr("jetzt").fg(DIM)).right_aligned(), axis);
}

/// Auf zwei Nachkommastellen, abgerundet. Kleinstbeträge ganz.
pub(super) fn span(minutes: u64) -> String {
    match minutes {
        0..=1 => tr("1 Min.").into(),
        2..60 => trf!("{} Min.", minutes),
        _ => trf!("{} Std. {} Min.", minutes / 60, minutes % 60),
    }
}

/// Was dir gehört, aber noch nicht ausgegeben werden kann, und wann es frei wird.
fn coming(app: &App) -> Vec<Line<'static>> {
    let (v, params) = (&app.view, &app.options.params);
    let mut lines = sides(app);
    if v.balance[1] > 0 {
        let mut line = vec![trf!("+ {} Marbles gemint", short(v.balance[1])).fg(VIOLET).bold()];
        let mut bar = None;
        if let Some((left, amount)) = v.mined.next(v.height, params.coinbase_maturity) {
            let blocks = if left == 1 { tr("1 Block").to_string() } else { trf!("{} Blöcken", left) };
            let when = if v.mined.wait > 0 { trf!("etwa {}", span(v.mined.wait.div_ceil(60))) } else { blocks.clone() };
            let first = if amount == v.balance[1] { tr("frei in").into() } else { trf!("die ersten {} in", short(amount)) };
            line.push(format!(", {first} {when}").fg(DIM));
            let all = params.coinbase_maturity.max(1);
            let done = all.saturating_sub(left);
            let full = (done * 30 / all) as usize;
            let mut spans = gradient(&"━".repeat(full));
            spans.push("━".repeat(30 - full).fg(LINE));
            spans.push(format!("  {}", if left == 1 { tr("noch 1 Block").to_string() } else { trf!("noch {} Blöcke", left) }).fg(DIM));
            bar = Some(Line::from(spans));
        }
        lines.push(Line::from(line));
        lines.extend(bar);
    }
    lines
}

fn entries(f: &mut Frame, area: Rect, app: &App, selected: Option<usize>) {
    let [title, area] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    f.render_widget(Line::from(tr("Letzte Zahlungen").fg(DIM)), title);
    let rows = usize::from(area.height);
    let first = selected.map_or(0, |s| (s + 1).saturating_sub(rows));
    for (i, e) in app.view.entries.iter().enumerate().skip(first).take(rows) {
        let mined = words::mined(&e.txid);
        let (mark, name, color) = match e.kind.as_str() {
            "mined" => ("◆", mined.as_str(), VIOLET),
            "in" if e.block.is_none() => ("↓", tr("Kommt gerade an"), GOOD),
            "out" if e.block.is_none() => ("↑", tr("Wird gesendet"), WARN),
            "in" => ("↓", tr("Erhalten"), GOOD),
            "out" => ("↑", tr("Gesendet"), WARN),
            _ => ("○", tr("An dich selbst"), DIM),
        };
        let sign = match e.kind.as_str() {
            "out" => "−",
            "self" => " ",
            _ => "+",
        };
        let color_of = match e.state.0 {
            Level::Good | Level::Info => DIM,
            Level::Warn | Level::Bad => WARN,
        };
        let (words, checks, _) = words::split_state(&e.state.1);
        // Wie in den anderen Apps: Ein Haken ist grau, zwei sind violett.
        let checks_in = if e.state.0 == Level::Good { VIOLET } else { color_of };
        let when = match e.block {
            None => tr("wartet").to_string(),
            Some((_, time)) => age(time),
        };
        let mut line = Line::from(vec![
            format!(" {mark} ").fg(color).bold(),
            format!("{name:<19}").fg(TEXT),
            format!("{:>18}", format!("{sign}{}", pretty(e.amount))).fg(color).bold(),
            format!("  {when:<14}").fg(DIM),
            format!("{words} ").fg(color_of),
            checks.to_string().fg(checks_in).bold(),
        ]);
        if selected == Some(i) {
            line = line.style(Style::new().bg(LINE));
        }
        f.render_widget(line, Rect::new(area.x, area.y + (i - first) as u16, area.width, 1));
    }
}

/// Heller Rand um den QR-Code, so breit es in 24 Zeilen geht.
const QUIET: i32 = 3;

/// QR-Code aus halben Blöcken. Immer dunkel auf hell, sonst lesen ihn viele Handys nicht.
fn qr(text: &str) -> Option<Vec<Line<'static>>> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L).ok()?;
    let (n, cells) = (code.width() as i32, code.to_colors());
    let dark = |x: i32, y: i32| {
        (0..n).contains(&x) && (0..n).contains(&y) && cells[(y * n + x) as usize] == qrcode::Color::Dark
    };
    let color = |on| if on { Color::Rgb(16, 20, 32) } else { Color::Rgb(255, 255, 255) };
    let row = |y: i32| {
        (-QUIET..n + QUIET).map(|x| Span::from("▀").fg(color(dark(x, y))).bg(color(dark(x, y + 1)))).collect::<Vec<_>>()
    };
    Some((-QUIET..n + QUIET).step_by(2).map(|y| Line::from(row(y))).collect())
}

fn receive(f: &mut Frame, area: Rect, app: &App) -> Line<'static> {
    let bill = app.bill.as_ref();
    let address = bill.map_or(app.shown_address(), |(_, code)| code.as_str());
    let code = qr(address).unwrap_or_default();
    let (w, h) = (code.first().map_or(0, Line::width) as u16, code.len() as u16);
    // Der Code darf den Rand oben und unten mitbenutzen, dann passt er auch in 24 Zeilen.
    let room = Rect::new(area.x, area.y.saturating_sub(1), area.width, area.height + 2);
    let fits = w > 0 && room.height >= h && room.width >= w + 28;
    let text = if fits {
        let y = room.y + (room.height - h).min(1);
        f.render_widget(Paragraph::new(code), Rect::new(area.x, y, w, h));
        Rect::new(area.x + w + 3, area.y, area.width - w - 3, area.height)
    } else {
        area
    };
    let mut lines = vec![Line::from(bill.map_or(tr("Deine Adresse").into(), |(units, _)| trf!("Rechnung über {} Marbles", pretty(*units))).fg(TEXT).bold()), Line::from("")];
    let width = usize::from(text.width).max(1);
    for part in address.as_bytes().chunks(width) {
        lines.push(Line::from(String::from_utf8_lossy(part).to_string().fg(ACCENT)));
    }
    lines.push(Line::from(""));
    let is_now = app.view.short.is_some() && !app.wants_short;
    let about = match () {
        () if bill.is_some() => vec![tr(words::BILL).to_string()],
        () if is_now => vec![words::fill(words::RECEIVE_NOW, &[&short(app.view.quick.room)]) + " [k] " + tr("Kurze Adresse")],
        () if app.view.short.is_some() => vec![format!("{} [k] {}", tr(words::RECEIVE_SHORT), tr("Sofort-Adresse"))],
        () => vec![tr("Zeig den QR-Code oder schick die Adresse weiter.").into(), tr("Nach jeder Zahlung erscheint hier automatisch eine neue. Alte Adressen funktionieren weiter.").into()],
    };
    for hint in about {
        lines.push(Line::from(hint.fg(DIM)));
        lines.push(Line::from(""));
    }
    if let Some(on) = app.view.reach.filter(|_| bill.is_none()) {
        let (mark, color) = if on { ("[✓] ", GOOD) } else { ("[ ] ", DIM) };
        lines.push(Line::from(vec![mark.fg(color), tr("Geld sofort empfangen").fg(TEXT), "  F2".fg(ACCENT).bold()]));
        lines.push(Line::from(tr(words::RECEIVE_SWITCH).fg(DIM)));
        lines.push(Line::from(""));
    }
    if !fits {
        lines.push(Line::from(tr("Für den QR-Code bitte das Fenster größer ziehen.").fg(WARN)));
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), text);
    let mut keys = vec![("c", tr("kopieren")), ("n", tr("neue Adresse"))];
    if app.view.quick.state == "ready" {
        keys.push(("r", tr("Betrag anfordern")));
    }
    if bill.is_none() {
        keys.push(("v", tr("für deinen Vermittler")));
    }
    keys.push(("Esc", tr("zurück")));
    hints(&keys)
}

/// Eingabefeld mit Rahmen. Lange Texte zeigen ihr Ende.
fn field(f: &mut Frame, area: Rect, title: &str, field: &Field, active: bool) {
    let block = card(title, if active { ACCENT } else { LINE });
    let inner = block.inner(area).inner(Margin::new(1, 0));
    f.render_widget(block, area);
    let count = field.text.chars().count();
    let room = usize::from(inner.width.saturating_sub(1)) * usize::from(inner.height.max(1));
    let shown: Zeroizing<String> = Zeroizing::new(if field.secret {
        "•".repeat(count.min(room))
    } else {
        field.text.chars().skip(count.saturating_sub(room)).collect()
    });
    let mut lines: Vec<Line> = vec![];
    let chars: Vec<char> = shown.chars().collect();
    let width = usize::from(inner.width.saturating_sub(1)).max(1);
    for part in chars.chunks(width) {
        lines.push(Line::from(part.iter().collect::<String>().fg(TEXT)));
    }
    f.render_widget(Paragraph::new(lines), inner);
    if active && inner.width > 0 && inner.height > 0 {
        let n = chars.len();
        let full = n > 0 && n.is_multiple_of(width) && n / width >= usize::from(inner.height);
        let (x, y) = if full { (width, n / width - 1) } else { (n % width, n / width) };
        f.set_cursor_position((inner.x + x as u16, inner.y + y as u16));
    }
}

fn send(f: &mut Frame, area: Rect, app: &App) -> Line<'static> {
    let form = &app.form;
    let area = Rect { width: area.width.min(90), ..area };
    if form.step == SendStep::Edit {
        let [to, amount, info] =
            Layout::vertical([Constraint::Length(4), Constraint::Length(3), Constraint::Min(0)]).areas(area);
        field(f, to, tr("An wen? Adresse, Rechnung oder Name aus dem Adressbuch"), &form.fields[0], form.focus == 0);
        field(f, amount, tr("Wie viele Marbles?"), &form.fields[1], form.focus == 1);
        let mut lines = vec![
            Line::from(""),
            Line::from(vec!["  ".into(), trf!("Verfügbar: {}", pretty(app.view.balance[0] + app.view.quick.balance)).fg(DIM)]),
            Line::from(format!("  {}", tr(words::FEE)).fg(DIM)),
            Line::from(""),
        ];
        if app.contacts.is_empty() {
            lines.push(Line::from(format!("  {}", tr("Namen speichern im Terminal: marbles contact-add ADRESSE NAME")).fg(DIM)));
        } else {
            lines.push(Line::from(format!("  {}", tr("Dein Adressbuch:")).fg(DIM)));
            lines.extend(app.contacts.iter().map(|(_, name)| Line::from(format!("  {name}").fg(TEXT))));
        }
        if let Some(hidden) = app.view.hidden {
            let mark = if hidden { "[✓]" } else { "[ ]" };
            let color = if hidden { GOOD } else { WARN };
            lines.push(Line::from(""));
            lines.push(Line::from(vec![format!("  {mark} ").fg(color), tr("Internetadresse verbergen").fg(TEXT), "  F2".fg(ACCENT).bold()]));
            let about = wrap(tr(words::HIDDEN), usize::from(area.width).saturating_sub(8));
            lines.extend(about.into_iter().map(|l| Line::from(format!("      {l}").fg(DIM))));
        }
        f.render_widget(Paragraph::new(lines), info);
        return hints(&[("Enter", tr("weiter")), ("↑↓", tr("Feld wechseln")), ("Tab", tr("nächster Bereich")), ("Esc", tr("zurück"))]);
    }
    let [summary, password] = Layout::vertical([Constraint::Max(if form.faster || form.is_instant() { 20 } else { 16 }), Constraint::Length(3)]).areas(area);
    let block = card(tr("Stimmt alles?"), WARN);
    let inner = block.inner(summary).inner(Margin::new(1, 0));
    f.render_widget(block, summary);
    let mut lines = vec![Line::from(tr("Du sendest").fg(DIM))];
    lines.push(Line::from(vec![pretty(form.amount).fg(ACCENT).bold(), " Marbles".fg(TEXT)]));
    lines.push(Line::from(""));
    lines.push(Line::from(tr("an").fg(DIM)));
    if let Some(name) = &form.name {
        lines.push(Line::from(name.clone().fg(ACCENT).bold()));
    }
    for part in form.fields[0].text.trim().as_bytes().chunks(usize::from(inner.width).max(1)) {
        lines.push(Line::from(String::from_utf8_lossy(part).to_string().fg(TEXT)));
    }
    lines.push(Line::from(""));
    if form.bill {
        // Der Code ist lang und sagt niemandem etwas.
        lines.truncate(2);
        lines.push(Line::from(""));
    }
    if form.again {
        lines.extend(wrap(tr(words::AGAIN), inner.width.into()).into_iter().map(|l| Line::from(l.fg(WARN))));
    }
    let by_block = |text: &str, fee: &str| text.replace("{}", &pretty(fee.parse().unwrap_or(0)));
    let about = match form.way.parse() {
        Ok(fee) => trf!("Kommt sofort an, über Marble Run. Maut: {} Marbles.", pretty(fee)),
        Err(_) if let Some(fee) = form.way.strip_prefix("chain:") => by_block(tr(words::BY_BLOCK_FEE), fee),
        Err(_) if let Some(fee) = form.way.strip_prefix("busy:") => by_block(tr(words::BUSY), fee),
        Err(_) if form.way == "collect" => tr(words::COLLECT).into(),
        Err(_) => tr(words::BY_BLOCK).into(),
    };
    lines.extend(wrap(&about, inner.width.into()).into_iter().map(|l| Line::from(l.fg(TEXT))));
    if form.raised {
        lines.extend(wrap(&words::fill(words::FEE_NOW, &[&words::money(form.most)]), inner.width.into()).into_iter().map(|l| Line::from(l.fg(WARN))));
    } else if form.is_instant() && !form.bill {
        let fee = form.vault.as_ref().map(|way| way.split_once(':').map(|(_, fee)| fee));
        let about = match fee {
            Some(Some(fee)) => by_block(tr(words::OR_VAULT), fee),
            Some(None) => tr(words::OR_VAULT_ANY).into(),
            None => tr(words::OR_NOTHING).into(),
        };
        lines.extend(wrap(&about, inner.width.into()).into_iter().map(|l| Line::from(l.fg(DIM))));
    }
    if form.faster {
        lines.extend(wrap(tr(words::ASK_BILL), inner.width.into()).into_iter().map(|l| Line::from(l.fg(DIM))));
    }
    lines.push(Line::from(""));
    if app.view.unpaid.iter().any(|a| a == form.fields[0].text.trim()) {
        lines.extend(wrap(tr(words::FIRST_PAYMENT), inner.width.into()).into_iter().map(|l| Line::from(l.fg(WARN))));
    }
    lines.push(Line::from(tr(words::FINAL).fg(WARN)));
    f.render_widget(Paragraph::new(lines), inner);
    if app.sending.is_some() {
        f.render_widget(Paragraph::new(tr("wird gesendet …")).fg(ACCENT), password);
        return hints(&[]);
    }
    let mut keys = vec![("Enter", tr("jetzt senden")), ("Esc", tr("ändern"))];
    if form.vault.is_some() && !form.tried {
        keys.push(("F3", tr("Lieber gleich aus dem Tresor")));
    }
    if !form.is_free(app.view.quick.free) {
        field(f, password, tr("Passwort"), &form.fields[2], true);
    }
    hints(&keys)
}

fn history(f: &mut Frame, area: Rect, app: &App) -> Line<'static> {
    if app.view.entries.is_empty() {
        f.render_widget(Paragraph::new(tr("Hier stehen später alle deine Zahlungen.")).fg(DIM), area);
        return hints(&[("←→", tr("wechseln")), ("Esc", tr("zurück"))]);
    }
    let [list, detail] = Layout::vertical([Constraint::Min(0), Constraint::Length(8)]).areas(area);
    entries(f, list, app, Some(app.selected));
    if let Some(e) = app.view.entries.get(app.selected) {
        let block = card("", LINE);
        let inner = block.inner(detail).inner(Margin::new(1, 0));
        f.render_widget(block, detail);
        let place = match e.block {
            None => tr(words::waits_for(&e.txid)).into(),
            Some(_) if words::is_quick(&e.txid) || words::mined_count(&e.txid).is_some() => String::new(),
            Some((h, _)) => match words::confirmations(h, app.view.height) {
                1 => trf!("1 Bestätigung, Block {}", h),
                n => trf!("{} Bestätigungen, Block {}", n, h),
            },
        };
        let fee = match e.fee {
            0 => String::new(),
            fee if words::is_quick(&e.txid) || words::is_held(&e.txid) => format!("   {}", trf!("Maut {}", pretty(fee))),
            fee => format!("   {}", trf!("Gebühr {}", pretty(fee))),
        };
        let more = match words::split_state(&e.state.1).2 {
            "" => String::new(),
            more => format!("{more}   "),
        };
        let mut lines = vec![Line::from(tr(e.about()).fg(TEXT)), Line::from(format!("{more}{place}{fee}").trim().to_string().fg(DIM))];
        if !words::is_quick(&e.txid) && !words::is_held(&e.txid) && words::mined_count(&e.txid).is_none() {
            lines.push(Line::from(e.txid.clone().fg(DIM)));
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
    }
    hints(&[("↑↓", tr("auswählen")), ("b", tr("wartende beschleunigen")), ("Esc", tr("zurück"))])
}

fn mining(f: &mut Frame, area: Rect, app: &App) -> Line<'static> {
    f.render_widget(Paragraph::new(mining_text(app)).wrap(Wrap { trim: true }), area);
    if app.options.params.fixed_difficulty {
        return hints(&[("m", tr("Block erzeugen")), ("a", tr("Murmeln an/aus")), ("Esc", tr("zurück"))]);
    }
    let action = if app.view.threads > 0 { tr("anhalten") } else { tr("starten") };
    hints(&[("m", action), ("+ −", tr("Leistung")), ("a", tr("Murmeln an/aus")), ("Esc", tr("zurück"))])
}

fn mining_text(app: &App) -> Vec<Line<'static>> {
    let v = &app.view;
    let words::Mined { count, sum, .. } = v.mined;
    let total = Line::from(vec![
        format!("{} ", tr("Bisher gemint:")).fg(DIM),
        pretty(sum).fg(VIOLET).bold(),
        format!(" {}", if count == 1 { tr("Marbles in 1 Block").into() } else { trf!("Marbles in {} Blöcken", count) }).fg(DIM),
    ]);
    if app.options.params.fixed_difficulty {
        return vec![
            Line::from(tr("Spielnetz").fg(TEXT).bold()),
            Line::from(""),
            Line::from(tr("Hier entstehen Blöcke auf Knopfdruck, ganz ohne Rechenarbeit. Zahlungen werden mit dem nächsten Block bestätigt.").fg(DIM)),
            Line::from(""),
            total,
        ];
    }
    let running = v.threads > 0;
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = if running { v.threads } else { app.threads };
    let state = match (running, v.rate) {
        (false, _) => tr("○ aus, starte es mit m").fg(WARN).bold(),
        (true, 0) => tr("◌ füllt den Speicher …").fg(WARN).bold(),
        (true, _) => tr("● läuft").fg(GOOD).bold(),
    };
    let name = |text| format!("{:<11}", tr(text)).fg(DIM);
    let used = (threads * 24).div_ceil(cores).min(24);
    let memory = if app.options.mode == Mode::Fast { tr("2,6 GB") } else { tr("0,3 GB") };
    let mut lines = vec![
        Line::from(vec![format!("{}  ", tr("Mining")).fg(TEXT).bold(), state]),
        Line::from(""),
        Line::from(vec![
            name(mark("Leistung")),
            "█".repeat(used).fg(if running { ACCENT } else { DIM }),
            "░".repeat(24 - used).fg(LINE),
            format!("  {}", trf!("{} von {} Threads", threads, cores)).fg(TEXT),
        ]),
        Line::from(vec![name(mark("Tempo")), trf!("{} Hashes pro Sekunde", v.rate).fg(TEXT)]),
        Line::from(vec![name(mark("Speicher")), trf!("etwa {} RAM, solange es läuft", memory).fg(TEXT)]),
        Line::from(""),
        total,
        Line::from(""),
        Line::from(tr("Mining läuft mit niedrigster Priorität und stört andere Programme kaum. Es braucht aber Strom. Frische Belohnungen sind erst nach 100 Blöcken frei, also nach gut anderthalb Stunden.").fg(DIM)),
    ];
    // Störungen beim Minen gehören auch hierher.
    lines.extend(alerts(app, 100));
    lines
}

// -- Einrichten --------------------------------------------------------------

const LOGO_ROWS: u16 = 10;

fn setup(f: &mut Frame, body: Rect, app: &App) -> Line<'static> {
    let height = match &app.screen {
        Screen::Welcome { .. } => LOGO_ROWS + 8,
        Screen::ShowWords { .. } => 17,
        _ => 14,
    };
    let area = center(body, 72, height);
    let title = |text: &str| vec![Line::from(text.to_string().fg(TEXT).bold()), Line::from("")];
    let text = |lines: Vec<Line<'static>>| Paragraph::new(lines).wrap(Wrap { trim: true });
    match &app.screen {
        Screen::Welcome { restore } => {
            scene::logo(f.buffer_mut(), Rect { height: LOGO_ROWS, ..area }.intersection(body));
            let mut lines = vec![Line::from(""); LOGO_ROWS.into()];
            lines.push(Line::from(""));
            lines.push(Line::from(tr("Willkommen bei Marbles").fg(TEXT).bold()).centered());
            lines.push(Line::from(tr(words::SLOGAN).fg(DIM)).centered());
            lines.push(Line::from(""));
            for (on, name) in [(!restore, tr("Neue Wallet anlegen")), (*restore, tr("Aus 24 Wörtern wiederherstellen"))] {
                let label = format!("  {} {name:<34}", if on { "›" } else { " " });
                let style = if on { Style::new().fg(INK).bg(ACCENT).bold() } else { Style::new().fg(DIM) };
                lines.push(Line::from(Span::styled(label, style)).centered());
            }
            let below = Paragraph::new(lines.split_off(LOGO_ROWS.into()));
            f.render_widget(below, Rect { y: area.y + LOGO_ROWS, height: area.height.saturating_sub(LOGO_ROWS), ..area }.intersection(body));
            hints(&[("↑↓", tr("auswählen")), ("Enter", tr("weiter")), ("l", other()), ("q", tr("beenden"))])
        }
        Screen::EnterWords(words) => {
            let [head, input] = Layout::vertical([Constraint::Length(5), Constraint::Length(7)]).areas(area);
            let mut lines = title(tr("Deine 24 Wörter"));
            lines.push(Line::from(tr(words::RESTORE).fg(DIM)));
            f.render_widget(text(lines), head);
            let count = words.text.split_whitespace().count();
            field(f, input, &trf!("{} von 24 Wörtern", count), words, true);
            hints(&[("Enter", tr("weiter")), ("Esc", tr("abbrechen"))])
        }
        Screen::Password { fields, focus, .. } => {
            let [head, one, two] =
                Layout::vertical([Constraint::Length(6), Constraint::Length(3), Constraint::Length(3)]).areas(area);
            let mut lines = title(tr("Wähle ein Passwort"));
            lines.push(Line::from(tr(words::PASSWORD).fg(DIM)));
            f.render_widget(text(lines), head);
            field(f, one, tr("Passwort"), &fields[0], *focus == 0);
            field(f, two, tr("Noch einmal"), &fields[1], *focus == 1);
            hints(&[("Enter", tr("weiter")), ("Esc", tr("abbrechen"))])
        }
        Screen::ShowWords { words, .. } => {
            let mut lines = title(tr("Schreib diese 24 Wörter auf Papier"));
            lines.push(Line::from(tr(words::WORDS).fg(DIM)));
            let [head, grid] = Layout::vertical([Constraint::Length(6), Constraint::Min(0)]).areas(area);
            f.render_widget(text(lines), head);
            let block = card("", VIOLET);
            let inner = block.inner(grid).inner(Margin::new(2, 1));
            f.render_widget(block, Rect { height: grid.height.min(10), ..grid });
            let words: Vec<_> = words.split(' ').collect();
            for (i, word) in words.iter().enumerate() {
                // Spaltenweise, so wie man es abschreibt.
                let (col, row) = ((i / 6) as u16, (i % 6) as u16);
                let place = Rect::new(inner.x + col * 16, inner.y + row, 16, 1).intersection(f.area());
                let line = Line::from(vec![format!("{:>2} ", i + 1).fg(DIM), word.to_string().fg(ACCENT).bold()]);
                f.render_widget(line, place);
            }
            hints(&[("Enter", tr("habe ich aufgeschrieben")), ("Esc", tr("abbrechen"))])
        }
        Screen::CheckWords { ask, done, field: input, .. } => {
            let [head, one] = Layout::vertical([Constraint::Length(5), Constraint::Length(3)]).areas(area);
            let mut lines = title(tr("Kurzer Test"));
            lines.push(Line::from(tr(words::CHECK_WORDS).fg(DIM)));
            f.render_widget(text(lines), head);
            field(f, one, &trf!("Wort Nummer {} ({} von 3)", ask[*done] + 1, done + 1), input, true);
            hints(&[("Enter", tr("prüfen")), ("Esc", tr("Wörter noch einmal zeigen"))])
        }
        Screen::Wallet => Line::default(),
    }
}
