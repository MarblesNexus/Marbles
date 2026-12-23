//! Brücke zwischen den Apps (Swift) und dem Kern. Die Apps zeigen nur an: Regeln,
//! Schlüssel, Beträge und Adressen prüft allein der Kern.
//!
//! Alles läuft über Textzeilen wie in der Terminal-Wallet. Was `Session::call` nicht
//! selbst beantwortet, geht an die Node.

use marbles::dial::Links;
use marbles::helper::Helper;
use marbles::instant::{Desk, split_hosts};
use marbles::light::{self, Light};
use marbles::miner::Mode;
use marbles::node::{self, Config, Handle};
use marbles::params::Params;
use marbles::pow::{Pow, RandomX, TestPow};
use marbles::signer::Signer;
use marbles::tor::{Engine, Tor};
use marbles::wallet::WalletFile;
use marbles::update::{self, Package};
pub use marbles::params::COIN;
pub use marbles::update::{restart, tidy};
pub use marbles::{trf, words};
use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use zeroize::{Zeroize, Zeroizing};

enum Backend {
    None,
    Own(Handle),
    /// Unsere eigene in einem eigenen Prozess, endet mit uns.
    Helper(#[allow(dead_code)] Helper),
    /// Eine schon laufende Node, etwa `marbles background`.
    Other,
    /// Keine Node, nur Fragen an fremde. Für Handys.
    Light(Box<Light>),
}

pub struct Session {
    params: Params,
    dir: PathBuf,
    /// Adressen und Schalter, siehe `Links::read`.
    peers: String,
    /// Sofortzahlungen. Steht vor der Node, denn er braucht sie bis zuletzt.
    desk: Option<Desk>,
    node: Arc<Node>,
    /// Befehl, der die Node als eigenen Prozess startet. Ohne ihn läuft sie in diesem mit.
    pub helper: Option<fn() -> std::io::Result<Command>>,
    /// Fragt fremde Nodes, statt selbst eine zu sein.
    pub light: bool,
}

/// Die Verbindung zur Node.
struct Node {
    dir: PathBuf,
    backend: Mutex<Backend>,
    /// Nur bei der leichten Wallet, sonst hat die Node es. Hier daneben, damit der Schalter auch
    /// während eines Abgleichs gilt.
    tor: OnceLock<Arc<Tor>>,
}

type Reply = Result<String, String>;

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Passwörter kommen hexkodiert, damit Leerzeichen darin nicht stören.
fn password(hex: &str) -> Result<Zeroizing<String>, String> {
    let raw = hex::decode(hex).map_err(text)?;
    String::from_utf8(raw).map(Zeroizing::new).map_err(|_| "Passwort nicht lesbar".into())
}

impl Session {
    pub fn open(net: &str, dir: &Path, peers: &str) -> Option<Self> {
        let params = Params::by_name(net)?;
        std::fs::create_dir_all(dir).ok()?;
        #[cfg(unix)]
        std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).ok()?;
        marbles::store::prepare(dir, &params).ok()?;
        let (hosts, peers) = split_hosts(peers);
        let node = Arc::new(Node { dir: dir.into(), backend: Mutex::new(Backend::None), tor: OnceLock::new() });
        // Sind die Adressen unlesbar, sagt es `connect`.
        let links = Links::read(peers.split_whitespace(), params.default_port).ok();
        let asked = node.clone();
        let desk = links.map(|links| {
            Desk::new(dir.into(), params.clone(), links, hosts, true, Arc::new(move |line: &str| asked.ask(line)))
        });
        Some(Session { params, dir: dir.into(), peers, desk, node, helper: None, light: false })
    }

    /// Was gegen ein neues Passwort spricht.
    pub fn password_problem(password: &str) -> Option<String> {
        marbles::passwords::check(password).err().map(|why| words::say(&why))
    }

    fn wallet(&self) -> PathBuf {
        self.dir.join("wallet.txt")
    }

    /// Führt einen Befehl aus. Sätze in der Antwort sind schon in der Sprache des Nutzers.
    pub fn call(&self, line: &str) -> Reply {
        let command = line.split(' ').next().unwrap_or_default();
        words::reply(command, self.answer(line))
    }

