//! Verbindungen nach außen. Alles läuft durch `Links::dial`: Mit Proxy verlässt nichts
//! das Heimnetz an ihm vorbei, auch keine Namensauflösung. Antwortet er nicht, gibt es
//! keine Verbindung, nie ersatzweise eine direkte. Dasselbe gilt für `Cover`, unser eigenes Tor.

use crate::net::{is_public, network_group};
use crate::params::Params;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Hier lauscht Tor üblicherweise.
pub const TOR: SocketAddr = SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 9050);
const DIRECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Tor baut erst einen Weg durch drei Rechner, zu einer Onion-Adresse durch sechs.
const PROXY_TIMEOUT: Duration = Duration::from_secs(60);
/// So lange wartet eine Verbindung, bis unser eigenes Tor gestartet ist.
const START_TIMEOUT: Duration = Duration::from_secs(20);
const NO_TOR: &str = "Tor antwortet nicht";
/// So oft rufen wir uns selbst an, bevor ein Port als geschlossen gilt.
const REACH_TRIES: usize = 3;
/// So viele Adressen eines Namens probieren wir.
const MAX_ADDRESSES: usize = 4;

/// Wohin eine Verbindung geht.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    Ip(SocketAddr),
    /// Domain oder Onion-Adresse, klein geschrieben.
    Name(String, u16),
}

impl Target {
    /// Liest `HOST`, `HOST:PORT`, `IP` oder `[IPv6]:PORT`.
    pub fn parse(text: &str, default_port: u16) -> Result<Self, String> {
        if let Ok(addr) = text.parse() {
            return Ok(Target::Ip(addr));
        }
        if let Ok(ip) = text.trim_start_matches('[').trim_end_matches(']').parse() {
            return Ok(Target::Ip(SocketAddr::new(ip, default_port)));
        }
        let bad = || format!("„{text}“ ist keine Adresse einer Node");
        let (name, port) = match text.split_once(':') {
            Some((name, port)) => (name, port.parse().map_err(|_| bad())?),
            None => (text, default_port),
        };
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        let label = |l: &str| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        // Ein Wort ohne Punkt ist eher ein Tippfehler in einer Option als ein Rechner.
        let known = name == "localhost" || name.contains('.');
        if port == 0 || !known || name.len() > 253 || !name.split('.').all(label) {
            return Err(bad());
        }
        // Vertippte IP-Adressen soll kein Namensdienst zu sehen bekommen.
        if name.split('.').next_back().is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit())) {
            return Err(bad());
        }
        if name.strip_suffix(".onion").is_some_and(|n| n.rsplit('.').next().is_none_or(|n| n.len() != 56)) {
            return Err(format!("„{text}“ ist keine vollständige Onion-Adresse"));
        }
        Ok(Target::Name(name, port))
    }

    pub fn is_onion(&self) -> bool {
        matches!(self, Target::Name(name, _) if name.ends_with(".onion"))
    }

    /// Wer viele Ziele in derselben Gruppe hat, soll nicht alle Verbindungen stellen.
    pub fn group(&self) -> Vec<u8> {
        match self {
            Target::Ip(addr) => network_group(addr.ip()),
            Target::Name(name, _) => name.as_bytes().to_vec(),
        }
    }

    /// Eigenes Netz, das eine Verbindung dorthin nicht verlässt.
    pub fn is_home(&self) -> bool {
        matches!(self, Target::Ip(addr) if !is_public(addr.ip().to_canonical()))
    }
}

impl From<SocketAddr> for Target {
    fn from(addr: SocketAddr) -> Self {
        Target::Ip(addr)
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Target::Ip(addr) => addr.fmt(f),
            Target::Name(name, port) => write!(f, "{name}:{port}"),
        }
    }
}

/// Bringt eine Liste in zufällige Reihenfolge, damit nicht alle dieselbe Node belasten.
pub fn shuffle<T>(list: &mut [T]) {
    let mut random = vec![0; 8 * list.len()];
    if getrandom::fill(&mut random).is_ok() {
        let mut keys = random.chunks(8);
        list.sort_by_cached_key(|_| keys.next().map(<[u8]>::to_vec));
    }
}

/// Ein SOCKS5-Proxy, bei unserem eigenen Tor mit Kennwort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub addr: SocketAddr,
    pub key: Option<String>,
}

/// Wie es gerade nach draußen geht.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Way {
    /// Der Nutzer hat das Verbergen ausgeschaltet.
    Direct,
    Through(Proxy),
    /// Verbergen ist an, aber noch kommt nichts durch. Nie ein Grund für `Direct`.
    NotYet,
}

impl fmt::Display for Way {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Way::Direct => f.write_str("direct"),
            Way::Through(Proxy { addr, key }) => write!(f, "through {addr} {}", key.as_deref().unwrap_or_default()),
            Way::NotYet => f.write_str("wait"),
        }
    }
}

