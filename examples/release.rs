//! Kündigt eine neue Version an, siehe `src/release.rs`. Den Schlüssel hat nur, wer die
//! offiziellen Versionen herausgibt. Er gehört nie in dieses Projekt.
//!
//!   cargo run --release --example release new DATEI            neuen Schlüssel anlegen
//!   cargo run --release --example release sign DATEI 1.2.3     Meldung unterschreiben
//!   cargo run --release --example release urgent DATEI 1.2.3   alles darunter ist gefährdet
//!   cargo run --release --example release packages DATEI ORDNER   Liste der Pakete schreiben
//!
//! Die Meldung gibt man einer laufenden Node: `marbles release MELDUNG`. Sie reicht sie weiter.

use marbles::crypto::KeyPair;
use marbles::params::Params;
use marbles::release::{Release, Version};
use marbles::update::{LIST, List};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use zeroize::Zeroizing;

fn read(path: &str) -> Result<KeyPair, Box<dyn std::error::Error>> {
    let text = Zeroizing::new(std::fs::read_to_string(path)?);
    let mut seed = Zeroizing::new([0; 32]);
    hex::decode_to_slice(text.trim(), &mut *seed)?;
    Ok(KeyPair::slh_dsa(&seed))
}

/// Das Netz, dessen Wallets diesen Schlüssel kennen. Zum Ausprobieren auch das lokale.
fn matching(path: &str) -> Result<(Params, KeyPair), Box<dyn std::error::Error>> {
    let key = read(path)?;
    let params = [Params::testnet(), Params::regtest()].into_iter().find(|p| key.public == p.release_key);
    Ok((params.ok_or_else(|| format!("src/params.rs nennt nicht diesen Schlüssel: {}", hex::encode(&key.public)))?, key))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["new", path] => {
            let mut seed = Zeroizing::new([0; 32]);
            getrandom::fill(&mut *seed).map_err(|e| e.to_string())?;
            let mut options = OpenOptions::new();
            // Ein vorhandener Schlüssel wird nie überschrieben.
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(path)?;
            writeln!(file, "{}", *Zeroizing::new(hex::encode(*seed)))?;
            file.sync_all()?;
            println!("release_key für src/params.rs: {}", hex::encode(read(path)?.public));
        }
        ["sign" | "urgent", path, version] => {
            let (params, key) = matching(path)?;
            let version = Version::parse(version).ok_or("Version so schreiben: 1.2.3")?;
            println!("{}", Release::sign(&params, &key, version, args[0] == "urgent")?.code());
        }
        // Für die Version, aus der dieses Werkzeug gebaut ist.
        ["packages", path, dir] => {
            let (params, key) = matching(path)?;
            let text = List::sign(&params, &key, Version::own(), Path::new(dir))?;
            std::fs::write(Path::new(dir).join(LIST), text)?;
        }
        _ => return Err("Aufruf: release new DATEI | sign DATEI VERSION | urgent DATEI VERSION | packages DATEI ORDNER".into()),
    }
    Ok(())
}
