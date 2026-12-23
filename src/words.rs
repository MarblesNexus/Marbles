//! Was alle Oberflächen gleich sagen: Hinweise, Beurteilung von Zahlungen und Sätze rund um
//! Geld und Sicherheit. Die Apps zeigen nur an, so gilt eine Änderung hier überall.
//!
//! `view` liefert Hinweise als Zeile `hint STUFE NAME TEXT` und hängt an jede Zahlung
//! `STUFE TEXT` an. An `NAME` erkennt eine App, wozu sie einen Knopf hat, siehe
//! `app/FUNKTIONEN.md`. Unbekannte Namen zeigt sie trotzdem an.

mod lang;
mod table;

use crate::chain::PACE_BLOCKS;
use crate::ledger::parse_amount;
use crate::params::COIN;
use crate::trf;
pub use lang::{Lang, choose, device, fill, key, lang, mark, reply, say, set, start, template, tr};
pub use table::TABLE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Alles in Ordnung.
    Good,
    /// Nur zur Kenntnis.
    Info,
    Warn,
    /// Hier geht es sofort um Geld.
    Bad,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Good => "good",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Bad => "bad",
        }
    }

    /// Unbekanntes gilt als Warnung, etwa von einer neueren Node.
    pub fn parse(name: &str) -> Self {
        match name {
            "good" => Level::Good,
            "info" => Level::Info,
            "bad" => Level::Bad,
            _ => Level::Warn,
        }
    }
}

/// Auch in der Antwort auf `submit`. Ein Fehler dort hieße, dass nichts gesendet wurde.
pub const UNSAVED: &str = "Deine Zahlung ist unterwegs, ließ sich aber nicht speichern. Schick sie nicht noch einmal und sieh nach, ob die Festplatte voll ist.";

const TOR_FAILED: &str = "Deine Internetadresse lässt sich gerade nicht verbergen, denn Tor antwortet nicht. Zahlungen warten deshalb. Darf Marbles sie direkt senden? Dann ist deine Internetadresse für die Gegenseite sichtbar.";

/// Ein Hinweis auf der Übersicht.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
    pub level: Level,
    pub name: String,
    pub text: String,
}

/// Alle Namen, die ein Hinweis haben kann.
pub const HINTS: [&str; 12] = ["tor", "visible", "update", "rival", "unrest", "unsaved", "low", "trouble", "node", "announced", "pending", "maturing"];

impl Hint {
    fn new(level: Level, name: &'static str, text: String) -> Self {
        debug_assert!(HINTS.contains(&name));
        // Eine Zeile ist ein Hinweis, auch wenn der Text von woanders kommt.
        Hint { level, name: name.into(), text: text.split_whitespace().collect::<Vec<_>>().join(" ") }
    }

    pub fn line(&self) -> String {
        format!("hint {} {} {}", self.level.name(), self.name, self.text)
    }

    /// Aus einer Zeile von `view`, ohne das erste Wort.
    pub fn parse(rest: &str) -> Option<Self> {
        let mut words = rest.splitn(3, ' ');
        let (level, name, text) = (words.next()?, words.next()?, words.next()?);
        Some(Hint { level: Level::parse(level), name: name.into(), text: text.into() })
    }

    pub fn rival(depth: u64, minutes: u64) -> Self {
        let minutes = if minutes == 1 { "1 Minute".to_string() } else { format!("{minutes} Minuten") };
        let text = format!("Nimm vorerst keine Zahlungen an: Die letzten {depth} Blöcke könnten ersetzt werden. Entscheidung in frühestens {minutes}.");
        Self::new(Level::Bad, "rival", text)
    }

    pub fn unrest(depth: u64) -> Self {
        let text = format!("Kürzlich wurden {depth} Blöcke ersetzt. Zahlungen brauchen gerade länger, bis sie sicher sind. Warte auf zwei Haken.");
        Self::new(Level::Warn, "unrest", text)
    }

    /// Eine eigene Zahlung ging hinaus, steht aber nicht auf der Platte.
    pub fn unsaved() -> Self {
        Self::new(Level::Warn, "unsaved", UNSAVED.into())
    }

    pub fn low() -> Self {
        Self::new(Level::Warn, "low", "Der Adressvorrat wird knapp.".into())
    }

    /// Eine Störung, vom Kern oder von der Verbindung zu ihm.
    pub fn trouble(text: &str) -> Self {
        Self::new(Level::Warn, "trouble", text.into())
    }

    /// Es gibt eine neuere Version. Wir nennen nur die Adresse, die in der App steht.
    pub fn update(version: &str) -> Self {
        let text = format!("Version {version} ist da. Deine Wallet bleibt beim Aktualisieren erhalten.");
        Self::new(Level::Info, "update", text)
    }

    /// Unsere Version ist gefährdet. Auch dafür hat die App den Knopf, deshalb derselbe Name.
    pub fn urgent(version: &str) -> Self {
        let text = format!("Dringend: Aktualisiere jetzt auf Version {version}. Deine Version hat eine Schwachstelle, die dein Geld gefährden kann. Deine Wallet bleibt dabei erhalten.");
        Self::new(Level::Bad, "update", text)
    }

    /// Unser Tor kommt nicht durch. Ob es direkt gehen darf, entscheidet nur der Nutzer.
    pub fn tor() -> Self {
        Self::new(Level::Warn, "tor", TOR_FAILED.into())
    }

    /// Er hat es erlaubt.
    pub fn visible() -> Self {
        Self::new(Level::Info, "visible", "Deine Internetadresse ist gerade nicht verborgen. Beim nächsten Start versucht Marbles es wieder.".into())
    }