    fn answer(&self, line: &str) -> Reply {
        let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
        match command {
            "wallet-exists" => Ok(if self.wallet().exists() { "yes" } else { "no" }.into()),
            // Reife der Belohnungen in Blöcken, Sekunden je Block, Anfang der Adressen.
            "params" => {
                Ok(format!("{} {} {}", self.params.coinbase_maturity, self.params.target_secs, self.params.address_prefix))
            }
            "new-words" => WalletFile::new_words().map(|w| w.to_string()).map_err(text),
            "check-words" => WalletFile::check_words(rest).map(|()| String::new()).map_err(text),
            "create" => {
                let (hex, words) = rest.split_once(' ').ok_or("Wörter fehlen")?;
                let password = password(hex)?;
                WalletFile::restore(&self.wallet(), words, &password).map_err(text)?;
                self.desk.iter().for_each(|d| d.is_fresh(&password));
                Ok(String::new())
            }
            // Betrag, wie ihn Menschen tippen. Antwort in kleinsten Einheiten.
            "parse-amount" => words::typed_amount(rest).map(|units| units.to_string()),
            // Leer, wenn es taugt, sonst ein Hinweis.
            "check-password" => Ok(marbles::passwords::check(&password(rest)?).err().unwrap_or_default()),
            "connect" => self.connect(),
            // Nur auf einen Klick. Antwort: die neue Version, danach muss die App neu starten.
            "update" => {
                let package = Package::here(false).ok_or("Für dieses Gerät gibt es kein fertiges Paket")?;
                update::install(&self.params, self.links()?.proxy, package, &update::installed()?).map(|v| v.to_string())
            }
            // Die App wird beendet: nicht mehr auf Downloads oder Blöcke warten.
            "leave" => {
                update::stop();
                self.desk.iter().for_each(Desk::stop);
                Ok(String::new())
            }
            // Das Passwort bleibt hier, die Node bekommt nur fertige Zahlungen.
            _ => {
                let desk = || self.desk.as_ref()?.line(line);
                let signed = || Signer { dir: &self.dir, params: &self.params, node: &mut |line| self.node.ask(line) }.line(line);
                desk().or_else(signed).unwrap_or_else(|| self.node.ask(line))
            }
        }
    }

    /// Hängt sich an eine laufende Node an oder startet eine. Dauert bei langer Kette etwas.
    fn connect(&self) -> Reply {
        let mut backend = self.node.backend();
        if let Backend::None = *backend {
            if !self.wallet().exists() {
                return Err("Es gibt noch keine Wallet".into());
            }
            if self.light {
                *backend = Backend::Light(Box::new(self.open_light()?));
                return Ok("light".into());
            }
            *backend = if node::control::send(&self.dir, "status").is_some() {
                Backend::Other
            } else {
                match self.helper {
                    Some(helper) => Backend::Helper(Helper::start(helper().map_err(text)?)?),
                    None => Backend::Own(self.spawn()?),
                }
            };
        }
        Ok(match *backend {
            Backend::Other => "other",
            Backend::Light(_) => "light",
            _ => "own",
        }
        .into())
    }

    /// Im Spielnetz gibt es keine Rechenarbeit, dort genügt die billige Prüfung der Tests.
    fn make_pow(&self) -> fn() -> Box<dyn Pow> {
        if self.params.fixed_difficulty { || Box::new(TestPow) } else { || Box::new(RandomX::default()) }
    }

    fn links(&self) -> Result<Links, String> {
        Ok(Links::read(self.peers.split_whitespace(), self.params.default_port)?.with_entries(&self.params))
    }

    fn open_light(&self) -> Result<Light, String> {
        let (params, dir) = (self.params.clone(), self.dir.clone());
        let links = self.links()?;
        let tor = self.tor().filter(|_| links.proxy.is_none()).map(|engine| self.node.tor.get_or_init(|| Tor::new(&dir, engine)).clone());
        Light::open(light::Config { params, dir, links, tor, make_pow: self.make_pow() })
    }

    /// Im Spielnetz gibt es niemanden, vor dem man sich verbergen müsste.
    fn tor(&self) -> Option<Engine> {
        (!self.params.fixed_difficulty).then(engine)
    }

    /// Die Seite des Helfers, siehe `marbles::helper`.
    pub fn serve(&self) -> std::io::Result<()> {
        marbles::helper::serve(&self.dir, self.spawn().map_err(std::io::Error::other))
    }

