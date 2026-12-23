//! Hält die Internetadresse des Nutzers verborgen: eigene Zahlungen und Sofortzahlungen gehen
//! über Tor, Blöcke direkt. Von Anfang an eingeschaltet, abschalten darf es nur der Nutzer.
//!
//! Hier steht nur, wer es startet und überwacht. Tor selbst liegt in `tor/` und läuft als eigener
//! Prozess. Antwortet es nicht, warten Zahlungen, bis der Nutzer entscheidet.

use crate::contacts::replace;
use crate::dial::{Cover, Proxy, Way};
use crate::words::Hint;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Der Nutzer will es nicht. Fehlt die Datei oder ist sie unlesbar, verbergen wir.
const OFF: &str = "tor-off";
/// Hier merkt sich Tor sein Verzeichnis, dann startet es beim nächsten Mal sofort.
const FOLDER: &str = "tor";
/// Danach sagen wir, dass Tor nicht antwortet. Der allererste Start dauert einige Sekunden.
const PATIENCE: Duration = Duration::from_secs(45);
/// Nach einem Absturz so lange bis zum nächsten Start, mit jedem Mal doppelt so lange.
const PAUSE: Duration = Duration::from_secs(2);
const MAX_DOUBLINGS: u32 = 7;

/// Was der laufende Baustein meldet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    /// Hier nimmt er Verbindungen an.
    Port(u16),
    /// Kommt er gerade durch?
    Ready(bool),
    Ended,
}

pub type Tell = Arc<dyn Fn(News) + Send + Sync>;
/// Startet Tor mit Datenordner und Kennwort. Es endet, wenn das Ergebnis wegfällt.
pub type Engine = Arc<dyn Fn(&Path, &str, Tell) -> io::Result<Box<dyn Send>> + Send + Sync>;

#[derive(Default)]
struct State {
    off: bool,
    /// Bis zum nächsten Start doch direkt: Der Nutzer hat es erlaubt, weil Tor nicht antwortet.
    open: bool,
    running: Option<Box<dyn Send>>,
    /// Zählt die Starts, damit niemand auf einen alten hört.
    number: u64,
    key: String,
    port: Option<u16>,
    ready: bool,
    /// Seit wann wir es brauchen, ohne dass es durchkommt.
    waiting: Option<Instant>,
    crashes: u32,
    next: Option<Instant>,
}