    /// Auffälliges an den gefragten Nodes.
    pub fn node(text: &str) -> Self {
        Self::new(Level::Warn, "node", text.into())
    }

    /// Was zu Beträgen zu sagen ist, die noch nicht frei sind.
    pub fn amounts(announced: u64, pending: u64, maturing: u64) -> Vec<Self> {
        let mut hints = vec![];
        // Der Kern schreibt immer deutsch, `reply` übersetzt auch den Betrag.
        let mut add = |name, amount, text: &str| {
            if amount > 0 {
                hints.push(Self::new(Level::Info, name, text.replace("{}", &number(rounded(amount), Lang::De))));
            }
        };
        add("announced", announced, "{} Marbles kommen gerade an. Bis zum nächsten Block kann der Absender dasselbe Geld noch anders ausgeben.");
        add("pending", pending, "{} Marbles sind kurz gebunden und mit dem nächsten Block wieder verfügbar.");
        add("maturing", maturing, "{} Marbles sind frisch gemint und werden später frei.");
        hints
    }
}

/// Was unter Marble Run steht. `state` wie in `instant`, `down`: `None`, wenn gerade nichts unterwegs ist.
pub fn run_says(state: &str, inside: u64, down: Option<bool>) -> &'static str {
    match (state, down) {
        ("locked", _) => INSTANT_LOCKED,
        ("searching", _) => INSTANT_SEARCHING,
        ("missing", _) => RUN_MISSING,
        ("offline", _) => RUN_OFFLINE,
        _ if inside > 0 => RUN_READY,
        (_, Some(false)) => RUN_COMING,
        (_, Some(true)) => RUN_LEAVING,
        _ => RUN_EMPTY,
    }
}

/// Was gerade zwischen Tresor und Marble Run unterwegs ist, und wie viele Blöcke es noch dauert.
pub fn run_road(units: u64, down: bool, left: u64) -> String {
    const HOUR: u64 = 60;
    let units = number(rounded(units), Lang::De);
    let (hours, days) = (left.div_ceil(HOUR), left.div_ceil(24 * HOUR));
    match (down, left) {
        (false, 0) => format!("{units} Marbles unterwegs zu Marble Run"),
        (false, 1) => format!("{units} Marbles unterwegs zu Marble Run, noch etwa 1 Block"),
        (false, _) => format!("{units} Marbles unterwegs zu Marble Run, noch etwa {left} Blöcke"),
        (true, 0) => format!("{units} Marbles unterwegs in den Tresor"),
        (true, 1) => format!("{units} Marbles unterwegs in den Tresor, noch etwa 1 Block"),
        (true, 2..=100) => format!("{units} Marbles unterwegs in den Tresor, noch etwa {left} Blöcke"),
        (true, 101..=2880) => format!("{units} Marbles unterwegs in den Tresor, noch etwa {hours} Stunden"),
        (true, _) => format!("{units} Marbles unterwegs in den Tresor, noch etwa {days} Tage"),
    }
}

/// Was hinter der Uhr steht. `soon`: Das gibt der nächste Block frei. `rest`: Das ist länger gebunden, bestellt war `moving`.
/// `after`: So viel liegt am Ende im Tresor und in Marble Run, und in so vielen Blöcken frühestens und spätestens.
pub fn run_clock(soon: u64, rest: u64, moving: u64, after: Option<([u64; 2], [u64; 2])>) -> Vec<String> {
    const HOUR: u64 = 60;
    let show = |units: u64| number(rounded(units), Lang::De);
    let mut lines = vec![];
    if soon > 0 {
        lines.push(format!("{} Marbles sind kurz gebunden und mit dem nächsten Block wieder verfügbar.", show(soon)));
    }
    if rest > 0 {
        lines.push(format!("{} Marbles sind gebunden, bis alles angekommen ist.", show(rest)));
    }
    // Gebühren machen noch keinen Unterschied, den man erklären müsste.
    if rest > moving + COIN / 100 && after.is_some() {
        lines.push(RUN_REBUILD.into());
    }
    if let Some(([vault, inside], [from, to])) = after {
        lines.push(match (from, to) {
            (_, 0..=1) => "Fertig in etwa 1 Minute.".into(),
            (_, 2..=100) if from >= to => format!("Fertig in etwa {to} Minuten."),
            (_, 2..=100) => format!("Fertig in etwa {from} bis {to} Minuten."),
            (_, 101..=2880) => format!("Fertig in etwa {} Stunden.", to.div_ceil(HOUR)),
            _ => format!("Fertig in etwa {} Tagen.", to.div_ceil(24 * HOUR)),
        });
        lines.push(format!("Danach liegen etwa {} Marbles im Tresor und {} in Marble Run.", show(vault), show(inside)));
    }
    lines
}

/// Warum der Tresor nicht reicht, obwohl er voller aussieht: Beim Umzug hält der neue Kanal schon Geld fest, und der alte
/// gibt seines erst am Ende zurück.
pub fn still_moving(free: u64) -> String {
    format!("Gerade sind nur {} Marbles im Tresor frei. Mehr geht wieder, sobald das Geld zwischen Tresor und Marble Run angekommen ist", number(rounded(free), Lang::De))
}

