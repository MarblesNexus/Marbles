//! Zahlen an eine Adresse über einen Vermittler, der betrügt: Er ändert Betrag, Päckchen oder Postfach, bevor er weiterreicht.
//! Und: Was der Zahlende nie wissen darf, steht in keiner seiner Dateien.
#![cfg(test)]

use super::*;
use crate::book::Own;
use crate::mailbox::Parcel;
use fips203::ml_kem_768::CipherText;
use fips203::traits::{Decaps, SerDes};
use std::path::Path;

const HONEST: usize = 0;
const LESS: usize = 1;
const MORE: usize = 2;
const OTHER_PARCEL: usize = 3;
const OTHER_BOX: usize = 4;
const NO_PARCEL: usize = 5;
const OTHER_BILL: usize = 6;

/// Die Zahl aus einer fremden Rechnung.
static BILL: Mutex<Bytes32> = Mutex::new([0; 32]);

struct Sly {
    trick: Arc<AtomicUsize>,
    /// Aus der ersten, ehrlichen Zahlung.
    parcel: Option<Box<Parcel>>,
    /// Nummern der Karten, die er angenommen hat.
    boxes: Vec<Bytes32>,
}

thread_local! {
    static SLY: RefCell<Option<Sly>> = const { RefCell::new(None) };
}
static CHANGED: AtomicUsize = AtomicUsize::new(0);

/// Was der Betrüger statt dieser Nachricht schickt. `None`: genau diese.
pub(super) fn change(packet: &Packet) -> Option<Packet> {
    SLY.with_borrow_mut(|sly| {
        let sly = sly.as_mut()?;
        let trick = sly.trick.load(Ordering::SeqCst);
        let bend = |change: &dyn Fn(&mut Order)| {
            let Packet::Orders(mut list) = packet.clone() else { return None };
            list.iter_mut().for_each(change);
            Some(Packet::Orders(list))
        };
        let changed = match packet {
            Packet::Stocked(list) => {
                sly.boxes.extend(list.iter().map(|(number, _)| *number));
                None
            }
            Packet::Parcel(_, parcel) if trick == HONEST => {
                sly.parcel = parcel.clone();
                None
            }
            Packet::Parcel(hash, _) if trick == OTHER_PARCEL => Some(Packet::Parcel(*hash, sly.parcel.clone())),
            Packet::Parcel(hash, _) if trick == NO_PARCEL => Some(Packet::Parcel(*hash, None)),
            // Statt eine eigene Rechnung anzukündigen, legt er unter der Zahl der fremden eine Karte ab.
            Packet::Expects(_) if trick == OTHER_BILL => Some(Packet::Stock(vec![Deposit { stem: *BILL.lock().unwrap(), owner: [9; 32], blob: Box::new([0; SEALED_CARD]) }])),
            _ if trick == LESS => bend(&|o| o.amount -= 1_000_000),
            _ if trick == MORE => bend(&|o| o.amount += 1),
            _ if trick == OTHER_BOX => bend(&|o| o.to.alias = *sly.boxes.iter().find(|n| **n != o.to.alias).unwrap()),
            _ => None,
        }?;
        CHANGED.fetch_add(1, Ordering::SeqCst);
        Some(changed)
    })
}

fn total(side: &Host) -> u64 {
    side.lines.as_ref().unwrap().send("status".into()).unwrap();
    let text = loop {
        let text = side.said.recv_timeout(Duration::from_secs(15)).expect("Status");
        if text.contains("  du ") {
            break text;
        }
    };
    let mine = |l: &str| l.trim().strip_prefix("du ")?.split(' ').next()?.replace('.', "").parse::<u64>().ok();
    text.lines().filter_map(mine).sum()
}

