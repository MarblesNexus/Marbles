//! Adressbuch: Namen für fremde Adressen, nur auf diesem Gerät.
//!
//! Je Zeile eine Adresse und ein Name. Die Prüfsumme in der Adresse entdeckt Schäden. Lange Adressen stehen in
//! eigenen Dateien: 0.7.3 hielte ihr Adressbuch sonst für beschädigt.

use crate::crypto::Hash;
use crate::mailbox::Recipient;
use crate::wallet::Wallet;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 40;
const MAX_CONTACTS: usize = 1000;
/// Kontakte und was schon bezahlt wurde, erst für kurze, dann für lange Adressen.
const LISTS: [&str; 2] = ["contacts.txt", "contacts-long.txt"];
const SEALS: [&str; 2] = ["contacts.known", "contacts-long.known"];

fn kind(to: &Recipient) -> usize {
    usize::from(to.mailbox.is_some())
}

/// Fehlt die Datei, ist sie leer.
fn read(path: &Path) -> io::Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

pub struct Contacts {
    dir: PathBuf,
    prefix: &'static str,
    all: Vec<(String, Recipient)>,
}

impl Contacts {
    pub fn open(dir: &Path, prefix: &'static str) -> Result<Self, String> {
        let mut all = vec![];
        for (i, file) in LISTS.iter().enumerate() {
            let path = dir.join(file);
            let text = read(&path).map_err(|e| format!("Adressbuch nicht lesbar: {e}"))?;
            let entry = |line: &str| {
                let (address, name) = line.split_once(' ')?;
                Some((name.to_string(), Recipient::decode(address, prefix).filter(|to| kind(to) == i)?))
            };
            let list: Option<Vec<_>> = text.lines().map(entry).collect();
            all.extend(list.ok_or(format!("Adressbuch beschädigt: {}", path.display()))?);
        }
        all.sort_by_key(|(n, _)| n.to_lowercase());
        Ok(Contacts { dir: dir.into(), prefix, all })
    }

    pub fn list(&self) -> impl Iterator<Item = (&str, &Recipient)> {
        self.all.iter().map(|(name, to)| (name.as_str(), to))
    }

    fn named(&self, name: &str) -> impl Iterator<Item = &Recipient> {
        let name = tidy(name).to_lowercase();
        self.all.iter().filter(move |(n, _)| n.to_lowercase() == name).map(|(_, to)| to)
    }

    /// Groß- und Kleinschreibung ist egal. Gab 0.7.3 inzwischen denselben Namen noch einmal, wählen wir nie selbst.
    pub fn find(&self, name: &str) -> Result<&Recipient, String> {
        let mut found = self.named(name);
        let first = found.next().ok_or("Diesen Namen gibt es nicht")?;
        if found.next().is_some() { Err(doubled(&tidy(name))) } else { Ok(first) }
    }

    /// Unter welchem Namen steht dieser Empfänger hier? Fehler, wenn sich das nicht eindeutig sagen lässt.
    pub fn name_of(&self, to: &Recipient) -> Result<Option<&str>, String> {
        if let Some((name, _)) = self.all.iter().find(|(_, own)| own == to) {
            return if self.named(name).count() > 1 { Err(doubled(name)) } else { Ok(Some(name)) };
        }
        match self.all.iter().find(|(_, own)| own.address == to.address && kind(own) == kind(to)) {
            Some((name, _)) => Err(changed(name)),
            None => Ok(None),
        }
    }

