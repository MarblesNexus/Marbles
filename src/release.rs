//! Hinweis auf eine neue Version, weitergereicht von Node zu Node.
//!
//! Er spielt nichts auf: Übertragen wird nur eine unterschriebene Versionsnummer. Text und
//! Adresse stehen fest in der App, und ob jemand aktualisiert, entscheidet er selbst, siehe
//! `update`. Ein falscher Hinweis bliebe stehen, bis eine neue Version einen neuen Schlüssel
//! mitbringt.
//!
//! Muss es schnell gehen, folgt ein zweiter, eigens unterschriebener Hinweis: Alles unter dieser
//! Version ist gefährdet. Beide stehen für sich. Erscheint danach eine gewöhnliche neue Version,
//! bleibt es für alle dringend, die noch darunter liegen.
//!
//! Ältere Nodes kennen die Nachricht nicht und würden sich trennen. Deshalb bekommt sie nur,
//! wer danach fragt, und die Frage beantworten auch ältere harmlos: siehe `Version::ask`.

use crate::codec::{DecodeError, Reader};
use crate::crypto::{Hash, KeyPair, SCHEME_SLH_DSA_128S, key_sizes, tagged_hash, verify};
use crate::net::Message;
use crate::params::Params;
use crate::words::Hint;
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Version(pub [u16; 3]);

impl Version {
    /// Nur so geschrieben, wie wir es zeigen: `1.02.3` oder `v1.2.3` gibt es nicht.
    pub fn parse(text: &str) -> Option<Self> {
        let parts: Vec<u16> = text.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
        Some(Version(parts.try_into().ok()?)).filter(|v| v.to_string() == text)
    }

    /// Diese hier. Alle Apps haben dieselbe wie der Kern.
    pub fn own() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("geprüft im Test")
    }

    /// „Gibt es etwas Neueres als `self`?“ Für ältere Nodes ist es die Frage nach einem
    /// unbekannten Block, sie antworten mit `Leaf(None)`. Neuere tun das auch, wenn sie
    /// nichts Neueres wissen, sonst antworten sie mit `Release`. `urgent`: nur Dringendes, das ist
    /// eine eigene Frage.
    pub fn ask(self, urgent: bool) -> Message {
        let [a, b, c] = self.0.map(u64::from);
        Message::GetLeaf { tip: question(urgent), index: a << 32 | b << 16 | c }
    }

    /// Ist das so eine Frage? Dann mit der Version, die der andere schon kennt, und ob es um Dringendes geht.
    pub fn asked(tip: &Hash, index: u64) -> Option<(Self, bool)> {
        let urgent = [false, true].into_iter().find(|u| *tip == question(*u))?;
        Some((Version([32, 16, 0].map(|n| (index >> n) as u16)), urgent))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

fn question(urgent: bool) -> Hash {
    tagged_hash(if urgent { "marbles/ask-urgent-release" } else { "marbles/ask-release" }, &[])
}

/// Eine angekündigte Version. Ob die Unterschrift stimmt, weiß erst `News`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Alles unter dieser Version ist gefährdet.
    pub urgent: bool,
    signature: Vec<u8>,
}

impl Release {
    fn digest(params: &Params, version: Version, urgent: bool) -> Hash {
        let numbers: Vec<u8> = version.0.iter().flat_map(|n| n.to_le_bytes()).collect();
        // Eine gewöhnliche Unterschrift darf nie als dringende gelten.
        let tag = if urgent { "marbles/urgent-release" } else { "marbles/release" };
        tagged_hash(tag, &[&params.release_id.to_le_bytes(), &numbers])
    }

