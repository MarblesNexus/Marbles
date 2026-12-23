//! Sprachen. Der Kern, die Node und alle Zeilen zwischen ihnen und den Apps sind deutsch,
//! übersetzt wird erst direkt vor der Anzeige. So versteht eine App auch eine Node, die mit
//! anderer Sprache läuft, und beide Sprachen stehen nebeneinander an einer Stelle: `table`.
//!
//! - `tr` und `trf!` für Texte, die im Quelltext einer Oberfläche stehen
//! - `say` für fertige Sätze aus dem Kern, `reply` für ganze Antworten
//!
//! Ein fehlender Text erscheint auf Deutsch, `tests/words.rs` findet ihn vorher.

use super::table::TABLE;
use std::collections::HashMap;
use std::fmt::Display;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// Die Nummer ist die Spalte in `TABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    De,
    En,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::De, Lang::En];

    pub fn code(self) -> &'static str {
        ["de", "en"][self as usize]
    }

    /// Name in der Sprache selbst, damit man ihn auch in der falschen findet.
    pub fn name(self) -> &'static str {
        ["Deutsch", "English"][self as usize]
    }

    /// Aus `de`, `de-AT` oder `de_DE.UTF-8`. Was es nicht gibt, wird Englisch.
    pub fn of(tag: &str) -> Self {
        let code = tag.split(['-', '_', '.', '@']).next().unwrap_or_default().to_lowercase();
        Self::ALL.into_iter().find(|l| l.code() == code).unwrap_or(Lang::En)
    }

    /// Wohin der Umschalter führt.
    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    /// Trennzeichen für Tausender und Nachkommastellen.
    pub(super) fn marks(self) -> (char, char) {
        match self {
            Lang::De => ('.', ','),
            Lang::En => (',', '.'),
        }
    }
}

/// Deutsch, bis eine Oberfläche `start` oder `set` aufruft.
#[cfg(not(test))]
static NOW: AtomicU8 = AtomicU8::new(0);
// Tests laufen nebeneinander, jeder in seiner Sprache.
#[cfg(test)]
thread_local!(static NOW: AtomicU8 = const { AtomicU8::new(0) });

pub fn lang() -> Lang {
    #[cfg(not(test))]
    let now = NOW.load(Ordering::Relaxed);
    #[cfg(test)]
    let now = NOW.with(|n| n.load(Ordering::Relaxed));
    Lang::ALL[usize::from(now)]
}

pub fn set(lang: Lang) {
    #[cfg(not(test))]
    NOW.store(lang as u8, Ordering::Relaxed);
    #[cfg(test)]
    NOW.with(|n| n.store(lang as u8, Ordering::Relaxed));
}

/// Hier merkt sich ein Datenordner die Wahl des Nutzers.
const FILE: &str = "language.txt";

/// Beim Programmstart: die gemerkte Wahl, sonst die Sprache des Geräts.
pub fn start(dir: &Path) {
    let chosen = std::fs::read_to_string(dir.join(FILE)).ok();
    let chosen = chosen.as_deref().map(str::trim).filter(|c| Lang::ALL.iter().any(|l| l.code() == *c));
    set(chosen.map_or_else(device, Lang::of));
}

/// Der Nutzer hat umgeschaltet. Lässt es sich nicht merken, gilt es bis zum Ende.
pub fn choose(dir: &Path, lang: Lang) {
    set(lang);
    let _ = std::fs::write(dir.join(FILE), lang.code());
}

/// Die Sprache des Geräts.
#[cfg(windows)]
pub fn device() -> Lang {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    const GERMAN: u16 = 0x07;
    // SAFETY: braucht nichts und liefert nur eine Zahl. Die unteren 10 Bit sind die Sprache.
    if unsafe { GetUserDefaultUILanguage() } & 0x3ff == GERMAN { Lang::De } else { Lang::En }
}

#[cfg(not(windows))]
pub fn device() -> Lang {
    from_env(|name| std::env::var(name).ok())
}

/// Die erste gesetzte Angabe gilt, wie bei anderen Programmen.
#[cfg_attr(windows, allow(dead_code))]
fn from_env(read: impl Fn(&str) -> Option<String>) -> Lang {
    let found = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|n| read(n)).find(|v| !v.is_empty());
    Lang::of(&found.unwrap_or_default())
}

