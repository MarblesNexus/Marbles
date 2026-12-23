//! Die Node als eigener Prozess neben der Oberfläche. Sie spricht mit Fremden, die
//! Oberfläche hat das Passwort: Eine Lücke im Netzwerkteil soll nicht im selben Speicher
//! landen wie der Schlüssel.
//!
//! Der Helfer meldet über seine Ausgabe, ob der Start geklappt hat. Solange seine Eingabe
//! offen ist, lebt die Oberfläche noch. Alles andere läuft über `node::control`.

use crate::node::{Handle, control};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

/// Kein schwarzes Fenster neben der App.
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Helper {
    child: Child,
    alive: Option<ChildStdin>,
}

impl Helper {
    /// Wartet, bis die Node ihre Daten geladen hat. Dauert bei langer Kette etwas.
    pub fn start(mut command: Command) -> Result<Self, String> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|e| format!("Die Node startet nicht: {e}"))?;
        let out = child.stdout.take().expect("eben angelegt");
        let helper = Helper { alive: child.stdin.take(), child };
        let mut line = String::new();
        BufReader::new(out).read_line(&mut line).map_err(|e| e.to_string())?;
        match line.trim_end().split_at_checked(1) {
            Some(("+", _)) => Ok(helper),
            Some(("-", why)) => Err(why.into()),
            _ => Err("Die Node ist beim Start abgebrochen".into()),
        }
    }
}

impl Drop for Helper {
    /// Wartet, bis die Node alles gespeichert hat.
    fn drop(&mut self) {
        self.alive = None;
        let _ = self.child.wait();
    }
}

/// Die andere Seite: läuft, bis die Oberfläche endet oder jemand die Node beendet.
pub fn serve(dir: &Path, node: io::Result<Handle>) -> io::Result<()> {
    let mut out = io::stdout();
    let handle = match node {
        Ok(handle) => handle,
        Err(e) => return writeln!(out, "-{}", e.to_string().replace('\n', " ")),
    };
    writeln!(out, "+")?;
    out.flush()?;
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let _ = io::stdin().read_to_end(&mut vec![]);
        // Allein soll keine Node weiterlaufen, auch wenn sie nicht mehr antwortet.
        for _ in 0..300 {
            if control::send(&dir, "stop").is_some_and(|r| r.is_ok()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        std::process::exit(1);
    });
    handle.join()
}