impl Way {
    /// Aus der Antwort einer Node auf `tor`. Unverständliches ist nie eine Erlaubnis.
    pub fn read(reply: &Result<String, String>) -> Self {
        let words: Vec<_> = reply.as_deref().unwrap_or_default().split(' ').collect();
        match words[..] {
            ["direct"] => Way::Direct,
            ["through", addr, key] if !key.is_empty() => {
                addr.parse().map_or(Way::NotYet, |addr| Way::Through(Proxy { addr, key: Some(key.into()) }))
            }
            _ => Way::NotYet,
        }
    }
}

/// Fragt bei jeder Verbindung neu, wie es nach draußen geht: Der Nutzer kann umschalten, und
/// unser Tor kann neu gestartet sein.
#[derive(Clone)]
pub struct Cover(Arc<dyn Fn() -> Way + Send + Sync>);

impl Cover {
    pub fn new(way: impl Fn() -> Way + Send + Sync + 'static) -> Self {
        Cover(Arc::new(way))
    }

    fn wait(&self) -> Way {
        let start = Instant::now();
        loop {
            match (self.0)() {
                Way::NotYet if start.elapsed() < START_TIMEOUT => std::thread::sleep(Duration::from_millis(200)),
                way => return way,
            }
        }
    }
}

impl fmt::Debug for Cover {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(stringify!(Cover))
    }
}

/// Mit wem und auf welchem Weg wir uns verbinden.
#[derive(Debug, Clone, Default)]
pub struct Links {
    pub peers: Vec<Target>,
    /// Hier fragt nach Adressen, wer sonst zu wenige Nodes findet, siehe `Params::entries`.
    pub entries: Vec<Target>,
    /// Niemanden sonst anwählen, keine Adressen lernen und keine verraten.
    pub only_peers: bool,
    /// SOCKS5-Proxy, etwa Tor. Nur das eigene Netz erreichen wir ohne ihn.
    pub proxy: Option<SocketAddr>,
    /// Unser eigenes Tor, siehe `tor`. Gilt nur ohne `proxy`.
    pub cover: Option<Cover>,
}

impl Links {
    pub fn to(peers: &[SocketAddr]) -> Self {
        Links { peers: peers.iter().copied().map(Target::Ip).collect(), ..Self::default() }
    }

    /// Nimmt die mitgelieferten Einstiegs-Nodes dazu.
    pub fn with_entries(mut self, params: &Params) -> Self {
        let read = |e: &&str| Target::parse(e, params.default_port).expect("geprüft im Test");
        self.entries.extend(params.entries.iter().map(read));
        self
    }

    /// Einstiegs-Nodes, die wir gerade nutzen dürfen, in zufälliger Reihenfolge. Über Tor
    /// zuerst die Onion-Adressen, viele Ausgänge lassen unseren Port nicht zu.
    pub fn usable_entries(&self) -> Vec<Target> {
        if self.only_peers {
            return vec![];
        }
        let mut entries: Vec<_> = {
            let covered = self.is_covered();
            self.entries.iter().filter(|e| covered || !e.is_onion()).cloned().collect()
        };
        shuffle(&mut entries);
        entries.sort_by_key(|e| !e.is_onion());
        entries
    }

