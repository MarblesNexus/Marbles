//! Zahlen, während Geld zwischen Tresor und Marble Run unterwegs ist.

use super::*;

const M: u64 = 100_000_000;

/// Die App zeigt beim Umzug mehr im Tresor, als frei ist: Der neue Kanal hält den ganzen Betrag, der alte gibt seinen erst
/// am Ende zurück. Wer zu viel senden will, erfährt sofort warum, und der Auftrag läuft ungestört zu Ende. Früher schloss
/// die Zahlung den alten Kanal, wartete zwanzig Minuten und scheiterte.
#[test]
fn a_payment_does_not_disturb_an_order() {
    let (homes, side, _, desk) = customer("while", 4);
    let password = hex::encode(PASSWORD);
    let line = |l: &str| desk.line(l).unwrap();
    line(&format!("unlock {password}")).unwrap();
    mine(&homes, 4);
    let calm = || shown(&desk)[2] == 0;
    line(&load(6 * M)).unwrap();
    mine_until(&homes, "die erste Ladung", calm);
    let to = homes[0].ask("address");

    for (order, wanted) in [(load(3 * M), 9 * M), (format!("instant-unload 2 {password}"), 7 * M)] {
        line(&order).unwrap();
        mine(&homes, 2);
        let [vault, inside, _] = shown(&desk);
        let free = numbers(&desk, "balance")[0];
        let more = vault - M / 10;
        assert!(free < more, "der neue Kanal hält mehr fest, als bestellt war");
        let amount = format!("{}.{:08}", more / M, more % M);
        assert!(line(&format!("check-pay {to} {amount}")).unwrap_err().contains("Gerade sind nur"));
        let start = Instant::now();
        assert!(line(&format!("send {to} {amount} {password}")).unwrap_err().contains("Gerade sind nur"));
        assert!(start.elapsed() < Duration::from_secs(20), "wartet nicht auf Geld, das nicht kommt");
        mine(&homes, 1);
        assert_eq!((shown(&desk)[1], quick(&desk).0.as_str()), (inside, "ready"), "der alte Kanal bleibt offen: {:?}", run_line(&desk));
        // Was frei ist, geht wie immer.
        assert!(line(&format!("check-pay {to} 1")).unwrap().contains(" chain:"));
        line(&format!("send {to} 1 {password}")).unwrap();
        mine_until(&homes, "der Auftrag", calm);
        assert_eq!(shown(&desk)[1], wanted);
    }
    // Danach löst eine große Zahlung Marble Run wieder auf.
    let units = shown(&desk)[0] + M;
    assert_eq!(line(&format!("check-pay {to} {}.{:08}", units / M, units % M)).unwrap(), format!("address {units} collect"));
    side.quit();
}

/// Kommt beim Aufladen Geld an, landet es im alten Kanal und geht mit ihm in den Tresor. In Marble Run bleibt genau, was
/// bestellt war. Dazwischen sind beide offen, und es ist mehr sofort verfügbar, als am Ende bleibt.
#[test]
fn what_arrives_while_loading_goes_to_the_vault() {
    let (homes, side, _, desk) = customer("income", 8);
    let password = hex::encode(PASSWORD);
    let line = |l: &str| desk.line(l).unwrap();
    line(&format!("unlock {password}")).unwrap();
    mine(&homes, 4);
    line(&load(10 * M)).unwrap();
    mine_until(&homes, "Platz zum Empfangen", || shown(&desk)[2] == 0 && can_receive(&desk));
    let [vault, inside, _] = shown(&desk);
    assert_eq!(inside, 10 * M);
    line(&load(15 * M)).unwrap();
    mine(&homes, 1);
    side.type_in(&format!("pay {}", line("bill 6").unwrap()));
    wait_until("das Geld", || shown(&desk)[1] == 16 * M);
    mine_until(&homes, "der Auftrag", || shown(&desk)[2] == 0);
    let [after, inside, _] = shown(&desk);
    assert_eq!(inside, 25 * M);
    assert!((vault - 9 * M).abs_diff(after) < 200_000, "die 6 liegen jetzt im Tresor: {vault} {after}");
    side.quit();
}