/// Zwei Kunden desselben Vermittlers und die lange Adresse des zweiten. `odd`: Wer von den dreien betrügt.
fn two_customers(open: &[Home], odd: usize, trick: &Arc<AtomicUsize>) -> (Host, Host, Host, String) {
    let mut sly = Some(Sly { trick: trick.clone(), parcel: None, boxes: vec![] });
    let mut start = |n: usize| {
        let (mut way, mut sly) = (open[n].way(None), if n == odd { sly.take() } else { None });
        let node = move |line: &str| {
            sly.take().into_iter().for_each(|s| SLY.set(Some(s)));
            way(line)
        };
        Host::start_with(&open[n], node, [n == 0, false])
    };
    let host = start(0);
    let code = host.ask("host", "Vermittler");
    let [a, b] = [1, 2].map(start);
    for (side, home) in [(&a, &open[1]), (&b, &open[2])] {
        side.ask(&format!("open {code} 4"), "Einzahlung verschickt");
        home.ask("generate 1");
    }
    let is_open = |side: &Host| {
        side.lines.as_ref().unwrap().send("status".into()).unwrap();
        std::iter::from_fn(|| side.said.recv_timeout(Duration::from_millis(300)).ok()).any(|t| t.matches(": offen, verbunden").count() == 2)
    };
    wait("die Kanäle", &open[2], || is_open(&a) && is_open(&b));
    let mut to = String::new();
    wait("die Karte", &open[2], || {
        b.lines.as_ref().unwrap().send("address".into()).unwrap();
        let text = std::iter::from_fn(|| b.said.recv_timeout(Duration::from_millis(300)).ok()).find(|t| t.starts_with("Adresse, hier"));
        text.into_iter().for_each(|t| to = t.lines().last().unwrap().into());
        !to.is_empty()
    });
    // Beim Warten entstanden viele Blöcke. Wer noch hinterherhinkt, gäbe der Zahlung eine zu knappe Frist.
    level(open, &open[2]);
    std::thread::sleep(Duration::from_millis(2_500));
    (host, a, b, to)
}

/// Der Empfänger nimmt nichts davon an, der Zahlende bekommt sein Geld zurück, und es kommt über die Kette.
#[test]
fn a_sly_host_changes_nothing_unnoticed() {
    let open = village("sly");
    open[1].ask("generate 8");
    let trick = Arc::new(AtomicUsize::new(HONEST));
    let (host, a, b, to) = two_customers(&open, 0, &trick);
    a.ask(&format!("send {to} 0.5"), "Bezahlt: 0.5");
    b.ask("sends", "Erhalten: 0.5");
    let (before, had) = ([total(&a), total(&b)], open[2].has());
    let tricks = [LESS, MORE, OTHER_PARCEL, OTHER_BOX, NO_PARCEL];
    for (n, how) in tricks.into_iter().enumerate() {
        trick.store(how, Ordering::SeqCst);
        let seen = CHANGED.load(Ordering::SeqCst);
        a.ask(&format!("send {to} 0.5 again"), "das Geld kam zurück");
        a.ask("sends", "Über die Kette gesendet: 0.5");
        assert!(CHANGED.load(Ordering::SeqCst) > seen, "{how}: Der Vermittler war ehrlich");
        assert_eq!([total(&a), total(&b)], before, "Trick {how}");
        assert!(b.said.try_iter().all(|t| !t.contains("Erhalten")), "Trick {how}");
        wait("das Geld über die Kette", &open[0], || open[2].has() == had + (n as u64 + 1) * 50_000_000);
    }
    [a, b, host].into_iter().for_each(Host::quit);
}

/// Wer eine Rechnung kennt, kann sie nicht stören, indem er beim Vermittler unter ihrer Zahl eine Karte ablegt.
#[test]
fn a_card_cannot_take_the_number_of_a_bill() {
    let open = village("belegt");
    let trick = Arc::new(AtomicUsize::new(HONEST));
    let (host, a, b, _) = two_customers(&open, 1, &trick);
    let text = b.ask("request 0.5", "marbles-pay-");
    let bill = text.split_whitespace().find(|w| w.starts_with("marbles-pay-")).unwrap();
    *BILL.lock().unwrap() = Invoice::decode(&Params::regtest(), bill).unwrap().hints[0].alias;
    let seen = CHANGED.load(Ordering::SeqCst);
    trick.store(OTHER_BILL, Ordering::SeqCst);
    a.ask("request 0.1", "marbles-pay-");
    assert!(CHANGED.load(Ordering::SeqCst) > seen, "Die Karte ging nie hinaus");
    a.ask(&format!("pay {bill}"), "Bezahlt: 0.5");
    [a, b, host].into_iter().for_each(Host::quit);
}

/// Alle Dateien eines Ordners, auch in Unterordnern.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    std::fs::read_dir(dir).unwrap().flatten().flat_map(|f| if f.path().is_dir() { files(&f.path()) } else { vec![(f.path(), std::fs::read(f.path()).unwrap_or_default())] }).collect()
}