    /// Speichert eine Adresse. Hat sie schon einen Namen, bekommt sie den neuen. Ein
    /// vergebener Name wechselt nie still die Adresse, sonst ginge Geld an die falsche.
    pub fn add(&mut self, name: &str, to: Recipient) -> Result<(), String> {
        let name = tidy(name);
        if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(is_hidden) {
            return Err(format!("Bitte einen Namen mit höchstens {MAX_NAME} Zeichen eingeben"));
        }
        if Recipient::decode(&name, self.prefix).is_some() {
            return Err("Der Name darf keine Adresse sein".into());
        }
        if self.named(&name).any(|own| *own != to) {
            return Err(format!("{name} gibt es schon mit einer anderen Adresse"));
        }
        if let Some((name, _)) = self.all.iter().find(|(_, own)| *own != to && own.address == to.address) {
            return Err(changed(name));
        }
        let mut all = self.all.clone();
        all.retain(|(_, own)| *own != to);
        if all.len() >= MAX_CONTACTS {
            return Err("Das Adressbuch ist voll".into());
        }
        let kind = kind(&to);
        all.push((name, to));
        all.sort_by_key(|(n, _)| n.to_lowercase());
        self.save(all, kind)
    }

    /// Nach Namen oder nach Adresse. Eine Adresse trifft immer nur einen.
    pub fn remove(&mut self, which: &str) -> Result<(), String> {
        let to = match Recipient::decode(which, self.prefix) {
            Some(to) => to,
            None => self.find(which)?.clone(),
        };
        let at = self.all.iter().position(|(_, own)| *own == to).ok_or("Diesen Namen gibt es nicht")?;
        let mut all = self.all.clone();
        let (name, _) = all.remove(at);
        self.save(all, kind(&to))?;
        // Wer den Kontakt neu anlegt, fängt auch mit dem Vergleichen neu an.
        let is_last = self.named(&name).next().is_none();
        let mut known = Known::open(&self.dir)?;
        known.forget(&name, |i| is_last || i == kind(&to)).map_err(|e| e.to_string())
    }

    /// Schreibt nur die Datei, in der sich etwas ändert.
    fn save(&mut self, all: Vec<(String, Recipient)>, which: usize) -> Result<(), String> {
        let text: String = all.iter().filter(|(_, to)| kind(to) == which).map(|(n, to)| format!("{} {n}\n", to.encode(self.prefix))).collect();
        replace(&self.dir.join(LISTS[which]), text.as_bytes()).map_err(|e| format!("Adressbuch nicht gespeichert: {e}"))?;
        self.all = all;
        Ok(())
    }
}

fn doubled(name: &str) -> String {
    format!("{name} steht zweimal in deinen Kontakten, mit verschiedenen Adressen. Frag nach, welche stimmt, und lösche die andere")
}

/// Dieselbe Adresse, aber dahinter steht etwas anderes, etwa ein neuer Vermittler.
fn changed(name: &str) -> String {
    format!("Die lange Adresse von {name} hat sich geändert. Frag nach, ob die neue stimmt, dann lösche den Kontakt und lege ihn neu an")
}

/// Welche Kontakte schon einmal bezahlt wurden, versiegelt mit dem Geheimnis der Wallet.
/// Tauscht ein Schadprogramm im Adressbuch eine Adresse aus, fällt das beim nächsten
/// Bezahlen auf, denn ein passendes Siegel kann es nicht herstellen.
pub struct Known {
    dir: PathBuf,
    /// Siegel und Name, je Datei aus `SEALS`.
    all: [Vec<(Hash, String)>; 2],
}