/// Zum Hinweis aus `pocket::show`: wie viel sich deshalb auszahlen ließe, und was zu sagen ist.
pub fn run_note(name: &str, inside: u64) -> Option<(u64, String)> {
    /// So viel darf ruhig dort bleiben, wenn sich viel angesammelt hat.
    const FINE: u64 = 10 * COIN;
    let amount = number(rounded(inside), Lang::De);
    Some(match name {
        "manual" => (inside, format!("Neu: Du bestimmst, was in Marble Run liegt. Deine {amount} Marbles bleiben dort. Von selbst nachgeladen wird nicht mehr.")),
        "much" => (inside.saturating_sub(FINE), format!("In Marble Run liegen {amount} Marbles. Größere Beträge sind im Tresor besser aufgehoben: Dort genügen immer deine 24 Wörter.")),
        "away" => (inside, format!("Marble Run ist seit Tagen nicht erreichbar. Deine {amount} Marbles gehören weiter dir. Willst du sie zurück in den Tresor holen? Das dauert etwa 3 Tage, bei vollem Netz länger.")),
        "copy" => (0, "Diese Wallet stammt aus einer älteren Kopie oder aus den 24 Wörtern. Zahlungen seitdem fehlen im Verlauf.".into()),
        "failed" => (0, "Das ging gerade nicht, Marble Run antwortet nicht. Dein Geld liegt, wo es vorher lag. Versuch es später noch einmal.".into()),
        _ => return None,
    })
}

/// Die Frage beim ersten Geld, ob ein Teil davon in Marble Run soll.
pub fn offer(units: u64) -> String {
    format!("Für Sofortzahlungen aufladen? Mit {} Marbles in Marble Run bezahlst und empfängst du in Sekunden. Das Aufladen dauert etwa 10 Minuten und kostet weniger als 0,001 Marbles Netzgebühr.", number(units, Lang::De))
}

/// Eine Zahlung an eine Adresse, die der Empfänger noch nicht angenommen hat. Nach so vielen Tagen ist das Geld sicher zurück.
pub fn locked(days: u64) -> String {
    match days {
        ..=1 => "noch unterwegs ✓ · Spätestens morgen ist das Geld zurück".into(),
        n => format!("noch unterwegs ✓ · Spätestens in {n} Tagen ist das Geld zurück"),
    }
}

/// Mehrere kleine Eingänge eines Tages in einer Zeile.
pub fn several(count: &str) -> String {
    format!("gehört dir ✓✓ · {count} kleine Zahlungen an diesem Tag")
}

/// Eine Zahlung an eine Adresse, bei der der Nutzer etwas entscheiden kann. `state` wie in `Run::show_sends`, `to`: Name oder
/// gekürzte Adresse.
pub fn order(state: &str, units: u64, to: &str) -> Option<String> {
    let amount = number(units, Lang::De);
    Some(match state {
        "back" => format!("{amount} Marbles an {to} wurden nicht gesendet. Das Geld gehört weiter dir."),
        "stuck" => format!("{amount} Marbles an {to} hängen fest, denn ein Teil des Geldes dafür fehlt gerade in der Blockchain. Sende sie nur hier noch einmal, dann kommen sie sicher nur einmal an."),
        "unclear" => format!("Ob {amount} Marbles an {to} ankamen, ist unklar. Frag nach, bevor du noch einmal zahlst."),
        _ => return None,
    })
}

/// Beurteilt Zahlungen so, dass man dafür nichts über Blöcke wissen muss.
#[derive(Clone, Copy)]
pub struct Judge {
    pub tip: u64,
    /// So viele Bestätigungen genügen für kleine Beträge.
    pub safe: u64,
    /// Das Netz wurde gerade umgeschrieben, `safe` ist deshalb höher.
    pub unrest: bool,
    /// So viele Bestätigungen, bis Geminte frei sind.
    pub maturity: u64,
    /// Sekunden je Block, solange sie sich sagen lassen.
    pub pace: Option<u64>,
    /// Sekunden je Block, auf die sich das Netz einpendelt.
    pub target: u64,
}

impl Judge {
    /// Sekunden, bis `left` weitere Blöcke da sind. Das jetzige Tempo schwankt stark und gilt nur für die nächsten
    /// Blöcke, danach zieht die Schwierigkeit nach. Sonst machte eine Pause von Minuten aus hundert Blöcken Stunden.
    pub fn wait(&self, left: u64) -> Option<u64> {
        let near = left.min(PACE_BLOCKS);
        self.pace.map(|p| near * p + (left - near) * self.target)
    }

    fn minutes(&self, left: u64) -> Option<u64> {
        self.wait(left).map(|s| s.div_ceil(60).max(1))
    }

    /// Stufe und Text. `height` ist der Block der Zahlung, 0 heißt keiner. Ein Haken heißt
    /// unterwegs, zwei heißen fertig. Hinter `MORE` steht, was erst beim Antippen erscheint.
    pub fn standing(&self, kind: &str, height: u64) -> String {
        let mined = kind == "mined";
        let needed = if mined { self.safe.max(self.maturity) } else { self.safe };
        let left = needed.saturating_sub(confirmations(height, self.tip));
        let level = if self.unrest { "warn" } else { "info" };
        match (height, left) {
            (0, _) if kind == "in" => return "info kommt an ✓".into(),
            (0, _) => return "info unterwegs ✓".into(),
            (_, 0) => return format!("good {}", done(kind)),
            _ => {}
        }
        let text = match (mined, self.minutes(left)) {
            (true, Some(m @ ..100)) => format!("frei in etwa {m} Min."),
            (true, Some(m)) => format!("frei in etwa {} Std. {} Min.", m / 60, m % 60),
            (true, None) if left == 1 => "frei in 1 Block".into(),
            (true, None) => format!("frei in {left} Blöcken"),
            (false, Some(m @ ..100)) => format!("fast fertig ✓ · Zwei Haken in etwa {m} Min."),
            (false, Some(m)) => format!("fast fertig ✓ · Zwei Haken in etwa {} Std. {} Min.", m / 60, m % 60),
            (false, None) if left == 1 => "fast fertig ✓ · Zwei Haken in 1 Block".into(),
            (false, None) => format!("fast fertig ✓ · Zwei Haken in {left} Blöcken"),
        };
        format!("{level} {text}")
    }

