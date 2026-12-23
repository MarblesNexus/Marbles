//! Zweite Ebene: Bezahlen, Betrügen und Abrechnen gegen die echten Konsensregeln.

mod common;
use marbles::chain::{Chain, Error};
use marbles::codec::Reader;
use marbles::channel::*;
use marbles::conditions::{Condition, address_of, assemble, part, secrets_in, update_in};
use marbles::crypto::{Address, Hash, KeyPair, sha256, tagged_hash};
use marbles::mempool::{Mempool, min_fee};
use marbles::params::{COIN, Params};
use marbles::pow::TestPow;
use marbles::types::{OutPoint, Transaction, TxOutput};
use marbles::wallet::Wallet;

const NOW: u64 = 1_800_000_000;
const DELAY: u32 = 6;

struct World {
    chain: Chain,
    miner: Wallet,
    /// Alles, was je bestätigt wurde.
    seen: Vec<Transaction>,
    /// Kanäle mit Ersatzweg, oder wie bis 0.7.0?
    backed: bool,
}

/// Eigenes Geld außerhalb des Kanals.
struct Pocket {
    key: KeyPair,
    conditions: Vec<Condition>,
}

impl Pocket {
    fn new(name: &str) -> Self {
        let key = KeyPair::ml_dsa(&tagged_hash("test-pocket", &[name.as_bytes()]).0);
        Pocket { conditions: vec![Condition::keys(1, vec![key.id()])], key }
    }
    fn address(&self) -> Address {
        address_of(&self.conditions).unwrap()
    }
    fn open(&self, w: &World) -> Purse<'_> {
        let (at, coin) = w.chain.utxos_of(self.address())[0];
        Purse { at, output: coin.output, conditions: &self.conditions, key: &self.key, change: self.address(), bid: Bid::default() }
    }
}

fn address(name: &str) -> Address {
    Address { version: 1, hash: tagged_hash("test-payout", &[name.as_bytes()]).0 }
}

impl World {
    fn new() -> Self {
        let chain = Chain::new(Params::regtest(), Box::new(TestPow));
        let mut w = World { chain, miner: Wallet::from_seed(&[1; 32]), seen: vec![], backed: true };
        w.wait(12);
        w
    }
    /// Blöcke laufen über die Warteliste, damit auch deren Regeln gelten.
    fn mine(&mut self, txs: Vec<Transaction>) -> Result<(), String> {
        let mut pool = Mempool::default();
        for tx in txs {
            pool.add(&self.chain, tx).map_err(|e| e.to_string())?;
        }
        let (txs, fees) = pool.select();
        let block = self.chain.template(txs, fees, self.miner.address(), NOW);
        self.seen.extend(block.txs[1..].iter().cloned());
        self.chain.accept(block, NOW + 1_000_000).map(|_| ()).map_err(|e| e.to_string())
    }
    fn wait(&mut self, blocks: u64) {
        (0..blocks).for_each(|_| self.mine(vec![]).unwrap());
    }
    fn has(&self, name: &str) -> u64 {
        self.chain.utxos_of(address(name)).iter().map(|(_, u)| u.output.amount).sum()
    }

    fn open(&mut self, names: [&str; 2], amount: u64) -> [Channel; 2] {
        self.open_with(names, amount, DELAY)
    }

    fn open_with(&mut self, names: [&str; 2], amount: u64, deal: impl Into<Deal>) -> [Channel; 2] {
        let deal = deal.into();
        for name in names {
            let coin = self.miner.pay(&self.chain, &Mempool::default(), Pocket::new(name).address(), COIN / 100).unwrap();
            self.mine(vec![coin]).unwrap();
        }
        let [a, b] = [0, 1].map(|i| opening(names, i)).map(|o| if self.backed { o.backed(None) } else { o });
        let cards = [a.card(), b.card()];
        let output = funding(&cards, amount, deal).unwrap();
        let deposit = self.miner.pay(&self.chain, &Mempool::default(), output.to, output.amount).unwrap();
        let index = deposit.outputs.iter().position(|o| *o == output).unwrap() as u32;
        let at = OutPoint { txid: deposit.txid(), index };
        let p = Params::regtest();
        let (mut a, for_b) = Channel::new(&p, deal, a, 0, cards, amount, at).unwrap();
        let (mut b, for_a) = Channel::new(&p, deal, b, 1, cards, amount, at).unwrap();
        assert!(a.start(for_b.clone()).is_err(), "eigene Unterschrift zählt nicht");
        a.start(for_a).unwrap();
        b.start(for_b).unwrap();
        // Erst jetzt, mit gesichertem Rückweg, geht das Geld hinein.
        self.mine(vec![deposit]).unwrap();
        assert!(!b.is_funded(&self.chain));
        self.wait(10);
        assert!(a.is_funded(&self.chain) && b.is_funded(&self.chain));
        [a, b]
    }

    /// Alle Seiten tun nach jedem Block, was nötig ist, mit Geld aus der Tasche `name`.
    fn settle(&mut self, sides: &[(&Channel, &str)]) {
        for _ in 0..90 {
            let mut txs: Vec<Transaction> = vec![];
            for (side, name) in sides {
                let pocket = Pocket::new(name);
                for tx in side.act(&self.chain, &self.seen, Some(&pocket.open(self))).unwrap() {
                    if txs.iter().all(|t| t.inputs[0] != tx.inputs[0]) {
                        txs.push(tx);
                    }
                }
            }
            self.mine(txs).unwrap();
        }
    }
}

fn opening(names: [&str; 2], i: usize) -> Opening {
    let seed = tagged_hash("test-seed", &[names[0].as_bytes(), names[1].as_bytes(), &[i as u8]]).0;
    Opening::new(&seed, address(names[i]))
}

/// Wie nach einem Neustart: Nur was auf der Platte lag, ist noch da.
fn restart(channel: &Channel, names: [&str; 2]) -> Channel {
    let data = channel.encode();
    let mut r = Reader::new(&data);
    let again = Channel::read(&Params::regtest(), opening(names, channel.me()), &mut r).unwrap();
    r.finish().unwrap();
    assert_eq!(again.encode(), data);
    assert!((0..data.len()).step_by(37).all(|n| Channel::read(&Params::regtest(), opening(names, 0), &mut Reader::new(&data[..n])).is_err()));
    again
}

/// Auch über die Leitung gehen nur Bytes.
fn wire(m: Message) -> Message {
    let mut b = vec![];
    m.put(&mut b);
    let mut r = Reader::new(&b);
    let m = Message::read(&mut r).unwrap();
    r.finish().unwrap();
    m
}

/// Beide melden sich neu, danach ist alles wieder gleich.
fn reconnect(pair: &mut [Channel; 2]) {
    let mut queue = std::collections::VecDeque::from([(1, pair[0].hello()), (0, pair[1].hello())]);
    let mut count = 0;
    while let Some((to, m)) = queue.pop_front() {
        if let Some(reply) = pair[to].handle(wire(m)).unwrap() {
            queue.push_back((1 - to, reply));
        }
        count += 1;
        assert!(count < 12, "endlos");
    }
    assert!(pair.iter().all(Channel::is_settled));
    assert_eq!(pair[0].state(), pair[1].state());
    // Beim Schließen spielt der Zug keine Rolle mehr.
    assert!(pair[0].is_my_turn() != pair[1].is_my_turn() || pair.iter().all(Channel::is_closing));
}

/// Übergibt Nachrichten, bis Ruhe ist.
fn deliver(pair: &mut [Channel; 2], mut to: usize, message: Message) {
    let mut next = Some(message);
    while let Some(m) = next {
        next = pair[to].handle(m).unwrap();
        to = 1 - to;
    }
}

fn change(pair: &mut [Channel; 2], by: usize, change: Change) -> Result<(), &'static str> {
    let message = match pair[by].propose(change) {
        Err("gerade nicht am Zug") => {
            deliver(pair, 1 - by, Message::AskTurn);
            pair[by].propose(change)?
        }
        other => other?,
    };
    deliver(pair, 1 - by, message);
    assert!(pair[0].is_settled() && pair[1].is_settled());
    assert_eq!(pair[0].state(), pair[1].state());
    Ok(())
}

fn secret(n: u8) -> ([u8; 32], Hash) {
    ([n; 32], sha256(&[n; 32]))
}

/// Gemeinsames Schließen, wie zwei Wallets es täten.
fn close(pair: &mut [Channel; 2]) -> Transaction {
    let [pa, pb] = [0, 1].map(|i| pair[i].close_together().unwrap());
    let done = pair[0].finish(pb).unwrap();
    assert_eq!(done.txid(), pair[1].finish(pa).unwrap().txid());
    done
}

/// Mehr als die Gebühren für ein paar Abholungen darf nie fehlen.
fn close_to(got: u64, want: u64) -> bool {
    got <= want && got + 30_000 >= want
}

#[test]
fn many_payments_need_only_two_transactions() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 10 * COIN);
    let blocks = w.chain.height();
    for i in 0..100 {
        change(&mut pair, 0, Change::Pay(COIN / 20)).unwrap();
        if i % 4 == 3 {
            change(&mut pair, 1, Change::Pay(COIN / 100)).unwrap();
        }
    }
    // Auch eine einzige kleinste Einheit geht.
    change(&mut pair, 1, Change::Pay(1)).unwrap();
    assert_eq!(pair[1].balance(), 5 * COIN - COIN / 4 - 1);
    assert_eq!(w.chain.height(), blocks, "alles ohne einen Block");

    let old = pair[0].close_alone(None).unwrap();
    let done = close(&mut pair);
    assert!(pair[0].propose(Change::Pay(1)).is_err(), "nach dem Abschluss gibt es keinen neuen Stand");
    w.mine(vec![done]).unwrap();
    assert!(w.mine(vec![old]).is_err());
    assert!(pair.iter().all(|c| c.act(&w.chain, &w.seen, None).unwrap().is_empty()));
    assert_eq!(w.has("b"), pair[1].balance());
    assert!(w.has("a") >= pair[0].balance());
}

/// Zwischen Vermittlern: Hunderte Zahlungen, aber nur eine Unterschrift je Richtung.
#[test]
fn many_changes_need_one_signature() {
    let mut w = World::new();
    let wide = Deal { room: MAX_ROOM as u16, ..DELAY.into() };
    let names = ["a", "b"];
    let mut pair = w.open_with(names, 10 * COIN, wide);
    let expiry = w.chain.height() + 70;
    let lock = |n: usize| Change::Lock { amount: COIN / 100, hash: secret(n as u8).1, expiry };
    let mut wishes: Vec<_> = (0..MAX_ROOM - 1).map(lock).collect();
    wishes.push(Change::Pay(COIN));
    let first = pair[0].propose_all(wishes.clone()).unwrap();
    let Message::Propose(sent, _) = &first else { unreachable!() };
    assert_eq!((sent.len(), pair[0].pending().len()), (MAX_ROOM, MAX_ROOM));
    // Die Antwort geht verloren, und beide starten neu.
    assert!(pair[1].handle(wire(first)).unwrap().is_some());
    pair = [restart(&pair[0], names), restart(&pair[1], names)];
    reconnect(&mut pair);
    assert_eq!((pair[0].state().number, pair[0].state().locked.len()), (2, MAX_ROOM - 1));
    assert_eq!(pair[1].balance(), COIN);

    // Eine einzige falsche Änderung, und keine gilt.
    deliver(&mut pair, 0, Message::AskTurn);
    let redeem = |n: usize| Change::Redeem(secret(n as u8).0);
    let mut answer: Vec<_> = (0..120).map(redeem).chain((120..150).map(|n| Change::Reject(secret(n).1))).collect();
    answer.push(redeem(3));
    let before = pair[1].encode();
    assert!(pair[1].propose_all(answer.clone()).is_err(), "zweimal eingelöst");
    assert_eq!(pair[1].encode(), before);
    let fits = pair[1].sort_out(answer.iter());
    assert!(fits[..150].iter().all(Result::is_ok) && fits[150].is_err());
    answer.pop();
    let message = pair[1].propose_all(answer).unwrap();
    deliver(&mut pair, 0, wire(message));
    assert_eq!(pair[0].state().locked.len(), MAX_ROOM - 1 - 150);
    assert_eq!(pair.each_ref().map(|c| c.state().balance), [[10 * COIN - COIN - 169 * COIN / 100, COIN + 120 * COIN / 100]; 2]);
    assert!((0..120).all(|n| pair[0].secret(&secret(n).1) == Some(secret(n).0)));

    // Mehr als vereinbart passt nicht hinein, und nichts zu ändern ist kein neuer Stand.
    deliver(&mut pair, 1, Message::AskTurn);
    let more: Vec<_> = (0..150).map(|n| Change::Lock { amount: COIN / 100, hash: sha256(&[n as u8, 1]), expiry }).collect();
    assert!(pair[0].propose_all([more, vec![lock(200)]].concat()).is_ok());
    let mut narrow = World::new().open(names, COIN);
    assert!(narrow[0].propose_all((0..=MAX_LOCKED).map(lock).collect()).is_err());
    assert!(narrow[0].propose_all(vec![]).is_err());
    assert_eq!(narrow[0].sort_out((0..=MAX_LOCKED).map(lock).collect::<Vec<_>>().iter()).iter().filter(|f| f.is_ok()).count(), MAX_LOCKED);
    let part = pair[1].own_part();
    assert!(narrow[1].handle(Message::Propose(vec![], part)).is_err());
}