// -- Texte im Quelltext ------------------------------------------------------

/// Merkt einen Text zum Übersetzen vor, wo `tr` noch nicht geht, etwa in Konstanten.
pub const fn mark(text: &'static str) -> &'static str {
    text
}

/// Der Text in der eingestellten Sprache.
pub fn tr(text: &'static str) -> &'static str {
    find(text, lang()).unwrap_or(text)
}

/// Wie `tr` für die Apps in Swift: Lücken bleiben als `{}` stehen.
pub fn template(text: &str) -> String {
    find(text, lang()).map_or_else(|| say(text), key)
}

/// Wie `tr`, setzt aber `parts` der Reihe nach in die Lücken ein, siehe `trf!`.
pub fn fill(text: &'static str, parts: &[&dyn Display]) -> String {
    let mut out = String::new();
    let mut parts = parts.iter();
    let mut rest = tr(text);
    while let Some((before, after)) = rest.split_once('{') {
        let Some((_, after)) = after.split_once('}') else { break };
        out += before;
        out += &parts.next().map(|p| p.to_string()).unwrap_or_default();
        rest = after;
    }
    out + rest
}

/// Wie `format!`, nur übersetzt. Lücken sind immer `{}`.
#[macro_export]
macro_rules! trf {
    ($text:literal $(, $part:expr)* $(,)?) => { $crate::words::fill($text, &[$(&$part),*]) };
}

// -- Fertige Sätze aus dem Kern ----------------------------------------------

/// Schlüssel einer Zeile in `TABLE`: Jede Art von Lücke gilt gleich viel.
pub fn key(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        let Some((_, after)) = after.split_once('}') else { break };
        out += before;
        // Zwei Lücken nebeneinander lassen sich im fertigen Satz nicht unterscheiden.
        if !(before.is_empty() && out.ends_with("{}")) {
            out += "{}";
        }
        rest = after;
    }
    out + rest
}

fn find(text: &str, lang: Lang) -> Option<&'static str> {
    static INDEX: OnceLock<HashMap<String, usize>> = OnceLock::new();
    let index = INDEX.get_or_init(|| TABLE.iter().enumerate().map(|(i, row)| (key(row[0]), i)).collect());
    let row = index.get(text).or_else(|| index.get(&key(text)).filter(|_| text.contains('{')))?;
    Some(TABLE[*row][lang as usize])
}

/// Was in einer Lücke steht.
#[derive(Clone, Copy, PartialEq)]
enum Gap {
    /// `{}`: Name, Zahl, Kennung. Bleibt, wie es ist.
    Raw,
    /// `{*}`: selbst ein Text aus der Tabelle.
    Text,
    /// `{#}`: ein Betrag in deutscher Schreibweise.
    Amount,
}

struct Pattern {
    row: usize,
    /// Fester Text vor, zwischen und nach den Lücken, immer einer mehr als `gaps`.
    fixed: Vec<&'static str>,
    gaps: Vec<Gap>,
}

/// Zeilen mit Lücken, die genaueste zuerst.
fn patterns() -> &'static [Pattern] {
    static ALL: OnceLock<Vec<Pattern>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut all: Vec<_> = TABLE
            .iter()
            .enumerate()
            .filter(|(_, row)| row[0].contains('{'))
            .map(|(row, texts)| {
                let mut pieces = texts[0].split('{');
                let mut p = Pattern { row, fixed: vec![pieces.next().unwrap_or_default()], gaps: vec![] };
                for piece in pieces {
                    let (gap, after) = piece.split_once('}').expect("Lücke ohne Ende");
                    p.gaps.push(match gap {
                        "*" => Gap::Text,
                        "#" => Gap::Amount,
                        _ => Gap::Raw,
                    });
                    p.fixed.push(after);
                }
                p
            })
            .collect();
        all.sort_by_key(|p| std::cmp::Reverse(p.fixed.iter().map(|f| f.len()).sum::<usize>()));
        all
    })
}