    /// Urteil über mehrere gefundene Blöcke zusammen, der neueste liegt in Höhe `newest`.
    pub fn mined(&self, newest: u64, count: u64) -> String {
        let left = self.safe.max(self.maturity).saturating_sub(confirmations(newest, self.tip));
        if count == 1 || left == 0 {
            return self.standing("mined", newest);
        }
        let text = match self.minutes(left) {
            Some(m @ ..100) => format!("noch nicht alles frei · Alles frei in etwa {m} Min."),
            Some(m) => format!("noch nicht alles frei · Alles frei in etwa {} Std. {} Min.", m / 60, m % 60),
            None if left == 1 => "noch nicht alles frei · Alles frei in 1 Block".into(),
            None => format!("noch nicht alles frei · Alles frei in {left} Blöcken"),
        };
        format!("{} {text}", if self.unrest { "warn" } else { "info" })
    }
}

/// Wie eine Zeile mit gefundenen Blöcken heißt. `view` fasst einen Tag zusammen, die Zahl steht in der Kennung
/// `mined-ANZAHL-TAG`. Swift liest sie genauso.
pub fn mined(txid: &str) -> String {
    match mined_count(txid) {
        None => tr("Gemint").into(),
        Some(1) => tr("Gemint: 1 Block").into(),
        Some(n) => trf!("Gemint: {} Blöcke", n),
    }
}

pub fn mined_count(txid: &str) -> Option<u64> {
    txid.strip_prefix("mined-")?.split('-').next()?.parse().ok()
}

/// Alles je Geminte, aus der Zeile `mined` in `view`, siehe `activity::tell`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Mined {
    pub count: u64,
    pub sum: u64,
    /// Höhe und Betrag des neuesten Blocks.
    pub newest: (u64, u64),
    /// Höhe und Betrag des nächsten, der frei wird. Höhe 0: keiner.
    next: (u64, u64),
    /// Sekunden bis dahin, 0: unbekannt, dann zählen wir in Blöcken.
    pub wait: u64,
}

impl Mined {
    pub fn parse(line: &str) -> Self {
        let mut n = line.split(' ').skip(1).map(|w| w.parse().unwrap_or(0));
        let mut next = || n.next().unwrap_or(0);
        Mined { count: next(), sum: next(), newest: (next(), next()), next: (next(), next()), wait: next() }
    }

    /// Blöcke bis zur nächsten freien Belohnung, und wie viel dann frei wird. Eine Belohnung aus Block h ist frei,
    /// sobald h + `maturity` - 1 erreicht ist.
    pub fn next(&self, height: u64, maturity: u64) -> Option<(u64, u64)> {
        let left = (self.next.0 + maturity).saturating_sub(height + 1);
        (self.next.0 > 0 && left > 0).then_some((left, self.next.1))
    }
}

/// Trennt im Urteil über eine Zahlung die Zeile in der Liste von dem, was beim Antippen dazukommt.
pub const MORE: &str = " · ";

/// Urteil über eine Zahlung, die niemand mehr zurückholt.
pub fn done(kind: &str) -> &'static str {
    match kind {
        "out" => "angekommen ✓✓",
        "self" => "fertig ✓✓",
        _ => "gehört dir ✓✓",
    }
}

/// Teilt ein Urteil in Worte, Haken und das, was erst beim Antippen erscheint.
/// Swift teilt genauso, siehe `Remark` in `app/swift/Core.swift`.
pub fn split_state(text: &str) -> (&str, &str, &str) {
    let (line, more) = text.split_once(MORE).unwrap_or((text, ""));
    let (words, checks) = line.split_at(line.find('✓').unwrap_or(line.len()));
    (words.trim_end(), checks, more)
}

/// So tief liegt eine Zahlung aus Block `height`, der Block selbst zählt mit.
pub fn confirmations(height: u64, tip: u64) -> u64 {
    (tip + 1).saturating_sub(height).max(1)
}

/// Was man über eine Zahlung wissen sollte, in ganzen Sätzen. `txid` und `level` wie in `view`.
/// Swift wählt genauso aus, siehe `Entry.about` in `app/swift/Core.swift`.
pub fn about(kind: &str, waiting: bool, txid: &str, level: Level) -> &'static str {
    match kind {
        _ if txid.starts_with("quick-") => ABOUT_INSTANT,
        _ if txid.starts_with("held-") => ABOUT_HELD,
        _ if txid.starts_with("lock-") => if level == Level::Warn { ABOUT_LEAVING } else { ABOUT_LOCKED },
        _ if txid.starts_with("lost-") => ABOUT_UNCLEAR,
        "in" if waiting => ABOUT_ARRIVING,
        _ if waiting => ABOUT_LEAVING,
        "self" => ABOUT_OWN,
        _ if level == Level::Good => ABOUT_SAFE,
        "mined" => ABOUT_MINED,
        "in" => ABOUT_RECEIVED,
        _ => ABOUT_SENT,
    }
}

/// Was nach dem Bezahlen einer Rechnung dasteht. `answer` wie von `pay`.
pub fn paid(answer: &str) -> &'static str {
    match answer {
        "paid" => PAID,
        "waits" => HELD,
        _ => SENT,
    }
}

