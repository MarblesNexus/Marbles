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