/// Vom Klick an zeigt die App den Endstand, ohne Zwischenschritte, und genau so kommt es auch. Dazu ergibt beides zusammen immer
/// alles, was dem Nutzer gehört.
#[test]
fn the_display_jumps_to_the_end_at_once() {
    let (homes, side, _, desk) = customer("goal", 4);
    let password = hex::encode(PASSWORD);
    let line = |l: &str| desk.line(l).unwrap();
    line(&format!("unlock {password}")).unwrap();
    mine(&homes, 4);
    let clock = || line("view").unwrap().lines().filter(|l| l.starts_with("clock ")).count();
    let goal = || <[u64; 2]>::try_from(numbers(&desk, "goal ")).unwrap();
    let near = |a: u64, b: u64| a.abs_diff(b) < M / 100;
    let mut vault = goal()[0];
    let all = format!("instant-unload all {password}");
    for (order, step, inside, paid) in [(load(6 * M), -6, 6, 0), (load(3 * M), -3, 9, 0), (format!("instant-unload 2 {password}"), 2, 7, 2), (all, 7, 0, 0)] {
        line(&order).unwrap();
        vault = vault.checked_add_signed(step * M as i64).unwrap();
        let steady = |vault: u64| {
            let ([a, b], shown) = (goal(), shown(&desk));
            assert!(near(a, vault) && b == inside * M, "soll {vault} {inside}, zeigt {a} {b}: {:?}", run_line(&desk));
            assert_eq!(a + b, shown.iter().sum::<u64>());
        };
        steady(vault);
        assert_eq!(clock(), 2, "die Uhr sagt, dass noch etwas läuft");
        mine(&homes, 2);
        steady(vault);
        if paid > 0 {
            // Der neue Platz ist schon bestellt, deshalb fehlt es am Ende im Tresor.
            assert_eq!(line(&format!("pay {} {password}", request(&side, "2"))).unwrap(), "paid");
            vault -= paid * M;
        }
        mine_until(&homes, "der Auftrag", || shown(&desk)[2] == 0 || { steady(vault); false });
        mine(&homes, 2);
        steady(vault);
        assert_eq!((clock(), numbers(&desk, "balance")[0], numbers(&desk, "instant")[0]), (0, goal()[0], goal()[1]), "alles ist frei");
    }
    side.quit();
}

/// Wechselgeld steht gleich wieder im Tresor. Wer es zu früh ausgeben will, erfährt, wann es geht.
#[test]
fn change_stays_in_sight() {
    let (homes, side, _, desk) = customer("change", 1);
    let password = hex::encode(PASSWORD);
    let line = |l: &str| desk.line(l).unwrap();
    line(&format!("unlock {password}")).unwrap();
    mine(&homes, 2);
    let (before, to) = (numbers(&desk, "goal ")[0], homes[0].ask("address"));
    let free = numbers(&desk, "balance")[0];
    let most = free - 2 * M;
    line(&format!("send {to} 1 {password}")).unwrap();
    assert!(numbers(&desk, "goal ")[0].abs_diff(before - M) < M / 100, "{:?}", line("view"));
    if numbers(&desk, "balance")[0] < most {
        let why = line(&format!("check-pay {to} {}.{:08}", most / M, most % M)).unwrap_err();
        assert!(why.contains("Mit dem nächsten Block"), "{why}");
    }
    mine(&homes, 1);
    assert!(line(&format!("check-pay {to} {}.{:08}", most / M, most % M)).is_ok());
    side.quit();
}

fn next_line(desk: &Desk) -> Option<String> {
    desk.line("view").unwrap().unwrap().lines().find_map(|l| l.strip_prefix("next ").map(Into::into))
}

fn goal(desk: &Desk) -> [u64; 2] {
    numbers(desk, "goal ").try_into().unwrap()
}

fn near(a: u64, b: u64) -> bool {
    a.abs_diff(b) < M / 100
}

