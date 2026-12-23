//! Aktualisieren gegen einen kleinen Webserver auf dem eigenen Rechner. Die Adresse steht in
//! den Regeln des lokalen Netzes fest, deshalb läuft alles in einem Test nacheinander.

use marbles::crypto::KeyPair;
use marbles::params::Params;
use marbles::release::Version;
use marbles::update::{LIST, List, PACKAGES, install};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;

const NEW: Version = Version([900, 0, 0]);
/// Die Nummer im Archiv `terminal-linux`: `tar.gz` packt jedes System aus.
const TAR: usize = 3;

fn serve(dir: PathBuf) {
    let listener = TcpListener::bind("127.0.0.1:17558").unwrap();
    std::thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let mut lines = BufReader::new(client.try_clone().unwrap()).lines().map_while(Result::ok);
            let first = lines.next().unwrap_or_default();
            lines.take_while(|l| !l.is_empty()).for_each(drop);
            let name = first.split(' ').nth(1).and_then(|p| p.strip_prefix("/download/")).unwrap_or("fehlt");
            let _ = match std::fs::read(dir.join(name)) {
                Ok(data) => {
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len());
                    client.write_all(head.as_bytes()).and_then(|()| client.write_all(&data))
                }
                Err(_) => client.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            };
        }
    });
}

/// Alle Pakete einer Version. Nur eines davon ist echt, es enthält `content`.
fn publish(web: &Path, version: Version, content: &[u8], key: u8) {
    for p in &PACKAGES {
        std::fs::write(web.join(p.file(version)), "nur ein Platzhalter").unwrap();
    }
    let inside = web.join("marbles");
    std::fs::write(&inside, content).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&inside, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let made = Command::new("tar").arg("-czf").arg(web.join(PACKAGES[TAR].file(version))).arg("-C").arg(web).arg("marbles").status();
    assert!(made.unwrap().success());
    let list = List::sign(&Params::regtest(), &KeyPair::slh_dsa(&[key; 32]), version, web).unwrap();
    std::fs::write(web.join(LIST), list).unwrap();
}

#[test]
fn only_a_signed_newer_package_is_installed() {
    if Command::new("curl").arg("--version").output().is_err() {
        // Wine hat weder curl noch tar. Windows bringt beides mit.
        return eprintln!("ÜBERSPRUNGEN: kein curl");
    }
    let dir = std::env::temp_dir().join(format!("marbles-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (web, home) = (dir.join("web"), dir.join("programm mit Lücke"));
    std::fs::create_dir_all(&web).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let target = home.join("marbles-eigener-name");
    std::fs::write(&target, "alt").unwrap();
    serve(web.clone());

    let params = Params::regtest();
    let update = || install(&params, None, &PACKAGES[TAR], &target);
    let refused = |why: &str| {
        let e = update().unwrap_err();
        assert!(e.contains(why), "{e}");
        assert_eq!(std::fs::read(&target).unwrap(), b"alt");
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 1, "nichts bleibt liegen");
    };

    refused("Laden");
    publish(&web, NEW, b"neu", 8);
    refused("Unterschrift");
    publish(&web, Version::own(), b"gleich", 7);
    refused("schon die neueste");
    publish(&web, Version([0, 0, 1]), b"uralt", 7);
    refused("schon die neueste");

    // Ein anderes Paket unter dem richtigen Namen, einmal gleich lang und einmal länger.
    publish(&web, NEW, b"neu", 7);
    let file = web.join(PACKAGES[TAR].file(NEW));
    let real = std::fs::read(&file).unwrap();
    let mut other = real.clone();
    *other.last_mut().unwrap() ^= 1;
    std::fs::write(&file, &other).unwrap();
    refused("nicht die unterschriebene");
    std::fs::write(&file, [&real[..], b"mehr"].concat()).unwrap();
    assert!(update().is_err());
    std::fs::remove_file(&file).unwrap();
    refused("Laden");
    std::fs::write(&file, &real).unwrap();

    // Eine veränderte Liste, auch wenn nur etwas dazukommt.
    let list = std::fs::read_to_string(web.join(LIST)).unwrap();
    assert!(List::read(&params, &list).is_some() && List::read(&Params::testnet(), &list).is_none());
    for bad in [list.replace("900.0.0", "901.0.0"), format!("{list}mehr"), format!("x\n{list}"), list.replace("signature ", ""), String::new()] {
        assert!(List::read(&params, &bad).is_none(), "{bad}");
    }

    assert_eq!(update(), Ok(NEW));
    assert_eq!(std::fs::read(&target).unwrap(), b"neu");
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}