    fn spawn(&self) -> Result<Handle, String> {
        let links = self.links()?;
        let make_pow = self.make_pow();
        node::spawn(Config {
            params: self.params.clone(),
            dir: self.dir.clone(),
            listen: None,
            onion: None,
            links,
            max_peers: node::PEERS,
            public: false,
            mine: None::<(Mode, usize)>,
            prune: false,
            make_pow,
            tor: self.tor(),
            verbose: false,
        })
        .map_err(text)
    }
}

impl Node {
    fn backend(&self) -> std::sync::MutexGuard<'_, Backend> {
        self.backend.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ask(&self, line: &str) -> Reply {
        if let Some(reply) = self.tor.get().and_then(|t| t.command(&[line])) {
            return reply;
        }
        let mut backend = self.backend();
        match &mut *backend {
            Backend::Light(light) => {
                light.command(&line.split(' ').collect::<Vec<_>>()).unwrap_or(Err("unbekannter Befehl".into()))
            }
            // So lange weiß niemand, ob wir uns verbergen. Also kein `direct`.
            Backend::None => Err("Noch nicht verbunden".into()),
            Backend::Own(handle) => handle.command(line),
            Backend::Other | Backend::Helper(_) => node::control::send(&self.dir, line).unwrap_or_else(|| {
                // Beim nächsten `connect` starten wir eine eigene. Nach dem Weg fragen wir nebenbei, den Grund soll
                // erst der erfahren, der etwas von der Node will.
                if line != "tor" {
                    *backend = Backend::None;
                }
                Err("Die Node wurde beendet".into())
            }),
        }
    }
}

/// Am Rechner ein eigener Prozess aus demselben Programm, siehe `tor_helper`.
#[cfg(not(target_os = "ios"))]
fn engine() -> Engine {
    marbles::tor::program()
}

/// Das iPhone erlaubt keinen eigenen Prozess.
#[cfg(target_os = "ios")]
fn engine() -> Engine {
    use marbles::tor::{News, Tell};
    use marbles_tor::{Inside, Report};
    Arc::new(|dir: &Path, key: &str, tell: Tell| {
        let ended = tell.clone();
        let report = move |report| {
            tell(match report {
                Report::Port(port) => News::Port(port),
                Report::Ready(ready) => News::Ready(ready),
            })
        };
        Ok(Box::new(Inside::start(dir, key, report, move || ended(News::Ended))))
    })
}

/// Muss jede App für den Rechner als Allererstes aufrufen. `true`: Dieser Prozess war nur Tor
/// und ist fertig.
pub use marbles_tor::helper as tor_helper;

/// Wie `tor_helper`.
#[unsafe(no_mangle)]
pub extern "C" fn marbles_tor_helper() -> bool {
    tor_helper()
}

/// Name des Netzes, in dem eine App ohne weitere Angaben läuft.
pub fn usual_net() -> &'static str {
    Params::usual().name
}

/// Wie `usual_net`. Nicht freigeben.
#[unsafe(no_mangle)]
pub extern "C" fn marbles_net() -> *const c_char {
    static NAME: std::sync::OnceLock<CString> = std::sync::OnceLock::new();
    NAME.get_or_init(|| CString::new(usual_net()).expect("fester Name")).as_ptr()
}

/// # Safety
/// `text` ist NULL oder ein gültiger, mit 0 beendeter Text.
unsafe fn read<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: sichert der Aufrufer zu.
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

/// # Safety
/// Alle Texte sind gültig und mit 0 beendet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_open(net: *const c_char, dir: *const c_char, peers: *const c_char) -> *mut Session {
    // SAFETY: siehe oben.
    let (net, dir, peers) = unsafe { (read(net), read(dir), read(peers)) };
    let (Some(net), Some(dir), Some(peers)) = (net, dir, peers) else { return std::ptr::null_mut() };
    let session = catch_unwind(|| Session::open(net, Path::new(dir), peers)).ok().flatten();
    session.map_or(std::ptr::null_mut(), |s| Box::into_raw(Box::new(s)))
}

/// Wie `marbles_open`, aber als leichte Wallet: Sie lädt keine Kette, sondern fragt fremde
/// Nodes und prüft deren Antworten.
///
/// # Safety
/// Alle Texte sind gültig und mit 0 beendet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_open_light(net: *const c_char, dir: *const c_char, peers: *const c_char) -> *mut Session {
    // SAFETY: siehe oben.
    let session = unsafe { marbles_open(net, dir, peers) };
    // SAFETY: kommt eben aus `marbles_open` und gehört noch niemandem.
    if let Some(session) = unsafe { session.as_mut() } {
        session.light = true;
    }
    session
}

