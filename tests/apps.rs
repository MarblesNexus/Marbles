//! Hält die Apps beisammen: gleiche Funktionen, gleiche Sätze, eine Version. Liest nur
//! Quelltext, deshalb läuft es überall, auch ohne Mac.

use marbles::words::TEXTS;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const LIST: &str = "app/FUNKTIONEN.md";
/// Spalten der Liste und wo die App steht.
const APPS: [(&str, &[&str]); 4] = [
    ("Mac", &["app/swift/App.swift", "app/swift/Store.swift", "app/swift/Views.swift", "app/swift/Setup.swift"]),
    ("iPhone", &["app/ios/App.swift", "app/ios/Views.swift", "app/ios/Setup.swift", "app/ios/Scan.swift", "app/ios/Vault.swift", "app/swift/Store.swift"]),
    ("Linux/Windows", &["app/desktop/src/window.rs", "app/desktop/src/core.rs"]),
    ("Terminal", &["src/tui/mod.rs", "src/tui/draw.rs"]),
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Ohne Kommentare und Tests: Dort beweist ein Wort nichts.
fn source(path: &str) -> String {
    let text = std::fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
    let code = text.split("#[cfg(test)]").next().unwrap_or_default();
    code.lines().filter(|l| !l.trim_start().starts_with("//")).map(|l| format!("{l}\n")).collect()
}

fn sources(app: usize) -> String {
    APPS[app].1.iter().map(|p| source(p)).collect()
}

fn quoted(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

/// Was an einer Zeile der Liste nicht stimmt.
fn problems(line: &str, code: &[String; 4], commands: &str) -> Vec<String> {
    let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
    let (Some(name), Some(mark), 6) = (cells.first(), cells.get(1).and_then(|m| quoted(m).first().copied()), cells.len()) else {
        return vec![format!("{line}: nicht lesbar")];
    };
    let mut found = vec![];
    for (i, cell) in cells[2..].iter().enumerate() {
        let own = quoted(cell).first().copied().unwrap_or(mark);
        let has = code[i].contains(own);
        let problem = match cell.split([':', ' ']).next().unwrap_or_default() {
            "ja" if !has => "fehlt",
            "Befehl" if i != 3 => "nur das Terminal hat Befehle",
            "Befehl" if !commands.contains(own) => "der Befehl fehlt",
            "nein" if cell.split_once(':').is_none_or(|(_, why)| why.trim().is_empty()) => "nein ohne Grund",
            "nein" if has => "ist da, steht aber als nein in der Liste",
            "ja" | "nein" | "Befehl" => continue,
            _ => "weder ja noch nein",
        };
        found.push(format!("{}: {name} (`{own}`): {problem}", APPS[i].0));
    }
    found
}

#[test]
fn every_app_has_what_the_list_says() {
    let list = std::fs::read_to_string(root().join(LIST)).unwrap();
    let code = [sources(0), sources(1), sources(2), sources(3)];
    let commands = source("src/main.rs");
    let rows: Vec<_> = list.lines().filter(|l| l.starts_with('|')).skip(2).collect();
    assert!(rows.len() >= 20);
    let all: Vec<_> = rows.iter().flat_map(|r| problems(r, &code, &commands)).collect();
    assert!(all.is_empty(), "{LIST} und Quelltext passen nicht zusammen:\n{}", all.join("\n"));

    // Der Test selbst muss Lücken auch finden.
    for (cells, why) in [
        ("ja | ja | ja | ja", 4),
        ("nein | nein: | nein: Grund | ja (`send `)", 2),
        ("Befehl | ? | ja (`send `) | Befehl", 3),
        ("nein: Grund (`send `) | ja (`send `) | ja (`send `) | ja (`send `)", 1),
    ] {
        assert_eq!(problems(&format!("| x | `gibt es nicht` | {cells} |"), &code, &commands).len(), why, "{cells}");
    }
}

/// Ein neuer Befehl im Kern fällt auf, bis jemand entscheidet, welche App ihn braucht.
#[test]
fn every_command_is_listed() {
    let mut commands = BTreeSet::new();
    for path in ["src/ledger.rs", "src/light/mod.rs", "src/contacts.rs", "src/signer.rs", "src/node.rs", "src/instant/desk.rs"] {
        for line in source(path).lines().filter(|l| l.trim_start().starts_with("[\"")) {
            commands.extend(line.split('"').nth(1).map(String::from));
        }
    }
    for line in source("app/core/src/lib.rs").lines().filter(|l| l.starts_with("            \"") && l.contains("=>")) {
        commands.extend(line.split('"').nth(1).map(String::from));
    }
    assert!(commands.len() > 35, "{commands:?}");
    let list = std::fs::read_to_string(root().join(LIST)).unwrap();
    let known: BTreeSet<_> = quoted(&list).into_iter().filter_map(|w| w.split_whitespace().next()).collect();
    let missing: Vec<_> = commands.iter().filter(|c| !known.contains(c.as_str())).collect();
    assert!(missing.is_empty(), "in {LIST} fehlen: {missing:?}");
}

/// Gemeinsame Sätze stehen nur im Kern, und jede App in Swift kennt sie alle.
#[test]
fn shared_sentences_live_in_one_place() {
    let bridge = source("app/swift/Core.swift");
    for (name, text) in TEXTS {
        assert!(bridge.contains(&format!("\"{name}\"")), "app/swift/Core.swift: {name} fehlt in Phrase");
        for (app, (title, _)) in APPS.iter().enumerate() {
            assert!(!sources(app).contains(text), "{title}: „{text}“ gehört nach src/words.rs");
        }
    }
}

fn version(manifest: &Path) -> String {
    let text = std::fs::read_to_string(manifest).unwrap();
    text.lines().find_map(|l| l.strip_prefix("version = ")).unwrap().trim_matches('"').into()
}

#[test]
fn all_apps_share_one_version() {
    let ours = version(&root().join("Cargo.toml"));
    for part in ["tor", "app/core", "app/desktop"] {
        assert_eq!(version(&root().join(part).join("Cargo.toml")), ours, "{part}");
    }
    for script in ["app/swift/build.sh", "app/ios/build.sh"] {
        let text = std::fs::read_to_string(root().join(script)).unwrap();
        assert!(text.contains(". \"$here/../version.sh\"") && text.contains("<string>$version</string>"), "{script}");
    }
}
