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

/// Tresor, Marble Run und Uhr ergeben immer die Summe, und was die App als frei zeigt, lässt sich auch ausgeben. Am Ende liegt
/// genau so viel da, wie die Uhr versprochen hat, auch wenn man zwischendurch bezahlt.
#[test]
fn the_clock_keeps_its_word() {
    let (homes, side, _, desk) = customer("clock", 4);
    let password = hex::encode(PASSWORD);
    let line = |l: &str| desk.line(l).unwrap();
    line(&format!("unlock {password}")).unwrap();
    mine(&homes, 4);
    let clock = || -> Vec<String> { line("view").unwrap().lines().filter_map(|l| l.strip_prefix("clock ").map(Into::into)).collect() };
    let calm = || shown(&desk)[2] == 0;
    // Was `Danach liegen …` verspricht, auf zwei Stellen.
    let promise = || {
        let text = clock().into_iter().find(|t| t.starts_with("Danach")).expect("die Uhr sagt, wie es ausgeht");
        let numbers: Vec<f64> = text.split(' ').filter_map(|w| w.replace('.', "").replace(',', ".").parse().ok()).collect();
        [numbers[0], numbers[1]].map(|n| (n * 100.0).round() as u64 * M / 100)
    };
    let check = |when: &str| {
        let ([vault, inside, moving], free, quick) = (shown(&desk), numbers(&desk, "balance")[0], numbers(&desk, "instant")[0]);
        assert!(free + quick <= vault + inside + moving, "{when}: {:?}", line("view"));
        assert!(clock().iter().any(|t| t.starts_with("Fertig in etwa")), "{when}: {:?}", clock());
    };
    for (order, wanted, paid) in [(load(6 * M), 6 * M, 0), (load(3 * M), 9 * M, 0), (format!("instant-unload 2 {password}"), 7 * M, 2)] {
        line(&order).unwrap();
        check("bestellt");
        mine(&homes, 2);
        check("unterwegs");
        if paid > 0 {
            assert_eq!(line(&format!("pay {} {password}", request(&side, "2"))).unwrap(), "paid");
        }
        let [vault, inside] = promise();
        assert_eq!(inside, wanted, "{:?}", clock());
        mine_until(&homes, "der Auftrag", || calm() || { check("gleich da"); false });
        mine(&homes, 2);
        let now = shown(&desk);
        assert!(now[0].abs_diff(vault) < 3 * M / 100 && now[1] == wanted, "versprochen {vault} {inside}, da ist {now:?}");
        assert_eq!((clock(), numbers(&desk, "balance")[0], numbers(&desk, "instant")[0]), (vec![], now[0], now[1]), "alles ist frei");
    }
    side.quit();
}
