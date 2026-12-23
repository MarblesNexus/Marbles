//! Zahlen an eine Adresse, wenn es schiefgeht: alte Kopien, Abstürze, zu wenig Zeit. Der gute Fall steht in `instant.rs`.

use super::*;
use marbles::signer::Signer;

/// Ein Befehl der Wallet, an der laufenden Oberfläche vorbei.
fn sign(home: &Home, words: &[&str]) -> Result<String, String> {
    let mut node = |line: &str| control::send(&home.dir, line).unwrap();
    Signer { dir: &home.dir, params: &Params::regtest(), node: &mut node }.run(words, PASSWORD)
}

/// Kennungen der eigenen Zahlungen, die auf einen Block warten.
fn waiting(home: &Home) -> Vec<String> {
    let view = home.ask("view");
    view.lines().filter_map(|l| l.strip_prefix("wait ")).map(|l| l.split(' ').nth(3).unwrap().into()).collect()
}

fn wait_for(side: &Side, part: &str) {
    let start = Instant::now();
    while !sends(side).contains(part) {
        assert!(start.elapsed() < PATIENCE, "„{part}“ kam nicht: {}", sends(side));
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn first_id(side: &Side) -> String {
    sends(side).split(' ').next().unwrap().into()
}

/// Der Empfänger geht, und der Vermittler hat es gemerkt.
fn send_away(sides: &mut Vec<Side>) -> (Side, Side) {
    sides.pop().unwrap().quit();
    let (h, a) = (sides.pop().unwrap(), sides.pop().unwrap());
    h.wait("Verbindung getrennt");
    (a, h)
}

/// Aus einem Platz bezahlt, der danach umzog. Dann kommt eine Kopie aus der Zeit, als das Geld noch unterwegs war, und
/// schließt allein. Der Vermittler räumt den Platz mit dem Code: Ihr Stand galt nie, also beweist er nichts.
fn old_copy_in_a_cleared_seat(name: &str, by_bill: bool) {
    let (homes, host, code, mut all) = crowd_with(name, 2, 130, 4);
    let own = number(&all[0], "balance");
    host.type_in(&format!("pay {}", all[0].bill(MARBLE).unwrap()));
    wait_until("Geld im Platz", || number(&all[0], "balance") == own + MARBLE);
    let rest = own - 30_000_000;
    let bill = request(&host, &format!("{}.{:08}", rest / MARBLE, rest % MARBLE));
    assert_eq!(all[0].pay(&bill, rest, true).unwrap(), "paid");
    std::thread::sleep(Duration::from_secs(1));
    all.drain(..).for_each(drop);

    let b = homes[2].start();
    let to = long_address(&b);
    b.quit();
    let (a, b) = (homes[1].start(), homes[2].start_with(false, true));
    [&a, &b].into_iter().for_each(|s| (0..2).for_each(|_| drop(s.wait("verbunden"))));
    std::thread::sleep(Duration::from_secs(1));
    let bill = by_bill.then(|| request(&b, "0.6"));
    a.type_in(&bill.as_ref().map_or(format!("send {to} 0.6"), |bill| format!("pay {bill}")));
    let start = Instant::now();
    // Der Platz ist der Kanal, in dem jetzt nur noch 0,4 weniger die Maut liegen.
    let seat = loop {
        a.type_in("status");
        let text = a.wait("  du ");
        let lines: Vec<_> = text.lines().collect();
        if let Some(at) = lines.iter().position(|l| l.contains("du 0.39")) {
            break lines[at - 1].split(' ').nth(1).unwrap().trim_end_matches(':').to_string();
        }
        assert!(start.elapsed() < PATIENCE, "nicht aus dem Platz bezahlt: {text}");
        std::thread::sleep(Duration::from_millis(100));
    };
    std::thread::sleep(Duration::from_millis(500));
    a.quit();
    let old = std::fs::read(homes[1].file()).unwrap();
    b.quit();
    let (a, b) = (homes[1].start(), homes[2].start());
    a.wait("Bezahlt: 0.6");
    a.quit();

    // Der Kunde hört auf: Der Platz zieht um, und der Vermittler kennt danach den Code.
    let s = homes[1].serve();
    s.keep(std::slice::from_ref(&code)).unwrap();
    wait_until("bereit", || value(&s, "state") == "ready");
    s.turn_off().unwrap();
    std::thread::sleep(Duration::from_secs(8));
    drop(s);
    host.quit();
    let had = homes[2].has() + total(&b, 2);

    std::fs::write(homes[1].file(), &old).unwrap();
    let a = homes[1].start();
    let (start, mut host, mut found) = (Instant::now(), None, None);
    while found.is_none() {
        if host.is_none() {
            a.type_in("close-alone");
        }
        homes[0].ask("generate 1");
        same_height(&homes);
        while let Ok(text) = a.heard.recv_timeout(Duration::from_millis(1_200)) {
            if ["das Geld ist zurück", "das Geld kam zurück", "ist unklar"].iter().any(|p| text.contains(p)) {
                found = Some(text);
            } else if host.is_none() && text.contains(&format!("{seat}: wird auf der Kette ausgezahlt")) {
                host = Some(homes[0].start_as(true));
            }
        }
        assert!(start.elapsed() < 6 * PATIENCE, "nichts entschieden");
    }
    let text = found.unwrap();
    assert!(text.contains("unklar"), "{text}");
    if let Some(bill) = bill {
        a.type_in(&format!("pay {bill}"));
        a.wait("schon bezahlt oder noch unterwegs");
    } else {
        a.type_in(&format!("send-chain {}", first_id(&a)));
        a.wait("Das geht nur, wenn das Geld sicher zurück ist");
    }
    homes[0].ask("generate 2");
    same_height(&homes);
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!(homes[2].has() + total(&b, 2), had);
    [Some(a), Some(b), host].into_iter().flatten().for_each(Side::quit);
}

#[test]
fn an_old_copy_in_a_cleared_seat_proves_nothing() {
    old_copy_in_a_cleared_seat("raum-adresse", false);
}

#[test]
fn a_bill_from_a_cleared_seat_stays_locked() {
    old_copy_in_a_cleared_seat("raum-rechnung", true);
}

/// Dieselbe Zahlung zweimal, so schnell es geht. Jede hat ihr eigenes Guthaben, also kommen beide an.
#[test]
fn two_quick_payments_are_two_payments() {
    let (homes, mut sides) = line_of("direkt-zwei", 1);
    let to = long_address(&sides[2]);
    let had = homes[2].has();
    let (a, h) = send_away(&mut sides);
    (0..2).for_each(|_| a.type_in(&format!("send {to} 1 again")));
    (0..2).for_each(|_| drop(a.wait("Über die Kette gesendet: 1")));
    (0..2).for_each(|_| drop(settle(&homes, &a, "Über die Kette angekommen: 1")));
    assert_eq!(sends(&a).matches("über die Kette angekommen").count(), 2);
    assert_eq!(homes[2].has(), had + 2 * MARBLE);
    [a, h].into_iter().for_each(Side::quit);
}

/// „Kommt sofort an“ steht nur da, solange es den Kanal gibt. Ist die Leitung kurz weg, gibt es ihn noch. Nach einem neuen
/// beim selben Vermittler liegt dort auch die Karte wieder.
#[test]
fn an_address_promises_only_what_the_channel_can_keep() {
    let (homes, mut sides) = line_of("direkt-zu", 1);
    let shown = |side: &Side| {
        side.type_in("address");
        side.wait_any(&["Adresse, hier", "Hier kommt Geld nur"])
    };
    let to = long_address(&sides[2]);
    sides.remove(1).quit();
    sides[1].wait("Verbindung getrennt");
    assert!(shown(&sides[1]).contains(&to), "der Vermittler ist nur kurz weg");
    sides.insert(1, homes[1].start_as(true));
    let [a, h, b] = &sides[..] else { unreachable!() };
    [a, b].into_iter().for_each(|s| drop(s.wait(": verbunden")));

    b.type_in("close");
    let start = Instant::now();
    while shown(b).starts_with("Adresse, hier") {
        assert!(start.elapsed() < PATIENCE, "der Kanal ist zu, und die Adresse verspricht es weiter");
        std::thread::sleep(Duration::from_millis(200));
    }
    for _ in 0..14 {
        homes[0].ask("generate 1");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_100));
    }
    assert!(shown(b).starts_with("Hier kommt Geld nur"));

    b.type_in("invite");
    let invite = b.wait("Einladung").lines().last().unwrap().to_string();
    h.type_in(&format!("open {invite} 3"));
    h.wait("Einzahlung verschickt");
    let start = Instant::now();
    let to = loop {
        homes[0].ask("generate 1");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_100));
        if let Some(to) = shown(b).strip_prefix("Adresse, hier") {
            break to.lines().last().unwrap().to_string();
        }
        assert!(start.elapsed() < 2 * PATIENCE, "keine neue Karte");
    };
    a.type_in(&format!("send {to} 1"));
    a.wait_any(&["Bezahlt: 1", "aus dem Tresor"]).contains("Bezahlt").then_some(()).expect("nicht sofort");
    sides.into_iter().for_each(Side::quit);
}