/// Wer während einer Auszahlung wieder auflädt, muss auf nichts warten: Die Anzeige springt gleich auf den Stand nach beidem,
/// der zweite Auftrag beginnt von selbst, auch nach einem Neustart, und nichts läuft doppelt.
#[test]
fn the_next_order_waits_its_turn() {
    let (homes, side, code, mut desk) = customer("next", 8);
    let password = hex::encode(PASSWORD);
    let unlock = format!("unlock {password}");
    desk.line(&unlock).unwrap().unwrap();
    mine(&homes, 4);
    desk.line(&load(20 * M)).unwrap().unwrap();
    mine_until(&homes, "die erste Ladung", || shown(&desk)[2] == 0);
    let [vault, _] = goal(&desk);
    desk.line(&format!("instant-unload 10 {password}")).unwrap().unwrap();
    assert!(desk.line(&load(16 * M)).unwrap().unwrap_err().contains("vorerst nicht"), "gerechnet wird mit dem Ende des ersten");
    assert!(numbers(&desk, "run ").last().is_some_and(|most| *most <= 15 * M));
    desk.line(&load(5 * M)).unwrap().unwrap();
    assert!(desk.line(&load(M)).unwrap().unwrap_err().contains("schon etwas vorgemerkt"));
    let steady = |desk: &Desk| {
        let [a, b] = goal(desk);
        assert!(near(a, vault + 5 * M) && near(b, 15 * M), "{a} {b}: {:?}", run_line(desk));
        assert_eq!(a + b, shown(desk).iter().sum::<u64>());
    };
    steady(&desk);
    assert!(next_line(&desk).unwrap().contains("5,00 Marbles aufgeladen"));
    mine(&homes, 3);
    for step in 0..2 {
        drop(desk);
        desk = desk_of(&homes[1], &code);
        desk.line(&unlock).unwrap().unwrap();
        steady(&desk);
        if step == 0 {
            assert!(next_line(&desk).is_some(), "ein Neustart vergisst ihn nicht");
            mine_until(&homes, "den Beginn des zweiten", || { steady(&desk); next_line(&desk).is_none() });
            assert!(desk.line("instant-undo").unwrap().is_err(), "läuft schon");
        }
    }
    mine_until(&homes, "das Ende des zweiten", || { steady(&desk); shown(&desk)[2] == 0 });
    mine(&homes, 3);
    steady(&desk);
    assert_eq!((shown(&desk)[2], next_line(&desk)), (0, None), "danach ist Ruhe");
    drop(desk);
    side.quit();
}

/// Zurückgenommen geschieht nichts. Und wer das Geld inzwischen ausgab, dem lädt niemand etwas anderes auf, er erfährt es.
#[test]
fn a_queued_order_can_be_undone_and_never_surprises() {
    let (homes, side, _, desk) = customer("undo", 4);
    let password = hex::encode(PASSWORD);
    let line = |l: &str| desk.line(l).unwrap();
    line(&format!("unlock {password}")).unwrap();
    mine(&homes, 4);
    line(&load(3 * M)).unwrap();
    let before = goal(&desk);
    line(&load(2 * M)).unwrap();
    assert!(goal(&desk)[1] == 5 * M);
    line("instant-undo").unwrap();
    assert_eq!((goal(&desk), next_line(&desk)), (before, None));
    assert!(line("instant-undo").is_err());
    assert!(line(&load(21 * M)).unwrap_err().contains("nicht verfügbar") || before[0] > 21 * M);
    line(&load(2 * M)).unwrap();
    mine_until(&homes, "den neuen Kanal", || numbers(&desk, "instant")[1] == 3 * M && numbers(&desk, "balance")[2] == 0);
    let most = numbers(&desk, "balance")[0] - M;
    line(&format!("send {} {}.{:08} {password}", homes[0].ask("address"), most / M, most % M)).unwrap();
    let note = || line("view").unwrap().lines().any(|l| l.starts_with("note dropped "));
    mine_until(&homes, "die Absage", note);
    assert!(next_line(&desk).is_none() && shown(&desk)[1..] == [3 * M, 0], "{:?}", run_line(&desk));
    line("instant-noted").unwrap();
    assert!(!note());
    side.quit();
}