    /// Liest eine Liste, wie sie die Apps kennen: Adressen, dazu `nur-diese` und `tor` oder
    /// `tor=IP:PORT`. Unbekanntes ist ein Fehler, ein vertipptes `tor` darf nicht
    /// stillschweigend ohne Tor weiterlaufen.
    pub fn read<'a>(words: impl IntoIterator<Item = &'a str>, default_port: u16) -> Result<Self, String> {
        let mut links = Self::default();
        for word in words {
            match word {
                "nur-diese" => links.only_peers = true,
                "tor" => links.proxy = Some(TOR),
                _ => match word.strip_prefix("tor=") {
                    Some(addr) => links.proxy = Some(addr.parse().map_err(|_| format!("„{word}“: erwartet tor=IP:PORT"))?),
                    None => links.peers.push(Target::parse(word, default_port)?),
                },
            }
        }
        links.check()?;
        Ok(links)
    }

    /// Findet Angaben, die weniger schützen würden, als man glaubt.
    pub fn check(&self) -> Result<(), String> {
        if self.only_peers && self.peers.is_empty() {
            return Err("Nur mit festen Nodes verbinden geht erst, wenn mindestens eine genannt ist".into());
        }
        if self.proxy.is_some_and(|p| is_public(p.ip().to_canonical())) {
            return Err("Der Proxy muss auf diesem Rechner oder im eigenen Netz laufen".into());
        }
        match self.peers.iter().find(|p| p.is_onion()) {
            Some(onion) if self.proxy.is_none() => Err(format!("{onion} ist nur über Tor erreichbar")),
            _ => Ok(()),
        }
    }

    /// Geht diese Verbindung durch den Proxy?
    pub fn is_proxied(&self, target: &Target) -> bool {
        self.proxy.is_some() && !target.is_home()
    }

    /// Bleibt unsere Internetadresse außerhalb des Heimnetzes verborgen?
    pub fn is_covered(&self) -> bool {
        self.proxy.is_some() || self.cover.as_ref().is_some_and(|c| (c.0)() != Way::Direct)
    }

    /// Wartet, bis unser eigenes Tor durchkommt. Fehler, wenn es das nicht tut.
    pub fn ready(&self) -> Result<(), String> {
        match self.cover.as_ref().filter(|_| self.proxy.is_none()).map(Cover::wait) {
            Some(Way::NotYet) => Err(NO_TOR.into()),
            _ => Ok(()),
        }
    }

    pub fn dial(&self, target: &Target) -> io::Result<TcpStream> {
        if let Some(addr) = self.proxy.filter(|_| self.is_proxied(target)) {
            return through(&Proxy { addr, key: None }, target);
        }
        if let Some(cover) = self.cover.as_ref().filter(|_| !target.is_home()) {
            match cover.wait() {
                Way::Direct => {}
                Way::Through(proxy) => return through(&proxy, target),
                Way::NotYet => return Err(io::Error::new(io::ErrorKind::NotConnected, NO_TOR)),
            }
        }
        match target {
            Target::Ip(addr) => TcpStream::connect_timeout(addr, DIRECT_TIMEOUT),
            // Schon die Frage nach dem Namen verriete einem Namensdienst, was wir suchen.
            Target::Name(..) if target.is_onion() => Err(io::Error::other("nur über Tor erreichbar")),
            Target::Name(name, port) => {
                // Jedes Mal neu: Der Rechner kann umgezogen sein.
                let mut last = io::Error::other("keine Adresse gefunden");
                let mut found: Vec<_> = (name.as_str(), *port).to_socket_addrs()?.collect();
                shuffle(&mut found);
                for addr in found.into_iter().take(MAX_ADDRESSES) {
                    match TcpStream::connect_timeout(&addr, DIRECT_TIMEOUT) {
                        Ok(stream) => return Ok(stream),
                        Err(e) => last = e,
                    }
                }
                Err(last)
            }
        }
    }
}

/// Ruft uns selbst von außen an: Durch Tor kommt der Anruf wirklich aus dem Internet, und niemand muss für uns prüfen.
/// Klappt es einmal nicht, liegt das vielleicht am Ausgang. Jeder Versuch nimmt einen anderen.
pub fn reach(links: &Links, targets: &[Target]) -> Result<Vec<bool>, String> {
    if let Some(home) = targets.iter().find(|t| t.is_home()) {
        return Err(format!("{home} ist keine Adresse im Internet"));
    }
    if !links.is_covered() {
        return Err("Tor ist hier ausgeschaltet, ohne Tor geht die Prüfung nicht".into());
    }
    links.ready()?;
    Ok(std::thread::scope(|s| {
        let calls: Vec<_> = targets.iter().map(|t| s.spawn(move || (0..REACH_TRIES).any(|_| links.dial(t).is_ok()))).collect();
        calls.into_iter().map(|c| c.join().unwrap_or(false)).collect()
    }))
}