/// Die Zahlung über die Kette bestand aus mehreren Guthaben, und eines davon ging anderswo hinaus. Sie kann nie mehr gelten,
/// also darf der Nutzer sie noch einmal schicken.
#[test]
fn a_payment_that_can_never_arrive_ends() {
    let (mut homes, mut sides) = line_of("direkt-tot", 1);
    let to = long_address(&sides[2]);
    sides.remove(0).quit();
    // Sie erreicht das Netz nie.
    homes[0].full = Some(Arc::default());
    let a = homes[0].start();
    a.wait(": verbunden");
    let (vault, had) = (homes[0].has(), homes[2].has());
    let amount = vault / 2;
    let text = |units: u64| format!("{}.{:08}", units / MARBLE, units % MARBLE);
    a.type_in(&format!("send {to} {}", text(amount)));
    a.wait("Über die Kette gesendet");
    assert!(waiting(&homes[0]).is_empty());
    let other = homes[1].ask("address");
    sign(&homes[0], &["send", &other, &text(vault / 4 * 3)]).unwrap();
    settle(&homes, &a, "Nicht gesendet: Ein Guthaben dieser Zahlung ging anderswo hinaus");
    assert!(sends(&a).contains("zurück, nicht gesendet"));
    assert_eq!(homes[2].has(), had);
    let id = first_id(&a);
    a.quit();

    homes[0].full = None;
    let a = homes[0].start();
    a.type_in(&format!("send-chain {id}"));
    a.wait("Über die Kette gesendet");
    settle(&homes, &a, "Über die Kette angekommen");
    assert_eq!(homes[2].has(), had + amount);
    a.quit();
    sides.into_iter().for_each(Side::quit);
}