/// Ein ganz voller Kanal zwischen zwei Vermittlern, und einer ist weg. Jede Zahlung kommt trotzdem an
/// oder zurück.
#[test]
fn a_full_channel_still_closes_alone() {
    let mut w = World::new();
    let mut pair = w.open_with(["a", "b"], 10 * COIN, Deal { room: MAX_ROOM as u16, ..DELAY.into() });
    let expiry = w.chain.height() + 60;
    let locks = (0..MAX_ROOM).map(|n| Change::Lock { amount: COIN / 25, hash: secret(n as u8).1, expiry }).collect();
    let message = pair[0].propose_all(locks).unwrap();
    deliver(&mut pair, 1, wire(message));
    // Die Hälfte der Codes kennt b.
    (0..100).for_each(|n| pair[1].remember(secret(n).0));
    w.mine(vec![pair[1].close_alone(None).unwrap()]).unwrap();
    w.wait(DELAY.into());
    // Auch so viele Ziele darf eine Auszahlung im Wartebereich haben.
    let split = pair[1].act(&w.chain, &w.seen, None).unwrap().remove(0);
    assert!(split.outputs.len() > MAX_ROOM, "{}", split.outputs.len());
    Mempool::default().add(&w.chain, split).unwrap();
    let [a, b] = &pair;
    w.settle(&[(a, "a"), (b, "b")]);
    assert!(a.is_over(&w.chain, &w.seen) && b.is_over(&w.chain, &w.seen));
    let fees = 100 * 20_000;
    assert!((4 * COIN - fees..=4 * COIN + COIN / 100).contains(&w.has("b")), "{}", w.has("b"));
    assert!((6 * COIN - fees..=6 * COIN + COIN / 100).contains(&w.has("a")), "{}", w.has("a"));
}

#[test]
fn unfair_wishes_are_refused() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], COIN);
    let (code, hash) = secret(1);
    assert!(change(&mut pair, 0, Change::Pay(0)).is_err());
    assert!(change(&mut pair, 0, Change::Pay(COIN + 1)).is_err());
    assert!(change(&mut pair, 1, Change::Pay(1)).is_err());
    assert!(change(&mut pair, 1, Change::Redeem(code)).is_err());
    let expiry = w.chain.height() + 70;
    change(&mut pair, 0, Change::Lock { amount: COIN / 2, hash, expiry }).unwrap();
    assert!(change(&mut pair, 0, Change::Redeem(code)).is_err(), "der Absender kann nicht selbst einlösen");
    assert!(change(&mut pair, 0, Change::Reject(hash)).is_err(), "und nichts zurückziehen");
    assert!(change(&mut pair, 1, Change::Redeem([9; 32])).is_err());
    assert!(pair[1].can_redeem(&hash, w.chain.height()));
    assert!(!pair[1].can_redeem(&hash, expiry - u64::from(DELAY)), "zu knapp vor dem Ablauf");
    assert!(pair[0].close_together().is_err());

    // Außer der Reihe, doppelt, verfälscht: nichts davon ändert den Stand.
    let state = pair[1].state().clone();
    let turn = usize::from(pair[1].propose(Change::Pay(1)).is_err_and(|e| e != "gerade nicht am Zug"));
    let good = pair[turn].propose(if turn == 0 { Change::Pay(5) } else { Change::Reject(hash) }).unwrap();
    assert!(pair[turn].handle(good.clone()).is_err());
    assert!(pair[turn].propose(Change::Pay(1)).is_err(), "nie zwei Vorschläge mit derselben Nummer");
    assert!(pair[turn].handle(Message::AskTurn).unwrap().is_none());
    let Message::Propose(what, mut part) = good.clone() else { unreachable!() };
    part.1[2000] ^= 1;
    assert!(pair[1 - turn].handle(Message::Propose(what.clone(), part.clone())).is_err());
    part.1[2000] ^= 1;
    assert!(pair[1 - turn].handle(Message::Propose(vec![Change::Pay(6)], part)).is_err(), "Betrag passt nicht zur Unterschrift");
    assert_eq!(*pair[1 - turn].state(), state);
    let reply = pair[1 - turn].handle(good).unwrap().unwrap();
    let Message::Accept(mut part) = reply.clone() else { unreachable!() };
    part.1[2000] ^= 1;
    assert!(pair[turn].handle(Message::Accept(part)).is_err());
    assert!(pair[turn].handle(reply.clone()).unwrap().is_none());
    assert!(pair[turn].handle(reply).is_err());
}

/// Ein untergeschobener Zug nützt nichts: Unterschrieben wird jede Nummer nur einmal.
#[test]
fn nobody_signs_the_same_number_twice() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], COIN);
    change(&mut pair, 0, Change::Pay(COIN / 2)).unwrap();
    pair[1].handle(Message::Turn).unwrap();
    let [first, second] = [0, 1].map(|i| pair[i].propose(Change::Pay(5)).unwrap());
    assert!(pair[1].handle(first).is_err());
    assert!(pair[0].handle(second).is_err());
    assert_eq!(pair[0].propose(Change::Pay(6)).err(), Some("gerade nicht am Zug"), "einer ist noch offen");
    // Es bleibt beim letzten gemeinsamen Stand, und schließen geht weiterhin.
    assert_eq!(pair[0].state(), pair[1].state());
    w.mine(vec![pair[0].close_alone(None).unwrap()]).unwrap();
}

/// Die gemeinsame Auszahlung ersetzt jeden Stand. Danach darf niemand mehr bezahlen.
#[test]
fn nothing_is_paid_after_the_last_signature() {
    for closed in 0..2 {
        let mut pair = World::new().open(["a", "b"], COIN);
        pair[closed].close_together().unwrap();
        match pair[0].propose(Change::Pay(5)) {
            Err(e) => assert_eq!((closed, e), (0, "gerade nicht am Zug")),
            Ok(m) => assert!(closed == 1 && pair[1].handle(m).is_err()),
        }
    }
}

/// Geht eine Antwort verloren, hilft Wiederholen. Bezahlt wird trotzdem nur einmal.
#[test]
fn lost_messages_are_repeated_without_paying_twice() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], COIN);
    let first = pair[0].propose(Change::Pay(100)).unwrap();
    let lost = pair[1].handle(first).unwrap();
    assert!(lost.is_some());
    let again = pair[0].repeat().unwrap();
    let reply = pair[1].handle(again.clone()).unwrap().unwrap();
    assert_eq!(pair[1].balance(), 100);
    assert!(pair[0].handle(reply).unwrap().is_none());
    assert!(pair[0].repeat().is_none());
    // Dieselbe Zahlung absichtlich noch einmal zählt dagegen.
    change(&mut pair, 0, Change::Pay(100)).unwrap();
    assert_eq!(pair.each_ref().map(|c| c.state().balance), [[COIN - 200, 200]; 2]);
    // Eine alte Nachricht ändert nichts.
    assert!(pair[1].handle(again).is_err());
    // Die Frage nach dem Zug darf auch zweimal kommen, den Zug gibt es nur einmal.
    let turn = pair[0].handle(Message::AskTurn).unwrap().unwrap();
    assert!(pair[0].handle(Message::AskTurn).unwrap().is_none());
    assert!(pair[1].handle(turn).unwrap().is_none());
    assert!(pair[0].propose(Change::Pay(1)).is_err());
    change(&mut pair, 1, Change::Pay(50)).unwrap();
}

#[test]
fn one_side_can_always_close_alone() {
    for paid in [0, 4 * COIN, 10 * COIN] {
        let mut w = World::new();
        let mut pair = w.open(["a", "b"], 10 * COIN);
        // Schon ganz am Anfang, falls der andere nie antwortet, und später genauso.
        if paid > 0 {
            change(&mut pair, 0, Change::Pay(paid)).unwrap();
        }
        w.mine(vec![pair[0].close_alone(None).unwrap()]).unwrap();
        for _ in 1..DELAY {
            assert!(pair.iter().all(|c| c.act(&w.chain, &w.seen, None).unwrap().is_empty()), "erst die Wartezeit");
            w.wait(1);
        }
        // Dafür braucht niemand Geld außerhalb des Kanals.
        let out = pair[0].act(&w.chain, &w.seen, None).unwrap();
        w.mine(out).unwrap();
        assert_eq!([w.has("a"), w.has("b")], [10 * COIN - paid, paid]);
        assert!(pair.iter().all(|c| c.act(&w.chain, &w.seen, None).unwrap().is_empty()));
    }
}

/// Wird es in der Kette teuer, legt jeder aus eigener Tasche nach.
#[test]
fn fees_can_be_raised_at_any_time() {
    let mut w = World::new();
    let pair = w.open(["a", "b"], 10 * COIN);
    let pocket = Pocket::new("b");
    let before = pocket.open(&w).output.amount;
    let closing = pair[1].close_alone(Some(&pocket.open(&w))).unwrap();
    assert_eq!((closing.inputs.len(), closing.outputs.len()), (2, 2));
    w.mine(vec![closing]).unwrap();
    w.wait(u64::from(DELAY) - 1);
    let out = pair[1].act(&w.chain, &w.seen, Some(&pocket.open(&w))).unwrap();
    w.mine(out).unwrap();
    assert_eq!(w.has("a"), 10 * COIN);
    assert!(pocket.open(&w).output.amount > before, "der Gebührentopf war größer als nötig");
}

