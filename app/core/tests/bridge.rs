//! Benutzt die Brücke so wie die App: nur über die C-Funktionen.

use marbles_app::*;
use std::ffi::{CStr, CString};

struct App(*mut Session, std::path::PathBuf);

impl App {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-app-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        App(Self::open(&dir), dir)
    }
    fn with(name: &str, peers: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("marbles-app-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        App(Self::open_with(&dir, peers), dir)
    }
    fn open(dir: &std::path::Path) -> *mut Session {
        Self::open_with(dir, "")
    }
    fn open_with(dir: &std::path::Path, peers: &str) -> *mut Session {
        let c = |s: &str| CString::new(s).unwrap();
        let (net, dir, peers) = (c("regtest"), c(dir.to_str().unwrap()), c(peers));
        let session = unsafe { marbles_open(net.as_ptr(), dir.as_ptr(), peers.as_ptr()) };
        assert!(!session.is_null());
        session
    }
    fn call(&self, line: &str) -> Result<String, String> {
        let line = CString::new(line).unwrap();
        let raw = unsafe { marbles_call(self.0, line.as_ptr()) };
        let reply = unsafe { CStr::from_ptr(raw) }.to_str().unwrap().to_string();
        unsafe { marbles_free(raw) };
        match reply.split_at(1) {
            ("+", text) => Ok(text.into()),
            ("-", text) => Err(text.into()),
            _ => panic!("falsche Antwort: {reply}"),
        }
    }
    fn set_up(&self) -> String {
        let words = self.call("new-words").unwrap();
        assert_eq!(words.split(' ').count(), 24);
        self.call(&format!("create {} {words}", hex::encode("nur zum Testen"))).unwrap();
        assert_eq!(self.call("connect").unwrap(), "own");
        words
    }
    fn balance(&self) -> u64 {
        let view = self.call("view").unwrap();
        let line = view.lines().find(|l| l.starts_with("balance")).unwrap();
        line.split(' ').nth(1).unwrap().parse().unwrap()
    }
}
impl Drop for App {
    fn drop(&mut self) {
        unsafe { marbles_close(self.0) };
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

#[test]
fn wallet_from_first_start_to_payment() {
    let (a, b) = (App::new("a"), App::new("b"));
    assert_eq!(a.call("wallet-exists").unwrap(), "no");
    assert!(a.call("connect").is_err(), "ohne Wallet keine Node");
    assert!(a.call("view").is_err());
    assert!(a.call("check-words drei falsche wörter").is_err());
    let words = a.set_up();
    a.call(&format!("check-words {words}")).unwrap();
    assert!(a.call(&format!("create {} {words}", hex::encode("anderes Passwort"))).is_err(), "nie überschreiben");
    assert_eq!((a.call("wallet-exists").unwrap(), a.call("params").unwrap()), ("yes".into(), "5 60 rmarble".into()));
    b.set_up();

    a.call("generate 6").unwrap();
    let before = a.balance();
    assert!(before > 0);
    let to = b.call("address").unwrap();
    a.call(&format!("check-pay {to}")).unwrap();
    assert!(a.call(&format!("check-pay {}", &to[1..])).is_err());
    assert_eq!(a.call("parse-amount 1,5").unwrap(), "150000000");
    for wrong in ["0", "", "-1", "abc", "1,5,5", "99999999999999999999"] {
        assert!(a.call(&format!("parse-amount {wrong}")).is_err(), "{wrong}");
    }
    let wrong = a.call(&format!("send {to} 1.50000000 {}", hex::encode("falsch")));
    assert!(wrong.unwrap_err().contains("Passwort falsch"));
    a.call(&format!("send {to} 1.50000000 {}", hex::encode("nur zum Testen"))).unwrap();
    assert!(a.call("view").unwrap().contains("wait out 150000000"));
    assert!(a.balance() < before);
}

#[test]
fn two_sessions_share_one_node() {
    let mut a = App::new("shared");
    a.set_up();
    let b = App(App::open(&a.1), a.1.join("gibt-es-nicht"));
    assert_eq!(b.call("connect").unwrap(), "other");
    b.call("generate 2").unwrap();
    assert!(a.call("view").unwrap().starts_with("chain 2 "));
    // Endet die fremde Node, übernimmt die zweite.
    unsafe { marbles_close(a.0) };
    a.0 = std::ptr::null_mut();
    assert!(b.call("view").unwrap_err().contains("beendet"));
    assert_eq!(b.call("connect").unwrap(), "own");
    assert!(b.call("view").unwrap().starts_with("chain 2 "));
}

/// Nach einem Neubeginn des Testnetzes öffnet die App denselben Ordner. Die alte Kette kommt beiseite, die Wallet bleibt.
#[test]
fn the_app_moves_to_the_next_network() {
    let app = App::new("next");
    app.set_up();
    let chain = |first: u8| {
        let block = [&[7; 24][..], &1u32.to_le_bytes(), &1u64.to_le_bytes(), &[first; 32], &[5; 400]].concat();
        let sum = &marbles::crypto::tagged_hash("marbles/store", &[&block]).0[..4];
        [&(block.len() as u32).to_le_bytes()[..], sum, &block].concat()
    };
    let dir = app.1.join("alt");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["wallet.txt", "wallet.addresses"] {
        std::fs::copy(app.1.join(name), dir.join(name)).unwrap();
    }
    std::fs::write(dir.join("blocks.dat"), chain(0xe6)).unwrap();
    let next = App(App::open(&dir), dir.clone());
    assert_eq!(next.call("wallet-exists").unwrap(), "yes");
    assert!(dir.join("old-network-e6e6e6e6/blocks.dat").exists());
    assert_eq!(next.call("connect").unwrap(), "own");
    assert_eq!(next.balance(), 0);
}

#[test]
fn bad_calls_do_no_harm() {
    let null = std::ptr::null();
    unsafe {
        assert!(marbles_open(null, null, null).is_null());
        let reply = marbles_call(std::ptr::null_mut(), null);
        assert_eq!(CStr::from_ptr(reply).to_bytes()[0], b'-');
        marbles_free(reply);
        marbles_free(std::ptr::null_mut());
        marbles_close(std::ptr::null_mut());
    }
    let a = App::new("bad");
    for line in ["", " ", "create", "create zz", "create ff x", "send", "unsinn", "mine fast x"] {
        assert!(a.call(line).is_err(), "{line:?}");
    }
}

/// Sofort bezahlen, wie es die Apps tun: einschalten, Rechnung zeigen, bezahlen.
#[test]
fn instant_payment_through_the_bridge() {
    use marbles::instant::{Wallets, run};
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};
    let secret = hex::encode("nur zum Testen");
    // Der Vermittler minet und hat Geld.
    let host = App::new("instant-host");
    host.set_up();
    host.call("generate 20").unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let (lines, typed) = channel::<String>();
    let (said, heard) = channel::<String>();
    let session = host.0 as usize;
    let dir = host.1.clone();
    let serving = std::thread::spawn(move || {
        // SAFETY: Der Vermittler endet vor seiner Sitzung, siehe unten.
        let session = unsafe { &*(session as *const Session) };
        let mut node = |line: &str| session.call(line);
        let mut tell = |text| drop(said.send(text));
        let params = marbles::params::Params::regtest();
        let wallets = Wallets { dir: &dir, params: &params, node: &mut node, tell: &mut tell, links: Default::default(), hosting: true, holding: false };
        run(wallets, "nur zum Testen", Some(port), move || typed.recv().ok())
    });
    lines.send("host".into()).unwrap();
    let code = loop {
        let text = heard.recv_timeout(Duration::from_secs(20)).unwrap();
        if let Some(code) = text.lines().find(|l| l.contains('+')) {
            break code.to_string();
        }
    };

    let state = |app: &App| -> Vec<String> {
        let view = app.call("view").unwrap();
        view.lines().find_map(|l| l.strip_prefix("instant ")).unwrap().split(' ').map(Into::into).collect()
    };
    assert_eq!(state(&host)[0], "none", "ohne bekannten Vermittler bietet die App nichts an");

    // Jeder Kunde hat hier seine eigene Kette. Die Zahlung über den Kanal prüft tests/instant.rs.
    let (a, b) = (App::with("instant-a", &code), App::with("instant-b", &code));
    a.set_up();
    b.set_up();
    let becomes = |app: &App, want: &str| {
        let start = Instant::now();
        while state(app)[0] != want {
            assert!(start.elapsed() < Duration::from_secs(20), "{want}: {:?}", state(app));
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    // Eine neue Wallet richtet sich ohne Zutun ein.
    becomes(&a, "empty");
    becomes(&b, "empty");
    let wrong = hex::encode("falsch falsch");
    assert!(a.call(&format!("instant-unload all {wrong}")).is_err() && a.call(&format!("unlock {wrong}")).is_err());
    assert_eq!(state(&a)[0], "empty", "falsches Passwort zahlt nichts aus");
    a.call(&format!("instant-unload all {secret}")).unwrap();
    becomes(&a, "off");
    assert!(a.call(&format!("instant-load 1 off {wrong}")).is_err());
    assert_eq!(state(&a)[0], "off", "falsches Passwort lädt nichts auf");

    let to = a.call("address").unwrap();
    assert!(a.call(&format!("check-pay {to} 1")).is_err(), "so viel ist nicht da");
    assert!(a.call(&format!("check-pay {} 1", &to[1..])).is_err());
    let bill = b.call("bill 1.5").unwrap();
    assert!(a.call(&format!("check-pay {}", &bill[..bill.len() - 1])).is_err());
    a.call("generate 6").unwrap();
    let way = a.call(&format!("check-pay {to} 1")).unwrap();
    let fee: u64 = way.strip_prefix("address 100000000 chain:").expect("mit Gebühr").parse().unwrap();
    assert!((5_000..20_000).contains(&fee), "{way}");
    let kind = a.call(&format!("check-pay {bill}")).unwrap();
    assert!(kind.starts_with("bill 150000000 rmarble1") && kind.contains(" chain:"), "{kind}");
    assert_eq!(a.call(&format!("pay {bill}")).unwrap(), "password", "ohne Weg erst das Passwort");
    // Ohne Kanal geht dieselbe Rechnung über die Kette.
    assert_eq!(a.call(&format!("pay {bill} {secret}")).unwrap(), "sent");
    let again = a.call(&format!("pay {bill} {secret}")).unwrap_err();
    assert!(again.contains("schon bezahlt"), "{again}");
    let view = a.call("view").unwrap();
    assert_eq!(view.lines().filter(|l| l.starts_with("wait out 150000000 ")).count(), 1, "{view}");

    // Nach dem Auszahlen geht Aufladen wieder.
    a.call("generate 1").unwrap();
    a.call(&format!("instant-load 1 off {secret}")).unwrap();
    becomes(&a, "opening");

    drop(lines);
    let start = Instant::now();
    while !serving.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    serving.join().unwrap().unwrap();
}