/// Was nach dem Senden an eine Adresse dasteht, und ob das gut ist. `answer` wie von `send-now`, `send` oder `order-send`.
/// Swift wählt genauso aus, siehe `Store.sent`.
pub fn sent(answer: &str) -> (String, bool) {
    if let Some(fee) = answer.strip_prefix("vault ").and_then(|fee| fee.parse().ok()) {
        return (fill(MOVED, &[&money(fee)]), true);
    }
    let (text, good) = match answer {
        "paid" => (PAID, true),
        "waits" => (STILL, false),
        "back" => (NOT_SENT, false),
        "unclear" => (ABOUT_UNCLEAR, false),
        "unknown" => (UNKNOWN, false),
        _ => (SENT, true),
    };
    (tr(text).into(), good)
}

/// Worauf eine Zahlung ohne Block wartet.
pub fn waits_for(txid: &str) -> &'static str {
    match () {
        () if txid.starts_with("held-") => mark("wartet auf den Empfänger"),
        () if txid.starts_with("lock-") => mark("noch nicht angekommen"),
        () => mark("wartet auf den nächsten Block"),
    }
}

/// Ging sie über Marble Run?
pub fn is_quick(txid: &str) -> bool {
    ["quick-", "lost-"].iter().any(|kind| txid.starts_with(kind))
}

/// Lässt sich eine wartende Zahlung beschleunigen? Nicht, wenn sie auf den Empfänger wartet.
pub fn can_speed_up(kind: &str, waiting: bool, txid: &str) -> bool {
    waiting && kind != "in" && !is_held(txid)
}

/// Liegt die Zahlung bei einem Vermittler oder ist sie sonst in keinem Block zu erwarten?
pub fn is_held(txid: &str) -> bool {
    ["held-", "lock-"].iter().any(|kind| txid.starts_with(kind))
}

macro_rules! texts {
    ($($name:ident = $text:expr;)*) => {
        $(pub const $name: &str = $text;)*
        /// Alle Sätze mit Namen, für die Apps in Swift.
        pub const TEXTS: &[(&str, &str)] = &[$((stringify!($name), $text)),*];
    };
}

/// Hier gibt es neue Versionen. Fest eingebaut, damit niemand sie umlenken kann.
pub const SITE: &str = "https://marbles.nexus";