/// Jeden veralteten Stand einmal einreichen: Immer gilt am Ende der neueste.
#[test]
fn an_old_state_is_always_replaced() {
    for cheater in 0..2 {
        let mut w = World::new();
        let mut pair = w.open(["a", "b"], 10 * COIN);
        let mut old = vec![pair[cheater].close_alone(None).unwrap()];
        // Die Frist ist beim Betrug schon um, und der Betrüger kennt alle Codes.
        let expiry = w.chain.height() + 1;
        let steps = [
            (0, Change::Pay(5 * COIN)),
            (0, Change::Lock { amount: COIN, hash: secret(1).1, expiry }),
            (1, Change::Lock { amount: COIN, hash: secret(2).1, expiry }),
            (1, Change::Redeem(secret(1).0)),
            (0, Change::Redeem(secret(2).0)),
            (1, Change::Pay(3 * COIN)),
        ];
        for (by, what) in steps {
            change(&mut pair, by, what).unwrap();
            old.push(pair[cheater].close_alone(None).unwrap());
        }
        old.pop(); // der neueste ist erlaubt
        let honest = 1 - cheater;
        let name = ["a", "b"][honest];
        for closing in old {
            let mut w2 = World::new();
            // Gleiche Schritte, gleiche Kette: So lässt sich jeder Betrug einzeln spielen.
            let _ = w2.open(["a", "b"], 10 * COIN);
            w2.mine(vec![closing.clone()]).unwrap();
            // Der Ehrliche schaut erst im letzten Moment nach.
            w2.wait(u64::from(DELAY) - 2);
            assert!(pair[honest].act(&w2.chain, &w2.seen, None).is_err(), "ohne Gebühr geht es nicht");
            let pocket = Pocket::new(name);
            let answer = pair[honest].act(&w2.chain, &w2.seen, Some(&pocket.open(&w2))).unwrap();
            assert_eq!(update_in(&answer[0].unlocks[0]).unwrap().0, 7);
            w2.mine(answer).unwrap();
            assert!(w2.mine(vec![closing]).is_err());
            w2.settle(&[(&pair[honest], name)]);
            assert_eq!([w2.has("a"), w2.has("b")], [8 * COIN, 2 * COIN]);
        }
    }
}

/// Die Wartezeit gilt für alle, auch für jemanden mit einer eigenen Wallet.
#[test]
fn nobody_pays_out_before_the_time_is_up() {
    let payout = |w: &mut World, pair: &[Channel; 2]| {
        w.mine(vec![pair[0].close_alone(None).unwrap()]).unwrap();
        w.wait(u64::from(DELAY) - 1);
        pair[0].act(&w.chain, &w.seen, None).unwrap()
    };
    let mut later = World::new();
    let pair = later.open(["a", "b"], COIN);
    let out = payout(&mut later, &pair);
    let mut w = World::new();
    let pair = w.open(["a", "b"], COIN);
    w.mine(vec![pair[0].close_alone(None).unwrap()]).unwrap();
    for _ in 2..DELAY {
        assert!(w.mine(out.clone()).unwrap_err().contains("Wartezeit"));
        w.wait(1);
    }
    w.wait(1);
    w.mine(out).unwrap();
}

/// Der andere reicht einen Vorschlag ein, ohne ihn je zu beantworten, und ist dann weg.
#[test]
fn an_unanswered_proposal_can_still_be_paid_out() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], COIN);
    let m = pair[0].propose(Change::Pay(COIN / 4)).unwrap();
    pair[1].handle(m).unwrap();
    assert!(!pair[0].is_settled());
    w.mine(vec![pair[1].close_alone(None).unwrap()]).unwrap();
    w.settle(&[(&pair[0], "a")]);
    assert_eq!([w.has("a"), w.has("b")], [3 * COIN / 4, COIN / 4]);
}

/// Wer nur noch eine alte Sicherung hat, verliert nichts, auch wenn er sie einreicht.
#[test]
fn an_old_backup_loses_nothing() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 10 * COIN);
    // Gleiche Schlüssel, aber nur der erste Stand.
    let backup = World::new().open(["a", "b"], 10 * COIN);
    change(&mut pair, 0, Change::Pay(COIN)).unwrap();
    change(&mut pair, 1, Change::Pay(COIN / 2)).unwrap();
    w.mine(vec![backup[0].close_alone(None).unwrap()]).unwrap();
    w.settle(&[(&backup[0], "a"), (&pair[1], "b")]);
    assert_eq!([w.has("a"), w.has("b")], [19 * COIN / 2, COIN / 2]);
}

/// Die Leitung reißt an jeder denkbaren Stelle ab, und beide starten neu. Es fehlt nie eine
/// angenommene Zahlung, und keine zählt doppelt.
#[test]
fn every_interruption_heals() {
    let names = ["a", "b"];
    for cut in 0..5 {
        for by in 0..2 {
            let mut pair = World::new().open(names, COIN);
            change(&mut pair, 0, Change::Pay(COIN / 2)).unwrap();
            change(&mut pair, 1 - by, Change::Pay(7)).unwrap();
            let before = pair[by].balance();
            // Zug erbitten, bekommen, vorschlagen, annehmen: Nach `cut` Nachrichten ist Schluss.
            let mut m = Some(Message::AskTurn);
            let mut to = 1 - by;
            let mut proposed = false;
            for _ in 0..cut {
                let Some(now) = m.take() else { break };
                m = pair[to].handle(wire(now)).unwrap();
                if m.is_none() && !proposed && pair[by].is_my_turn() {
                    m = Some(pair[by].propose(Change::Pay(100)).unwrap());
                    proposed = true;
                    to = by;
                }
                to = 1 - to;
            }
            let mut pair = pair.each_ref().map(|c| restart(c, names));
            reconnect(&mut pair);
            assert_eq!(pair[by].balance(), before - if proposed { 100 } else { 0 }, "Schnitt {cut}");
            change(&mut pair, by, Change::Pay(1)).unwrap();
            change(&mut pair, 1 - by, Change::Pay(1)).unwrap();
        }
    }
}

/// Der Empfänger löst ein, der Vermittler hat den Code schon und gibt ihn weiter, aber seine Antwort kommt nie an. Dann weiß
/// der Zahlende früher Bescheid, als es beim Empfänger verbucht ist. Dem fehlt trotzdem nichts, mit dem Vermittler und ohne ihn.
#[test]
fn a_lost_answer_to_a_code_costs_nothing() {
    let names = ["host", "b"];
    for returns in [true, false] {
        let mut w = World::new();
        let mut pair = w.open(names, 10 * COIN);
        let (code, hash) = secret(7);
        let expiry = w.chain.height() + hop(DELAY);
        change(&mut pair, 0, Change::Lock { amount: 2 * COIN, hash, expiry }).unwrap();
        pair[1].remember(code);
        if !pair[1].is_my_turn() {
            deliver(&mut pair, 0, Message::AskTurn);
        }
        let redeem = pair[1].propose(Change::Redeem(code)).unwrap();
        assert!(pair[0].handle(wire(redeem)).unwrap().is_some());
        let mut pair = pair.each_ref().map(|c| restart(c, names));
        assert_eq!((pair[0].secret(&hash), pair[0].state().balance[1]), (Some(code), 2 * COIN));
        assert_eq!((pair[1].secret(&hash), pair[1].balance()), (Some(code), 0), "noch nicht verbucht");
        if returns {
            reconnect(&mut pair);
            assert_eq!(pair[1].balance(), 2 * COIN);
            w.mine(vec![close(&mut pair)]).unwrap();
        } else {
            w.mine(vec![pair[1].close_alone(None).unwrap()]).unwrap();
            w.settle(&[(&pair[1], "b")]);
        }
        assert!(close_to(w.has("b"), 2 * COIN), "{returns}: {}", w.has("b"));
    }
}

/// Wer mit einer alten Datei wiederkommt, bekommt den neuesten Stand zurück. Einen
/// erfundenen nimmt er nicht an.
#[test]
fn a_lost_state_comes_back_from_the_other_side() {
    let names = ["a", "b"];
    let mut pair = World::new().open(names, COIN);
    let mut old = restart(&pair[0], names);
    change(&mut pair, 0, Change::Pay(COIN / 4)).unwrap();
    change(&mut pair, 1, Change::Lock { amount: DUST, hash: secret(3).1, expiry: 500 }).unwrap();
    let Some(Message::Newest(state, theirs, ours, false)) = pair[1].handle(old.hello()).unwrap() else { panic!() };
    let richer = State { balance: [state.balance[0] - 5, state.balance[1] + 5], ..state.clone() };
    assert!(old.handle(Message::Newest(richer, theirs.clone(), ours.clone(), false)).is_err());
    assert!(old.handle(Message::Newest(state.clone(), theirs.clone(), theirs.clone(), false)).is_err(), "nur mit eigener Unterschrift");
    assert!(old.handle(Message::Newest(state.clone(), ours.clone(), ours.clone(), false)).is_err());
    let more = State { balance: [u64::MAX, state.balance[1]], ..state.clone() };
    assert!(old.handle(Message::Newest(more, theirs.clone(), ours.clone(), false)).is_err());
    assert_eq!(old.state().number, 1);
    old.handle(Message::Newest(state, theirs, ours, false)).unwrap();
    pair[0] = old;
    reconnect(&mut pair);
    change(&mut pair, 0, Change::Pay(9)).unwrap();
}

/// Gemeinsam schließen klappt auch, wenn die Antwort dazu verloren geht.
#[test]
fn closing_together_survives_a_restart() {
    let names = ["a", "b"];
    for (by, lost) in [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2)] {
        let mut w = World::new();
        let mut pair = w.open(names, COIN);
        change(&mut pair, 0, Change::Pay(COIN / 4)).unwrap();
        change(&mut pair, by, Change::Pay(1)).unwrap();
        let bob = pair[1].balance();
        let ask = Message::Close(pair[by].close_together().unwrap());
        assert!(pair[by].finished().is_none());
        // Die Frage geht verloren, oder erst die Antwort.
        let reply = if lost == 1 { None } else { pair[1 - by].handle(wire(ask)).unwrap() };
        if lost > 0 {
            pair = pair.each_ref().map(|c| restart(c, names));
            reconnect(&mut pair);
        } else {
            assert!(pair[by].handle(reply.unwrap()).unwrap().is_none());
        }
        let [a, b] = pair.each_ref().map(|c| c.finished().unwrap());
        assert_eq!(a.txid(), b.txid());
        w.mine(vec![a]).unwrap();
        assert_eq!(w.has("b"), bob);
        assert!(pair[0].propose(Change::Pay(1)).is_err());
    }
}

/// Steht irgendwo in diesen Freigaben ein Schlüssel für ML-DSA? Der Ersatzweg darf keinen brauchen.
fn uses_ml_dsa(tx: &Transaction) -> bool {
    let (_, ml_dsa) = marbles::crypto::key_sizes(1).unwrap();
    let (key, slh_dsa) = marbles::crypto::key_sizes(2).unwrap();
    // Zwei Unterschriften mit SLH-DSA und wenig dazu: Für eine mit ML-DSA ist kein Platz mehr.
    tx.unlocks.iter().any(|u| u.len() < 2 * (key + slh_dsa) || u.len() >= 2 * (key + slh_dsa) + ml_dsa)
}

/// ML-DSA ist gefallen: Beide zusammen kommen trotzdem an ihr Geld, auch nach Unterbrechungen und auch,
/// wenn einer schon gewöhnlich schließen wollte.
#[test]
fn both_get_their_money_without_ml_dsa() {
    let names = ["a", "b"];
    for (by, lost, late) in [(0, 0, false), (0, 1, false), (0, 2, false), (1, 1, false), (0, 0, true), (0, 2, true), (1, 1, true)] {
        let mut w = World::new();
        let mut pair = w.open(names, COIN);
        change(&mut pair, 0, Change::Pay(COIN / 4)).unwrap();
        change(&mut pair, by, Change::Pay(1)).unwrap();
        let bob = pair[1].balance();
        if late {
            // Gewöhnlich fertig geschlossen, nur noch nicht in der Kette.
            let ask = Message::Close(pair[by].close_together().unwrap());
            deliver(&mut pair, 1 - by, ask);
            assert!(uses_ml_dsa(&pair[by].finished().unwrap()));
        }
        let ask = Message::Close(pair[by].rescue_together().unwrap());
        assert!(pair[by].is_rescuing() && pair[by].finished().is_none(), "die alte Unterschrift zählt nicht mehr");
        let reply = if lost == 1 { None } else { pair[1 - by].handle(wire(ask)).unwrap() };
        if lost > 0 {
            pair = pair.each_ref().map(|c| restart(c, names));
            reconnect(&mut pair);
        } else {
            assert!(pair[by].handle(reply.unwrap()).unwrap().is_none());
        }
        let [a, b] = pair.each_ref().map(|c| c.finished().unwrap());
        assert_eq!(a.txid(), b.txid());
        assert!(!uses_ml_dsa(&a) && a.encode().len() < 16_200, "{}", a.encode().len());
        // Sind die Blöcke voll, legt einer allein nach, ohne den anderen noch einmal zu fragen.
        let pocket = Pocket::new("b");
        let faster = pair[1].finished_faster(&Purse { bid: Bid { waited: 6, stake: 0 }, ..pocket.open(&w) }).unwrap();
        let mut pool = Mempool::default();
        pool.add(&w.chain, a.clone()).unwrap();
        pool.add(&w.chain, faster.clone()).unwrap();
        assert_eq!(pool.select().0, vec![faster.clone()], "verdrängt die billigere");
        w.mine(vec![if late { a } else { faster }]).unwrap();
        assert_eq!(w.has("b"), bob);
        assert!(pair[0].propose(Change::Pay(1)).is_err());
        assert!(pair[0].is_over(&w.chain, &w.seen) && pair[0].act(&w.chain, &w.seen, None).unwrap().is_empty());
    }
}

