//! Findet Texte ohne Übersetzung. Liest den Quelltext aller Apps, deshalb läuft es überall:
//!
//! - Was ein Mensch lesen kann, steht in `src/words/table.rs`, und umgekehrt nichts Unnützes.
//! - Oberflächen zeigen keinen Text, ohne ihn zu übersetzen.

use marbles::words::{Lang, TABLE, TEXTS, key};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Ein fester Text im Quelltext und was direkt davor steht. Lücken sind `{}`.
struct Literal {
    place: String,
    before: String,
    text: String,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn files(dir: &str, ending: &str) -> Vec<String> {
    let mut found = vec![];
    for entry in std::fs::read_dir(root().join(dir)).unwrap_or_else(|e| panic!("{dir}: {e}")) {
        let entry = entry.unwrap();
        let path = format!("{dir}/{}", entry.file_name().into_string().unwrap());
        if entry.file_type().unwrap().is_dir() {
            found.extend(files(&path, ending));
        } else if path.ends_with(ending) {
            found.push(path);
        }
    }
    found.sort();
    found
}

struct Scanner<'a> {
    file: &'a str,
    code: Vec<char>,
    swift: bool,
    found: Vec<Literal>,
}

impl Scanner<'_> {
    fn at(&self, i: usize, text: &str) -> bool {
        text.chars().enumerate().all(|(n, c)| self.code.get(i + n) == Some(&c))
    }

    /// Liest einen Text ab dem Anführungszeichen bei `start`, liefert die Stelle dahinter.
    fn literal(&mut self, start: usize) -> usize {
        let before: String = self.code[start.saturating_sub(24)..start].iter().collect();
        let line = self.code[..start].iter().filter(|c| **c == '\n').count() + 1;
        let slot = self.found.len();
        self.found.push(Literal { place: format!("{}:{line}", self.file), before, text: String::new() });
        let (mut i, mut text) = (start + 1, String::new());
        while self.code[i] != '"' {
            if self.swift && self.at(i, "\\(") {
                text += "{}";
                i = self.inside(i + 2);
            } else if self.code[i] == '\\' {
                match self.code[i + 1] {
                    'n' => text.push('\n'),
                    '\n' => {
                        i += 2;
                        while self.code[i].is_whitespace() {
                            i += 1;
                        }
                        continue;
                    }
                    c => text.push(c),
                }
                i += 2;
            } else {
                text.push(self.code[i]);
                i += 1;
            }
        }
        self.found[slot].text = text;
        i + 1
    }

    /// Durch die Klammer eines eingesetzten Wertes in Swift.
    fn inside(&mut self, mut i: usize) -> usize {
        let mut depth = 1;
        while depth > 0 {
            match self.code[i] {
                '"' => {
                    i = self.literal(i);
                    continue;
                }
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        i
    }

    fn run(mut self) -> Vec<Literal> {
        let mut i = 0;
        while i < self.code.len() {
            if self.at(i, "//") {
                while i < self.code.len() && self.code[i] != '\n' {
                    i += 1;
                }
            } else if self.at(i, "r#\"") {
                // Programme für die Grafikkarte.
                while !self.at(i, "\"#") {
                    i += 1;
                }
                i += 2;
            } else if self.code[i] == '\'' && self.code.get(i + 1) == Some(&'\\') {
                i += 3;
                while self.code[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if self.code[i] == '\'' && self.code.get(i + 2) == Some(&'\'') {
                i += 3;
            } else if self.code[i] == '"' {
                i = self.literal(i);
            } else {
                i += 1;
            }
        }
        self.found
    }
}

fn literals(file: &str) -> Vec<Literal> {
    let code = std::fs::read_to_string(root().join(file)).unwrap();
    // Auch ganze Dateien nur für Tests: Dort steht es mit Ausrufezeichen oben.
    let code = code.split("#[cfg(test)]").next().unwrap().split("#![cfg(test)]").next().unwrap().chars().collect();
    Scanner { file, code, swift: file.ends_with(".swift"), found: vec![] }.run()
}

/// Alles, was nur für Entwickler ist oder nirgends erscheint.
fn is_hidden(l: &Literal) -> bool {
    ["expect(", "assert!(", "system(", "kernel32"].iter().any(|w| l.before.contains(w))
}

/// Kann das ein Satz oder eine Beschriftung sein? Lieber einmal zu oft.
fn is_human(text: &str) -> bool {
    const NO: [&str; 23] = [
        "Marbles", "Marble Run", "· Marble Run", "◉ Marbles", "Touch ID", "Face ID", "English", "Deutsch", "Enter", "Esc", "Tab", "Marbles entwurf", "MRBLS", "TB", "XTASK",
        "MarblesNet", "MarblesDir", "MarblesPeers", "MarblesTab", "AppleLanguages", "CFBundleShortVersionString", "gdi generic", "basic render",
    ];
    let mut plain = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        plain += before;
        plain.push(' ');
        rest = after.split_once('}').map_or("", |(_, a)| a);
    }
    plain += rest;
    let plain = plain.trim();
    let first = plain.split(' ').next().unwrap_or_default();
    // Zeilen und Befehle zwischen App und Kern, Dateien, Bezeichner.
    const LINES: [&str; 39] = [
        "chain", "balance", "receive", "wait", "entry", "move", "unpaid", "shared", "synced", "peers", "mining", "hint", "funds", "submit", "pending", "send",
        "speedup", "create", "mine", "check-words", "check-address", "check-password", "parse-amount", "contact-add", "contact-remove", "address", "generate",
        "wort", "neuer", "neue", "warn", "info", "good", "instant-load", "instant-unload", "instant-auto", "instant", "note", "instant-receive",
    ];
    if NO.contains(&plain) || LINES.contains(&first) && !["neue Adresse", "neuer Kontakt"].contains(&plain) {
        return false;
    }
    if !plain.contains(' ') && plain.chars().any(|c| "./_-:#".contains(c)) && !plain.contains(['ä', 'ö', 'ü']) && plain != "Merkle-Root" {
        return false;
    }
    let words: Vec<&str> = plain.split(|c: char| !c.is_alphabetic()).filter(|w| w.chars().count() > 1).collect();
    words.len() > 1 || words.iter().any(|w| w.chars().any(|c| "äöüßÄÖÜ".contains(c)) || w.chars().next().is_some_and(char::is_uppercase) && w.chars().skip(1).all(char::is_lowercase) && w.len() > 2)
}

/// Texte, die trotzdem keine sind: Namen in der Oberfläche, Listen, Muster.
const NEVER_SHOWN: [&str; 19] = [
    "System32", "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec open \"$2\"",
    "jeder Zweig endet in Genesis", "Fenster von zwei", "entwurf-{}.txt", "passw0rt", "passw0rd",
    "empfänger", "wörter", "frühling", "fußball", "münchen", "qwertzuiopü", "asdfghjklöä", "über-tor",
    "nur-diese", "Marbles Marbles", "marbles-nodes.txt", "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork",
];

fn known() -> BTreeMap<String, usize> {
    TABLE.iter().enumerate().map(|(i, row)| (key(row[0]), i)).collect()
}

const DESKTOP: [&str; 4] = ["app/desktop/src/window.rs", "app/desktop/src/core.rs", "app/desktop/src/look.rs", "app/desktop/src/main.rs"];

/// Zeigen selbst an und übersetzen deshalb selbst.
fn interfaces() -> Vec<String> {
    let mut all: Vec<_> = ["src/tui/mod.rs", "src/tui/draw.rs"].into_iter().chain(DESKTOP).map(String::from).collect();
    all.extend(files("app/swift", ".swift").into_iter().chain(files("app/ios", ".swift")).filter(|f| !f.contains("/test/") && !f.ends_with("Preview.swift")));
    all
}

/// Liefern deutsche Sätze, übersetzt wird am Rand.
fn cores() -> Vec<String> {
    let skip = ["src/tui/", "src/words/"];
    files("src", ".rs").into_iter().filter(|f| !skip.iter().any(|s| f.starts_with(s))).chain(["app/core/src/lib.rs".into()]).collect()
}

fn is_translated(l: &Literal) -> bool {
    let before = l.before.trim_end();
    ["tr(", "trf!(", "mark("].iter().any(|w| before.ends_with(w) && !before.ends_with(&format!("_{w}")))
}

/// Die Stufe am Anfang mancher Urteile ist für die App.
fn without_level(text: &str) -> &str {
    ["good ", "info ", "warn ", "bad "].iter().find_map(|l| text.strip_prefix(l)).unwrap_or(text)
}

#[test]
fn the_table_is_complete_and_tidy() {
    let mut problems = vec![];
    let mut seen = BTreeSet::new();
    let gaps = |text: &str| text.split('{').skip(1).map(|p| p.split('}').next().unwrap().to_string()).collect::<Vec<_>>();
    for row in TABLE {
        for text in row {
            if text.trim().is_empty() || text.trim() != *text || text.contains('\n') {
                problems.push(format!("{row:?}: leer, mehrere Zeilen oder Leerzeichen am Rand"));
            }
        }
        if row.iter().any(|t| gaps(t) != gaps(row[0])) {
            problems.push(format!("{row:?}: verschiedene Lücken"));
        }
        if !seen.insert(key(row[0])) {
            problems.push(format!("{}: steht doppelt da", row[0]));
        }
        if row[Lang::En as usize].chars().any(|c| "äöüßÄÖÜ„".contains(c)) {
            problems.push(format!("{}: ist noch deutsch", row[1]));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn every_text_has_a_translation() {
    let known = known();
    let mut used = BTreeSet::new();
    let mut problems = BTreeSet::new();
    for file in interfaces() {
        for l in literals(&file) {
            let key = key(l.text.trim());
            if let Some(row) = known.get(&key) {
                used.insert(*row);
            }
            let hidden = is_hidden(&l) || NEVER_SHOWN.contains(&l.text.as_str());
            if is_translated(&l) {
                if !known.contains_key(&key) || l.text != l.text.trim() {
                    problems.insert(format!("{}: „{}“ fehlt in src/words/table.rs", l.place, l.text));
                }
            } else if !hidden && (is_human(&l.text) || known.get(&key).is_some_and(|r| TABLE[*r][0] != TABLE[*r][1] && l.text.contains(' '))) {
                problems.insert(format!("{}: „{}“ steht da ohne tr", l.place, l.text));
            }
        }
        // Gemeinsame Sätze in den Oberflächen aus Rust.
        let code = std::fs::read_to_string(root().join(&file)).unwrap();
        for (at, _) in code.match_indices("words::").filter(|(at, _)| code[at + 7..].starts_with(|c: char| c.is_ascii_uppercase())) {
            let name: String = code[at + 7..].chars().take_while(|c| c.is_ascii_uppercase() || *c == '_').collect();
            if TEXTS.iter().any(|(n, _)| *n == name) && !["tr(", "fill("].iter().any(|w| code[..at].ends_with(w)) {
                problems.insert(format!("{file}: words::{name} ohne tr"));
            }
        }
    }
    for file in cores() {
        for l in literals(&file).iter().filter(|l| !is_hidden(l)) {
            for line in l.text.split('\n').map(|t| without_level(t.trim())) {
                match known.get(&key(line)) {
                    Some(row) => drop(used.insert(*row)),
                    None if is_human(line) && !NEVER_SHOWN.contains(&line) => {
                        problems.insert(format!("{}: „{line}“ fehlt in src/words/table.rs", l.place));
                    }
                    None => {}
                }
            }
        }
    }
    for (i, row) in TABLE.iter().enumerate() {
        if !used.contains(&i) && row[0] != "{*}: {*}" {
            problems.insert(format!("src/words/table.rs: „{}“ braucht niemand mehr", row[0]));
        }
    }
    assert!(problems.is_empty(), "{} Stellen:\n{}", problems.len(), problems.into_iter().collect::<Vec<_>>().join("\n"));
}

/// Der Finder selbst muss Lücken auch sehen.
#[test]
fn the_search_finds_untranslated_text() {
    let scan = |code: &str, swift| Scanner { file: "x", code: code.chars().collect(), swift, found: vec![] }.run();
    let swift = scan("Text(\"Block \\(a ? \"Neue Wallet\" : tr(\"alt\")) da\") // \"nichts\"", true);
    let texts: Vec<_> = swift.iter().map(|l| (l.text.as_str(), is_translated(l))).collect();
    assert_eq!(texts, [("Block {} da", false), ("Neue Wallet", false), ("alt", true)]);
    let rust = scan("let c = '\"'; f(\"eins \\\n   zwei\\ndrei\"); tr(\"x\")", false);
    assert_eq!(rust.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["eins zwei\ndrei", "x"]);
    for text in ["Senden", "nicht da", "ungültig", "Höhe: {}", "{} Blöcke"] {
        assert!(is_human(text), "{text}");
    }
    for text in ["wallet.txt", "{} {}", "send {address} {}", "Marbles", "mined", "arrow.down"] {
        assert!(!is_human(text), "{text}");
    }
}

/// Apple zeigt diese Sätze selbst an, sie stehen deshalb in den Bauskripten.
#[test]
fn apple_asks_in_both_languages() {
    for script in ["app/swift/build.sh", "app/ios/build.sh"] {
        let text = std::fs::read_to_string(root().join(script)).unwrap();
        let asked: Vec<_> = text.match_indices("<key>NS").map(|(at, _)| text[at + 5..].split('<').next().unwrap()).filter(|k| k.ends_with("UsageDescription")).collect();
        assert!(!asked.is_empty(), "{script}");
        for name in asked {
            assert_eq!(text.matches(&format!("{name} = \"")).count(), 1, "{script}: {name} fehlt auf Deutsch");
        }
        assert!(text.contains("<string>en</string><string>de</string>") && Path::new(script).exists(), "{script}");
    }
}
