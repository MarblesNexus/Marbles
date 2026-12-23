//! Aktualisieren auf Knopfdruck. Nie von selbst: Es beginnt immer mit einem Klick.
//!
//! Auf der Webseite liegt neben den Paketen eine Liste mit ihren Prüfsummen, unterschrieben
//! mit demselben Schlüssel wie der Hinweis in `release`. Installiert wird nur, was darin
//! steht und neuer ist als dieses Programm. Die Webseite allein kann also niemandem etwas
//! unterschieben. Wer auch noch den Schlüssel hat, könnte es, sobald jemand klickt.
//!
//! Laden und Auspacken übernehmen `curl` und `tar`, die zu Windows, macOS und fast jedem Linux
//! gehören. So kommt keine weitere Bibliothek in das Programm, das den Geldschlüssel hält.

use crate::crypto::{Hash, KeyPair, SCHEME_SLH_DSA_128S, sha256, tagged_hash, verify};
use crate::params::Params;
use crate::release::Version;
use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Name der Liste neben den Paketen.
pub const LIST: &str = "update.txt";
const MAX_LIST: u64 = 100_000;
const MAX_PACKAGE: u64 = 100_000_000;

/// Die App wird beendet: Ein Download soll sie nicht aufhalten.
static STOP: AtomicBool = AtomicBool::new(false);

pub fn stop() {
    STOP.store(true, Ordering::Relaxed);
}

/// Ein Paket: Name, Endung und wo darin das Programm liegt.
#[derive(Debug, PartialEq, Eq)]
pub struct Package {
    kind: &'static str,
    ending: &'static str,
    inside: &'static str,
}

pub const PACKAGES: [Package; 5] = [
    Package { kind: "windows", ending: "zip", inside: "Marbles/Marbles.exe" },
    Package { kind: "macos", ending: "zip", inside: "Marbles.app" },
    Package { kind: "linux", ending: "tar.gz", inside: "marbles/marbles-desktop" },
    Package { kind: "terminal-linux", ending: "tar.gz", inside: "marbles" },
    Package { kind: "terminal-windows", ending: "zip", inside: "marbles.exe" },
];

impl Package {
    /// Das Paket für dieses Gerät, `None`, wo es kein fertiges gibt.
    pub fn here(terminal: bool) -> Option<&'static Self> {
        let kind = match (std::env::consts::OS, std::env::consts::ARCH, terminal) {
            ("windows", "x86_64", false) => "windows",
            ("windows", "x86_64", true) => "terminal-windows",
            ("linux", "x86_64", false) => "linux",
            ("linux", "x86_64", true) => "terminal-linux",
            ("macos", "aarch64", false) => "macos",
            _ => return None,
        };
        PACKAGES.iter().find(|p| p.kind == kind)
    }

    pub fn file(&self, version: Version) -> String {
        format!("marbles-{version}-{}.{}", self.kind, self.ending)
    }
}

/// Die unterschriebene Liste. Lesbarer Text, damit jeder sie nachprüfen kann.
#[derive(Debug, PartialEq, Eq)]
pub struct List {
    pub version: Version,
    /// Art, Größe und SHA-256 je Paket.
    packages: Vec<(String, u64, Hash)>,
}

impl List {
    fn digest(params: &Params, text: &str) -> Hash {
        tagged_hash("marbles/update", &[&params.release_id.to_le_bytes(), text.as_bytes()])
    }

    /// Liest die fertigen Pakete aus `dir` und unterschreibt ihre Prüfsummen.
    pub fn sign(params: &Params, key: &KeyPair, version: Version, dir: &Path) -> Result<String, String> {
        let mut text = format!("marbles-update {version}\n");
        for p in &PACKAGES {
            let data = std::fs::read(dir.join(p.file(version))).map_err(|e| format!("{}: {e}", p.file(version)))?;
            let _ = writeln!(text, "{} {} {}", p.kind, data.len(), hex::encode(sha256(&data).0));
        }
        let signature = key.sign(&Self::digest(params, &text))?;
        Ok(format!("{text}signature {}\n", hex::encode(signature)))
    }

    /// `None`, wenn irgendetwas nicht stimmt.
    pub fn read(params: &Params, text: &str) -> Option<Self> {
        let at = text.find("signature ")?;
        let (signed, rest) = text.split_at(at);
        let signature = hex::decode(rest.strip_prefix("signature ")?.trim_end()).ok()?;
        if !verify(SCHEME_SLH_DSA_128S, &params.release_key, &Self::digest(params, signed), &signature) {
            return None;
        }
        let mut lines = signed.lines();
        let version = Version::parse(lines.next()?.strip_prefix("marbles-update ")?)?;
        let package = |line: &str| {
            let [kind, size, sum] = line.split(' ').collect::<Vec<_>>()[..] else { return None };
            Some((kind.into(), size.parse().ok()?, Hash(hex::decode(sum).ok()?.try_into().ok()?)))
        };
        Some(List { version, packages: lines.map(package).collect::<Option<_>>()? })
    }
}