/// Wer den Ersatzweg gewählt hat, lässt sich nicht zurücklocken, und falsche Unterschriften zählen nicht.
#[test]
fn a_rescue_never_goes_back() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], COIN);
    let everyday = pair.each_ref().map(|c| restart(c, ["a", "b"]).close_together().unwrap());
    let ours = pair[0].rescue_together().unwrap();
    assert_eq!(pair[0].close_together().unwrap(), ours);
    let reply = pair[0].handle(Message::Close(everyday[1].clone())).unwrap();
    assert!(matches!(reply, Some(Message::Close(part)) if part == ours) && pair[0].finished().is_none());
    // Die eigene, eine beschädigte, eine für einen anderen Kanal.
    let other = w.open(["a", "c"], COIN)[1].rescue_together().unwrap();
    let mut bad = ours.clone();
    bad.1[5_000] ^= 1;
    for theirs in [ours.clone(), bad.clone(), other, (0, vec![]), (1, vec![])] {
        assert!(pair[0].handle(Message::Close(theirs.clone())).is_err() && pair[0].finish(theirs).is_err());
    }
    assert!(pair[1].handle(Message::Close(bad)).is_err() && !pair[1].is_closing());
    // Mitten in einer Zahlung geht es noch nicht.
    let mut busy = w.open(["a", "d"], COIN);
    change(&mut busy, 0, Change::Lock { amount: DUST, hash: secret(1).1, expiry: 500 }).unwrap();
    assert!(busy[0].rescue_together().is_err() && !busy[0].is_closing());
}

/// Kanäle mit Wallets bis 0.7.0 bleiben, wie sie sind. Halbe Sachen gibt es nicht.
#[test]
fn channels_without_a_backup_stay_as_they_were() {
    let mut w = World::new();
    w.backed = false;
    let mut pair = w.open(["a", "b"], COIN);
    assert!(!pair[0].has_rescue() && pair[0].rescue_together().is_err() && !pair[0].is_closing());
    let done = close(&mut pair);
    w.mine(vec![done]).unwrap();
    assert_eq!(w.has("a") / 1_000_000, COIN / 1_000_000);
    let cards = |i| [opening(["a", "b"], i).card(), opening(["a", "b"], i).backed(None).card()];
    let ([a, a2], [b, b2]) = (cards(0), cards(1));
    assert_eq!([a, a2].map(|c| c.encode().len()), [66, 99]);
    for card in [a, a2] {
        let raw = card.encode();
        assert_eq!(Card::read(&mut Reader::new(&raw)).unwrap(), card);
        assert!((0..raw.len()).all(|n| Card::read(&mut Reader::new(&raw[..n])).is_err()));
    }
    assert!(funding(&[a, b], COIN, DELAY).is_ok() && funding(&[a2, b2], COIN, DELAY).is_ok());
    assert!(funding(&[a, b2], COIN, DELAY).is_err() && funding(&[a2, b], COIN, DELAY).is_err());
    // Auch nicht mit demselben Schlüssel für beide oder mit einem, der selbst an ML-DSA hängt.
    let backup = |c: &Card| marbles::conditions::KeyId { scheme: c.encode()[33], hash: Hash(c.encode()[34..66].try_into().unwrap()) };
    let same = opening(["a", "b"], 1).backed(Some(backup(&a2))).card();
    let weak = opening(["a", "b"], 1).backed(Some(KeyPair::ml_dsa(&[5; 32]).id())).card();
    assert!(funding(&[a2, same], COIN, DELAY).is_err() && funding(&[a2, weak], COIN, DELAY).is_err());
}

/// Eine höhere Gebühr ändert die Kennung der Einzahlung. Die Unterschriften gelten weiter.
#[test]
fn the_deposit_may_change_its_id() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 10 * COIN);
    let gone = OutPoint { txid: Hash([9; 32]), index: 0 };
    let real = pair[0].close_alone(None).unwrap().inputs[0];
    pair[0].moved(gone);
    assert!(!pair[0].is_funded(&w.chain));
    pair[0].moved(real);
    assert!(pair[0].is_funded(&w.chain));
    w.mine(vec![pair[0].close_alone(None).unwrap()]).unwrap();
}

/// A zahlt C über B. B verlangt eine kleine Gebühr und hat nichts, was er behalten könnte.
#[test]
fn payment_through_a_friend() {
    let mut w = World::new();
    let mut ab = w.open(["a", "b1"], 10 * COIN);
    let mut bc = w.open(["b2", "c"], 10 * COIN);
    let (code, hash) = secret(7);
    let last = w.chain.height() + hop(DELAY);
    change(&mut ab, 0, Change::Lock { amount: 2 * COIN + 100, hash, expiry: last + hop(DELAY) }).unwrap();
    change(&mut bc, 0, Change::Lock { amount: 2 * COIN, hash, expiry: last }).unwrap();
    assert!(bc[1].can_redeem(&hash, w.chain.height()));
    change(&mut bc, 1, Change::Redeem(code)).unwrap();
    change(&mut ab, 1, Change::Redeem(code)).unwrap();
    assert_eq!((ab[0].balance(), ab[1].balance()), (8 * COIN - 100, 2 * COIN + 100));
    assert_eq!((bc[0].balance(), bc[1].balance()), (8 * COIN, 2 * COIN));

    // Geht es nicht weiter, bekommt A alles zurück.
    let hash = secret(8).1;
    change(&mut ab, 0, Change::Lock { amount: COIN, hash, expiry: last + hop(DELAY) }).unwrap();
    change(&mut ab, 1, Change::Reject(hash)).unwrap();
    assert_eq!(ab[0].balance(), 8 * COIN - 100);
}

/// C löst erst auf der Kette ein. B liest dort den Geheimcode und holt sich seines von A,
/// auch wenn A nicht mehr mitspielt.
#[test]
fn friend_learns_the_code_from_the_chain() {
    for c_closes in [true, false] {
        let mut w = World::new();
        let mut ab = w.open(["a", "b1"], 10 * COIN);
        let mut bc = w.open(["b2", "c"], 10 * COIN);
        let (code, hash) = secret(7);
        let last = w.chain.height() + hop(DELAY);
        change(&mut ab, 0, Change::Lock { amount: 2 * COIN, hash, expiry: last + hop(DELAY) }).unwrap();
        change(&mut bc, 0, Change::Lock { amount: 2 * COIN, hash, expiry: last }).unwrap();
        bc[1].remember(code);
        while !bc[1].must_close(w.chain.height()) {
            w.wait(1);
        }
        assert!(!ab[1].must_close(w.chain.height()));
        w.mine(vec![bc[usize::from(c_closes)].close_alone(None).unwrap()]).unwrap();
        let claim = loop {
            assert!(w.chain.height() < last, "C kommt rechtzeitig an sein Geld");
            let mut found = bc[1].act(&w.chain, &w.seen, None).unwrap();
            if found.first().is_some_and(|tx| secrets_in(&tx.unlocks[0]) == [code]) {
                break found.remove(0);
            }
            w.mine(found).unwrap();
        };
        w.mine(vec![claim.clone()]).unwrap();
        ab[1].remember(secrets_in(&claim.unlocks[0])[0]);
        // B wartet bis zur letzten Minute.
        while !ab[1].must_close(w.chain.height()) {
            w.wait(1);
        }
        w.mine(vec![ab[1].close_alone(None).unwrap()]).unwrap();
        w.settle(&[(&ab[1], "b1"), (&ab[0], "a")]);
        w.settle(&[(&bc[0], "b2"), (&bc[1], "c")]);
        assert!(close_to(w.has("b1"), 2 * COIN) && close_to(w.has("c"), 2 * COIN));
        assert!(close_to(w.has("a"), 8 * COIN) && close_to(w.has("b2"), 8 * COIN));
    }
}

/// Meldet sich niemand mit dem Code, kommt das Geld nach Ablauf zurück.
#[test]
fn locked_money_returns_after_the_deadline() {
    for closer in 0..2 {
        let mut w = World::new();
        let mut pair = w.open(["a", "b"], 10 * COIN);
        let expiry = w.chain.height() + 20;
        change(&mut pair, 0, Change::Lock { amount: 3 * COIN, hash: secret(1).1, expiry }).unwrap();
        w.mine(vec![pair[closer].close_alone(None).unwrap()]).unwrap();
        w.settle(&[(&pair[0], "a"), (&pair[1], "b")]);
        assert!(close_to(w.has("a"), 10 * COIN));
        assert_eq!(w.has("b"), 0);
    }
}

/// Holt der andere seine abgelaufene Zahlung nie zurück, ist der Kanal für uns trotzdem fertig.
/// Sonst suchten wir seinetwegen für immer jeden neuen Block ab.
#[test]
fn money_nobody_fetches_does_not_keep_us_busy() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 10 * COIN);
    let expiry = w.chain.height() + 20;
    change(&mut pair, 0, Change::Lock { amount: 3 * COIN, hash: secret(1).1, expiry }).unwrap();
    w.mine(vec![pair[1].close_alone(None).unwrap()]).unwrap();
    // Nur b handelt.
    w.settle(&[(&pair[1], "b")]);
    assert_eq!(w.has("a"), 7 * COIN, "3 liegen noch dort");
    let height = w.chain.height();
    assert!(height <= expiry + hop(DELAY), "so lange könnte der Code noch auftauchen");
    assert!(!pair[1].is_over(&w.chain, &w.seen));
    w.wait(expiry + hop(DELAY) + 1 - height);
    assert!(pair[1].is_over(&w.chain, &w.seen));
    assert!(!pair[0].is_over(&w.chain, &w.seen), "a gehört noch etwas");
    w.settle(&[(&pair[0], "a")]);
    assert!(close_to(w.has("a"), 10 * COIN) && pair[0].is_over(&w.chain, &w.seen));
}

/// Zufällige Abläufe, an beliebiger Stelle abgebrochen, und jemand reicht irgendeine
/// jemals gültige Auszahlung ein. Der Ehrliche bekommt immer mindestens das Seine.
#[test]
fn honest_side_never_loses() {
    std::thread::scope(|s| {
        for t in 0..4u64 {
            s.spawn(move || (0..common::rounds(12) as u64).for_each(|i| random_run(t * 100_000 + i)));
        }
    });
}