texts! {
    SLOGAN = "Dein Geld. Quantensicher. Ohne Bank.";
    PASSWORD = "Du brauchst es bei jeder Zahlung. Am besten sind drei oder vier zufällige Wörter. Es gilt nur auf diesem Gerät.";
    WORDS = "Sie sind dein Geld: Wer sie hat, kann alles ausgeben. Ohne sie ist bei einem Defekt alles weg. Kein Foto, keine Cloud, kein Chat.";
    CHECK_WORDS = "Schau auf deinen Zettel. So wissen wir, dass er stimmt.";
    RESTORE = "Tippe sie der Reihe nach ein, mit Leerzeichen dazwischen. Achte darauf, dass niemand zuschaut.";
    RECEIVE = "Zeig diesen Code oder schick deine Adresse. Für jede Zahlung nimmt die Wallet eine neue.";
    FEE = "Dazu kommt eine kleine Netzgebühr. Du siehst sie, bevor du sendest.";
    FINAL = "Eine Zahlung lässt sich nicht zurückholen.";
    FIRST_PAYMENT = "Erste Zahlung an diesen Kontakt von diesem Gerät: Vergleiche bitte die Adresse.";
    TOO_MUCH = "So viel ist gerade nicht verfügbar";
    SENT = "Unterwegs! Meist kommt sie in etwa einer Minute an";
    SPEEDUP = "Die Gebühr wird mindestens verdoppelt und vom Wechselgeld abgezogen.";
    SPED_UP = "Neu verschickt, mit höherer Gebühr";
    REFILL = "Damit deine Wallet weiter neue Adressen ausgeben kann.";
    REFILLED = "Adressvorrat aufgefüllt";
    CONTACTS = "Speichere Adressen unter einem Namen, dann musst du sie nicht jedes Mal kopieren. Die Liste bleibt auf diesem Gerät.";
    READY = "Deine Wallet ist fertig";
    VAULT = "Dein Guthaben auf der Blockchain. Die 24 Wörter genügen immer.";
    RUN_READY = "Bezahlen und empfangen in Sekunden.";
    RUN_EMPTY = "Lade auf, dann bezahlst du in Sekunden.";
    RUN_COMING = "Gleich kannst du damit bezahlen.";
    RUN_LEAVING = "Wird ausgezahlt.";
    RUN_REBUILD = "Das ist mehr, als du bewegst: Ein neuer Platz entsteht, bevor der alte schließt. So kannst du weiter sofort bezahlen.";
    RUN_CLOCK = "Was gerade gebunden ist";
    RUN_OFFLINE = "Gerade nicht erreichbar. Bezahlt wird solange aus dem Tresor.";
    RUN_MISSING = "Gerade nicht erreichbar. Lag hier früher Guthaben von dir, holt Marbles es zurück, sobald es geht.";
    LOAD = "Dauert etwa 10 Minuten und kostet weniger als 0,001 Marbles Netzgebühr. Lade nur auf, was du bald ausgibst: Geht dein Gerät verloren, genügen die 24 Wörter dafür nicht immer.";
    LOAD_AUTO = "Automatisch nachladen, wenn fast nichts mehr da ist";
    UNLOAD = "Dauert etwa 2 Minuten und kostet weniger als 0,001 Marbles Netzgebühr.";
    UNLOAD_PART = "Dauert etwa 15 Minuten und kostet weniger als 0,001 Marbles Netzgebühr. Bezahlen geht währenddessen weiter.";
    UNLOAD_ALONE = "Dauert etwa 3 Tage, bei vollem Netz länger. Öffne Marbles danach noch einmal.";
    COLLECT = "Dafür zahlt Marbles erst Marble Run in den Tresor aus und sendet dann alles zusammen. Das dauert etwa drei Minuten. Lass Marbles so lange offen.";
    ROOM = "Bis {} Marbles kommen in Sekunden an, über Marble Run. Größere Beträge kommen in etwa einer Minute in den Tresor.";
    NO_ROOM = "Kommt in etwa einer Minute im Tresor an. Mit aufgeladenem Marble Run geht es in Sekunden. Wer dir etwas schickt, sieht das vorher.";
    INSTANT_OPEN = "Solange Marbles offen ist, gehen kleine Beträge ohne Passwort hinaus. Größere fragen weiter danach.";
    INSTANT_LOCKED = "Einmal das Passwort eingeben, dann geht es in Sekunden.";
    INSTANT_SEARCHING = "Marbles sucht nach Guthaben von früher und holt es zurück. Alles andere geht wie gewohnt.";
    HIDDEN = "Zahlungen gehen dann über das Tor-Netz. So sieht die Gegenseite nicht, von welchem Internetanschluss sie kommen. Marbles bringt alles dafür mit.";
    NOT_INSTANT = "Sofort ging es nicht, es ist nichts bezahlt. Mit Passwort kommt die Zahlung in etwa einer Minute an.";
    BY_BLOCK = "Kommt aus dem Tresor, mit dem nächsten Block, meist in etwa einer Minute. Dazu kommt eine kleine Netzgebühr.";
    BY_BLOCK_FEE = "Kommt aus dem Tresor, mit dem nächsten Block, meist in etwa einer Minute. Netzgebühr: {} Marbles.";
    OR_VAULT = "Ist der Empfänger gerade nicht erreichbar, kommt das Geld aus dem Tresor, in etwa einer Minute. Netzgebühr dann höchstens {} Marbles.";
    OR_VAULT_ANY = "Ist der Empfänger gerade nicht erreichbar, kommt das Geld aus dem Tresor, in etwa einer Minute. Dazu kommt dann eine kleine Netzgebühr.";
    OR_NOTHING = "Ist der Empfänger gerade nicht erreichbar, wird nichts gesendet.";
    AGAIN = "An diese Adresse ist noch eine Zahlung offen. Das hier wäre eine zweite.";
    MOVED = "Sofort ging es gerade nicht. Das Geld kommt jetzt aus dem Tresor, in etwa einer Minute. Netzgebühr: {} Marbles.";
    STILL = "Noch unterwegs. Das Geld kommt an oder zurück, bitte nicht noch einmal senden.";
    NOT_SENT = "Nicht gesendet, das Geld ist zurück. Auf der Übersicht kannst du es aus dem Tresor senden.";
    RESEND = "Kommt aus dem Tresor, mit dem nächsten Block, meist in etwa einer Minute. Netzgebühr höchstens {} Marbles. Es kommt sicher nur einmal an.";
    UNKNOWN = "Die Zahlung ist noch unterwegs. Bitte nicht noch einmal senden, der Verlauf zeigt, ob sie ankam";
    FEE_NOW = "Aus dem Tresor kostet das gerade {} Marbles Netzgebühr. Noch ist nichts gesendet. Passt das, dann bestätige noch einmal.";
    RECEIVE_NOW = "An diese Adresse kommen bis {} Marbles in Sekunden an, solange Marbles offen ist. Größere Beträge kommen in etwa einer Minute in den Tresor.";
    RECEIVE_SHORT = "Diese kurze Adresse versteht auch, wer noch eine ältere Version hat. Geld kommt hier in etwa einer Minute im Tresor an.";
    RECEIVE_SWITCH = "Der Vermittler, der die Zahlungen weiterreicht, sieht, dass mehrere an dieselbe Adresse gehen. Gib deshalb jedem Kontakt eine eigene. Veröffentlichst du eine, kann er sie dir zuordnen.";
    ABOUT_LOCKED = "Der Empfänger hat das Geld noch nicht angenommen. Es kommt an oder zurück, verloren geht es nicht. Sende nicht noch einmal.";
    ABOUT_UNCLEAR = "Marbles weiß nicht, ob diese Zahlung ankam. Frag den Empfänger, bevor du noch einmal zahlst.";
    ASK_BILL = "Schneller geht es mit einer Rechnung: Hat auch der Empfänger Marble Run aufgeladen, trägt er den Betrag unter „Empfangen“ ein und schickt dir den Code.";
    BUSY = "Gerade ist viel los. Damit deine Zahlung trotzdem bald ankommt, ist die Netzgebühr höher als sonst: {} Marbles.";
    UPDATING = "Wird geladen und geprüft. Danach startet Marbles neu.";
    PAID = "Bezahlt! Das Geld ist schon angekommen";
    HELD = "Unterwegs! Der Empfänger hat Marbles gerade nicht offen. Sobald er es öffnet, ist das Geld da";
    ABOUT_HELD = "Der Empfänger hat Marbles gerade nicht offen. Ein Vermittler hebt die Zahlung so lange auf, behalten kann er sie nicht. Öffnet der Empfänger Marbles innerhalb eines Tages, ist das Geld sofort da. Sonst bekommst du es zurück. Du kannst Marbles ruhig schließen.";
    ABOUT_ARRIVING = "Die Zahlung ist angekündigt, steht aber noch nicht fest. Bis zum nächsten Block kann der Absender dasselbe Geld noch anders ausgeben. Gib noch nichts dafür heraus.";
    ABOUT_LEAVING = "Deine Zahlung ist unterwegs und kommt meist mit dem nächsten Block an. Dauert es länger, kannst du sie beschleunigen.";
    ABOUT_RECEIVED = "Das Geld ist da, und du kannst es schon ausgeben. In den ersten Minuten ließe sich eine Zahlung mit sehr viel Aufwand noch rückgängig machen. Kennst du den Absender, musst du nicht warten. Verkaufst du etwas an Fremde, warte auf zwei Haken. Bei großen Beträgen warte lieber eine Stunde.";
    ABOUT_SENT = "Das Geld ist beim Empfänger. Manche warten noch auf zwei Haken, bevor sie etwas herausgeben.";
    ABOUT_OWN = "Dieses Geld ging von dir an dich selbst. Du musst auf nichts warten.";
    ABOUT_MINED = "Frisch geminte Marbles kannst du erst nach einer Weile ausgeben. Du musst dafür nichts tun.";
    ABOUT_SAFE = "Diese Zahlung ist sicher. Nur bei großen Beträgen warte lieber, bis es 60 Bestätigungen sind.";
    ABOUT_INSTANT = "Sofort bezahlt, über Marble Run. Das Geld ist angekommen und lässt sich gleich wieder ausgeben. Hier musst du auf nichts warten.";
    BILL = "Zeig diesen Code dem, der bezahlt. Er gilt für genau eine Zahlung.";
}