/// # Safety
/// `session` stammt aus `marbles_open` und ist nicht geschlossen, `line` ist ein gültiger Text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_call(session: *mut Session, line: *const c_char) -> *mut c_char {
    // SAFETY: siehe oben. Mehrere Aufrufe zugleich regelt das Schloss in `Session`.
    let (session, line) = unsafe { (session.as_ref(), read(line)) };
    let reply = match (session, line) {
        // Ein Absturz im Kern darf nicht durch Swift hindurchlaufen.
        (Some(session), Some(line)) => {
            catch_unwind(AssertUnwindSafe(|| session.call(line))).unwrap_or(Err("interner Fehler".into()))
        }
        _ => Err("ungültiger Aufruf".into()),
    };
    let (mark, mut text) = match reply {
        Ok(text) => ('+', text),
        Err(text) => ('-', text),
    };
    text.retain(|c| c != '\0');
    let full = CString::new(format!("{mark}{text}")).expect("Nullen sind entfernt");
    text.zeroize();
    full.into_raw()
}

/// Befehl für die Node der Mac-App: dasselbe Programm mit `--node-helper` am Ende.
fn own_helper() -> std::io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(std::env::args_os().skip(1)).arg("--node-helper");
    Ok(command)
}

/// Die eigene Node soll ein eigener Prozess sein. Das Programm muss mit `--node-helper`
/// nichts anderes tun, als `marbles_serve` aufzurufen.
///
/// # Safety
/// `session` stammt aus `marbles_open`, und noch niemand benutzt sie.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_use_helper(session: *mut Session) {
    // SAFETY: siehe oben.
    if let Some(session) = unsafe { session.as_mut() } {
        session.helper = Some(own_helper);
    }
}

/// Die Seite des Helfers: läuft, bis die App endet.
///
/// # Safety
/// `session` stammt aus `marbles_open` und ist nicht geschlossen.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_serve(session: *mut Session) {
    // SAFETY: siehe oben.
    if let Some(session) = unsafe { session.as_ref() } {
        let _ = catch_unwind(AssertUnwindSafe(|| session.serve()));
    }
}

/// Ein Text der App in der eingestellten Sprache. Freigeben wie bei `marbles_call`.
///
/// # Safety
/// `text` ist NULL oder ein gültiger, mit 0 beendeter Text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_say(text: *const c_char) -> *mut c_char {
    // SAFETY: siehe oben.
    let text = unsafe { read(text) }.unwrap_or_default();
    CString::new(words::template(text)).unwrap_or_default().into_raw()
}

/// Ein Satz aus `words` in der eingestellten Sprache, NULL bei unbekanntem Namen.
/// Freigeben wie bei `marbles_call`.
///
/// # Safety
/// `name` ist NULL oder ein gültiger, mit 0 beendeter Text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_words(name: *const c_char) -> *mut c_char {
    // SAFETY: siehe oben.
    let name = unsafe { read(name) };
    let found = words::TEXTS.iter().find(|(n, _)| Some(*n) == name).and_then(|(_, text)| CString::new(words::tr(text)).ok());
    found.map_or(std::ptr::null_mut(), CString::into_raw)
}

/// Stellt die Sprache ein, etwa mit `de-AT`. Was es nicht gibt, wird Englisch. Antwort: die
/// Nummer der Sprache in `Lang::ALL`.
///
/// # Safety
/// `tag` ist NULL oder ein gültiger, mit 0 beendeter Text.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_language(tag: *const c_char) -> i32 {
    // SAFETY: siehe oben.
    let lang = words::Lang::of(unsafe { read(tag) }.unwrap_or_default());
    words::set(lang);
    lang as i32
}

/// # Safety
/// `text` stammt aus `marbles_call` und wird nur einmal zurückgegeben.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_free(text: *mut c_char) {
    if !text.is_null() {
        // SAFETY: siehe oben.
        unsafe { CString::from_raw(text) }.into_bytes().zeroize();
    }
}

/// # Safety
/// `session` stammt aus `marbles_open` und wird danach nicht mehr benutzt.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn marbles_close(session: *mut Session) {
    if !session.is_null() {
        // SAFETY: siehe oben.
        let session = unsafe { Box::from_raw(session) };
        let _ = catch_unwind(AssertUnwindSafe(|| drop(session)));
    }
}