    /// `key` ist ein Schlüssel für SLH-DSA: Unterschrieben wird selten, halten muss es lange.
    pub fn sign(params: &Params, key: &KeyPair, version: Version, urgent: bool) -> Result<Self, &'static str> {
        Ok(Release { version, urgent, signature: key.sign(&Self::digest(params, version, urgent))? })
    }

    fn is_genuine(&self, params: &Params) -> bool {
        verify(SCHEME_SLH_DSA_128S, &params.release_key, &Self::digest(params, self.version, self.urgent), &self.signature)
    }

    /// Ob es dringend ist, steht nicht dabei: Das zeigt schon die Art der Nachricht oder der Name der Datei.
    pub fn encode(&self) -> Vec<u8> {
        let mut b: Vec<u8> = self.version.0.iter().flat_map(|n| n.to_le_bytes()).collect();
        b.extend(&self.signature);
        b
    }

    pub fn read(r: &mut Reader, urgent: bool) -> Result<Self, DecodeError> {
        let mut number = || Ok(u16::from_le_bytes(r.array()?));
        let version = Version([number()?, number()?, number()?]);
        let (_, len) = key_sizes(SCHEME_SLH_DSA_128S).expect("bekanntes Verfahren");
        Ok(Release { version, urgent, signature: r.bytes(len)?.to_vec() })
    }

    pub fn decode(data: &[u8], urgent: bool) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let release = Self::read(&mut r, urgent)?;
        r.finish()?;
        Ok(release)
    }

    /// Zum Weitergeben an eine Node, siehe `examples/release.rs`.
    pub fn code(&self) -> String {
        format!("{}{}", if self.urgent { URGENT } else { "" }, hex::encode(self.encode()))
    }

    pub fn from_code(text: &str) -> Option<Self> {
        let (urgent, text) = text.strip_prefix(URGENT).map_or((false, text), |rest| (true, rest));
        Self::decode(&hex::decode(text).ok()?, urgent).ok()
    }
}

const URGENT: &str = "urgent:";

/// Die neueste Version, von der wir wissen, und die neueste dringende.
pub type Newest = [Option<Release>; 2];

/// Was davon weiß jemand noch nicht, der `known` kennt?
pub fn newer(newest: &Newest, known: Version, urgent: bool) -> Option<&Release> {
    newest[usize::from(urgent)].as_ref().filter(|r| r.version > known)
}

/// Die angekündigten Versionen. Übersteht einen Neustart.
pub struct News {
    params: Params,
    dir: PathBuf,
    newest: Newest,
}

const FILES: [&str; 2] = ["release.dat", "urgent.dat"];

impl News {
    /// Eine fehlende oder unlesbare Datei schadet nicht, andere Nodes erzählen es uns wieder.
    pub fn open(params: &Params, dir: &Path) -> Self {
        let stored = |urgent| {
            let data = std::fs::read(dir.join(FILES[usize::from(urgent)])).ok()?;
            Release::decode(&data, urgent).ok().filter(|r| r.is_genuine(params))
        };
        News { params: params.clone(), dir: dir.into(), newest: [false, true].map(stored) }
    }

    /// Die neueste, die wir kennen, oder die neueste dringende.
    pub fn known(&self, urgent: bool) -> Version {
        self.newest[usize::from(urgent)].as_ref().map(|r| r.version).unwrap_or_default()
    }

    pub fn newest(&self) -> &Newest {
        &self.newest
    }

    /// Merkt sich eine neuere Version. `None`: Die Unterschrift stimmt nicht. `Some(false)`:
    /// Wir wussten es schon, dann wird auch nichts nachgerechnet.
    pub fn learn(&mut self, release: Release) -> Option<bool> {
        let at = usize::from(release.urgent);
        if release.version <= self.known(release.urgent) {
            return Some(false);
        }
        if !release.is_genuine(&self.params) {
            return None;
        }
        // Geht das Speichern schief, fragen wir nach dem nächsten Start eben noch einmal.
        let _ = std::fs::write(self.dir.join(FILES[at]), release.encode());
        self.newest[at] = Some(release);
        Some(true)
    }