impl Known {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let mut all = [vec![], vec![]];
        for (list, file) in all.iter_mut().zip(SEALS) {
            let path = dir.join(file);
            let text = read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let entry = |line: &str| {
                let (seal, name) = line.split_once(' ')?;
                Some((Hash(hex::decode(seal).ok()?.try_into().ok()?), name.to_string()))
            };
            // Eine unlesbare Zeile zählt wie eine fehlende: Dann ist es wieder die erste Zahlung.
            *list = text.lines().filter_map(entry).collect();
        }
        Ok(Known { dir: dir.into(), all })
    }

    /// Ging an diesen Namen schon einmal etwas, an welche Adresse auch immer?
    pub fn has(&self, name: &str) -> bool {
        self.all.iter().flatten().any(|(_, n)| n.to_lowercase() == name.to_lowercase())
    }

    /// `true`: An diesen Namen ging noch nie etwas.
    pub fn check(&self, wallet: &Wallet, name: &str, to: &Recipient) -> Result<bool, String> {
        if !self.has(name) {
            return Ok(true);
        }
        let right = wallet.seal_contact(name, to);
        if self.all[kind(to)].iter().any(|(seal, _)| *seal == right) {
            return Ok(false);
        }
        Err(format!(
            "ACHTUNG: {name} hat im Adressbuch eine andere Adresse als bei deiner letzten Zahlung. Nichts wurde gesendet. \
             Frag nach, ob die neue stimmt, dann lösche den Kontakt und lege ihn neu an"
        ))
    }

    pub fn add(&mut self, wallet: &Wallet, name: &str, to: &Recipient) -> io::Result<()> {
        self.all[kind(to)].push((wallet.seal_contact(name, to), name.into()));
        self.save(kind(to))
    }

    fn forget(&mut self, name: &str, from: impl Fn(usize) -> bool) -> io::Result<()> {
        let name = tidy(name).to_lowercase();
        for i in (0..SEALS.len()).filter(|i| from(*i)) {
            let before = self.all[i].len();
            self.all[i].retain(|(_, n)| n.to_lowercase() != name);
            if self.all[i].len() != before {
                self.save(i)?;
            }
        }
        Ok(())
    }

    fn save(&self, which: usize) -> io::Result<()> {
        let text: String = self.all[which].iter().map(|(seal, name)| format!("{seal} {name}\n")).collect();
        replace(&self.dir.join(SEALS[which]), text.as_bytes())
    }
}

/// Befehle rund ums Adressbuch, für Node und leichte Wallet. `None`: gehört nicht hierher.
pub fn command(dir: &Path, prefix: &'static str, words: &[&str]) -> Option<Result<String, String>> {
    let open = || Contacts::open(dir, prefix);
    Some(match words {
        ["contacts"] => open().map(|c| {
            c.list().map(|(name, a)| format!("{} {name}", a.encode(prefix))).collect::<Vec<_>>().join("\n")
        }),
        ["contact", name @ ..] => open().and_then(|c| c.find(&name.join(" ")).map(|to| to.encode(prefix))),
        ["contact-add", address, name @ ..] => Recipient::decode(address, prefix)
            .ok_or("ungültige Adresse".to_string())
            .and_then(|a| open()?.add(&name.join(" "), a).map(|()| "Gespeichert".into())),
        ["contact-remove", name @ ..] => {
            open().and_then(|mut c| c.remove(&name.join(" "))).map(|()| "Gelöscht".into())
        }
        _ => return None,
    })
}

/// Kontakte, an die noch nie etwas ging: Dort lohnt sich ein Blick auf die Adresse.
pub fn unpaid(dir: &Path, prefix: &'static str) -> Result<Vec<Recipient>, String> {
    let known = Known::open(dir)?;
    let contacts = Contacts::open(dir, prefix)?;
    Ok(contacts.list().filter(|(name, _)| !known.has(name)).map(|(_, to)| to.clone()).collect())
}

/// Was jemand vor der ersten Zahlung an einen Kontakt sehen soll, solange er noch abbrechen kann. Wer
/// an die Dateien kommt, könnte die Adresse vertauscht haben.
pub fn first_time(dir: &Path, prefix: &'static str, to: &str) -> Option<String> {
    let to = Recipient::decode(to, prefix)?;
    if !unpaid(dir, prefix).ok()?.contains(&to) {
        return None;
    }
    let contacts = Contacts::open(dir, prefix).ok()?;
    let (name, _) = contacts.list().find(|(_, own)| **own == to)?;
    Some(format!("Erste Zahlung an {name} von diesem Gerät. Vergleiche die Adresse, bevor du das Passwort eingibst: {}", to.encode(prefix)))
}

fn tidy(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Steuerzeichen und solche, die Schrift unsichtbar machen oder umdrehen.
fn is_hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Ganz oder gar nicht: Ein Absturz lässt die alte Datei stehen.
pub(crate) fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    // Am ganzen Namen, sonst teilen sich `contacts.txt` und `contacts.known` eine Datei.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    move_over(Path::new(&tmp), path)
}