fn random_run(seed: u64) {
    let mut x = tagged_hash("test-random", &[&seed.to_le_bytes()]).0;
    let mut roll = |below: usize| {
        x = tagged_hash("test-random", &[&x]).0;
        usize::from(u16::from_le_bytes([x[0], x[1]])) % below
    };
    let mut w = World::new();
    w.backed = !seed.is_multiple_of(4);
    let mut pair = w.open(["a", "b"], 10 * COIN);
    let expiry = w.chain.height() + 60;
    let cheater = roll(2);
    let honest = 1 - cheater;
    let mut every = vec![pair[cheater].close_alone(None).unwrap()];
    let steps = 3 + roll(12);
    for step in 0..steps {
        let by = roll(2);
        let locked = pair[0].state().locked.clone();
        let what = match roll(4) {
            0 | 1 => Change::Pay(1 + roll(60_000) as u64 * 5000),
            2 => Change::Lock { amount: DUST + roll(60_000) as u64 * 1000, hash: secret(step as u8 + 1).1, expiry },
            _ => match locked.iter().find(|l| l.from != by) {
                None => continue,
                Some(l) if roll(2) == 0 => Change::Reject(l.hash),
                Some(l) => Change::Redeem((1..=20).map(secret).find(|(_, h)| *h == l.hash).unwrap().0),
            },
        };
        if step + 1 < steps {
            if change(&mut pair, by, what).is_err() {
                continue;
            }
        } else {
            // Die letzte Zahlung bricht nach 1, 2 oder 3 Nachrichten ab.
            deliver(&mut pair, 1 - by, Message::AskTurn);
            let Ok(mut m) = pair[by].propose(what) else { break };
            let mut to = 1 - by;
            for _ in 0..roll(3) {
                m = match pair[to].handle(m).unwrap() {
                    Some(m) => m,
                    None => break,
                };
                to = 1 - to;
                every.push(pair[cheater].close_alone(None).unwrap());
            }
        }
        every.push(pair[cheater].close_alone(None).unwrap());
    }
    // Der Ehrliche kennt die Hälfte der Codes, der Betrüger alle.
    for (code, hash) in (1..=20).map(secret) {
        pair[cheater].remember(code);
        if hash.0[0] % 2 == 0 {
            pair[honest].remember(code);
        }
    }
    let me = &pair[honest];
    let sure = |s: &State| {
        s.balance[honest]
            + s.locked.iter().filter(|l| l.from != honest && l.hash.0[0] % 2 == 0).map(|l| l.amount).sum::<u64>()
    };
    // Der Betrüger reicht nacheinander mehrere alte Stände ein, mal bezahlt aus dem
    // Gebührentopf, mal aus eigener Tasche. Der Ehrliche schaut nur ab und zu hin.
    let (name, evil) = (["a", "b"][honest], ["a", "b"][cheater]);
    let first = if roll(4) == 0 { me.close_alone(None).unwrap() } else { every[roll(every.len())].clone() };
    w.mine(vec![first]).unwrap();
    for block in 0..90 {
        let (mine, theirs) = (Pocket::new(name), Pocket::new(evil));
        let mut txs = pair[cheater].act(&w.chain, &w.seen, Some(&theirs.open(&w))).unwrap();
        if roll(3) == 0 {
            let _ = w.mine(std::mem::take(&mut txs));
        }
        if block % u64::from(DELAY - 2) == 0 {
            for tx in me.act(&w.chain, &w.seen, Some(&mine.open(&w))).unwrap() {
                txs.retain(|t| t.inputs[0] != tx.inputs[0]);
                txs.push(tx);
            }
        }
        w.mine(txs).unwrap();
    }
    let got = w.has(name);
    // Mitten in einer Zahlung darf der andere zwischen zwei Ständen wählen.
    let least = sure(me.state()).min(sure(pair[cheater].state()));
    assert!(got + 80_000 >= least, "Lauf {seed}: {got} statt {least}");
}

/// Ein Wächter bekommt seine Stände von Fremden. Was nicht genau zum eingereichten Guthaben
/// passt und von beiden unterschrieben ist, darf ihn weder abstürzen lassen noch Geld kosten.
#[test]
fn a_watcher_survives_any_garbage() {
    let names = ["a", "b"];
    let mut w = World::new();
    let mut pair = w.open(names, 10 * COIN);
    let old = pair[0].close_alone(Some(&Pocket::new("a").open(&w))).unwrap();
    change(&mut pair, 0, Change::Pay(COIN)).unwrap();
    change(&mut pair, 0, Change::Lock { amount: COIN, hash: sha256(&[7; 32]), expiry: 500 }).unwrap();
    let good = pair[1].guard().encode();
    let (number, note) = update_in(&old.unlocks[0]).unwrap();
    let at = OutPoint { txid: old.txid(), index: 0 };
    let coin = old.outputs[0];
    w.mine(vec![old]).unwrap();

    let pocket = Pocket::new("b");
    let p = Params::regtest();
    let attempt = |data: &[u8]| {
        let mut r = Reader::new(data);
        let guard = Guard::read(&mut r).ok().filter(|_| r.finish().is_ok())?;
        guard.replace(&p, (at, coin), number, note, &pocket.open(&w)).ok()
    };
    let real = attempt(&good).expect("der echte Stand passt");
    // Beträge und Zahlen an ihren Grenzen, dann Zufall.
    let mut bad: Vec<Vec<u8>> = vec![];
    for from in 0..good.len().min(500) {
        for value in [0, 1, u64::MAX, u64::MAX / 2] {
            let mut d = good.clone();
            d[from..from + 8].copy_from_slice(&value.to_le_bytes());
            bad.push(d);
        }
    }
    let mut dice = common::Dice::new("guard", 0);
    bad.extend((0..common::rounds(2000)).map(|_| dice.damage(&good)));
    for data in bad.iter().filter(|d| **d != good) {
        assert!(attempt(data).is_none(), "beschädigter Stand angenommen");
    }
    w.mine(vec![real]).unwrap();
}

/// Bleibt eine Zahlung liegen, bietet jede neue Fassung so viel mehr, dass sie die alte in
/// der Warteliste verdrängt. Nichts davon geht vom Geld im Kanal ab.
#[test]
fn a_waiting_payout_offers_more_and_more() {
    let fee = |waited, stake| Bid { waited, stake }.fee(100) / 100;
    assert_eq!([0, 1, 2, 3, 4, 6, 8, 10, 500].map(|n| fee(n, 0)), [1, 1, 4, 4, 8, 16, 32, 64, 64]);
    assert_eq!([0, 1, 2, 3, 4, 6, 8, 500].map(|n| fee(n, 1_000_000)), [1, 1, 4, 16, 64, 1000, 5000, 5000]);
    assert_eq!([4, 7, 8, 500].map(|n| fee(n, 100_000_000)), [64, 4096, 16_384, 100_000], "bei großen Beträgen ändert das nichts");
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 5 * COIN);
    let (code, hash) = secret(7);
    change(&mut pair, 0, Change::Lock { amount: 2 * COIN, hash, expiry: w.chain.height() + hop(DELAY) }).unwrap();
    pair[1].remember(code);
    // Reicht jede Fassung an dieselbe Warteliste und bestätigt nur die letzte.
    let replace = |w: &mut World, make: &dyn Fn(&World, u64) -> Transaction| {
        let mut pool = Mempool::default();
        let mut fees = vec![];
        for waited in [0, 2, 4, 6, 8, 10] {
            match pool.add(&w.chain, make(w, waited)) {
                Ok(id) => fees.push(pool.fee(&id).unwrap()),
                // An der Obergrenze ändert sich nichts mehr.
                Err(Error::Duplicate) if fees.len() > 2 => {}
                Err(e) => panic!("nach {waited} Blöcken: {e}, bisher {fees:?}"),
            }
        }
        assert!(fees.is_sorted_by(|a, b| a < b) && *fees.last().unwrap() <= COIN / 5, "{fees:?}");
        let last = pool.transactions().next().unwrap().clone();
        w.mine(vec![last]).unwrap();
    };
    let pocket = Pocket::new("genug für jede Gebühr");
    let coin = w.miner.pay(&w.chain, &Mempool::default(), pocket.address(), COIN).unwrap();
    w.mine(vec![coin]).unwrap();
    let purse = |w: &World, waited| Purse { bid: Bid { waited, stake: 0 }, ..pocket.open(w) };
    replace(&mut w, &|w, waited| pair[1].close_alone((waited > 1).then(|| purse(w, waited)).as_ref()).unwrap());
    w.wait(DELAY.into());
    replace(&mut w, &|w, waited| {
        let pay = (waited > 1).then(|| purse(w, waited));
        pair[1].act_urgently(&w.chain, &w.seen, pay.as_ref(), |_| waited).unwrap().remove(0)
    });
    assert_eq!(w.has("a"), 3 * COIN, "Gebühren kommen aus der eigenen Tasche");
    let before = w.has("b");
    replace(&mut w, &|w, waited| pair[1].act_urgently(&w.chain, &w.seen, None, |_| waited).unwrap().remove(0));
    assert!(w.has("b") - before > 2 * COIN - COIN / 4);
}

/// Der Zahlende reicht einen alten Stand nach dem anderen ein und überbietet uns dabei in jedem
/// Block, damit die Frist abläuft, bevor der Empfänger sein Geld holen kann. Das muss ihn mehr
/// kosten, als es bringt.
#[test]
fn stalling_with_old_states_costs_more_than_it_steals() {
    const LOCKED: u64 = 3 * COIN;
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 5 * COIN);
    let copy = |c: &Channel| Channel::read(&Params::regtest(), opening(["a", "b"], 0), &mut Reader::new(&c.encode())).unwrap();
    let old: Vec<Channel> = (0..60)
        .map(|_| {
            change(&mut pair, 0, Change::Pay(1)).unwrap();
            copy(&pair[0])
        })
        .collect();
    let (code, hash) = secret(7);
    let expiry = w.chain.height() + hop(DELAY);
    change(&mut pair, 0, Change::Lock { amount: LOCKED, hash, expiry }).unwrap();
    pair[1].remember(code);
    let [evil, good] = ["reicher Angreifer", "Gebührentopf"].map(Pocket::new);
    for (pocket, amount) in [(&evil, 20 * COIN), (&good, 5 * COIN)] {
        w.wait(4);
        let coin = w.miner.pay(&w.chain, &Mempool::default(), pocket.address(), amount).unwrap();
        w.mine(vec![coin]).unwrap();
    }
    let before = good.open(&w).output.amount;
    let mut since = std::collections::HashMap::new();
    // Er wartet, bis uns möglichst wenig Zeit bleibt, und ist auch dann noch einen Block schneller.
    while !pair[1].must_close(w.chain.height()) {
        w.wait(1);
    }
    let (mut spent, mut stalled) = (0, 1);
    w.mine(vec![old[0].close_alone(None).unwrap()]).unwrap();
    while w.chain.height() < expiry + 20 {
        let (me, height) = (&pair[1], w.chain.height());
        since.entry(me.funding()).or_insert(height);
        let waited = |at: &OutPoint| since.get(at).map_or(0, |s| height - s);
        let ours = me.act_urgently(&w.chain, &w.seen, Some(&good.open(&w)), waited).unwrap();
        let mut pool = Mempool::default();
        for tx in ours {
            since.entry(tx.inputs[0]).or_insert(height);
            let id = pool.add(&w.chain, tx).unwrap();
            let rival = pool.fee(&id).unwrap();
            // Der Angreifer sieht unser Gebot und bietet nur so viel mehr, wie nötig ist.
            for step in 1..60 {
                let fee = rival + (rival / 50).max(4000) * step;
                let waited = (2..40).find(|n| 20_000 * (4 << (2 * (n - 2))) >= fee).unwrap();
                let purse = Purse { bid: Bid { waited, stake: 10 * fee }, ..evil.open(&w) };
                let Some(c) = old.get(stalled) else { break };
                let last = w.seen.iter().rfind(|tx| update_in(&tx.unlocks[0]).is_some()).unwrap();
                let at = OutPoint { txid: last.txid(), index: 0 };
                let (number, note) = update_in(&last.unlocks[0]).unwrap();
                let Some(coin) = w.chain.utxo(&at) else { break };
                let tx = c.guard().replace(&Params::regtest(), (at, coin.output), number, note, &purse);
                // Den neuesten Stand ersetzt keiner mehr.
                let Ok(tx) = tx else { break };
                let mut both = Mempool::default();
                pool.transactions().for_each(|tx| _ = both.add(&w.chain, tx.clone()).unwrap());
                let Ok(id) = both.add(&w.chain, tx) else { continue };
                let paid = both.fee(&id).unwrap();
                if spent + paid < LOCKED {
                    (spent, stalled, pool) = (spent + paid, stalled + 1, both);
                }
                break;
            }
        }
        // Lohnt es sich nicht mehr, gibt er auf.
        let (txs, _) = pool.select();
        w.mine(txs).unwrap();
    }
    // Kommt der Kanal glatt heraus, bleibt sogar etwas von seiner Rücklage übrig.
    let cost = before.saturating_sub(good.open(&w).output.amount);
    println!("{stalled} Blöcke aufgehalten, Angreifer {spent}, wir {cost}");
    assert!(w.has("b") + LOCKED / 100 > LOCKED, "{} nach {stalled} alten Ständen für {spent}", w.has("b"));
    assert!(cost < LOCKED / 4, "Abwehr kostet {cost}");
}