/// Mindestens zwei Stellen nach dem Komma, sonst so viele wie nötig. Nie genau drei: „19,995“ lehnt `typed_amount` ab, weil
/// es auch neunzehntausend heißen könnte. Was wir zeigen, muss sich aber so eintippen lassen.
fn number(units: u64, lang: Lang) -> String {
    let (thousands, point) = lang.marks();
    let whole = (units / COIN).to_string();
    let mut text = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            text.push(thousands);
        }
        text.push(c);
    }
    let digits = format!("{:08}", units % COIN);
    text.push(point);
    let needed = digits.trim_end_matches('0').len().max(2);
    text + &digits[..if needed == 3 && units >= COIN { 4 } else { needed }]
}

/// Auf zwei Stellen abgerundet. Kleinstbeträge erscheinen nicht als 0,00.
fn rounded(units: u64) -> u64 {
    let cut = units / (COIN / 100) * (COIN / 100);
    if cut == 0 { units } else { cut }
}

/// Für Sätze aus dem Kern: Die sind deutsch, bis die Anzeige sie übersetzt.
pub(crate) fn german(units: u64) -> String {
    number(units, Lang::De)
}

/// Zum Lesen, in der Schreibweise der eingestellten Sprache.
pub fn money(units: u64) -> String {
    number(units, lang())
}

/// Wie `money`, auf zwei Stellen gekürzt.
pub fn short(units: u64) -> String {
    money(rounded(units))
}