/// SOCKS5 nach RFC 1928. Namen löst erst der Proxy auf. Jede Verbindung meldet sich mit
/// anderen Zufallsdaten an, dann nimmt Tor für jede einen eigenen Weg, und zwei Peers
/// können nicht am gemeinsamen Ausgang erkennen, dass sie mit demselben sprechen.
fn through(proxy: &Proxy, target: &Target) -> io::Result<TcpStream> {
    let refused = |why: &str| io::Error::other(format!("Proxy: {why}"));
    let mut stream = TcpStream::connect_timeout(&proxy.addr, DIRECT_TIMEOUT)
        .map_err(|e| io::Error::new(io::ErrorKind::NotConnected, format!("Tor oder Proxy auf {} antwortet nicht: {e}", proxy.addr)))?;
    stream.set_read_timeout(Some(PROXY_TIMEOUT))?;
    stream.set_write_timeout(Some(PROXY_TIMEOUT))?;

    stream.write_all(&[5, 2, 0, 2])?;
    let mut choice = [0; 2];
    stream.read_exact(&mut choice)?;
    match choice {
        [5, 0] => {}
        [5, 2] => {
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
            let word = hex::encode(random);
            let mut login = vec![1];
            // Unser eigenes Tor erkennt uns am Namen.
            for part in [proxy.key.as_ref().unwrap_or(&word), &word] {
                login.push(part.len() as u8);
                login.extend(part.as_bytes());
            }
            stream.write_all(&login)?;
            let mut answer = [0; 2];
            stream.read_exact(&mut answer)?;
            if answer[1] != 0 {
                return Err(refused("Anmeldung abgelehnt"));
            }
        }
        _ => return Err(refused("versteht kein SOCKS5")),
    }

    let mut request = vec![5, 1, 0];
    let port = match target {
        Target::Ip(addr) => {
            match addr.ip().to_canonical() {
                IpAddr::V4(ip) => {
                    request.push(1);
                    request.extend(ip.octets());
                }
                IpAddr::V6(ip) => {
                    request.push(4);
                    request.extend(ip.octets());
                }
            }
            addr.port()
        }
        Target::Name(name, port) => {
            request.extend([3, u8::try_from(name.len()).map_err(|_| refused("Name zu lang"))?]);
            request.extend(name.as_bytes());
            *port
        }
    };
    request.extend(port.to_be_bytes());
    stream.write_all(&request)?;

    let mut answer = [0; 4];
    stream.read_exact(&mut answer)?;
    if answer[0] != 5 || answer[1] != 0 {
        return Err(refused(&format!("Ziel nicht erreichbar (Grund {})", answer[1])));
    }
    // Die Adresse in der Antwort brauchen wir nicht, sie muss nur aus dem Weg.
    let rest = match answer[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0];
            stream.read_exact(&mut len)?;
            usize::from(len[0])
        }
        _ => return Err(refused("unverständliche Antwort")),
    };
    stream.read_exact(&mut vec![0; rest + 2])?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_read_strictly() {
        let read = |t: &str| Target::parse(t, 17555).map(|t| t.to_string());
        let onion = format!("{}.onion", "a2".repeat(28));
        for (text, want) in [
            ("8.8.8.8", "8.8.8.8:17555"),
            ("8.8.8.8:99", "8.8.8.8:99"),
            ("2606:4700::1", "[2606:4700::1]:17555"),
            ("[2606:4700::1]:99", "[2606:4700::1]:99"),
            ("Seed.Example.org.", "seed.example.org:17555"),
            ("localhost:5", "localhost:5"),
        ] {
            assert_eq!(read(text).as_deref(), Ok(want));
        }
        assert_eq!(read(&format!("{onion}:7")), Ok(format!("{onion}:7")));
        let long = format!("{}.org", "a".repeat(64));
        for bad in ["", "tor", "nur-dise", "a b.org", "a..org", "x.org:0", "x.org:99999", "x.org:", "300.1.1.1", "1.2.3", "kurz.onion", "ä.org", &long] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn built_in_entries_are_valid_and_used_with_care() {
        for name in ["testnet3", "regtest"] {
            let params = Params::by_name(name).unwrap();
            assert_eq!(Links::default().with_entries(&params).entries.len(), params.entries.len());
        }
        let onion = Target::parse(&format!("{}.onion", "a".repeat(56)), 1).unwrap();
        let plain = Target::parse("a.org", 1).unwrap();
        let mut links = Links { entries: vec![plain.clone(), onion.clone()], ..Links::default() };
        assert_eq!(links.usable_entries(), [plain.clone()].as_slice());
        links.proxy = Some(TOR);
        assert_eq!(links.usable_entries(), [onion, plain].as_slice());
        links.only_peers = true;
        assert!(links.usable_entries().is_empty());
    }

    #[test]
    fn a_typo_never_switches_protection_off() {
        let read = |t: &str| Links::read(t.split_whitespace(), 17555);
        assert_eq!(read("a.org nur-diese tor").unwrap().proxy, Some(TOR));
        assert!(read("a.org nur-diese").unwrap().only_peers);
        assert_eq!(read("tor=192.168.0.5:9150").unwrap().proxy, Some("192.168.0.5:9150".parse().unwrap()));
        for bad in ["a.org Tor", "a.org nurdiese", "nur-diese", "tor=", "tor=8.8.8.8:1", "tor:9150"] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unsafe_combinations_are_refused() {
        let onion = Target::parse(&format!("{}.onion", "a".repeat(56)), 1).unwrap();
        let links = |peers: &[&Target], only_peers, proxy: Option<&str>| Links {
            peers: peers.iter().map(|t| (*t).clone()).collect(),
            only_peers,
            proxy: proxy.map(|p| p.parse().unwrap()),
            ..Links::default()
        };
        assert!(links(&[], false, None).check().is_ok());
        assert!(links(&[], true, None).check().is_err());
        assert!(links(&[&onion], true, None).check().is_err());
        assert!(links(&[&onion], true, Some("127.0.0.1:9050")).check().is_ok());
        assert!(links(&[], false, Some("8.8.8.8:9050")).check().is_err());
        assert!(links(&[&onion], false, None).dial(&onion).is_err());
    }
}