/// Beide reden durcheinander, geben den Zug ungefragt weiter, und die Leitung reißt immer wieder ab.
/// Nie darf eine ehrliche Seite die andere für unehrlich halten, und am Ende sind beide gleich.
#[test]
fn crossing_messages_never_confuse_anyone() {
    for seed in 0..12u64 {
        let mut dice = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut roll = move |sides: u64| {
            dice ^= dice << 13;
            dice ^= dice >> 7;
            dice ^= dice << 17;
            dice % sides
        };
        let names = ["a", "b"];
        let mut pair = World::new().open(names, COIN);
        // Was an wen unterwegs ist, in der Reihenfolge des Absendens.
        let mut lines: [std::collections::VecDeque<Message>; 2] = Default::default();
        let mut synced = [true; 2];
        let (mut done, mut passed) = (0, 0);
        for _ in 0..400 {
            let i = roll(2) as usize;
            match roll(20) {
                0 => {
                    lines.iter_mut().for_each(|l| l.clear());
                    synced = [false; 2];
                    if roll(2) == 0 {
                        pair[i] = restart(&pair[i], names);
                    }
                    for i in 0..2 {
                        lines[1 - i].push_back(pair[i].hello());
                    }
                }
                1..=3 if synced[i] => lines[1 - i].extend(pair[i].pass_turn().inspect(|_| passed += 1)),
                4..=8 if synced[i] && pair[i].is_settled() => {
                    if !pair[i].is_my_turn() {
                        lines[1 - i].push_back(Message::AskTurn);
                        continue;
                    }
                    let what = match pair[i].state().locked.first() {
                        Some(l) if l.from != i => {
                            let code = (0..=255).map(secret).find(|(_, hash)| *hash == l.hash).unwrap().0;
                            if roll(2) == 0 { Change::Redeem(code) } else { Change::Reject(l.hash) }
                        }
                        None if roll(2) == 0 => Change::Lock { amount: 100_000, hash: secret(roll(256) as u8).1, expiry: 1_000 },
                        _ => Change::Pay(1 + roll(1_000)),
                    };
                    // Reicht das Geld gerade nicht, ist das kein Fehler.
                    lines[1 - i].extend(pair[i].propose(what));
                }
                _ => {
                    let Some(m) = lines[i].pop_front() else { continue };
                    let told = if let Message::Hello { number, .. } = &m { Some(*number) } else { None };
                    let is_newest = matches!(m, Message::Newest(..));
                    done += u32::from(matches!(m, Message::Accept(_)));
                    let reply = pair[i].handle(wire(m)).unwrap_or_else(|e| panic!("Lauf {seed}: {e}"));
                    // Wie in `instant`: Erst wenn beide denselben Stand haben, geht es weiter.
                    synced[i] = told.map_or(synced[i], |n| n == pair[i].state().number) || is_newest;
                    lines[1 - i].extend(reply);
                }
            }
            assert!(!(synced == [true; 2] && pair.iter().all(Channel::is_my_turn)), "Lauf {seed}: beide halten sich für dran");
            for c in &pair {
                let s = c.state();
                assert_eq!(s.balance.iter().sum::<u64>() + s.locked.iter().map(|l| l.amount).sum::<u64>(), COIN);
            }
        }
        while let Some(i) = (0..2).find(|i| !lines[*i].is_empty()) {
            let m = lines[i].pop_front().unwrap();
            lines[1 - i].extend(pair[i].handle(m).unwrap());
        }
        reconnect(&mut pair);
        assert_eq!(pair[0].state(), pair[1].state(), "Lauf {seed}");
        assert!(pair.iter().all(Channel::is_settled) && pair[0].is_my_turn() != pair[1].is_my_turn(), "Lauf {seed}");
        assert!(done >= 5 && passed > 3, "Lauf {seed}: {done} Zahlungen, {passed}-mal weitergegeben");
    }
}

/// `sim/rush.py` rechnet mit diesen Größen aus, wie viele Kanäle bei einer Massenflucht rechtzeitig hinauskommen. Früher
/// stand dort eine zu kleine.
#[test]
fn the_simulation_uses_real_sizes() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 10 * COIN);
    let sim = include_str!("../sim/rush.py");
    let written = |tx: &Transaction| {
        let size = tx.encode().len();
        let text = format!("{}_{:03} / 1_000_000", size / 1000, size % 1000);
        assert!(sim.contains(&text), "{text} fehlt in sim/rush.py");
    };
    let old = pair[0].close_alone(None).unwrap();
    written(&old);
    change(&mut pair, 0, Change::Pay(COIN)).unwrap();
    w.mine(vec![old]).unwrap();
    let p = Pocket::new("b");
    let answer = pair[1].act(&w.chain, &w.seen, Some(&p.open(&w))).unwrap();
    assert_eq!(answer.len(), 1);
    written(&answer[0]);
}

/// `n` Ausgänge auf lauter verschiedene Adressen.
fn padding(n: usize) -> Vec<TxOutput> {
    let one = |i: u64| {
        let mut hash = [9; 32];
        hash[..8].copy_from_slice(&i.to_le_bytes());
        TxOutput { amount: 1, to: Address { version: 1, hash } }
    };
    (0..n as u64).map(one).collect()
}

/// Baut eine Zahlung mit genau dem `rate`-Fachen der Mindestgebühr in Hundertsteln. `make` bekommt die Gebühr.
fn priced(rate: u64, make: impl Fn(u64) -> Transaction) -> Transaction {
    let tx = make(0);
    make(min_fee(tx.encode().len(), tx.inputs.len(), tx.outputs.len()) * rate / 100)
}

/// Reicht `state` ein, dazu eigenes Geld und Ausgänge, die niemand sonst unterschrieben hat.
fn padded(w: &World, state: &Transaction, pocket: &Pocket, extras: usize) -> Transaction {
    let (held, own) = (w.chain.utxo(&state.inputs[0]).unwrap().output, pocket.open(w));
    priced(100, |fee| {
        let mut outputs = [&state.outputs[..], &padding(extras)].concat();
        let sent: u64 = outputs.iter().map(|o| o.amount).sum();
        outputs.push(TxOutput { amount: held.amount + own.output.amount - sent - fee, to: own.change });
        let mut tx = Transaction { inputs: vec![state.inputs[0], own.at], outputs, unlocks: vec![], ..state.clone() };
        let spend = tx.spend(&Params::regtest(), &[held, own.output]);
        tx.unlocks = vec![state.unlocks[0].clone(), assemble(own.conditions, 0, &[], None, vec![part(own.conditions, 0, own.key, &spend).unwrap()])];
        tx
    })
}

/// Eine gewöhnliche Zahlung von irgendwem, die zehn Prozent mehr bietet als das Mindeste.
fn ordinary(w: &World, pocket: &Pocket) -> Transaction {
    simple(w, pocket, 110)
}

fn simple(w: &World, pocket: &Pocket, rate: u64) -> Transaction {
    let own = pocket.open(w);
    priced(rate, |fee| {
        let outputs = vec![TxOutput { amount: 1000, to: address("irgendwer") }, TxOutput { amount: own.output.amount - 1000 - fee, to: own.change }];
        let mut tx = Transaction { version: 1, height: 0, inputs: vec![own.at], outputs, unlocks: vec![] };
        let spend = tx.spend(&Params::regtest(), &[own.output]);
        tx.unlocks = vec![assemble(own.conditions, 0, &[], None, vec![part(own.conditions, 0, own.key, &spend).unwrap()])];
        tx
    })
}

fn fill(w: &mut World, pockets: &[(&Pocket, u64)]) {
    for (pocket, amount) in pockets {
        w.wait(4);
        let coin = w.miner.pay(&w.chain, &Mempool::default(), pocket.address(), *amount).unwrap();
        w.mine(vec![coin]).unwrap();
    }
}

/// Mint, was der Wartebereich hergibt, und räumt ihn auf.
fn mine_pool(w: &mut World, pool: &mut Mempool) {
    let (txs, fees) = pool.select();
    let block = w.chain.template(txs, fees, w.miner.address(), NOW);
    w.seen.extend(block.txs[1..].iter().cloned());
    w.chain.accept(block, NOW + 1_000_000).unwrap();
    pool.extended(&w.chain);
}

/// Fund E1 vom 28.12.2026: Ein alter Stand mit tausend angehängten Ausgängen blieb im Wartebereich liegen, bis eine kleine
/// laufende Zahlung verfiel, denn niemand konnte seine Gebühr überbieten und kein Block hatte Platz. So einen nimmt der
/// Wartebereich nicht mehr, und mit einem schlanken gelingt es nicht.
#[test]
fn a_bloated_state_cannot_hold_up_a_payment() {
    for locked in [COIN / 100, COIN / 20, COIN / 10, COIN / 5] {
        let mut w = World::new();
        let mut pair = w.open(["a", "b"], 5 * COIN);
        change(&mut pair, 0, Change::Pay(1)).unwrap();
        let old = Channel::read(&Params::regtest(), opening(["a", "b"], 0), &mut Reader::new(&pair[0].encode())).unwrap();
        let [evil, good, crowd] = ["Angreifer", "Gebührentopf", "Leute"].map(Pocket::new);
        fill(&mut w, &[(&evil, COIN), (&good, 5 * COIN), (&crowd, 5 * COIN)]);
        let (code, hash) = secret(7);
        let expiry = w.chain.height() + hop(DELAY);
        change(&mut pair, 0, Change::Lock { amount: locked, hash, expiry }).unwrap();
        pair[1].remember(code);
        while !pair[1].must_close(w.chain.height() + 1) {
            w.wait(1);
        }
        // Einen Block bevor b schließen muss, ist a da.
        let mut pool = Mempool::default();
        let state = old.close_alone(None).unwrap();
        // Mit 999 passt er neben keine einzige gewöhnliche Zahlung in den Block.
        for extras in [1, 10, 999] {
            assert!(matches!(pool.add(&w.chain, padded(&w, &state, &evil, extras)), Err(Error::Refused(_))), "{extras} Ausgänge");
        }
        pool.add(&w.chain, padded(&w, &state, &evil, 0)).unwrap();
        let mut since = std::collections::HashMap::new();
        let had = good.open(&w).output.amount;
        while w.chain.height() < expiry + 5 {
            let height = w.chain.height();
            pool.add(&w.chain, ordinary(&w, &crowd)).unwrap();
            let me = &pair[1];
            let ours = if w.chain.utxo(&me.funding()).is_some() {
                if me.must_close(height) {
                    let waited = height - *since.entry(me.funding()).or_insert(height);
                    let purse = Purse { bid: Bid { waited, stake: 0 }, ..good.open(&w) };
                    vec![me.close_alone((waited > 1).then_some(&purse)).unwrap()]
                } else {
                    vec![]
                }
            } else {
                since.entry(me.funding()).or_insert(height);
                me.act_urgently(&w.chain, &w.seen, Some(&good.open(&w)), |at| since.get(at).map_or(0, |s| height - s)).unwrap()
            };
            for tx in ours {
                since.entry(tx.inputs[0]).or_insert(height);
                let _ = pool.add(&w.chain, tx);
            }
            mine_pool(&mut w, &mut pool);
        }
        let cost = had.saturating_sub(good.open(&w).output.amount);
        assert!(w.has("b") + 60_000 > locked + cost, "gesperrt {locked}, bekommen {}, gezahlt {cost}", w.has("b"));
    }
}

