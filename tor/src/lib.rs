//! Tor in der App. Niemand muss etwas installieren.
//!
//! Spricht SOCKS5, aber nur auf diesem Rechner und nur mit dem, der das Kennwort kennt: Andere
//! Programme sollen nicht unbemerkt über uns ins Netz gehen. Auf dem Rechner läuft das in einem
//! eigenen Prozess, der Wallet und Passwort nie zu sehen bekommt. Ein Handy erlaubt keinen
//! zweiten Prozess, dort läuft es in der App mit.

use arti_client::config::TorClientConfigBuilder;
use arti_client::{IntoTorAddr, StreamPrefs, TorClient};
use futures::StreamExt;
use std::io::{self, BufRead, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, oneshot};
use tor_rtcompat::PreferredRuntime;

/// Mit diesem Wort als erstem Argument ist ein Marbles-Programm nur Tor, siehe `helper`.
pub const ARGUMENT: &str = "--tor-helper";
/// Wer sich in dieser Zeit nicht anmeldet, fliegt raus.
const LOGIN: Duration = Duration::from_secs(10);
const CONNECT: Duration = Duration::from_secs(55);
/// So lange bis zum nächsten Versuch, wenn der Start scheitert.
const AGAIN: Duration = Duration::from_secs(5);
/// Mehr Verbindungen braucht eine Wallet nie.
const MOST: usize = 64;

/// Was sich ändert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    /// Hier nehmen wir Verbindungen an.
    Port(u16),
    /// Kommt Tor gerade durch?
    Ready(bool),
}

/// Vergleicht ohne Abkürzung, die Dauer verrät also nichts.
fn is_same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

/// Liest Anmeldung und Ziel nach RFC 1928 und 1929.
async fn greet(s: &mut TcpStream, key: &str) -> io::Result<(String, u16)> {
    let bad = |why: &str| io::Error::other(why.to_string());
    let version = s.read_u8().await?;
    let mut offered = vec![0; s.read_u8().await?.into()];
    s.read_exact(&mut offered).await?;
    if version != 5 || !offered.contains(&2) {
        s.write_all(&[5, 0xff]).await?;
        return Err(bad("ohne Anmeldung"));
    }
    s.write_all(&[5, 2]).await?;
    s.read_u8().await?;
    let mut login = [vec![], vec![]];
    for part in &mut login {
        part.resize(s.read_u8().await?.into(), 0);
        s.read_exact(part).await?;
    }
    if !is_same(&login[0], key.as_bytes()) {
        s.write_all(&[1, 1]).await?;
        return Err(bad("falsches Kennwort"));
    }
    s.write_all(&[1, 0]).await?;
    let mut head = [0; 4];
    s.read_exact(&mut head).await?;
    if head[..2] != [5, 1] {
        return Err(bad("unbekannter Wunsch"));
    }
    let host = match head[3] {
        1 => Ipv4Addr::from(s.read_u32().await?).to_string(),
        3 => {
            let mut name = vec![0; s.read_u8().await?.into()];
            s.read_exact(&mut name).await?;
            String::from_utf8(name).map_err(|_| bad("Name"))?
        }
        4 => Ipv6Addr::from(s.read_u128().await?).to_string(),
        _ => return Err(bad("Adresse")),
    };
    Ok((host, s.read_u16().await?))
}

fn answer(code: u8) -> [u8; 10] {
    [5, code, 0, 1, 0, 0, 0, 0, 0, 0]
}

async fn serve(tor: Arc<TorClient<PreferredRuntime>>, key: Arc<str>, mut near: TcpStream) -> io::Result<()> {
    near.set_nodelay(true)?;
    let (host, port) = tokio::time::timeout(LOGIN, greet(&mut near, &key)).await??;
    // Für jede Verbindung ein eigener Weg: Zwei Gegenseiten sollen nicht erkennen, dass sie mit
    // derselben Wallet sprechen.
    let mut prefs = StreamPrefs::new();
    prefs.isolate_every_stream();
    let connect = async { tor.connect_with_prefs((host.as_str(), port).into_tor_addr()?, &prefs).await };
    let Ok(Ok(mut far)) = tokio::time::timeout(CONNECT, connect).await else { return near.write_all(&answer(1)).await };
    near.write_all(&answer(0)).await?;
    copy_bidirectional(&mut near, &mut far).await.map(drop)
}