    /// Nur wenn sie neuer ist als dieses Programm.
    pub fn hint(&self) -> Option<Hint> {
        let [usual, urgent] = [false, true].map(|u| self.known(u));
        let (own, newest) = (Version::own(), usual.max(urgent).to_string());
        match () {
            () if urgent > own => Some(Hint::urgent(&newest)),
            () if usual > own => Some(Hint::update(&newest)),
            () => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> KeyPair {
        KeyPair::slh_dsa(&[7; 32])
    }

    #[test]
    fn versions_are_read_strictly_and_compared_as_numbers() {
        let v = |t| Version::parse(t);
        assert!(v("0.10.0") > v("0.9.9") && v("1.0.0") > v("0.99.99"));
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1.02.3", "+1.2.3", "1.2.70000", " 1.2.3", "1.2.3-rc"] {
            assert_eq!(v(bad), None, "{bad}");
        }
        assert_eq!(Version::own().to_string(), env!("CARGO_PKG_VERSION"));
        for known in [Version::default(), Version([1, 2, 3]), Version([u16::MAX; 3])] {
            for urgent in [false, true] {
                let Message::GetLeaf { tip, index } = known.ask(urgent) else { panic!() };
                assert_eq!(Version::asked(&tip, index), Some((known, urgent)));
                assert_eq!(Version::asked(&Hash::default(), index), None);
            }
        }
    }

    #[test]
    fn only_the_right_key_is_believed() {
        let params = Params::regtest();
        let dir = std::env::temp_dir().join(format!("marbles-release-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sign = |params: &Params, key: &KeyPair, v| Release::sign(params, key, Version(v), false).unwrap();
        let real = sign(&params, &key(), [900, 0, 1]);
        assert_eq!(Release::decode(&real.encode(), false).unwrap(), real);
        assert_eq!(Release::from_code(&real.code()).unwrap(), real);
        assert!(Release::decode(&real.encode()[1..], false).is_err());

        let mut news = News::open(&params, &dir);
        assert!(news.hint().is_none() && news.known(false) == Version::default());
        let lies = [
            sign(&params, &KeyPair::slh_dsa(&[8; 32]), [900, 0, 1]),
            sign(&Params::testnet(), &key(), [900, 0, 1]),
            Release { version: Version([901, 0, 0]), ..real.clone() },
            Release { signature: vec![], ..real.clone() },
            // Aus einem gewöhnlichen Hinweis macht niemand einen dringenden.
            Release { urgent: true, ..real.clone() },
        ];
        assert!(lies.iter().all(|l| news.learn(l.clone()).is_none()) && news.hint().is_none());
        assert_eq!(news.learn(real.clone()), Some(true));
        assert_eq!(news.learn(real.clone()), Some(false));
        assert_eq!(news.learn(sign(&params, &key(), [2, 0, 0])), Some(false), "nie zurück");
        assert!(news.hint().unwrap().text.contains("900.0.1"));
        assert!(newer(news.newest(), real.version, false).is_none());

        // Nach einem Neustart noch da, mit anderem Schlüssel oder beschädigt nicht mehr.
        assert_eq!(News::open(&params, &dir).known(false), real.version);
        assert_eq!(News::open(&Params::testnet(), &dir).known(false), Version::default());
        std::fs::write(dir.join("release.dat"), &real.encode()[..100]).unwrap();
        assert_eq!(News::open(&params, &dir).known(false), Version::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Wer die Meldung schon hat, braucht keine: die eigene oder eine ältere Version.
    #[test]
    fn nobody_is_told_about_what_he_has() {
        let dir = std::env::temp_dir().join(format!("marbles-release-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let params = Params::regtest();
        let mut news = News::open(&params, &dir);
        for urgent in [false, true] {
            assert_eq!(news.learn(Release::sign(&params, &key(), Version::own(), urgent).unwrap()), Some(true));
            assert!(news.hint().is_none() && newer(news.newest(), Version::default(), urgent).is_some());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Dringend bleibt es, bis jemand aktualisiert hat, auch wenn danach etwas Gewöhnliches erscheint.
    #[test]
    fn urgent_news_stay_urgent() {
        use crate::words::Level;
        let dir = std::env::temp_dir().join(format!("marbles-release-urgent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let params = Params::regtest();
        let mut news = News::open(&params, &dir);
        let mut learn = |v, urgent| {
            let release = Release::sign(&params, &key(), Version(v), urgent).unwrap();
            assert_eq!(Release::from_code(&release.code()).unwrap(), release);
            assert_eq!(news.learn(release), Some(true));
            let hint = news.hint().unwrap();
            assert_eq!((hint.name.as_str(), news.hint()), ("update", News::open(&params, &dir).hint()));
            (hint.level, hint.text)
        };
        assert_eq!(learn([900, 0, 0], false).0, Level::Info);
        // Erst hinterher zeigt sich, wie wichtig sie war.
        assert_eq!(learn([900, 0, 0], true).0, Level::Bad);
        let (level, text) = learn([900, 0, 1], false);
        assert!(level == Level::Bad && text.contains("900.0.1"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
