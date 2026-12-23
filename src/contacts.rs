//! Adressbuch: Namen für fremde Adressen, nur auf diesem Gerät.
//!
//! Je Zeile eine Adresse und ein Name. Die Prüfsumme in der Adresse entdeckt Schäden.

use crate::crypto::{Address, Hash};
use crate::wallet::Wallet;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 40;
const MAX_CONTACTS: usize = 1000;

pub struct Contacts {
    path: PathBuf,
    prefix: &'static str,
    all: Vec<(String, Address)>,
}

impl Contacts {
    pub fn open(path: PathBuf, prefix: &'static str) -> Result<Self, String> {
        let text = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            other => other.map_err(|e| format!("Adressbuch nicht lesbar: {e}"))?,
        };
        let read = |line: &str| {
            let (address, name) = line.split_once(' ')?;
            Some((name.to_string(), Address::decode(address, prefix)?))
        };
        let all = text.lines().map(read).collect::<Option<_>>();
        let all = all.ok_or(format!("Adressbuch beschädigt: {}", path.display()))?;
        Ok(Contacts { path, prefix, all })
    }

    pub fn list(&self) -> impl Iterator<Item = (&str, &Address)> {
        self.all.iter().map(|(name, address)| (name.as_str(), address))
    }

    /// Groß- und Kleinschreibung ist egal.
    pub fn find(&self, name: &str) -> Option<&Address> {
        self.position(name).map(|i| &self.all[i].1)
    }

    fn position(&self, name: &str) -> Option<usize> {
        let name = tidy(name).to_lowercase();
        self.all.iter().position(|(n, _)| n.to_lowercase() == name)
    }

    /// Speichert eine Adresse. Hat sie schon einen Namen, bekommt sie den neuen. Ein
    /// vergebener Name wechselt nie still die Adresse, sonst ginge Geld an die falsche.
    pub fn add(&mut self, name: &str, address: Address) -> Result<(), String> {
        let name = tidy(name);
        if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(is_hidden) {
            return Err(format!("Bitte einen Namen mit höchstens {MAX_NAME} Zeichen eingeben"));
        }
        if Address::decode(&name, self.prefix).is_some() {
            return Err("Der Name darf keine Adresse sein".into());
        }
        if self.find(&name).is_some_and(|a| *a != address) {
            return Err(format!("{name} gibt es schon mit einer anderen Adresse"));
        }
        let mut all = self.all.clone();
        all.retain(|(_, a)| *a != address);
        if all.len() >= MAX_CONTACTS {
            return Err("Das Adressbuch ist voll".into());
        }
        all.push((name, address));
        all.sort_by_key(|(n, _)| n.to_lowercase());
        self.save(all)
    }

    pub fn remove(&mut self, name: &str) -> Result<(), String> {
        let at = self.position(name).ok_or("Diesen Namen gibt es nicht")?;
        let mut all = self.all.clone();
        all.remove(at);
        self.save(all)?;
        // Wer den Kontakt neu anlegt, fängt auch mit dem Vergleichen neu an.
        let mut known = Known::open(self.path.parent().unwrap_or(Path::new("")))?;
        known.forget(name).map_err(|e| e.to_string())
    }

    fn save(&mut self, all: Vec<(String, Address)>) -> Result<(), String> {
        let text: String = all.iter().map(|(n, a)| format!("{} {n}\n", a.encode(self.prefix))).collect();
        replace(&self.path, text.as_bytes()).map_err(|e| format!("Adressbuch nicht gespeichert: {e}"))?;
        self.all = all;
        Ok(())
    }
}

/// Welche Kontakte schon einmal bezahlt wurden, versiegelt mit dem Geheimnis der Wallet.
/// Tauscht ein Schadprogramm im Adressbuch eine Adresse aus, fällt das beim nächsten
/// Bezahlen auf, denn ein passendes Siegel kann es nicht herstellen.
pub struct Known {
    path: PathBuf,
    /// Siegel und Name.
    all: Vec<(Hash, String)>,
}