/// Die erste Fassung geht verloren, taucht nach einem Absturz wieder auf und wird während des nächsten beschleunigt. Am Ende
/// kommt eine an, und der Auftrag erkennt sie.
#[test]
fn a_faster_version_counts_as_the_same_payment() {
    let (mut homes, mut sides) = line_of("direkt-eilig", 1);
    let to = long_address(&sides[2]);
    let (a, h) = send_away(&mut sides);
    a.quit();
    homes[0].full = Some(Arc::default());
    let a = homes[0].start();
    a.wait(": verbunden");
    let had = homes[2].has();
    a.type_in(&format!("send {to} 1"));
    a.wait("Über die Kette gesendet: 1");
    homes[0].ask("generate 2");
    same_height(&homes);
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(waiting(&homes[0]).is_empty() && homes[2].has() == had);
    a.quit();

    homes[0].full = None;
    let a = homes[0].start();
    wait_until("dieselben Bytes noch einmal", || waiting(&homes[0]).len() == 1);
    a.quit();
    let slow = waiting(&homes[0]).remove(0);
    sign(&homes[0], &["speedup", &slow]).unwrap();
    let fast = waiting(&homes[0]);
    assert!(fast.len() == 1 && fast[0] != slow);
    let a = homes[0].start();
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!(waiting(&homes[0]), fast, "die langsame verdrängt sie nicht");
    settle(&homes, &a, "Über die Kette angekommen: 1");
    assert_eq!(homes[2].has(), had + MARBLE);
    [a, h].into_iter().for_each(Side::quit);
}

/// Echte Kopien der Datei aus allen sechs Zuständen, jede erst lange danach zurückgespielt.
#[test]
fn a_copy_of_any_state_pays_nothing_again() {
    let (homes, mut sides) = line_of("direkt-alle", 1);
    let to = long_address(&sides[2]);
    sides.drain(..).for_each(Side::quit);
    let copy = || std::fs::read(homes[0].file()).unwrap();
    let old: Vec<_> = homes.iter().map(|h| std::fs::read(h.file()).unwrap()).collect();
    let mut copies = vec![];

    // Unterwegs, und dann weiß außer dem Zahlenden niemand mehr davon.
    let (h, b, a) = (homes[1].start_as(true), homes[2].start_with(false, true), homes[0].start());
    (0..2).for_each(|_| drop(h.wait("verbunden")));
    std::thread::sleep(Duration::from_millis(700));
    a.type_in(&format!("send {to} 1"));
    wait_for(&a, ": unterwegs");
    std::thread::sleep(Duration::from_millis(500));
    [a, h, b].into_iter().for_each(Side::quit);
    copies.push((copy(), Some("ist unklar"), "ungeklärt"));
    (1..3).for_each(|n| std::fs::write(homes[n].file(), &old[n]).unwrap());

    let (h, b, a) = (homes[1].start_as(true), homes[2].start(), homes[0].start());
    a.wait("send-chain");
    let id = first_id(&a);
    a.quit();
    copies.push((copy(), Some("ist unklar"), "ungeklärt"));
    let a = homes[0].start();
    a.type_in(&format!("send-chain {id}"));
    a.wait("Über die Kette gesendet: 1");
    a.quit();
    copies.push((copy(), Some("Über die Kette angekommen: 1"), "über die Kette angekommen"));
    let a = homes[0].start();
    settle(&homes, &a, "Über die Kette angekommen: 1");
    a.quit();
    copies.push((copy(), None, "über die Kette angekommen"));
    let a = homes[0].start();
    a.wait(": verbunden");
    std::thread::sleep(Duration::from_secs(1));
    a.type_in(&format!("send {to} 0.5"));
    a.wait("Bezahlt: 0.5");
    std::thread::sleep(Duration::from_millis(500));
    a.quit();
    copies.push((copy(), None, ": angekommen"));

    let (vault, had) = (homes[0].has(), homes[2].has() + total(&b, 1));
    let mut n = 0;
    while n < copies.len() {
        let (data, said, state) = &copies[n];
        std::fs::write(homes[0].file(), data).unwrap();
        let a = homes[0].start();
        said.iter().for_each(|part| drop(a.wait(part)));
        assert!(sends(&a).contains(state), "Kopie {n}: {}", sends(&a));
        for line in sends(&a).lines() {
            a.type_in(&format!("send-chain {}", line.split(' ').next().unwrap()));
            a.wait("Das geht nur, wenn das Geld sicher zurück ist");
        }
        homes[0].ask("generate 2");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_500));
        assert_eq!(homes[2].has() + total(&b, 1), had, "Kopie {n}");
        assert!(homes[0].has() >= vault, "Kopie {n}");
        a.quit();
        if n == 0 {
            copies.push((copy(), None, "ungeklärt"));
        }
        n += 1;
    }
    assert_eq!(n, 6);
    [h, b].into_iter().for_each(Side::quit);
}