/// Auch der Wächter kommt an einem Stand vorbei, der mit hoher Gebühr hängen blieb. Er zahlt aus eigener Tasche, also nur
/// bis zu einer festen Grenze.
#[test]
fn a_watcher_outbids_a_hanging_state() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 5 * COIN);
    let old = Channel::read(&Params::regtest(), opening(["a", "b"], 0), &mut Reader::new(&pair[0].encode())).unwrap();
    change(&mut pair, 0, Change::Pay(1)).unwrap();
    let newer = pair[0].guard();
    change(&mut pair, 0, Change::Pay(COIN)).unwrap();
    let [evil, good] = ["Angreifer", "Wächter"].map(Pocket::new);
    fill(&mut w, &[(&evil, COIN), (&good, COIN)]);
    let first = old.close_alone(None).unwrap();
    w.mine(vec![first.clone()]).unwrap();
    let (at, (number, note)) = (OutPoint { txid: first.txid(), index: 0 }, update_in(&first.unlocks[0]).unwrap());
    let coin = w.chain.utxo(&at).unwrap().output;
    for (stake, works) in [(3_000_000, true), (300_000_000, false)] {
        let mut pool = Mempool::default();
        let theirs = Purse { bid: Bid { waited: 40, stake }, ..evil.open(&w) };
        pool.add(&w.chain, newer.replace(&Params::regtest(), (at, coin), number, note, &theirs).unwrap()).unwrap();
        let (_, fee, least) = pool.spender(&at).unwrap();
        let ours = |waited, rival| {
            let purse = Purse { bid: Bid { waited, stake: 0 }, ..good.open(&w) };
            pair[1].guard().replace_against(&Params::regtest(), (at, coin), number, note, &purse, rival).unwrap()
        };
        let rival = Some(Rival { fee, least });
        for early in [ours(PATIENT, None), ours(PATIENT - 1, rival)] {
            assert!(matches!(pool.add(&w.chain, early), Err(Error::Conflict)));
        }
        assert_eq!(pool.add(&w.chain, ours(PATIENT, rival)).is_ok(), works, "gegen {fee}");
    }
}

/// Zahlung aus dem Guthaben `coin` mit dem Weg `way` der Bedingungen `both`, das `rate`-Fache der Mindestgebühr.
fn take(at: OutPoint, coin: TxOutput, (both, way): (&[Condition], usize), key: &KeyPair, to: &str, extras: usize, rate: u64) -> Transaction {
    priced(rate, |fee| {
        let outputs = [&[TxOutput { amount: coin.amount - extras as u64 - fee, to: address(to) }][..], &padding(extras)].concat();
        let mut tx = Transaction { version: 1, height: 0, inputs: vec![at], outputs, unlocks: vec![] };
        let spend = tx.spend(&Params::regtest(), &[coin]);
        tx.unlocks = vec![assemble(both, way, &[], None, vec![part(both, way, key, &spend).unwrap()])];
        tx
    })
}

/// Schlüssel und Bedingungen einer laufenden Zahlung von a an b, wie sie in der Auszahlung stehen.
fn locked_way(hash: Hash, expiry: u64) -> (KeyPair, [Condition; 2]) {
    let key = |i: u8| KeyPair::ml_dsa(&tagged_hash("marbles/channel-key", &[&tagged_hash("test-seed", &[b"a", b"b", &[i]]).0]).0);
    let mut both = [1, 0].map(|i| Condition::keys(1, vec![key(i).id()]));
    (both[0].secrets, both[1].after_clock) = (vec![hash], expiry);
    (key(0), both)
}

/// Ist die Frist um, dürfen beide abholen: der eine mit dem Geheimcode, der andere zurück. Dieser Zahlung sieht niemand an,
/// dass sie aus einem Kanal kommt, aber dick darf auch sie nicht sein. Liegt eine teure im Weg, folgen wir ihr nach ein paar
/// Blöcken Stufe um Stufe, bis neun Zehntel weg wären.
#[test]
fn a_bid_follows_a_rival_in_steps() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 5 * COIN);
    let ((code, hash), locked) = (secret(7), COIN);
    let expiry = w.chain.height() + 40;
    change(&mut pair, 0, Change::Lock { amount: locked, hash, expiry }).unwrap();
    pair[1].remember(code);
    w.mine(vec![pair[1].close_alone(None).unwrap()]).unwrap();
    w.wait(DELAY.into());
    let split = pair[1].act(&w.chain, &w.seen, None).unwrap().remove(0);
    w.mine(vec![split.clone()]).unwrap();
    while w.chain.height() < expiry {
        w.wait(1);
    }
    let (key, both) = locked_way(hash, expiry);
    let index = split.outputs.iter().position(|o| Some(o.to) == address_of(&both)).unwrap();
    let (at, coin) = (OutPoint { txid: split.txid(), index: index as u32 }, split.outputs[index]);
    for extras in [101, 999] {
        let refused = Mempool::default().add(&w.chain, take(at, coin, (&both, 1), &key, "a", extras, 100));
        assert!(matches!(refused, Err(Error::Refused(_))), "{extras}");
    }
    let least = { let tx = take(at, coin, (&both, 1), &key, "a", 0, 100); coin.amount - tx.outputs[0].amount };
    for (percent, from) in [(25, Some(3)), (45, Some(4)), (65, Some(5)), (85, Some(6)), (92, None)] {
        let mut pool = Mempool::default();
        pool.add(&w.chain, take(at, coin, (&both, 1), &key, "a", 0, locked * percent / least)).unwrap();
        let (_, fee, least) = pool.spender(&at).unwrap();
        let mut bid = |waited| {
            let ours = pair[1].act_against(&w.chain, &w.seen, None, |_| waited, |_| Some(Rival { fee, least })).unwrap().remove(0);
            pool.add(&w.chain, ours).is_ok()
        };
        assert_eq!((0..40).find(|waited| bid(*waited)), from, "gegen {percent} %");
    }
}

/// Fund F1 vom 28.12.2026: a gibt einen teuren alten Stand Y nur der Node von b und allen anderen eine Zahlung Z aus demselben
/// Geld. Y und Z weichen einander nicht. War Z sperrig, blieb sie überall liegen, und die Node von b wies dessen Schließung
/// jedes Mal ab, bis die Frist um war. `share`: Gebühr von Y in Tausendsteln der laufenden Zahlung. `relays`: Bekommen die
/// anderen auch, was bei b daneben liegt? Liefert, was a und b am Ende mehr haben als vorher.
fn split_pools(locked: u64, share: u64, relays: bool) -> [i64; 2] {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], locked + 5 * COIN);
    change(&mut pair, 0, Change::Pay(1)).unwrap();
    let old = Channel::read(&Params::regtest(), opening(["a", "b"], 0), &mut Reader::new(&pair[0].encode())).unwrap();
    let [evil, good, crowd] = ["Angreifer", "Gebührentopf", "Leute"].map(Pocket::new);
    let cost = locked * share / 1000;
    fill(&mut w, &[(&evil, cost + COIN), (&good, locked + 5 * COIN), (&crowd, 20 * COIN)]);
    let (code, hash) = secret(7);
    let expiry = w.chain.height() + hop(DELAY);
    change(&mut pair, 0, Change::Lock { amount: locked, hash, expiry }).unwrap();
    pair[1].remember(code);
    while !pair[1].must_close(w.chain.height() + 1) {
        w.wait(1);
    }
    let purse = |w: &World, p: &Pocket| w.chain.utxos_of(p.address()).iter().map(|(_, u)| u.output.amount as i64).sum::<i64>();
    let had = [purse(&w, &evil) + purse(&w, &crowd), purse(&w, &good)];
    let state = old.close_alone(None).unwrap();
    let (held, own) = (w.chain.utxo(&state.inputs[0]).unwrap().output, evil.open(&w));
    let own_part = |tx: &Transaction, coins: &[TxOutput]| assemble(own.conditions, 0, &[], None, vec![part(own.conditions, 0, own.key, &tx.spend(&Params::regtest(), coins)).unwrap()]);
    let y = {
        let sent: u64 = state.outputs.iter().map(|o| o.amount).sum();
        let rest = TxOutput { amount: held.amount + own.output.amount - sent - cost, to: own.change };
        let mut tx = Transaction { inputs: vec![state.inputs[0], own.at], outputs: [&state.outputs[..], &[rest]].concat(), unlocks: vec![], ..state.clone() };
        tx.unlocks = vec![state.unlocks[0].clone(), own_part(&tx, &[held, own.output])];
        tx
    };
    let z = |extras: usize| {
        let rest = TxOutput { amount: own.output.amount - extras as u64 - cost, to: own.change };
        let mut tx = Transaction { version: 1, height: 0, inputs: vec![own.at], outputs: [&padding(extras)[..], &[rest]].concat(), unlocks: vec![] };
        tx.unlocks = vec![own_part(&tx, &[own.output])];
        tx
    };
    let (mut mine, mut theirs) = (Mempool::default(), Mempool::default());
    mine.add(&w.chain, y.clone()).unwrap();
    assert!(matches!(theirs.add(&w.chain, z(999)), Err(Error::Refused(_))), "sperrig darf sie nicht mehr sein");
    let blocker = theirs.add(&w.chain, z(99)).unwrap();
    assert!(matches!(mine.add(&w.chain, z(99)), Err(Error::Conflict)) && matches!(theirs.add(&w.chain, y), Err(Error::Conflict)), "Y und Z weichen einander nicht");
    let dearer = { let (_, fee, least) = theirs.spender(&own.at).unwrap(); (u128::from(fee) * 102 / u128::from(least)) as u64 + 1 };
    let (mut since, mut blocked) = (std::collections::HashMap::new(), std::collections::HashMap::new());
    let mut sent = vec![];
    while w.chain.height() < expiry + 40 {
        let height = w.chain.height();
        // a überbietet Z in jedem Block mit einer gewöhnlichen Zahlung und lässt erst los, wenn b es nicht mehr bis zur Frist
        // schafft. Das hält Z nicht mehr draußen, sie passt daneben.
        if theirs.get(&blocker).is_some() && height + u64::from(DELAY) + 1 < expiry {
            theirs.add(&w.chain, simple(&w, &crowd, dearer)).unwrap();
        }
        // b, wie `leave`, `act` und `rival` in instant.rs.
        let me = &pair[1];
        let mut rival = |at: &OutPoint| {
            let (tx, fee, least) = mine.spender(at)?;
            if sent.contains(&tx.txid()) || update_in(&tx.unlocks[0]).is_some_and(|(n, _)| n >= me.state().number) {
                blocked.remove(at);
                return None;
            }
            (*blocked.entry(*at).or_insert(height) + PATIENT <= height).then_some(Rival { fee, least })
        };
        let ours = if w.chain.utxo(&me.funding()).is_none() {
            let places: Vec<_> = w.seen.iter().flat_map(|tx| (0..tx.outputs.len() as u32).map(|index| OutPoint { txid: tx.txid(), index })).collect();
            let found: std::collections::HashMap<_, _> = places.into_iter().filter_map(|at| Some((at, rival(&at)?))).collect();
            me.act_against(&w.chain, &w.seen, Some(&good.open(&w)), |at| since.get(at).map_or(0, |s| height - s), |at| found.get(at).copied()).unwrap()
        } else if me.must_close(height) {
            let waited = height - *since.entry(me.funding()).or_insert(height);
            let (rival, money) = (rival(&me.funding()), Purse { bid: Bid { waited, stake: 0 }, ..good.open(&w) });
            let plain = me.close_alone(None).unwrap();
            if waited > 1 || rival.is_some() { vec![me.close_against(Some(&money), rival).unwrap(), plain] } else { vec![plain] }
        } else {
            vec![]
        };
        for tx in ours {
            since.entry(tx.inputs[0]).or_insert(height);
            sent.push(tx.txid());
            let _ = mine.insist(&w.chain, tx, false);
        }
        let waiting: Vec<_> = mine.secret().map(|(_, tx)| tx).chain(mine.transactions()).cloned().collect();
        for tx in waiting.into_iter().filter(|tx| sent.contains(&tx.txid()) && (relays || mine.get(&tx.txid()).is_some())) {
            let _ = theirs.add(&w.chain, tx);
        }
        // a holt sich das Gesperrte, sobald die Frist um ist.
        if height >= expiry {
            let (key, both) = locked_way(hash, expiry);
            for tx in &w.seen {
                for (index, coin) in tx.outputs.iter().enumerate().filter(|(_, o)| Some(o.to) == address_of(&both)) {
                    let _ = theirs.add(&w.chain, take(OutPoint { txid: tx.txid(), index: index as u32 }, *coin, (&both, 1), &key, "a", 0, 2000));
                }
            }
        }
        mine_pool(&mut w, &mut theirs);
        mine.extended(&w.chain);
    }
    // Ehrlich hätte a den Rest seines Kanals zurück und b die laufende Zahlung samt der einen Einheit.
    let a = w.has("a") as i64 - (5 * COIN - 1) as i64 + purse(&w, &evil) + purse(&w, &crowd) - had[0];
    [a, w.has("b") as i64 - 1 - locked as i64 + purse(&w, &good) - had[1]]
}