/// Alles auszahlen geht jederzeit, auch mitten im Aufladen, und nimmt mit, was vorgemerkt war.
#[test]
fn paying_out_everything_needs_no_turn() {
    let (homes, side, _, desk) = customer("allout", 4);
    let password = hex::encode(PASSWORD);
    let line = |l: &str| desk.line(l).unwrap();
    line(&format!("unlock {password}")).unwrap();
    mine(&homes, 4);
    let all = goal(&desk)[0];
    for blocks in [0, 2, 13] {
        line(&load(3 * M)).unwrap();
        mine_until(&homes, "die erste Ladung", || shown(&desk)[2] == 0);
        line(&load(4 * M)).unwrap();
        line(&load(2 * M)).unwrap();
        mine(&homes, blocks);
        line(&format!("instant-unload all {password}")).unwrap();
        assert_eq!((goal(&desk)[1], next_line(&desk)), (0, None), "{:?}", run_line(&desk));
        assert!(line(&load(M)).is_err(), "erst muss alles draußen sein");
        mine_until(&homes, "alles zurück", || quick(&desk).0 == "off");
        mine(&homes, 1);
        assert!(near(goal(&desk)[0], all) && shown(&desk)[1..] == [0, 0], "{all} {:?}", run_line(&desk));
    }
    side.quit();
}

/// Zufällig aufladen, auszahlen, vormerken, zurücknehmen, bezahlen und neu starten. Am Ende ist Ruhe, und nichts fehlt.
#[test]
fn whatever_happens_to_orders_the_money_stays() {
    let (homes, side, code, mut desk) = customer("orders", 8);
    let password = hex::encode(PASSWORD);
    let unlock = format!("unlock {password}");
    desk.line(&unlock).unwrap().unwrap();
    mine(&homes, 4);
    let all: u64 = goal(&desk).iter().sum();
    let word = std::env::var("MARBLES_DICE").unwrap_or_else(|_| std::process::id().to_string());
    println!("MARBLES_DICE={word}");
    let mut dice = u32::from_le_bytes(tagged_hash("test", &[word.as_bytes()]).0[..4].try_into().unwrap());
    let mut roll = |most: u32| {
        dice = dice.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        u64::from((dice >> 16) % most)
    };
    let (mut paid, mut unsure, mut story) = (0, 0, vec![]);
    for _ in 0..16 {
        let units = (1 + roll(12)) * M;
        let line = match roll(10) {
            0..=3 => load(units),
            4..=5 => format!("instant-unload {} {password}", units / M),
            6 if roll(2) == 0 => format!("instant-unload all {password}"),
            6 | 7 => "instant-undo".into(),
            8 => {
                // Eine Rechnung schreibt der Vermittler nur mit offenem Kanal, und der kann gerade schließen.
                let ready = quick(&desk).0 == "ready" && quick(&desk).1 > M;
                let bill = ready.then(|| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| request(&side, "0.5"))).ok()).flatten();
                bill.map_or_else(|| format!("send {} 0.5 {password}", homes[0].ask("address")), |bill| format!("pay {bill} {password}"))
            }
            _ => {
                drop(desk);
                desk = desk_of(&homes[1], &code);
                unlock.clone()
            }
        };
        let before = goal(&desk);
        let answer = desk.line(&line).unwrap();
        let what = line.split(' ').take(if line.starts_with("instant-") { 2 } else { 1 }).collect::<Vec<_>>().join(" ");
        match (&answer, what.as_str()) {
            (Ok(done), "pay") if ["paid", "sent", "waits"].contains(&done.as_str()) => paid += M / 2,
            (Ok(_), "send") => paid += M / 2,
            (Err(_), "pay") => unsure += M / 2,
            // Abgelehnt heißt: Es ist nichts geschehen.
            (Err(why), _) => assert!(goal(&desk).iter().sum::<u64>().abs_diff(before.iter().sum()) < M / 100, "{what}: {why}"),
            _ => {}
        }
        story.push(format!("{what} -> {answer:?} {:?}", goal(&desk)));
        mine(&homes, roll(9) as usize);
    }
    let calm = || shown(&desk)[2] == 0 && next_line(&desk).is_none();
    for _ in 0..100 {
        if calm() {
            break;
        }
        homes[0].ask("generate 2");
        same_height(&homes);
        std::thread::sleep(Duration::from_millis(1_100));
    }
    assert!(calm(), "kommt nicht zur Ruhe: {:?}\n{}", run_line(&desk), story.join("\n"));
    mine(&homes, 3);
    let sum: u64 = goal(&desk).iter().sum();
    // Gebühren und Maut kosten je Schritt höchstens ein paar Tausendstel.
    assert!(calm() && sum <= all - paid && sum + paid + unsure + M / 5 >= all, "{all} {sum} {paid} {unsure}\n{}", story.join("\n"));
    assert!(goal(&desk)[1] <= 25 * M);
    drop(desk);
    side.quit();
}