/// Der Vermittler hat die Sperre angenommen und geht aus, bevor er sie weiterreicht. Seine Zusage kam nie an, und der
/// Empfänger ist nicht da. Danach gibt er das Geld zurück, statt es aufzuheben.
#[test]
fn a_host_that_stops_halfway_gives_the_money_back() {
    let leak = Leak { armed: Arc::new(AtomicUsize::new(OPEN)) };
    let (homes, mut sides) = line_through("direkt-halb", 1, |n, invite| if n == 0 { leak.reroute(&invite) } else { invite });
    let to = long_address(&sides[2]);
    let had = homes[2].has();
    let (a, h) = send_away(&mut sides);
    let before = total(&a, 1);
    leak.armed.store(ARMED, Ordering::SeqCst);
    a.type_in(&format!("send {to} 1"));
    let start = Instant::now();
    while leak.armed.load(Ordering::SeqCst) != CUT || !sends(&a).contains(": unterwegs") {
        assert!(start.elapsed() < PATIENCE, "{}", sends(&a));
        std::thread::sleep(Duration::from_millis(50));
    }
    h.quit();
    assert_eq!(homes[1].records("parcel").len(), 1, "das Päckchen liegt beim Auftrag");
    leak.armed.store(OPEN, Ordering::SeqCst);
    let h = homes[1].start_as(true);
    let text = a.wait_any(&["das Geld kam zurück", "das Geld ist zurück"]);
    if text.contains("send-chain") {
        assert!(sends(&a).contains("zurück, nicht gesendet"));
        a.type_in(&format!("send-chain {}", first_id(&a)));
    }
    settle(&homes, &a, "Über die Kette angekommen: 1");
    assert_eq!((total(&a, 1), homes[2].has()), (before, had + MARBLE));
    assert!(homes[1].records("parcel").is_empty());
    let b = homes[2].start();
    b.wait(": verbunden");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(total(&b, 1), 0, "nichts lag für ihn bereit");
    [a, h, b].into_iter().for_each(Side::quit);
}

/// Der Empfänger kennt den Code, sagt ihn niemandem und spielt dann eine Kopie von vorher ein. Das Päckchen bekommt er noch
/// einmal, und bezahlt wird einmal.
#[test]
fn a_receiver_from_an_old_copy_gets_the_parcel_again() {
    let (homes, mut sides) = line_of("direkt-empf", 1);
    let to = long_address(&sides[2]);
    let had = total(&sides[2], 1);
    sides.pop().unwrap().quit();
    let old = std::fs::read(homes[2].file()).unwrap();
    let b = homes[2].start_with(false, true);
    b.wait(": verbunden");
    std::thread::sleep(Duration::from_millis(700));
    sides[0].type_in(&format!("send {to} 1"));
    wait_until("das Geld beim Empfänger", || !homes[2].records("bill").is_empty());
    b.quit();
    assert_eq!(homes[1].records("parcel").len(), 1);
    std::fs::write(homes[2].file(), &old).unwrap();
    assert!(homes[2].records("bill").is_empty(), "er weiß nichts mehr davon");
    let b = homes[2].start();
    b.wait("Erhalten: 1");
    sides[0].wait("Bezahlt: 1");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(total(&b, 1), had + MARBLE);
    assert!(homes[1].records("parcel").is_empty());
    b.quit();
    sides.into_iter().for_each(Side::quit);
}

/// Kaum hat der Empfänger angenommen, ist der Vermittler weg. Er holt sich das Geld über die Kette, und der Vermittler findet
/// dort den Code für den Zahlenden.
#[test]
fn a_receiver_takes_the_money_from_the_chain() {
    let (homes, mut sides) = line_of("direkt-hol", 1);
    let to = long_address(&sides[2]);
    let had = homes[2].has() + total(&sides[2], 1);
    sides.pop().unwrap().quit();
    let b = homes[2].start_with(false, true);
    b.wait(": verbunden");
    std::thread::sleep(Duration::from_millis(700));
    sides[0].type_in(&format!("send {to} 1"));
    wait_until("das Geld beim Empfänger", || !homes[2].records("bill").is_empty());
    std::thread::sleep(Duration::from_millis(500));
    b.quit();
    sides.pop().unwrap().quit();
    let b = homes[2].start();
    b.type_in("close-alone");
    b.wait("Eingereicht");
    let start = Instant::now();
    while homes[2].has() + 1_000_000 < had + MARBLE {
        homes[0].ask("generate 3");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_100));
        assert!(start.elapsed() < 3 * PATIENCE, "{} statt {}", homes[2].has(), had + MARBLE);
    }
    assert!(homes[2].has() <= had + MARBLE);
    assert!(sends(&sides[0]).contains(": unterwegs"));
    let h = homes[1].start_as(true);
    sides[0].wait("Bezahlt: 1");
    [h, b].into_iter().chain(sides).for_each(Side::quit);
}

fn text_of(units: u64) -> String {
    format!("{}.{:08}", units / MARBLE, units % MARBLE)
}