/// Ein Betrag, wie ihn Menschen tippen, mit Komma oder Punkt. Was sich als das Tausendfache
/// lesen ließe, lehnt es ab: „1.000“ ist je nach Land eins oder tausend.
pub fn typed_amount(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let parts: Vec<&str> = text.split(['.', ',']).collect();
    if parts.len() > 2 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        return Err("Bitte ohne Trennzeichen für Tausender schreiben, zum Beispiel 1234,5".into());
    }
    let units = parse_amount(&text.replace(',', ".")).filter(|a| *a > 0);
    let units = units.ok_or("Bitte einen Betrag eingeben, zum Beispiel 1,5")?;
    if let [whole, part] = parts[..]
        && part.len() == 3
        && whole.bytes().any(|b| b != b'0')
    {
        let (large, small) = (format!("{whole}{part}"), format!("{whole},{part}0"));
        return Err(format!("„{text}“ ist nicht eindeutig. Schreib {large} oder {small}"));
    }
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_readable_and_exact() {
        assert_eq!((money(0).as_str(), money(123_456_789_000_000).as_str()), ("0,00", "1.234.567,89"));
        assert_eq!((money(150_000_001).as_str(), short(596_046_447).as_str()), ("1,50000001", "5,96"));
        assert_eq!(short(4100), "0,000041");
        assert_eq!(number(123_456_789_000_000, Lang::En), "1,234,567.89");
    }

    /// „So viel wie geht“ schreibt seinen Betrag in dasselbe Feld, in das Menschen tippen.
    #[test]
    fn every_amount_shown_can_be_typed() {
        for units in [1, 500_000, 12_500_000, COIN, 1_999_500_000, 1_999_550_000, 1_999_555_000, 2_499_999_999, 99_912_300_000] {
            for lang in [Lang::De, Lang::En] {
                assert_eq!(typed_amount(&number(units, lang)), Ok(units), "{}", number(units, lang));
            }
        }
        assert_eq!(number(1_999_500_000, Lang::De), "19,9950");
    }

    #[test]
    fn typed_amounts_are_never_a_thousand_times_too_big() {
        let coins = |n: u64| Ok(n * COIN / 10);
        for (text, wanted) in [("1,5", 15), ("1.5", 15), (" 7 ", 70), ("1000", 10_000), ("1,0000", 10), ("0,125", 1), ("1234,50", 12_345)] {
            let wanted = if text == "0,125" { Ok(COIN / 8) } else { coins(wanted) };
            assert_eq!(typed_amount(text), wanted, "{text}");
        }
        assert_eq!(typed_amount("0,001"), Ok(COIN / 1000));
        for text in ["1.000", "1,000", "12.345", "01,250"] {
            assert!(typed_amount(text).unwrap_err().contains("nicht eindeutig"), "{text}");
        }
        assert!(typed_amount("1.250").unwrap_err().ends_with("Schreib 1250 oder 1,2500"));
        for text in ["1.234,56", "1,234.56", "1.000.000"] {
            assert!(typed_amount(text).unwrap_err().contains("ohne Trennzeichen"), "{text}");
        }
        for text in ["", "0", "0,00", "-1", "1e3", "abc", "1,", ",5", "1 000", "1,123456789", ",,"] {
            assert!(typed_amount(text).unwrap_err().contains("zum Beispiel 1,5"), "{text}");
        }
    }

    #[test]
    fn hints_survive_the_way_to_the_app() {
        let mut all = Hint::amounts(5 * COIN, 1, COIN);
        all.extend([Hint::rival(12, 1), Hint::unrest(12), Hint::low(), Hint::trouble("a\nb  c"), Hint::node("x"), Hint::update("1.2.3"), Hint::urgent("1.2.3"), Hint::unsaved(), Hint::tor(), Hint::visible()]);
        for h in &all {
            let line = h.line();
            assert_eq!(line.lines().count(), 1);
            assert_eq!(Hint::parse(line.strip_prefix("hint ").unwrap()).as_ref(), Some(h));
        }
        let mut names: Vec<_> = all.iter().map(|h| h.name.as_str()).collect();
        names.sort_unstable();
        // Auch der dringende heißt `update`, daran hängt der Knopf in den Apps.
        names.dedup();
        let mut known = HINTS;
        known.sort_unstable();
        assert_eq!(names, known, "jeder Name kommt vor");
        assert!(all[3].text.ends_with("in frühestens 1 Minute.") && Hint::amounts(0, 0, 0).is_empty());
        assert_eq!(Hint::parse("neu etwas Text dazu").unwrap().level, Level::Warn);
    }

    #[test]
    fn standing_follows_the_depth() {
        let calm = Judge { tip: 1000, safe: 11, unrest: false, maturity: 100, pace: Some(60), target: 60 };
        let blocks = Judge { pace: None, ..calm };
        for (judge, kind, height, wanted) in [
            (calm, "in", 0, "info kommt an ✓"),
            (calm, "out", 0, "info unterwegs ✓"),
            (calm, "in", 1000, "info fast fertig ✓ · Zwei Haken in etwa 10 Min."),
            (calm, "in", 991, "info fast fertig ✓ · Zwei Haken in etwa 1 Min."),
            (calm, "out", 990, "good angekommen ✓✓"),
            (calm, "in", 990, "good gehört dir ✓✓"),
            (calm, "self", 990, "good fertig ✓✓"),
            (Judge { pace: Some(1), ..calm }, "in", 1000, "info fast fertig ✓ · Zwei Haken in etwa 3 Min."),
            (Judge { pace: Some(900), ..calm }, "in", 1000, "info fast fertig ✓ · Zwei Haken in etwa 2 Std. 2 Min."),
            (blocks, "in", 997, "info fast fertig ✓ · Zwei Haken in 7 Blöcken"),
            (blocks, "in", 991, "info fast fertig ✓ · Zwei Haken in 1 Block"),
            // Geminte sind erst frei, wenn man sie ausgeben kann.
            (calm, "mined", 990, "info frei in etwa 89 Min."),
            // Eine Pause der Miner macht aus hundert Blöcken keine vielen Stunden.
            (Judge { pace: Some(240), ..calm }, "mined", 990, "info frei in etwa 1 Std. 53 Min."),
            (blocks, "mined", 902, "info frei in 1 Block"),
            (calm, "mined", 901, "good gehört dir ✓✓"),
            (Judge { safe: 60, unrest: true, ..calm }, "in", 990, "warn fast fertig ✓ · Zwei Haken in etwa 49 Min."),
        ] {
            assert_eq!(judge.standing(kind, height), wanted, "{kind} {height}");
        }
    }

    #[test]
    fn a_state_splits_into_words_checks_and_the_rest() {
        assert_eq!(split_state("fast fertig ✓ · Zwei Haken in etwa 7 Min."), ("fast fertig", "✓", "Zwei Haken in etwa 7 Min."));
        assert_eq!(split_state("gehört dir ✓✓"), ("gehört dir", "✓✓", ""));
        assert_eq!(split_state("frei in etwa 89 Min."), ("frei in etwa 89 Min.", "", ""));
    }

    #[test]
    fn every_payment_has_an_explanation() {
        assert_eq!(about("in", true, "ab", Level::Warn), ABOUT_ARRIVING);
        assert_eq!(about("out", true, "ab", Level::Warn), ABOUT_LEAVING);
        assert_eq!(about("in", false, "ab", Level::Info), ABOUT_RECEIVED);
        assert_eq!(about("out", false, "ab", Level::Warn), ABOUT_SENT);
        assert_eq!(about("mined", false, "ab", Level::Info), ABOUT_MINED);
        assert_eq!(about("mined", false, "ab", Level::Good), ABOUT_SAFE);
        assert_eq!(about("self", false, "ab", Level::Good), ABOUT_OWN);
        assert_eq!(about("in", false, "quick-1-0", Level::Good), ABOUT_INSTANT);
        assert_eq!(about("out", true, "held-0", Level::Warn), ABOUT_HELD);
        assert!(can_speed_up("out", true, "ab") && !can_speed_up("out", true, "held-0"));
        assert!(!can_speed_up("in", true, "ab") && !can_speed_up("out", false, "ab"));
    }
}