async fn work(dir: &Path, key: Arc<str>, report: impl Fn(Report) + Send + Sync + 'static) -> Result<(), String> {
    fn text(e: impl std::fmt::Display) -> String {
        e.to_string()
    }
    // Schon gewählt ist auch gut. Er warnt, weil ihm Quantenschutz fehlt. Am Geld ändert das
    // nichts: Sofortzahlungen verschlüsselt Marbles selbst, alles andere ist ohnehin öffentlich.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut config = TorClientConfigBuilder::from_directories(dir.join("state"), dir.join("cache"));
    config.address_filter().allow_onion_addrs(true);
    // Der Ordner gehört zur Wallet und ist schon geschützt. Ordner weiter oben gehen uns nichts
    // an, manche Rechner sind dort großzügig eingerichtet.
    config.storage().permissions().dangerously_trust_everyone();
    let runtime = PreferredRuntime::current().map_err(text)?;
    let tor = TorClient::with_runtime(runtime).config(config.build().map_err(text)?).create_unbootstrapped().map_err(text)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(text)?;
    report(Report::Port(listener.local_addr().map_err(text)?.port()));

    let starting = tor.clone();
    let watch = async move {
        let mut news = starting.bootstrap_events();
        let mut last = false;
        loop {
            let ready = starting.bootstrap_status().ready_for_traffic();
            if ready != last {
                last = ready;
                report(Report::Ready(ready));
            }
            // Nach einer Weile von selbst nachsehen: Das Verzeichnis läuft auch still ab.
            let _ = tokio::time::timeout(Duration::from_secs(30), news.next()).await;
        }
    };
    let starting = tor.clone();
    let start = async move {
        while starting.bootstrap().await.is_err() {
            tokio::time::sleep(AGAIN).await;
        }
        std::future::pending::<()>().await
    };
    let room = Arc::new(Semaphore::new(MOST));
    let accept = async {
        loop {
            let Ok((near, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let Ok(place) = room.clone().try_acquire_owned() else { continue };
            let (tor, key) = (tor.clone(), key.clone());
            tokio::spawn(async move {
                let _ = serve(tor, key, near).await;
                drop(place);
            });
        }
    };
    tokio::join!(watch, start, accept);
    Ok(())
}

/// Läuft, bis `stop` kommt oder wegfällt.
fn run(dir: &Path, key: &str, stop: oneshot::Receiver<()>, report: impl Fn(Report) + Send + Sync + 'static) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|e| e.to_string())?;
    let result = runtime.block_on(async {
        tokio::select! {
            result = work(dir, key.into(), report) => result,
            _ = stop => Ok(()),
        }
    });
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

/// Tor in diesem Prozess. Endet, wenn das hier wegfällt.
pub struct Inside(#[allow(dead_code)] oneshot::Sender<()>);

impl Inside {
    /// `ended` läuft, wenn Tor von sich aus aufhört.
    pub fn start(dir: &Path, key: &str, report: impl Fn(Report) + Send + Sync + 'static, ended: impl FnOnce() + Send + 'static) -> Self {
        let (alive, stop) = oneshot::channel();
        let (dir, key) = (dir.to_path_buf(), key.to_string());
        std::thread::spawn(move || {
            let _ = run(&dir, &key, stop, report);
            ended();
        });
        Inside(alive)
    }
}

/// Muss jedes Programm als Allererstes aufrufen. `true`: Es war nur als Tor gestartet und ist
/// jetzt fertig.
///
/// Das Kennwort kommt über die Eingabe, in den Argumenten könnte es jeder auf dem Rechner lesen.
/// Ist die Eingabe zu Ende, ist auch Marbles zu Ende, also hören wir auf.
pub fn helper() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != ARGUMENT) {
        return false;
    }
    let Some(dir) = args.next() else { return true };
    let mut key = String::new();
    if io::stdin().lock().read_line(&mut key).is_err() || key.trim().is_empty() {
        return true;
    }
    let (alive, stop) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = io::stdin().lock().read_to_end(&mut vec![]);
        drop(alive);
        // Falls das Aufräumen hängt.
        std::thread::sleep(Duration::from_secs(5));
        std::process::exit(0);
    });
    let _ = run(Path::new(&dir), key.trim(), stop, |report| {
        let line = match report {
            Report::Port(port) => format!("port {port}"),
            Report::Ready(true) => "ready".into(),
            Report::Ready(false) => "wait".into(),
        };
        let mut out = io::stdout();
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn try_login(bytes: &[u8]) -> (io::Result<(String, u16)>, Vec<u8>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut near = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (mut far, _) = listener.accept().await.unwrap();
        near.write_all(bytes).await.unwrap();
        near.shutdown().await.unwrap();
        let result = greet(&mut far, "geheim").await;
        drop(far);
        let mut answer = vec![];
        let _ = near.read_to_end(&mut answer).await;
        (result, answer)
    }

    #[tokio::test]
    async fn only_who_knows_the_word_gets_through() {
        let to = [&[5, 1, 0, 3, 5][..], b"a.org", &[0, 80]].concat();
        let login = |name: &[u8]| [&[5, 2, 0, 2, 1, name.len() as u8][..], name, &[1, b'x'], &to].concat();
        let (result, answer) = try_login(&login(b"geheim")).await;
        assert_eq!((result.unwrap(), answer), (("a.org".into(), 80), vec![5, 2, 1, 0]));
        for name in [&b"geheim1"[..], b"geheix", b""] {
            let (result, answer) = try_login(&login(name)).await;
            assert!(result.is_err());
            assert_eq!(answer, [5, 2, 1, 1]);
        }
        // Ganz ohne Anmeldung, wie es die meisten Programme zuerst versuchen.
        let (result, answer) = try_login(&[&[5, 1, 0][..], &to].concat()).await;
        assert!(result.is_err());
        assert_eq!(answer, [5, 0xff]);
        // Auch nicht als Eingang für andere: Nur ausgehende Verbindungen.
        let bind = [&[5, 1, 2, 1, 6][..], b"geheim", &[0], &[5, 2, 0, 1, 1, 2, 3, 4, 0, 80]].concat();
        assert!(try_login(&bind).await.0.is_err());
    }
}