pub struct Tor {
    dir: PathBuf,
    engine: Engine,
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Merkt sich die Wahl des Nutzers in diesem Datenordner.
pub fn choose(dir: &Path, hide: bool) -> io::Result<()> {
    if !hide {
        return replace(&dir.join(OFF), b"");
    }
    match std::fs::remove_file(dir.join(OFF)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl Tor {
    pub fn new(dir: &Path, engine: Engine) -> Arc<Self> {
        let state = State { off: dir.join(OFF).exists(), ..State::default() };
        Arc::new(Tor { dir: dir.into(), engine, state: Arc::new(Mutex::new(state)) })
    }

    /// Soll verborgen werden? Startet nichts.
    pub fn hides(&self) -> bool {
        let state = lock(&self.state);
        !state.off && !state.open
    }

    /// Der Weg nach draußen. Der erste Aufruf startet Tor, ein Absturz auch.
    pub fn way(&self) -> Way {
        let mut state = lock(&self.state);
        if state.off || state.open {
            return Way::Direct;
        }
        if !state.ready {
            state.waiting.get_or_insert_with(Instant::now);
        }
        if state.running.is_none() && state.next.is_none_or(|at| at <= Instant::now()) {
            drop(state);
            self.start();
            state = lock(&self.state);
        }
        match state.port {
            Some(port) if state.ready => Way::Through(Proxy { addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)), key: Some(state.key.clone()) }),
            _ => Way::NotYet,
        }
    }

    pub fn cover(self: &Arc<Self>) -> Cover {
        let tor = self.clone();
        Cover::new(move || tor.way())
    }

    /// Ohne das Schloss beim eigentlichen Start: Tor meldet sich womöglich, bevor er fertig ist.
    fn start(&self) {
        let mut state = lock(&self.state);
        if state.running.is_some() || state.next.is_some_and(|at| at > Instant::now()) {
            return;
        }
        let mut key = [0; 32];
        // Erst merken, wann wir es wieder versuchen: Dann dreht sich nichts im Kreis.
        state.next = Some(Instant::now() + PAUSE * 2u32.pow(state.crashes.min(MAX_DOUBLINGS)));
        state.crashes += 1;
        if getrandom::fill(&mut key).is_err() {
            return;
        }
        state.number += 1;
        (state.key, state.port, state.ready) = (hex::encode(key), None, false);
        let (number, key, shared) = (state.number, state.key.clone(), Arc::downgrade(&self.state));
        drop(state);
        let tell = move |news| {
            let Some(shared) = shared.upgrade() else { return };
            let mut state = lock(&shared);
            if state.number != number {
                return;
            }
            match news {
                News::Port(port) => state.port = Some(port),
                News::Ready(true) => (state.ready, state.waiting, state.crashes) = (true, None, 0),
                News::Ready(false) | News::Ended => {
                    if state.ready {
                        // Es lief schon: gleich noch einmal.
                        (state.waiting, state.next) = (Some(Instant::now()), None);
                    }
                    state.ready = false;
                }
            }
            if news == News::Ended {
                // Auch wenn `start` noch nicht fertig ist, soll niemand mehr auf diesen warten.
                state.number += 1;
                let old = state.running.take();
                state.port = None;
                drop(state);
                drop(old);
            }
        };
        let running = (self.engine)(&self.dir.join(FOLDER), &key, Arc::new(tell)).ok();
        let mut state = lock(&self.state);
        // Inzwischen umgeschaltet? Dann endet es gleich wieder.
        if state.number == number && !state.off && !state.open {
            state.running = running;
        }
    }

    fn stop(&self, change: impl FnOnce(&mut State)) {
        let mut state = lock(&self.state);
        change(&mut state);
        let old = state.running.take();
        state.number += 1;
        (state.port, state.ready, state.waiting, state.crashes, state.next) = (None, false, None, 0, None);
        drop(state);
        drop(old);
    }

    /// Kommt Tor schon länger nicht durch, obwohl es jemand braucht?
    pub fn has_failed(&self) -> bool {
        lock(&self.state).waiting.is_some_and(|since| since.elapsed() > PATIENCE)
    }

    /// Zeilen für `view`. `stuck`: Eine Zahlung kommt nicht durch, obwohl Tor läuft.
    pub fn view(&self, stuck: bool) -> String {
        let (off, open) = {
            let state = lock(&self.state);
            (state.off, state.open)
        };
        let (name, hint) = match () {
            () if off => ("off", None),
            () if open => ("open", Some(Hint::visible())),
            () if stuck || self.has_failed() => ("failed", Some(Hint::tor())),
            () => ("on", None),
        };
        let hint = hint.map(|h| format!("\n{}", h.line())).unwrap_or_default();
        format!("\ntor {name}{hint}")
    }

    /// `None`: gehört nicht hierher.
    pub fn command(&self, words: &[&str]) -> Option<Result<String, String>> {
        let choice = |hide| choose(&self.dir, hide).map_err(|e| format!("Die Einstellung ließ sich nicht speichern: {e}"));
        Some(match words {
            // Der Weg für Sofortzahlungen, siehe `Way::read`.
            ["tor"] => Ok(self.way().to_string()),
            ["tor-on"] => choice(true).map(|()| {
                self.stop(|s| (s.off, s.open) = (false, false));
                String::new()
            }),
            ["tor-off"] => choice(false).map(|()| {
                self.stop(|s| s.off = true);
                String::new()
            }),
            ["tor-open"] => {
                self.stop(|s| s.open = true);
                Ok(String::new())
            }
            _ => return None,
        })
    }
}

/// Tor als eigener Prozess: dasselbe Programm mit `--tor-helper`, siehe `tor/`.
struct Program {
    child: Child,
    alive: Option<ChildStdin>,
}

impl Drop for Program {
    fn drop(&mut self) {
        // Von selbst hört es auf, sobald seine Eingabe endet. Zu speichern hat es nichts.
        self.alive = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Startet Tor aus dem laufenden Programm. Der Pfad steht gleich fest: Nach einem Update hieße
/// er unter Linux anders.
pub fn program() -> Engine {
    let path = std::env::current_exe();
    // Eine App, die vergaß, sich als Tor zu erkennen, startete sonst immer neue von sich.
    let is_helper = std::env::args_os().any(|a| a == marbles_tor::ARGUMENT);
    Arc::new(move |dir: &Path, key: &str, tell: Tell| {
        if is_helper {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut command = Command::new(path.as_ref().map_err(|e| io::Error::from(e.kind()))?);
        command.arg(marbles_tor::ARGUMENT).arg(dir);
        run(command, key, tell)
    })
}

/// Startet `command` als Tor. Das Kennwort geht in seine Eingabe, Meldungen kommen je Zeile.
pub fn run(mut command: Command, key: &str, tell: Tell) -> io::Result<Box<dyn Send>> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, crate::helper::CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    let (alive, out) = (child.stdin.take(), child.stdout.take().expect("eben angelegt"));
    let mut program = Program { child, alive };
    writeln!(program.alive.as_mut().expect("eben angelegt"), "{key}")?;
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            match line.split_once(' ') {
                Some(("port", port)) => port.parse().into_iter().for_each(|port| tell(News::Port(port))),
                None if line == "ready" => tell(News::Ready(true)),
                None if line == "wait" => tell(News::Ready(false)),
                _ => {}
            }
        }
        tell(News::Ended);
    });
    Ok(Box::new(program))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        dir: PathBuf,
        tor: Arc<Tor>,
        tells: Arc<Mutex<Vec<Tell>>>,
        starts: Arc<AtomicUsize>,
    }

    fn fake(name: &str) -> Fake {
        let dir = std::env::temp_dir().join(format!("marbles-cover-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (tells, starts) = (Arc::<Mutex<Vec<Tell>>>::default(), Arc::<AtomicUsize>::default());
        let (kept, counted) = (tells.clone(), starts.clone());
        let engine: Engine = Arc::new(move |_: &Path, key: &str, tell: Tell| {
            assert_eq!(key.len(), 64);
            counted.fetch_add(1, Ordering::Relaxed);
            kept.lock().unwrap().push(tell);
            Ok(Box::new(()))
        });
        Fake { tor: Tor::new(&dir, engine), dir, tells, starts }
    }

    #[test]
    fn it_is_never_direct_without_a_word_from_the_user() {
        let f = fake("nie");
        // Schon das Nachsehen startet nichts, der erste Wunsch genau einmal.
        assert!(f.tor.hides() && !f.tor.has_failed());
        assert_eq!(f.starts.load(Ordering::Relaxed), 0);
        assert_eq!((f.tor.way(), f.tor.way()), (Way::NotYet, Way::NotYet));
        assert_eq!(f.starts.load(Ordering::Relaxed), 1);
        let tell = f.tells.lock().unwrap()[0].clone();
        tell(News::Port(7));
        assert_eq!(f.tor.way(), Way::NotYet);
        tell(News::Ready(true));
        let Way::Through(Proxy { addr, key: Some(key) }) = f.tor.way() else { panic!() };
        assert_eq!((addr.to_string().as_str(), key.len()), ("127.0.0.1:7", 64));
        // Abgestürzt: warten, neu starten, aber nicht im Kreis.
        tell(News::Ended);
        assert_eq!((f.tor.way(), f.tor.way()), (Way::NotYet, Way::NotYet));
        assert_eq!(f.starts.load(Ordering::Relaxed), 2);
        // Der Alte hat nichts mehr zu melden.
        tell(News::Port(9));
        tell(News::Ready(true));
        assert_eq!(f.tor.way(), Way::NotYet);
        lock(&f.tor.state).waiting = Instant::now().checked_sub(PATIENCE * 2);
        assert!(f.tor.has_failed() && f.tor.view(false).starts_with("\ntor failed\nhint warn tor "));
        assert_eq!(f.tor.way(), Way::NotYet);
        // Erst auf ausdrücklichen Wunsch, und nur bis zum nächsten Start.
        assert!(f.tor.command(&["tor-open"]).unwrap().is_ok());
        assert_eq!(f.tor.way(), Way::Direct);
        assert!(f.tor.view(true).starts_with("\ntor open\nhint info visible "));
        assert!(Tor::new(&f.dir, f.tor.engine.clone()).hides());
        // Ausgeschaltet bleibt es auch danach.
        assert!(f.tor.command(&["tor-off"]).unwrap().is_ok());
        assert_eq!((f.tor.way(), f.tor.view(false).as_str()), (Way::Direct, "\ntor off"));
        assert!(!Tor::new(&f.dir, f.tor.engine.clone()).hides());
        assert!(f.tor.command(&["tor-on"]).unwrap().is_ok());
        assert_eq!((f.tor.way(), f.tor.view(false).as_str()), (Way::NotYet, "\ntor on"));
        assert!(f.tor.command(&["send"]).is_none());
        std::fs::remove_dir_all(&f.dir).unwrap();
    }

    /// Endet er, bevor `start` ihn sich merken kann, wartet niemand für immer auf ihn.
    #[test]
    fn one_that_dies_at_once_is_started_again() {
        let mut f = fake("tot");
        let starts = f.starts.clone();
        let engine: Engine = Arc::new(move |_, _, tell| {
            starts.fetch_add(1, Ordering::Relaxed);
            tell(News::Port(7));
            tell(News::Ended);
            Ok(Box::new(()))
        });
        f.tor = Tor::new(&f.dir, engine);
        for count in 1..4 {
            assert_eq!((f.tor.way(), f.tor.way()), (Way::NotYet, Way::NotYet));
            assert_eq!(f.starts.load(Ordering::Relaxed), count);
            lock(&f.tor.state).next = None;
        }
        std::fs::remove_dir_all(&f.dir).unwrap();
    }

    #[test]
    fn a_way_survives_the_trip_to_the_app() {
        let through = Way::Through(Proxy { addr: "127.0.0.1:9".parse().unwrap(), key: Some("ab".into()) });
        for way in [Way::Direct, Way::NotYet, through] {
            assert_eq!(Way::read(&Ok(way.to_string())), way);
        }
        // Was wir nicht verstehen, ist nie eine Erlaubnis.
        for odd in [Err("direct".to_string()), Ok("".into()), Ok("through x y".into()), Ok("through 127.0.0.1:9".into()), Ok("Direct".into())] {
            assert_eq!(Way::read(&odd), Way::NotYet);
        }
    }
}