impl Pattern {
    /// Was im Text in den Lücken steht, wenn er passt.
    fn read<'a>(&self, text: &'a str) -> Option<Vec<&'a str>> {
        let mut rest = text.strip_prefix(self.fixed[0])?;
        let mut found = vec![];
        for (i, fixed) in self.fixed[1..].iter().enumerate() {
            let last = i + 2 == self.fixed.len();
            let end = if last { rest.len().checked_sub(fixed.len()).filter(|_| rest.ends_with(fixed))? } else { rest.find(fixed)? };
            found.push(&rest[..end]);
            rest = &rest[end + fixed.len()..];
        }
        let amounts = self.gaps.iter().zip(&found).filter(|(g, _)| **g == Gap::Amount);
        amounts.into_iter().all(|(_, f)| !f.is_empty() && f.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',')).then_some(found)
    }

    fn write(&self, found: &[&str], lang: Lang, depth: u8) -> String {
        let mut pieces = TABLE[self.row][lang as usize].split('{');
        let mut out = pieces.next().unwrap_or_default().to_string();
        for ((piece, gap), text) in pieces.zip(&self.gaps).zip(found) {
            match gap {
                Gap::Raw => out += text,
                Gap::Text => {
                    let done = sentence(text, lang, depth + 1);
                    // Danach kommt eine Spalte, sie soll bleiben, wo sie war.
                    let width = if piece.contains("}  ") { text.chars().count() } else { 0 };
                    out += &format!("{done:<width$}");
                }
                Gap::Amount => out += &amount(text, lang),
            }
            out += piece.split_once('}').map_or("", |(_, after)| after);
        }
        out
    }
}

fn amount(text: &str, lang: Lang) -> String {
    let (thousands, point) = lang.marks();
    text.chars().map(|c| if c == '.' { thousands } else if c == ',' { point } else { c }).collect()
}

/// Eine Zeile. Leerzeichen am Ende halten Spalten gerade, sie gleichen die Länge aus.
fn sentence(text: &str, lang: Lang, depth: u8) -> String {
    let core = text.trim();
    if core.is_empty() || depth > 4 {
        return text.into();
    }
    let done = match find(core, lang) {
        Some(found) if !core.contains('{') => found.to_string(),
        _ => match patterns().iter().find_map(|p| Some((p, p.read(core)?))) {
            Some((p, found)) => p.write(&found, lang, depth),
            None => return text.into(),
        },
    };
    let start = &text[..text.len() - text.trim_start().len()];
    let end = text.len() - text.trim_end().len();
    if end == 0 {
        return format!("{start}{done}");
    }
    let width = core.chars().count() + end;
    format!("{start}{done:<width$}{}", if done.chars().count() >= width { " " } else { "" })
}

/// Ein fertiger Satz des Kerns in der eingestellten Sprache. Unbekanntes bleibt stehen.
pub fn say(text: &str) -> String {
    match lang() {
        Lang::De => text.into(),
        lang => text.split('\n').map(|line| sentence(line, lang, 0)).collect::<Vec<_>>().join("\n"),
    }
}

/// Antwort auf einen Befehl. Adressen und Namen darin sind keine Sätze.
pub fn reply(command: &str, answer: Result<String, String>) -> Result<String, String> {
    match (command, answer) {
        (_, Err(why)) => Err(say(&why)),
        (_, Ok(text)) if lang() == Lang::De => Ok(text),
        ("view", Ok(text)) => Ok(text.lines().map(view_line).collect::<Vec<_>>().join("\n")),
        ("address" | "contacts" | "shared-key" | "new-words", ok) => ok,
        (_, Ok(text)) => Ok(say(&text)),
    }
}