/// Ein Programm des Systems, unter Windows ohne aufblitzendes Fenster. Dort nennen wir den
/// Ordner, sonst fände es auch ein untergeschobenes neben unserem Programm.
fn tool(name: &str) -> Command {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut command = Command::new(Path::new(&root).join("System32").join(name).with_extension("exe"));
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    Command::new(name)
}

/// Der Fehler ist die letzte Zeile dessen, was es dazu sagt.
fn run(command: &mut Command) -> Result<(), String> {
    let failed = |e: io::Error| e.to_string();
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(failed)?;
    // Beide Programme melden höchstens ein paar Zeilen, die Leitung läuft davon nicht voll.
    while child.try_wait().map_err(failed)?.is_none() {
        if STOP.load(Ordering::Relaxed) {
            let _ = child.kill();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().map_err(failed)?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(why.lines().last().unwrap_or_default().trim().into())
}

/// Lädt eine Datei von der Webseite. Umleitungen folgt es nicht.
fn load(params: &Params, proxy: Option<SocketAddr>, name: &str, most: u64, to: &Path) -> Result<Vec<u8>, String> {
    let secure = params.downloads.starts_with("https:");
    let mut curl = tool("curl");
    // `-q`: keine Einstellungen des Nutzers, sie könnten etwa die Prüfung abschalten.
    curl.args(["-q", "--fail", "--silent", "--show-error", "--user-agent", "marbles", "--connect-timeout", "30", "--max-time", "900"]);
    curl.args(["--proto", if secure { "=https" } else { "=http" }, "--max-filesize", &most.to_string()]);
    if let Some(proxy) = proxy {
        curl.args(["--socks5-hostname", &proxy.to_string()]);
    } else if !secure {
        curl.args(["--noproxy", "*"]);
    }
    curl.arg("--output").arg(to).arg(format!("{}/{name}", params.downloads));
    run(&mut curl).map_err(|why| format!("Das Laden ist gescheitert: {why}"))?;
    let size = std::fs::metadata(to).map_err(|e| e.to_string())?.len();
    if size > most {
        return Err("Die Datei auf der Webseite ist zu groß".into());
    }
    std::fs::read(to).map_err(|e| e.to_string())
}

/// Was ersetzt wird: das laufende Programm, bei macOS die ganze App. Gemerkt beim ersten
/// Aufruf, nach dem Tausch nennt das System vielleicht das alte.
pub fn installed() -> Result<PathBuf, String> {
    static PROGRAM: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    PROGRAM.get_or_init(find_installed).clone()
}

fn find_installed() -> Result<PathBuf, String> {
    let program = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| e.to_string())?;
    if !cfg!(target_os = "macos") {
        return Ok(program);
    }
    let app = program.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
    // Aus dem Ordner Downloads startet macOS nur eine schreibgeschützte Kopie.
    match app {
        Some(app) if !app.components().any(|c| c.as_os_str() == "AppTranslocation") => Ok(app.into()),
        _ => Err("Zieh Marbles zuerst in den Ordner Programme und öffne es dort".into()),
    }
}

/// Name neben dem Programm, für das Alte und für das, was wir gerade auspacken.
fn beside(target: &Path, ending: &str) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    target.with_file_name(format!(".{name}.{ending}"))
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(_) => Ok(()),
    }
}

/// Beim Start: räumt nach dem letzten Mal auf und merkt sich `installed`. Windows gibt das alte Programm erst frei, wenn es beendet ist.
pub fn tidy() {
    if let Ok(target) = installed() {
        let _ = remove(&beside(&target, "alt"));
    }
}

/// Setzt `new` an die Stelle von `target`. Geht es schief, bleibt das Alte.
fn swap(new: &Path, target: &Path) -> io::Result<()> {
    // Eine einzelne Datei ersetzen Linux und macOS in einem Schritt, auch wenn sie läuft.
    if cfg!(unix) && target.is_file() {
        return std::fs::rename(new, target);
    }
    let old = beside(target, "alt");
    remove(&old)?;
    std::fs::rename(target, &old)?;
    if let Err(e) = std::fs::rename(new, target) {
        std::fs::rename(&old, target)?;
        return Err(e);
    }
    let _ = remove(&old);
    Ok(())
}