impl Known {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join("contacts.known");
        let text = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            other => other.map_err(|e| format!("{}: {e}", path.display()))?,
        };
        let read = |line: &str| {
            let (seal, name) = line.split_once(' ')?;
            Some((Hash(hex::decode(seal).ok()?.try_into().ok()?), name.to_string()))
        };
        // Eine unlesbare Zeile zählt wie eine fehlende: Dann ist es wieder die erste Zahlung.
        Ok(Known { path, all: text.lines().filter_map(read).collect() })
    }

    /// Ging an diesen Namen schon einmal etwas?
    pub fn has(&self, name: &str) -> bool {
        self.all.iter().any(|(_, n)| n.to_lowercase() == name.to_lowercase())
    }

    /// `true`: An diesen Namen ging noch nie etwas.
    pub fn check(&self, wallet: &Wallet, name: &str, address: &Address) -> Result<bool, String> {
        if !self.has(name) {
            return Ok(true);
        }
        let right = wallet.seal_contact(name, address);
        if self.all.iter().any(|(seal, _)| *seal == right) {
            return Ok(false);
        }
        Err(format!(
            "ACHTUNG: {name} hat im Adressbuch eine andere Adresse als bei deiner letzten Zahlung. Nichts wurde gesendet. \
             Frag nach, ob die neue stimmt, dann lösche den Kontakt und lege ihn neu an"
        ))
    }

    pub fn add(&mut self, wallet: &Wallet, name: &str, address: &Address) -> io::Result<()> {
        self.all.push((wallet.seal_contact(name, address), name.into()));
        self.save()
    }

    fn forget(&mut self, name: &str) -> io::Result<()> {
        let before = self.all.len();
        let name = tidy(name).to_lowercase();
        self.all.retain(|(_, n)| n.to_lowercase() != name);
        if self.all.len() == before { Ok(()) } else { self.save() }
    }

    fn save(&self) -> io::Result<()> {
        let text: String = self.all.iter().map(|(seal, name)| format!("{seal} {name}\n")).collect();
        replace(&self.path, text.as_bytes())
    }
}

/// Befehle rund ums Adressbuch, für Node und leichte Wallet. `None`: gehört nicht hierher.
pub fn command(dir: &Path, prefix: &'static str, words: &[&str]) -> Option<Result<String, String>> {
    let open = || Contacts::open(dir.join("contacts.txt"), prefix);
    Some(match words {
        ["contacts"] => open().map(|c| {
            c.list().map(|(name, a)| format!("{} {name}", a.encode(prefix))).collect::<Vec<_>>().join("\n")
        }),
        ["contact", name @ ..] => open().and_then(|c| {
            c.find(&name.join(" ")).map(|a| a.encode(prefix)).ok_or("Diesen Namen gibt es nicht".into())
        }),
        ["contact-add", address, name @ ..] => Address::decode(address, prefix)
            .ok_or("ungültige Adresse".to_string())
            .and_then(|a| open()?.add(&name.join(" "), a).map(|()| "Gespeichert".into())),
        ["contact-remove", name @ ..] => {
            open().and_then(|mut c| c.remove(&name.join(" "))).map(|()| "Gelöscht".into())
        }
        _ => return None,
    })
}

/// Kontakte, an die noch nie etwas ging: Dort lohnt sich ein Blick auf die Adresse.
pub fn unpaid(dir: &Path, prefix: &'static str) -> Result<Vec<Address>, String> {
    let known = Known::open(dir)?;
    let contacts = Contacts::open(dir.join("contacts.txt"), prefix)?;
    Ok(contacts.list().filter(|(name, _)| !known.has(name)).map(|(_, a)| *a).collect())
}

/// Was jemand vor der ersten Zahlung an einen Kontakt sehen soll, solange er noch abbrechen kann. Wer
/// an die Dateien kommt, könnte die Adresse vertauscht haben.
pub fn first_time(dir: &Path, prefix: &'static str, to: &str) -> Option<String> {
    let to = Address::decode(to, prefix)?;
    if !unpaid(dir, prefix).ok()?.contains(&to) {
        return None;
    }
    let contacts = Contacts::open(dir.join("contacts.txt"), prefix).ok()?;
    let (name, _) = contacts.list().find(|(_, a)| **a == to)?;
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
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_with_their_address() {
        let dir = std::env::temp_dir().join(format!("marbles-contacts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("contacts.txt");
        let open = || Contacts::open(path.clone(), "tmarble");
        let wallet = crate::wallet::Wallet::from_seed(&[1; 32]);
        let (a, b) = (wallet.address_at(0), wallet.address_at(1));
        let mut c = open().unwrap();
        c.add("  Oma   Erna ", a).unwrap();
        c.add("bäcker", b).unwrap();
        assert!(c.add("OMA ERNA", b).unwrap_err().contains("gibt es schon"), "nie still umlenken");
        for bad in ["", "  ", "a\u{202e}b", "a\u{200b}", &"x".repeat(41), &a.encode("tmarble")] {
            assert!(c.add(bad, a).is_err(), "{bad:?}");
        }
        c.add("Bäckerei Süd", b).unwrap();
        let c = open().unwrap();
        assert_eq!(c.list().map(|(n, _)| n).collect::<Vec<_>>(), ["Bäckerei Süd", "Oma Erna"]);
        assert_eq!((c.find("oma erna"), c.find("BÄCKEREI SÜD"), c.find("bäcker")), (Some(&a), Some(&b), None));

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