/// Setzt `tmp` an die Stelle von `path`.
pub(crate) fn move_over(tmp: &Path, path: &Path) -> io::Result<()> {
    patiently(|| std::fs::rename(tmp, path))
}

/// Versucht es bis zu fünf Sekunden lang. Unter Windows lässt sich eine Datei nicht ersetzen, löschen oder beschreiben, solange
/// jemand sie liest, etwa die Wallet nebenan oder ein Virenscanner. Das dauert nur einen Augenblick, und die Node soll deshalb
/// weder anhalten noch taub werden.
pub(crate) fn patiently<T>(step: impl Fn() -> io::Result<T>) -> io::Result<T> {
    // „Zugriff verweigert“ und „wird von einem anderen Prozess verwendet“.
    let is_busy = |e: &io::Error| cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32));
    let start = std::time::Instant::now();
    loop {
        match step() {
            // Oft und kurz: Wer die Datei ständig liest, lässt nur kleine Lücken.
            Err(e) if is_busy(&e) && start.elapsed().as_secs() < 5 => std::thread::sleep(std::time::Duration::from_millis(5)),
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Own;
    use crate::mailbox::Reach;

    /// Die Node ersetzt ihr Adressbuch, während die Wallet es liest. Unter Windows scheitert das Ersetzen in diesem
    /// Augenblick, und die Node hielte deshalb an.
    #[test]
    fn a_reader_does_not_stop_the_writer() {
        let path = std::env::temp_dir().join(format!("marbles-replace-{}.txt", std::process::id()));
        replace(&path, &[0; 9_000]).unwrap();
        let is_done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !is_done.load(std::sync::atomic::Ordering::Relaxed) {
                        assert_eq!(std::fs::read(&path).map(|data| data.len()).unwrap_or(9_000), 9_000);
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                });
            }
            let failed = (0..200).filter_map(|n| replace(&path, &[n; 9_000]).err()).map(|e| e.to_string()).collect::<Vec<_>>();
            is_done.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(failed.is_empty(), "{} von 200: {}", failed.len(), failed[0]);
        });
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn names_stay_with_their_address() {
        let dir = std::env::temp_dir().join(format!("marbles-contacts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("contacts.txt");
        let open = || Contacts::open(&dir, "tmarble");
        let wallet = crate::wallet::Wallet::from_seed(&[1; 32]);
        let [a, b]: [Recipient; 2] = [0, 1].map(|i| wallet.address_at(Own::short(i)).into());
        let mut c = open().unwrap();
        c.add("  Oma   Erna ", a.clone()).unwrap();
        c.add("bäcker", b.clone()).unwrap();
        assert!(c.add("OMA ERNA", b.clone()).unwrap_err().contains("gibt es schon"), "nie still umlenken");
        for bad in ["", "  ", "a\u{202e}b", "a\u{200b}", &"x".repeat(41), &a.encode("tmarble")] {
            assert!(c.add(bad, a.clone()).is_err(), "{bad:?}");
        }
        c.add("Bäckerei Süd", b.clone()).unwrap();
        let c = open().unwrap();
        assert_eq!(c.list().map(|(n, _)| n).collect::<Vec<_>>(), ["Bäckerei Süd", "Oma Erna"]);
        assert_eq!((c.find("oma erna"), c.find("BÄCKEREI SÜD")), (Ok(&a), Ok(&b)));
        assert!(c.find("bäcker").is_err());

        // Ein vertauschtes Zeichen in der Datei fällt auf.
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replacen(&text[20..22], if &text[20..22] == "00" { "11" } else { "00" }, 1)).unwrap();
        assert!(open().is_err_and(|e| e.contains("beschädigt")));
        std::fs::write(&path, text).unwrap();
        let mut c = open().unwrap();
        c.remove("oma erna").unwrap();
        assert!(c.remove("Oma Erna").is_err());
        assert_eq!(open().unwrap().list().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 0.7.3 sieht nur ihre eigenen Dateien. Was sie dort ändert, darf hier nie still die Adresse wechseln.
    #[test]
    fn long_contacts_live_beside_the_old_ones() {
        let dir = std::env::temp_dir().join(format!("marbles-contacts-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let open = || Contacts::open(&dir, "tmarble").unwrap();
        let text = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
        let wallet = Wallet::from_seed(&[1; 32]);
        let [short, other]: [Recipient; 2] = [1, 2].map(|i| wallet.address_at(Own::short(i)).into());
        let long = |host: u8, secret: u8| Recipient {
            address: wallet.address_at(Own::long(1)),
            mailbox: Reach::new(crate::mailbox::Secret([secret; 16]), vec![[host; 32]]),
        };
        open().add("Anna", other.clone()).unwrap();
        let old = text("contacts.txt");
        open().add("Max", long(1, 1)).unwrap();
        assert_eq!(text("contacts.txt"), old, "ihre Datei bleibt lesbar");
        assert_eq!(open().list().map(|(n, _)| n).collect::<Vec<_>>(), ["Anna", "Max"]);
        assert!(open().add("max", short.clone()).unwrap_err().contains("gibt es schon"));
        Known::open(&dir).unwrap().add(&wallet, "Max", &long(1, 1)).unwrap();
        assert!(text("contacts.known").is_empty());

        // Anderer Vermittler oder anderes Geheimnis: nachfragen, auch unter neuem Namen.
        for new in [long(2, 1), long(1, 2)] {
            assert!(open().name_of(&new).unwrap_err().contains("Max"));
            assert!(open().add("Moritz", new.clone()).unwrap_err().contains("Max"));
            assert!(Known::open(&dir).unwrap().check(&wallet, "Max", &new).unwrap_err().contains("ACHTUNG"));
        }
        assert_eq!(open().name_of(&long(1, 1)), Ok(Some("Max")));
        assert_eq!(Known::open(&dir).unwrap().check(&wallet, "Max", &long(1, 1)), Ok(false));
        // Auch gegen eine kurze ausgetauscht fällt es auf.
        assert!(Known::open(&dir).unwrap().check(&wallet, "Max", &short).is_err());

        // 0.7.3 legt denselben Namen noch einmal an: Wir wählen nicht, wir fragen.
        std::fs::write(dir.join("contacts.txt"), format!("{old}{} max\n", short.encode("tmarble"))).unwrap();
        for to in [&short, &long(1, 1)] {
            assert!(open().name_of(to).unwrap_err().contains("zweimal"));
        }
        assert!(open().find("Max").is_err() && open().remove("Max").is_err());
        open().remove(&short.encode("tmarble")).unwrap();
        assert_eq!(open().name_of(&long(1, 1)), Ok(Some("Max")));
        assert_eq!(Known::open(&dir).unwrap().check(&wallet, "Max", &long(1, 1)), Ok(false), "sein Siegel ist noch da");
        open().remove("max").unwrap();
        assert!(!Known::open(&dir).unwrap().has("Max"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Zwei Dateien mit gleichem Anfang dürfen sich beim Schreiben nicht in die Quere kommen.
    #[test]
    fn files_with_similar_names_do_not_share_a_draft() {
        let dir = std::env::temp_dir().join(format!("marbles-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (list, known) = (dir.join("contacts.txt"), dir.join("contacts.known"));
        // Die eine lässt sich gerade nicht schreiben, die andere schon.
        std::fs::create_dir(dir.join("contacts.txt.tmp")).unwrap();
        assert!(replace(&list, b"a").is_err());
        replace(&known, b"b").unwrap();
        assert_eq!(std::fs::read(&known).unwrap(), b"b");
        std::fs::remove_dir(dir.join("contacts.txt.tmp")).unwrap();
        std::thread::scope(|s| {
            for (path, data) in [(&known, b"b"), (&list, b"c")] {
                s.spawn(move || {
                    for _ in 0..50 {
                        replace(path, data).unwrap();
                        assert_eq!(std::fs::read(path).unwrap(), data);
                    }
                });
            }
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