/// Lädt die neueste Version, prüft sie und setzt sie an die Stelle von `target`. Danach muss
/// das Programm neu starten.
pub fn install(params: &Params, proxy: Option<SocketAddr>, package: &Package, target: &Path) -> Result<Version, String> {
    // Ein eigener Ordner daneben: Nur im selben Laufwerk ist der Tausch ein einziger Schritt.
    let work = beside(target, "neu");
    let no_access = |e: io::Error| format!("Marbles darf seinen Ordner nicht ändern: {e}");
    remove(&work).map_err(no_access)?;
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        let mut own = builder;
        std::os::unix::fs::DirBuilderExt::mode(&mut own, 0o700);
        own
    };
    builder.create(&work).map_err(no_access)?;
    let done = fetch(params, proxy, package, &work).and_then(|(version, new)| {
        swap(&new, target).map_err(no_access)?;
        Ok(version)
    });
    let _ = remove(&work);
    done
}

fn fetch(params: &Params, proxy: Option<SocketAddr>, package: &Package, work: &Path) -> Result<(Version, PathBuf), String> {
    let list = load(params, proxy, LIST, MAX_LIST, &work.join(LIST))?;
    let list = std::str::from_utf8(&list).ok().and_then(|text| List::read(params, text));
    let list = list.ok_or("Die Unterschrift stimmt nicht. Es wurde nichts verändert")?;
    if list.version <= Version::own() {
        return Err("Du hast schon die neueste Version".into());
    }
    let (_, size, sum) = list.packages.iter().find(|(kind, ..)| kind == package.kind).ok_or("Für dieses Gerät gibt es kein fertiges Paket")?;
    if *size > MAX_PACKAGE {
        return Err("Die Datei auf der Webseite ist zu groß".into());
    }
    let packed = work.join(package.file(list.version));
    let data = load(params, proxy, &package.file(list.version), *size, &packed)?;
    if data.len() as u64 != *size || sha256(&data) != *sum {
        return Err("Die geladene Datei ist nicht die unterschriebene. Es wurde nichts verändert".into());
    }
    let out = work.join("inhalt");
    std::fs::create_dir(&out).map_err(|e| e.to_string())?;
    let mut unpack;
    if cfg!(target_os = "macos") && package.ending == "zip" {
        unpack = tool("ditto");
        unpack.args(["-x", "-k"]).arg(&packed).arg(&out);
    } else {
        unpack = tool("tar");
        unpack.arg("-xf").arg(&packed).arg("-C").arg(&out);
    }
    run(&mut unpack).map_err(|why| format!("Das Auspacken ist gescheitert: {why}"))?;
    let new = out.join(package.inside);
    let program = if new.is_dir() { new.join("Contents/MacOS/Marbles") } else { new.clone() };
    // Erst sicher auf der Platte, dann der Tausch.
    File::options().append(true).open(&program).and_then(|f| f.sync_all()).map_err(|e| format!("{}: {e}", package.inside))?;
    Ok((list.version, new))
}

/// Startet das neue Programm mit denselben Optionen, wenn das alte alles gespeichert hat.
/// Windows kann ein Programm nicht ersetzen: Im Terminal wartet dort das alte auf das neue.
pub fn restart(terminal: bool) -> io::Result<()> {
    let mut command = Command::new(installed().map_err(io::Error::other)?);
    command.args(std::env::args_os().skip(1));
    #[cfg(unix)]
    {
        let _ = terminal;
        Err(std::os::unix::process::CommandExt::exec(&mut command))
    }
    #[cfg(not(unix))]
    command.spawn().and_then(|mut new| if terminal { new.wait().map(drop) } else { Ok(()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows und macOS tauschen in zwei Schritten. Fehlt das Neue, kommt das Alte zurück.
    #[test]
    fn a_failed_swap_brings_the_old_one_back() {
        let dir = std::env::temp_dir().join(format!("marbles-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for folder in [false, true] {
            let (target, new) = (dir.join("Marbles.app"), dir.join("neu"));
            let make = |at: &Path, text: &str| {
                std::fs::create_dir_all(if folder { at } else { &dir }).unwrap();
                std::fs::write(if folder { at.join("x") } else { at.into() }, text).unwrap();
            };
            let read = || std::fs::read_to_string(if folder { target.join("x") } else { target.clone() }).unwrap();
            make(&target, "alt");
            assert!(swap(&new, &target).is_err());
            assert_eq!(read(), "alt");
            make(&new, "neu");
            // Ein Rest vom letzten Mal stört nicht.
            std::fs::write(beside(&target, "alt"), "").unwrap();
            swap(&new, &target).unwrap();
            assert_eq!(read(), "neu");
            assert!(!new.exists());
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn every_system_has_its_own_package() {
        let names: std::collections::BTreeSet<_> = PACKAGES.iter().map(|p| p.file(Version([1, 2, 3]))).collect();
        assert_eq!(names.len(), PACKAGES.len());
        assert!(names.contains("marbles-1.2.3-terminal-linux.tar.gz"));
    }
}