#[test]
fn nobody_can_lock_a_host_out() {
    let cases = [(25 * COIN, 510), (25 * COIN, 480), (25 * COIN, 110), (2 * COIN, 510), (2 * COIN, 110)];
    std::thread::scope(|s| {
        for ((locked, share), relays) in cases.into_iter().flat_map(|c| [(c, true), (c, false)]) {
            s.spawn(move || {
                let [a, b] = split_pools(locked, share, relays);
                println!("gesperrt {locked}, Gebühr {share} ‰, weitergereicht {relays}: a {a}, b {b}");
                assert!(b > -5_000_000 && a < -((locked * share / 1000) as i64) / 2, "gesperrt {locked}, {share} ‰, {relays}: a {a}, b {b}");
            });
        }
    });
}

/// Lehnt die eigene Node einen Kanalschritt ab, weil etwas Fremdes im Weg liegt, bekommen ihn die Peers trotzdem.
#[test]
fn a_blocked_step_waits_aside() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 5 * COIN);
    let old = Channel::read(&Params::regtest(), opening(["a", "b"], 0), &mut Reader::new(&pair[0].encode())).unwrap();
    change(&mut pair, 0, Change::Pay(COIN)).unwrap();
    let [evil, good] = ["Angreifer", "Gebührentopf"].map(Pocket::new);
    fill(&mut w, &[(&evil, COIN), (&good, COIN)]);
    let mut pool = Mempool::default();
    let theirs = Purse { bid: Bid { waited: 40, stake: COIN }, ..evil.open(&w) };
    let block = pool.add(&w.chain, old.close_alone(Some(&theirs)).unwrap()).unwrap();
    let bid = |waited| pair[1].close_alone(Some(&Purse { bid: Bid { waited, stake: 0 }, ..good.open(&w) })).unwrap();
    let (plain, tries) = (pair[1].close_alone(None).unwrap(), [2, 4, 6].map(bid));
    // Eine gewöhnliche Zahlung bleibt draußen, ein Kanalschritt liegt daneben. Zuerst weiß kein Peer davon.
    assert!(matches!(pool.add(&w.chain, plain.clone()), Err(Error::Conflict)));
    assert_eq!(pool.insist(&w.chain, plain.clone(), false).unwrap(), (plain.txid(), true));
    assert!(matches!(pool.insist(&w.chain, plain.clone(), false), Err(Error::Duplicate)));
    assert!(pool.offer(&plain.txid()).is_none() && !pool.ids().contains(&plain.txid()));
    assert_eq!(pool.secret().map(|(id, _)| id).collect::<Vec<_>>(), [plain.txid()]);
    assert_eq!(pool.show_all(&w.chain), [plain.txid()]);
    assert!(pool.offer(&plain.txid()) == Some(&plain) && pool.ids().contains(&plain.txid()) && pool.secret().next().is_none());
    // Die beiden letzten Fassungen genügen. Ihr Geld ist verplant.
    assert!(!pool.is_spent(&tries[0].inputs[1]));
    tries.iter().for_each(|tx| assert!(pool.insist(&w.chain, tx.clone(), false).unwrap().1));
    assert!(pool.is_spent(&tries[0].inputs[1]));
    let mut left: Vec<_> = pool.secret().map(|(id, _)| id).collect();
    left.sort_unstable();
    let mut want = [&tries[1], &tries[2]].map(Transaction::txid);
    want.sort_unstable();
    assert_eq!(left, want);
    // Schickt ihn uns jemand zurück, ändert das nichts: Wir geben ihn nicht zu und stellen ihn weiter zu.
    for tx in &tries[1..] {
        assert!(matches!(pool.add(&w.chain, tx.clone()), Err(Error::Conflict)));
        assert!(pool.offer(&tx.txid()).is_none() && !pool.ids().contains(&tx.txid()));
    }
    assert_eq!(pool.secret().count(), 2);
    // Unsinn kommt auch so nicht hinaus.
    let mut forged = plain.clone();
    *forged.unlocks[0].last_mut().unwrap() ^= 1;
    forged.outputs[0].amount -= 1;
    assert!(pool.insist(&w.chain, forged, false).is_err());
    // Weicht das Fremde, wartet unser Schritt ganz gewöhnlich, und die eigene ältere Fassung ist kein Hindernis.
    let mut free = Mempool::default();
    assert_eq!(free.insist(&w.chain, tries[2].clone(), false).unwrap(), (tries[2].txid(), false));
    assert!(matches!(free.insist(&w.chain, plain.clone(), false), Err(Error::Conflict)) && free.secret().next().is_none());
    // Mit dem Block, der das Guthaben ausgibt, ist alles erledigt.
    w.mine(vec![plain]).unwrap();
    pool.extended(&w.chain);
    assert!(pool.get(&block).is_none() && pool.ids().is_empty() && pool.show_all(&w.chain).is_empty());
}

/// Hinter Tor verdrängt ein eigener Schritt nichts, bevor er über andere zurückkommt. Sonst kennte unsere Node als erste das
/// Fremde nicht mehr. Unbesiegbar ist es deswegen nicht. Fund G2 vom 29.12.2026.
#[test]
fn a_covered_step_displaces_nothing_until_it_returns() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 5 * COIN);
    let old = Channel::read(&Params::regtest(), opening(["a", "b"], 0), &mut Reader::new(&pair[0].encode())).unwrap();
    change(&mut pair, 0, Change::Pay(COIN)).unwrap();
    let good = Pocket::new("Gebührentopf");
    fill(&mut w, &[(&good, COIN)]);
    let bid = |waited| pair[1].close_alone(Some(&Purse { bid: Bid { waited, stake: 0 }, ..good.open(&w) })).unwrap();
    let (old, step, more) = (old.close_alone(None).unwrap(), bid(4), bid(6));
    let at = old.inputs[0];
    for first in [true, false] {
        let mut pool = Mempool::default();
        let front = |pool: &Mempool| pool.spender(&at).unwrap().0.txid();
        if first {
            pool.add(&w.chain, old.clone()).unwrap();
        }
        assert_eq!(pool.insist(&w.chain, step.clone(), true).unwrap(), (step.txid(), true));
        if !first {
            pool.add(&w.chain, old.clone()).unwrap();
        }
        // Nach außen wie jede andere Node, nach innen zählt unser Schritt.
        assert!(pool.offer(&old.txid()).is_some() && pool.ids() == [old.txid()]);
        assert!(front(&pool) == step.txid() && pool.is_spent(&step.inputs[1]));
        assert!(pool.listed().any(|(tx, fee)| tx.txid() == step.txid() && fee > 0));
        // Eigene Fassungen überbieten einander wie im Wartebereich.
        let plain = pair[1].close_alone(None).unwrap();
        assert!(matches!(pool.insist(&w.chain, step.clone(), true), Err(Error::Duplicate)));
        assert!(matches!(pool.insist(&w.chain, plain, true), Err(Error::Conflict)));
        // Er kommt zurück und setzt sich durch wie überall. Ab da ist er kein Geheimnis mehr.
        pool.add(&w.chain, step.clone()).unwrap();
        assert!(pool.ids() == [step.txid()] && pool.secret().next().is_none() && pool.listed().count() == 1);
        // Das nächste Gebot verdrängt auch ihn noch nicht.
        assert_eq!(pool.insist(&w.chain, more.clone(), true).unwrap(), (more.txid(), true));
        assert!(pool.ids() == [step.txid()] && front(&pool) == more.txid());
        assert_eq!(pool.secret().map(|(id, _)| id).collect::<Vec<_>>(), [more.txid()]);
        pool.add(&w.chain, more.clone()).unwrap();
        assert!(pool.ids() == [more.txid()] && pool.secret().next().is_none());
        // Ohne Tor gibt es nichts zu verbergen: Da verdrängt er sofort.
        let mut open = Mempool::default();
        open.add(&w.chain, old.clone()).unwrap();
        assert!(!open.insist(&w.chain, step.clone(), false).unwrap().1 && open.offer(&old.txid()).is_none());
    }
}

/// Reicht unser Geld nicht, um die Rivalin zu überbieten, bieten wir das Übliche und nicht alles, was da ist.
#[test]
fn a_hopeless_bid_burns_nothing() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 5 * COIN);
    let (_, hash) = secret(7);
    change(&mut pair, 0, Change::Lock { amount: 4 * COIN, hash, expiry: 1_000 }).unwrap();
    let good = Pocket::new("Gebührentopf");
    fill(&mut w, &[(&good, COIN / 2)]);
    let purse = Purse { bid: Bid { waited: 40, stake: 0 }, ..good.open(&w) };
    let rest = |fee| {
        let rival = fee > 0;
        let tx = pair[1].close_against(Some(&purse), rival.then_some(Rival { fee, least: 10_000 })).unwrap();
        tx.outputs.last().unwrap().amount
    };
    assert!(rest(COIN / 4) < COIN / 4, "dafür reicht es");
    assert_eq!(rest(COIN), rest(0), "dafür nicht");
}

/// Was ein Vermittler weitergereicht hat, holt er sich früher: Auf dieser Seite bleibt ihm Zeit für zwei Wege.
#[test]
fn a_host_leaves_early() {
    let mut w = World::new();
    let mut pair = w.open(["a", "b"], 5 * COIN);
    let (code, hash) = secret(7);
    let expiry = 10_000;
    change(&mut pair, 0, Change::Lock { amount: COIN, hash, expiry }).unwrap();
    let way = pair[1].way_out();
    let from = |passed: bool| (0..expiry).find(|height| pair[1].must_close_early(*height, |h| passed && *h == hash));
    assert_eq!(from(true), None, "ohne Geheimcode gibt es nichts zu holen");
    pair[1].remember(code);
    let from = |passed: bool| (0..expiry).find(|height| pair[1].must_close_early(*height, |h| passed && *h == hash));
    assert_eq!((from(false), from(true)), (Some(expiry - way), Some(expiry - 2 * way + 10)));
    assert!(hop(DELAY) >= 2 * way + 10, "nie schon beim Weiterreichen");
}