/// Ein Guthaben der Zahlung fehlt samt seiner Herkunft und kommt dann wieder. Bis dahin heißt es nie „nicht gesendet“, denn
/// dann gilt die alte Zahlung wieder. Wer neu sendet, zahlt trotzdem nur einmal.
#[test]
fn a_coin_that_may_return_never_means_not_sent() {
    let (mut homes, mut sides) = line_of("direkt-luecke", 1);
    let to = long_address(&sides[2]);
    let (a, h) = send_away(&mut sides);
    a.quit();
    let gap = Arc::new(Mutex::new(Gap::default()));
    homes[0].gap = Some(gap.clone());
    let a = homes[0].start();
    a.wait(": verbunden");
    let (vault, had) = (homes[0].has(), homes[2].has());
    let amount = vault / 2;
    a.type_in(&format!("send {to} {}", text_of(amount)));
    a.wait("Noch nicht angenommen");
    let text = settle(&homes, &a, "hängen fest");
    let id = first_id(&a);
    assert!(text.ends_with(&format!("send-chain {id}")), "{text}");
    assert!(!sends(&a).contains("zurück") && !sends(&a).contains("ungeklärt"), "{}", sends(&a));
    a.type_in(&format!("send-drop {id}"));
    a.wait("Verwerfen geht nur");
    a.type_in(&format!("send {to} 1"));
    a.wait("läuft schon eine Zahlung");

    // Die neue Fassung wartet, da taucht das Guthaben wieder auf, und jemand hat die alte noch.
    a.type_in(&format!("send-chain {id}"));
    a.wait("Über die Kette gesendet");
    let old = std::mem::take(&mut gap.lock().unwrap().tx);
    gap.lock().unwrap().coin = Some("keines".into());
    let _ = control::send(&homes[1].dir, &format!("submit {old}"));
    settle(&homes, &a, "Über die Kette angekommen");
    homes[0].ask("generate 3");
    same_height(&homes);
    assert_eq!(homes[2].has(), had + amount);
    [a, h].into_iter().for_each(Side::quit);
}

/// Verworfen ist verworfen: Danach geht der Auftrag auch von Hand nicht mehr hinaus.
#[test]
fn a_dropped_payment_is_never_sent() {
    let (homes, mut sides) = line_of("direkt-verworfen", 1);
    let to = long_address(&sides[2]);
    let had = homes[2].has();
    let (a, h) = send_away(&mut sides);
    a.type_in(&format!("send {to} 1"));
    a.wait("Über die Kette gesendet: 1");
    let id = first_id(&a);
    a.type_in(&format!("send-drop {id}"));
    a.wait("Verwerfen geht nur");
    a.quit();
    // So steht er da, wenn das Geld erst spät zurückkam.
    turn_back(&homes[0], BACK);
    let a = homes[0].start();
    a.type_in(&format!("send-drop {id}"));
    a.wait("Verworfen");
    for _ in 0..2 {
        assert!(sends(&a).contains("verworfen, nicht gesendet"));
        a.type_in(&format!("send-chain {id}"));
        a.wait("Das geht nur, wenn das Geld sicher zurück ist");
        // Die eine, die schon im Netz war, kommt an. Mehr nicht.
        homes[0].ask("generate 12");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_500));
        assert_eq!(homes[2].has(), had + MARBLE);
    }
    [a, h].into_iter().for_each(Side::quit);
}

/// Die Zeilen der Anzeige, die so anfangen.
fn lines(desk: &Desk, start: &str) -> Vec<String> {
    let view = desk.line("view").unwrap().unwrap();
    view.lines().filter(|l| l.starts_with(start)).map(Into::into).collect()
}

fn line(desk: &Desk, start: &str) -> String {
    lines(desk, start).into_iter().next().unwrap_or_default()
}

/// Was das Fenster einer App zu dieser Zahlung schickt, noch ohne Passwort.
fn window(desk: &Desk, to: &str, amount: &str) -> String {
    let way = desk.line(&format!("check-pay {to} {amount}")).unwrap().unwrap();
    let word = |start: &str| way.split(' ').find_map(|w| w.strip_prefix(start)).unwrap_or_default();
    let most: u64 = word("vault:").split_once(':').map_or(0, |(_, fee)| fee.parse().unwrap());
    assert_eq!(word("tag:").len(), 32, "{way}");
    format!("send-now {} {to} {amount} {} {most}", word("tag:"), if way.ends_with(" again") { "again" } else { "once" })
}