/// Alles, was diese Wallet gesichert hat, entschlüsselt, und dazu jede Datei, wie sie ist.
fn all_of(home: &Home, wallet: &Wallet) -> Vec<(String, Vec<u8>)> {
    let kinds: [&[u8]; 9] = [
        HEADER, b"marbles-bill-v1", b"marbles-sending-v1", b"marbles-boxes-v1", b"marbles-history-v1", b"marbles-team-v1", b"marbles-plan-v1", b"marbles-safe-v1", b"marbles-safe-v2",
    ];
    let vault = Vault::open(&home.dir.join("instant")).unwrap();
    let records = vault.all("").unwrap().into_iter().map(|(name, data)| {
        // Was ein Vermittler für andere aufhebt, kann er selbst nicht lesen.
        if [".card", ".parcel", ".safe", ".watched"].iter().any(|kind| name.ends_with(kind)) {
            return (name, data);
        }
        let sealed = data.strip_prefix(HEADER).unwrap_or(&data);
        let raw = kinds.iter().find_map(|kind| seal::open(wallet, kind, sealed));
        (name.clone(), raw.unwrap_or_else(|| panic!("{name} ist nicht zu entschlüsseln, also auch nicht geprüft")))
    });
    let mut all: Vec<_> = records.collect();
    all.extend(files(&home.dir).into_iter().map(|(path, data)| (path.display().to_string(), data)));
    all
}

fn who_has(all: &[(String, Vec<u8>)], secret: &[u8]) -> Vec<String> {
    let text = hex::encode(secret);
    let has = |data: &[u8], what: &[u8]| data.windows(what.len()).any(|w| w == what);
    all.iter().filter(|(_, data)| has(data, secret) || has(data, text.as_bytes())).map(|(name, _)| name.clone()).collect()
}

/// Kennte der Zahlende den Code, hielte seine Wallet eine zurückgewiesene Zahlung für angekommen. Nach dem Sperren steht er
/// deshalb nirgends, und auch nicht das Geheimnis, aus dem er entstand. Dessen Zufall verlässt `mailbox::wrap` nie.
#[test]
fn the_payer_keeps_no_secret() {
    let open = village("secret");
    let (host, a, b, to) = two_customers(&open, 0, &Arc::default());
    b.quit();
    let b = Host::start_with(&open[2], open[2].way(None), [false, true]);
    let start = Instant::now();
    // Bis beide Kanäle verbunden sind.
    while start.elapsed() < Duration::from_secs(3) {
        let _ = b.said.recv_timeout(Duration::from_millis(100));
    }
    // Wie oft sich jeder seiner Kanäle geändert hat.
    let count = || {
        b.lines.as_ref().unwrap().send("status".into()).unwrap();
        let text = std::iter::from_fn(|| b.said.recv_timeout(PATIENCE).ok()).find(|t| t.contains("  du ")).expect("Status");
        text.lines().filter_map(|l| l.split("Zahlungen ").nth(1).map(String::from)).collect::<Vec<_>>()
    };
    let before = count();
    a.lines.as_ref().unwrap().send(format!("send {to} 0.5")).unwrap();
    let start = Instant::now();
    while !a.ask("sends", "").contains(": unterwegs") {
        assert!(start.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(50));
    }
    // Beim Empfänger muss sie auch liegen, unter Last dauert das.
    while count() == before {
        assert!(start.elapsed() < PATIENCE, "beim Empfänger kam nichts an");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_secs(1));
    [a, b, host].into_iter().for_each(Host::quit);

    let params = Params::regtest();
    let [payer, receiver] = [1, 2].map(|n| WalletFile::open(&open[n].dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap());
    let vault = Vault::open(&open[1].dir.join("instant")).unwrap();
    let (amount, hash, parcel) = direct::parcels(&vault, &payer, &params).remove(0);
    drop(vault);
    let opened = (0..200).find_map(|n| {
        let mailbox = receiver.mailbox(n);
        let code = mailbox.unwrap(params.network_id, &parcel, &receiver.address_at(Own::long(n)), amount, &hash)?;
        Some((code, mailbox.dk.try_decaps(&CipherText::try_from_bytes(*parcel).unwrap()).unwrap().into_bytes()))
    });
    let (code, shared) = opened.expect("der Empfänger kann es öffnen");
    let (his, mine) = (all_of(&open[2], &receiver), all_of(&open[1], &payer));
    assert!(!who_has(&his, &code).is_empty(), "die Suche findet ihn beim Empfänger");
    assert!(!who_has(&mine, &parcel[..]).is_empty(), "und beim Zahlenden das Päckchen");
    assert_eq!((who_has(&mine, &code), who_has(&mine, &shared)), (vec![], vec![]));
    let hosts = all_of(&open[0], &WalletFile::open(&open[0].dir.join("wallet.txt")).unwrap().unlock(PASSWORD).unwrap());
    assert_eq!((who_has(&hosts, &code), who_has(&hosts, &shared)), (vec![], vec![]), "auch der Vermittler kennt ihn nicht");
}