/// In `view` ist nur das Ende mancher Zeilen für Menschen.
fn view_line(line: &str) -> String {
    let words = match line.split(' ').next() {
        Some("hint") => 3,
        Some("wait") => 6,
        Some("says" | "clock") => 1,
        Some("note" | "order" | "next") => 3,
        Some("entry") => 8,
        _ => return line.into(),
    };
    match line.match_indices(' ').nth(words - 1) {
        Some((at, _)) => format!("{} {}", &line[..at], say(&line[at + 1..])),
        None => line.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{money, short};
    use super::*;

    fn english(text: &str) -> String {
        sentence(text, Lang::En, 0)
    }

    #[test]
    fn devices_get_their_language() {
        for (tag, lang) in [("de_DE.UTF-8", Lang::De), ("de", Lang::De), ("de-AT", Lang::De), ("DE", Lang::De), ("en_US.UTF-8", Lang::En), ("fr-FR", Lang::En), ("den", Lang::En), ("C", Lang::En), ("", Lang::En)] {
            assert_eq!(Lang::of(tag), lang, "{tag}");
        }
        let env = |set: &'static [(&str, &str)]| from_env(move |n| set.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string()));
        assert_eq!(env(&[("LANG", "de_DE.UTF-8")]), Lang::De);
        assert_eq!(env(&[("LANG", "de_DE.UTF-8"), ("LC_ALL", "en_GB")]), Lang::En);
        assert_eq!(env(&[("LANG", "de_DE.UTF-8"), ("LC_ALL", "")]), Lang::De);
        assert_eq!(env(&[]), Lang::En);
    }

    #[test]
    fn sentences_from_the_core_become_english() {
        for (german, wanted) in [
            ("Passwort falsch", "Wrong password"),
            ("fast fertig ✓ · Zwei Haken in etwa 7 Min.", "almost done ✓ · Two check marks in about 7 min"),
            // Beträge wechseln die Schreibweise, Unbekanntes wie Pfade bleibt.
            ("1.234,5 Marbles sind frisch gemint und werden später frei.", "1,234.5 Marbles are freshly mined and will unlock later."),
            ("/a/b c/wallet.txt: Passwort falsch", "/a/b c/wallet.txt: Wrong password"),
            ("ganz neuer Satz: mit Rest", "ganz neuer Satz: mit Rest"),
        ] {
            assert_eq!(english(german), wanted);
        }
        // Ein Name bleibt ein Name, auch wenn er wie ein Knopf heißt.
        let warning = "Senden gibt es schon mit einer anderen Adresse";
        assert!(english(warning).starts_with("Senden "), "{}", english(warning));
    }

    #[test]
    fn the_choice_is_remembered() {
        let dir = std::env::temp_dir().join(format!("marbles-lang-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for lang in [Lang::En, Lang::De] {
            choose(&dir, lang);
            set(lang.next());
            start(&dir);
            assert_eq!(self::lang(), lang);
        }
        std::fs::write(dir.join(FILE), "klingonisch").unwrap();
        start(&dir);
        assert_eq!(self::lang(), device());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_sentences_in_an_answer_change() {
        set(Lang::En);
        let view = "chain 5 7\nreceive tmarble1x\nhint warn low Der Adressvorrat wird knapp.\nwait out 5 1 id info unterwegs ✓\nentry in 3 4 5 0 id good gehört dir ✓✓\nmove self 3 4 5 0 id";
        let wanted = "chain 5 7\nreceive tmarble1x\nhint warn low The address supply is running low.\nwait out 5 1 id info on its way ✓\nentry in 3 4 5 0 id good yours ✓✓\nmove self 3 4 5 0 id";
        assert_eq!(reply("view", Ok(view.into())).unwrap(), wanted);
        assert_eq!(reply("contacts", Ok("tmarble1x Senden".into())).unwrap(), "tmarble1x Senden");
        assert_eq!(reply("contacts", Err("Passwort falsch".into())).unwrap_err(), "Wrong password");
        assert_eq!(fill("Mit {} Nodes verbunden", &[&3]), "Connected to 3 nodes");
        assert_eq!((money(150_000_001).as_str(), short(123_456_789_000_000).as_str()), ("1.50000001", "1,234,567.89"));
    }

    #[test]
    fn columns_stay_straight() {
        let line = |kind: &str| english(&format!("{kind}  {:>12}  {:>6} Blöcke  gut bestätigt", 5, 7));
        let (a, b) = (line("gemint "), line("Zahlung"));
        assert_eq!(a.find('5'), b.find('5'), "{a}\n{b}");
        assert!(a.starts_with("mined ") && a.ends_with("well confirmed"), "{a}");
    }
}