/// Vermittler, A und B, beide Apps aufgeladen, und die lange Adresse von B. Im Tresor von A liegt nur, was B ihm schickt.
/// `node`: Was die Node von A vor jeder Antwort noch tut.
fn two_apps(name: &str, gifts: &[&str], node: impl Fn(&str) -> Result<(), String> + Send + 'static) -> (Vec<Home>, Side, [Desk; 2], String) {
    let mut homes = vec![Home::new(&format!("{name}-host"), &[])];
    for n in ["a", "b"] {
        homes.push(Home::new(&format!("{name}-{n}"), &[homes[0].addr()]));
    }
    for (n, blocks) in [(0, 20), (2, 40), (0, 12)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let host = homes[0].start_as(true);
    let code = host_code(&host);
    let way = Mutex::new((node, homes[1].way()));
    let ask = move |line: &str| {
        let way = way.lock().unwrap();
        (way.0)(line).and_then(|()| (way.1)(line))
    };
    let a = Desk::new(homes[1].dir.clone(), Params::regtest(), Links::default(), vec![code.clone()], true, Arc::new(ask));
    let b = desk_of(&homes[2], &code);
    for gift in gifts {
        let own = line(&a, "receive ")["receive ".len()..].to_string();
        b.line(&format!("send {own} {gift} {}", hex::encode(PASSWORD))).unwrap().unwrap();
        mine(&homes, 2);
    }
    homes[0].ask("generate 12");
    same_height(&homes);
    a.line(&load(2_000_000_000)).unwrap().unwrap();
    fill(&b);
    mine_until(&homes, "beide", || can_receive(&b) && quick(&a).0 == "ready" && !lines(&b, "short ").is_empty());
    homes[0].ask("generate 12");
    same_height(&homes);
    std::thread::sleep(Duration::from_secs(2));
    let to = line(&b, "receive ")["receive ".len()..].to_string();
    (homes, host, [a, b], to)
}

/// Nach diesem Auftrag bezahlt A dreimal, während der alte und der neue Kanal beide offen sind: an die Adresse, auf eine
/// Rechnung und wieder an die Adresse. `run`: was Marble Run vom Klick an und nach jeder Zahlung zeigt. Alles andere liegt im Tresor.
fn pay_while_both_are_open(name: &str, order: &str, amounts: [u64; 3], run: [u64; 4]) {
    let (homes, host, [a, b], to) = two_apps(name, &["40", "40"], |_| Ok(()));
    let password = hex::encode(PASSWORD);
    let goal = || <[u64; 2]>::try_from(numbers(&a, "goal ")).unwrap();
    a.line(order).unwrap().unwrap();
    let all: u64 = goal().iter().sum();
    let check = |paid: u64, run: u64| {
        let [vault, inside] = goal();
        let near = |a: u64, b: u64| a.abs_diff(b) < MARBLE / 50;
        assert!(near(inside, run * MARBLE) && near(vault + inside, all - paid * MARBLE), "nach {paid} soll {run}, zeigt {vault} {inside} von {all}");
    };
    check(0, run[0]);
    for _ in 0..30 {
        if numbers(&a, "instant ")[0] > 20 * MARBLE {
            break;
        }
        mine(&homes, 1);
    }
    assert_eq!(numbers(&a, "instant ")[0], (20 + run[0]) * MARBLE, "beide sind offen");
    let mut paid = 0;
    for (n, amount) in amounts.into_iter().enumerate() {
        let order = if n == 1 { format!("pay {} {password}", b.line(&format!("bill {amount}")).unwrap().unwrap()) } else { format!("{} {password}", window(&a, &to, &amount.to_string())) };
        assert_eq!(a.line(&order).unwrap().unwrap(), "paid");
        paid += amount;
        check(paid, run[n + 1]);
    }
    mine_until(&homes, "das Ende", || shown(&a)[2] == 0);
    mine(&homes, 2);
    check(paid, run[3]);
    assert_eq!(numbers(&a, "instant ")[0], goal()[1]);
    drop((a, b));
    host.quit();
}

/// Bezahlt wird aus dem neuen Kanal, und Marble Run sinkt sofort. Aus dem alten bezahlt blieb es bis 0.8.4 stehen, und der
/// Betrag fehlte am Ende im Tresor.
#[test]
fn paying_while_loading_lowers_marble_run() {
    pay_while_both_are_open("sinkt", &load(5 * MARBLE), [10, 2, 1], [25, 15, 13, 12]);
}

/// Was der neue nicht mehr hergibt, geht weiter sofort aus dem alten.
#[test]
fn a_large_payment_still_uses_the_old_channel() {
    pay_while_both_are_open("reicht", &format!("instant-unload 14 {}", hex::encode(PASSWORD)), [2, 1, 5], [6, 4, 3, 3]);
}

/// Die Node hängt so lange, dass die App keine Antwort mehr bekommt. Danach drückt der Nutzer im selben Fenster noch einmal.
fn second_press(again: &str) {
    let gate = Arc::new(Mutex::new(()));
    let shut = gate.clone();
    let (homes, host, [a, b], to) = two_apps(&format!("nochmal-{again}"), &["40", "40"], move |_| {
        drop(shut.lock().unwrap());
        Ok(())
    });
    let ask = |line: &str| a.line(line).unwrap().unwrap();
    wait_until("die Leitung", || ask(&window(&a, &to, "0.5")) == "paid");
    std::thread::sleep(Duration::from_secs(1));
    let (quick, vault) = (shown(&b)[1], homes[2].has());
    let press = format!("{} {}", window(&a, &to, "3").replace(" once ", &format!(" {again} ")), hex::encode(PASSWORD));
    assert!(press.contains(&format!(" {again} ")));
    let shut = gate.lock().unwrap();
    assert_eq!(ask(&press), "unknown");
    drop(shut);
    // Nach dem Hänger verbindet sich die Wallet neu. Dauert das unter Last zu lange, geht es auch hier aus dem Tresor.
    let start = Instant::now();
    // Mit `lock-` ist sie noch sofort unterwegs, sonst steht dort die Zahlung aus dem Tresor.
    while shown(&b)[1] == quick && lines(&a, "wait out").iter().all(|l| l.contains(" lock-")) {
        assert!(start.elapsed() < 3 * PATIENCE, "das Geld kam nicht");
        std::thread::sleep(Duration::from_millis(50));
    }
    let is_quick = shown(&b)[1] > quick;
    for _ in 0..2 {
        let answer = ask(&press);
        assert!(if is_quick { answer == "paid" } else { answer.starts_with("vault ") }, "{answer}");
    }
    // Dasselbe Fenster kann nichts anderes bezahlen.
    let other = a.line(&press.replace(" 3 ", " 2 ")).unwrap();
    assert!(other.unwrap_err().contains("zu einer anderen Zahlung"));
    std::thread::sleep(Duration::from_secs(2));
    mine(&homes, 2);
    assert_eq!((shown(&b)[1] - quick) + (homes[2].has() - vault), 3 * MARBLE);
    drop((a, b));
    host.quit();
}

#[test]
fn a_second_press_does_not_pay_twice() {
    second_press("once");
}

#[test]
fn a_second_press_does_not_pay_twice_even_if_allowed() {
    second_press("again");
}

/// Ein kleines altes und ein großes frisches Guthaben: Das alte muss hinein und reicht allein nicht. Trotzdem kostet es nie
/// mehr, als vorher dastand, und wer weniger erlaubt, wird gefragt.
#[test]
fn the_vault_never_costs_more_than_shown() {
    let (homes, host, [a, b], to) = two_apps("gebuehr", &["0.6", "40"], |_| Ok(()));
    let password = hex::encode(PASSWORD);
    let ask = |line: &str| a.line(line).unwrap().unwrap();
    let short = line(&b, "short ")["short ".len()..].to_string();
    ask(&format!("send {short} 1 {password}"));
    mine(&homes, 2);
    let press = window(&a, &to, "1");
    let (start, said) = press.rsplit_once(' ').unwrap();
    let said: u64 = said.parse().unwrap();
    drop(b);
    host.wait("Verbindung getrennt");
    let had = homes[2].has();
    assert_eq!(ask(&press), "password");
    let id = line(&a, "order ").split(' ').nth(1).unwrap().to_string();
    let fee: u64 = ask(&format!("order-fee {id}")).parse().unwrap();
    assert!(0 < fee && fee <= said, "{fee} statt höchstens {said}");
    let less = fee - 1;
    for line in [format!("{start} 0 {password}"), format!("{start} {less} {password}"), format!("order-send {id} {less} {password}")] {
        assert_eq!(ask(&line), format!("fee {fee}"));
    }
    assert!(lines(&a, "wait out").is_empty() && lines(&a, "order ").len() == 1);
    // Von der Karte aus gesendet. Das Fenster von vorhin sendet danach nichts mehr.
    assert_eq!(ask(&format!("order-send {id} {fee} {password}")), format!("vault {fee}"));
    assert_eq!(ask(&format!("{press} {password}")), format!("vault {fee}"));
    mine(&homes, 3);
    assert_eq!(homes[2].has(), had + MARBLE);
    drop(a);
    host.quit();
}

/// Mit Passwort scheitert es einmal, weil die Node kurz nicht antwortet. Derselbe Druck danach bezahlt, und nur einmal. Im
/// Tresor liegt dabei nur ein einziges Guthaben, und das hält der Auftrag selbst fest.
#[test]
fn a_failed_press_can_be_repeated() {
    let is_down = Arc::new(AtomicBool::new(false));
    let down = is_down.clone();
    let (homes, host, [a, b], to) = two_apps("gescheitert", &["40"], move |line| {
        if down.load(Ordering::SeqCst) && line.starts_with("funds") { Err("Die Node antwortet nicht".into()) } else { Ok(()) }
    });
    let press = window(&a, &to, "1");
    let with = format!("{press} {}", hex::encode(PASSWORD));
    drop(b);
    host.wait("Verbindung getrennt");
    let had = homes[2].has();
    assert_eq!(a.line(&press).unwrap().unwrap(), "password");
    is_down.store(true, Ordering::SeqCst);
    assert!(a.line(&with).unwrap().unwrap_err().contains("Die Node antwortet nicht"));
    is_down.store(false, Ordering::SeqCst);
    for _ in 0..2 {
        assert!(a.line(&with).unwrap().unwrap().starts_with("vault "));
    }
    assert!(lines(&a, "order ").is_empty());
    mine(&homes, 3);
    assert_eq!(homes[2].has(), had + MARBLE);
    drop(a);
    host.quit();
}

/// Was ein Mensch in der App sieht: vom ersten Geld über Sofortzahlungen bis zu dem Tag, an dem der andere nicht da ist.
#[test]
fn the_app_pays_an_address() {
    let mut homes = vec![Home::new("app-host", &[])];
    for name in ["a", "b"] {
        homes.push(Home::new(&format!("app-{name}"), &[homes[0].addr()]));
    }
    for (n, blocks) in [(0, 20), (1, 8), (2, 8), (0, 6)] {
        homes[n].ask(&format!("generate {blocks}"));
        same_height(&homes);
    }
    let host = homes[0].start_as(true);
    let code = host_code(&host);
    let password = hex::encode(PASSWORD);
    let [a, b] = [1, 2].map(|n| desk_of(&homes[n], &code));
    let ask = |desk: &Desk, l: &str| desk.line(l).unwrap();

    // Das erste Geld: eine Frage, und nach „Nicht jetzt“ keine mehr.
    assert!(line(&a, "note ").starts_with("note offer "), "{:?}", line(&a, "note "));
    ask(&a, "instant-later").unwrap();
    assert_eq!(line(&a, "note "), "");
    assert!(lines(&b, "short ").is_empty());
    for desk in [&a, &b] {
        fill(desk);
    }
    mine_until(&homes, "beide", || [&a, &b].iter().all(|d| can_receive(d)) && !lines(&b, "short ").is_empty());
    assert_eq!(line(&b, "note "), "", "wer auflädt, braucht die Frage nicht");
    let to = line(&b, "receive ")["receive ".len()..].to_string();
    assert_eq!((to.len(), line(&b, "short ").len(), line(&b, "reach ")), (178, "short ".len() + 82, "reach on".into()));

    // Kleine Beträge gehen ohne Passwort, größere nicht.
    let way = ask(&a, &format!("check-pay {to} 1")).unwrap();
    assert!(way.starts_with("address 100000000 50000 tag:") && way.contains(" vault:chain:"), "{way}");
    assert_eq!(ask(&a, &window(&a, &to, "1")).unwrap(), "paid");
    let more = window(&a, &to, "3");
    assert_eq!(ask(&a, &more).unwrap(), "password");
    assert_eq!(ask(&a, &format!("{more} {password}")).unwrap(), "paid");
    for _ in 0..3 {
        assert_eq!(ask(&a, &window(&a, &to, "0.02")).unwrap(), "paid");
    }
    let small: Vec<_> = lines(&b, "entry in").into_iter().filter(|l| l.contains("kleine Zahlungen")).collect();
    assert!(small.len() == 1 && small[0].contains(" 6000000 0 ") && small[0].ends_with("3 kleine Zahlungen an diesem Tag"), "{small:?}");

    // Jemand vertauscht im Adressbuch die Adresse, an die schon einmal etwas ging.
    homes[1].ask(&format!("contact-add {to} Max"));
    assert_eq!(ask(&a, &window(&a, &to, "0.02")).unwrap(), "paid");
    homes[2].ask("address new");
    wait_until("die nächste Adresse", || line(&b, "receive ").len() == "receive ".len() + 178 && !line(&b, "receive ").contains(&to));
    let other = line(&b, "receive ")["receive ".len()..].to_string();
    let (book, before) = (homes[1].dir.join("contacts-long.txt"), shown(&a));
    let right = std::fs::read_to_string(&book).unwrap();
    std::fs::write(&book, right.replace(&to, &other)).unwrap();
    for send in [window(&a, &other, "0.02"), format!("{} {password}", window(&a, &other, "3"))] {
        assert!(ask(&a, &send).unwrap_err().contains("Max hat im Adressbuch eine andere Adresse"));
    }
    assert_eq!(shown(&a), before);
    std::fs::write(&book, right).unwrap();

    // Eben gestartet, die Leitung steht noch nicht: Es wartet kurz und zahlt trotzdem sofort.
    let old = std::fs::read(homes[1].file()).unwrap();
    let presses = [window(&a, &to, "0.5"), window(&a, &to, "0.5")];
    drop(a);
    let a = desk_of(&homes[1], &code);
    ask(&a, &format!("unlock {password}")).unwrap();
    for press in &presses {
        assert_eq!(ask(&a, press).unwrap(), "paid");
    }
    // Auch nach einem Neustart zahlt ein Fenster nicht noch einmal.
    std::thread::sleep(Duration::from_secs(1));
    let (before, count) = (shown(&a), lines(&a, "entry out").len());
    drop(a);
    let a = desk_of(&homes[1], &code);
    ask(&a, &format!("unlock {password}")).unwrap();
    wait_until("die Leitung", || quick(&a).0 == "ready");
    assert_eq!(ask(&a, &presses[1]).unwrap(), "paid");
    assert_eq!((shown(&a), lines(&a, "entry out").len()), (before, count));

    // Der andere ist nicht da. Ohne Passwort geht nichts aus dem Tresor, mit ihm genau einmal.
    drop(b);
    host.wait("Verbindung getrennt");
    let (had, vault) = (homes[2].has(), homes[1].has());
    let press = window(&a, &to, "1");
    assert_eq!(ask(&a, &press).unwrap(), "password");
    assert_eq!((homes[1].has(), lines(&a, "wait out").len()), (vault, 0));
    // Kam sie schon zurück, wartet sie auf eine Entscheidung. Mit Passwort geht derselbe Auftrag hinaus, kein zweiter.
    assert!(lines(&a, "order ").iter().all(|l| l.contains(" back 1,00 Marbles an Max")), "{:?}", lines(&a, "order "));
    let sent = ask(&a, &format!("{press} {password}")).unwrap();
    assert!(sent.strip_prefix("vault ").is_some_and(|fee| fee.parse::<u64>().is_ok_and(|fee| fee > 0)), "{sent}");
    assert!(lines(&a, "order ").is_empty());
    assert!(ask(&a, &format!("check-pay {to} 1")).unwrap().ends_with(" again"));
    assert!(ask(&a, &window(&a, &to, "1").replace(" again ", " once ")).unwrap_err().contains("wäre eine zweite"));
    mine(&homes, 3);
    assert_eq!(homes[2].has(), had + MARBLE);

    // Der Schalter: Danach nennt die App nur noch die kurze Adresse.
    let b = desk_of(&homes[2], &code);
    ask(&b, &format!("unlock {password}")).unwrap();
    wait_until("die lange Adresse", || !lines(&b, "short ").is_empty());
    ask(&b, "instant-receive off").unwrap();
    assert_eq!((line(&b, "reach "), lines(&b, "short ").len(), line(&b, "receive ").len()), ("reach off".into(), 0, "receive ".len() + 82));
    ask(&b, "instant-receive on").unwrap();
    wait_until("wieder die lange", || !lines(&b, "short ").is_empty());

    // Eine Kopie von vorhin: Die App sagt, dass etwas fehlt, bis man es gelesen hat.
    drop(a);
    std::fs::write(homes[1].file(), &old).unwrap();
    let a = desk_of(&homes[1], &code);
    ask(&a, &format!("unlock {password}")).unwrap();
    wait_until("der Hinweis", || line(&a, "note ").starts_with("note copy "));
    ask(&a, "instant-noted").unwrap();
    assert_eq!(line(&a, "note "), "");
    drop((a, b));
    host.quit();
}
