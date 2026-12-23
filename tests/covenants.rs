//! Feste Outputs, Kanalstände und Gruppen von Geheimcodes: die Bausteine der zweiten
//! Ebene (ZWEITE-EBENE.md) an echten Zahlungen mit echten Unterschriften.

mod common;
use common::Dice;
use marbles::chain::{Checked, Error, Utxo, When, check_tx};
use marbles::conditions::{ChannelState, Condition, Fixed, Part, Update, address_of, assemble, unlock, update_in, update_part};
use marbles::crypto::{Address, Hash, KeyPair, sha256};
use marbles::params::Params;
use marbles::types::{OutPoint, TX_VERSION, Transaction, TxOutput};
use std::collections::BTreeMap;

const DELAY: u32 = 6;

/// Guthaben ohne Kette drumherum. Geprüft wird mit den echten Regeln.
struct World {
    params: Params,
    height: u64,
    coins: BTreeMap<u32, (OutPoint, Utxo)>,
    next: u32,
}

impl World {
    fn new() -> Self {
        World { params: Params::regtest(), height: 1, coins: BTreeMap::new(), next: 0 }
    }

    fn put(&mut self, txid: Hash, index: u32, output: TxOutput) -> u32 {
        self.next += 1;
        let coin = (OutPoint { txid, index }, Utxo { output, height: self.height, clock: self.height, coinbase: false });
        self.coins.insert(self.next, coin);
        self.next
    }

    fn fund(&mut self, amount: u64, to: Address) -> u32 {
        self.put(sha256(&self.next.to_le_bytes()), 0, TxOutput { amount, to })
    }

    fn check(&self, tx: &Transaction) -> Result<bool, &'static str> {
        let find = |at: &OutPoint| self.coins.values().find(|(p, _)| p == at).map(|(_, u)| *u);
        match check_tx(&self.params, tx, When { height: self.height, clock: self.height }, find) {
            Ok(Checked { known, .. }) => Ok(known),
            Err(Error::Invalid(why)) => Err(why),
            Err(e) => panic!("{e}"),
        }
    }

    fn apply(&mut self, tx: &Transaction) -> Result<bool, &'static str> {
        let known = self.check(tx)?;
        self.coins.retain(|_, (at, _)| !tx.inputs.contains(at));
        for (i, o) in tx.outputs.iter().enumerate() {
            self.put(tx.txid(), i as u32, *o);
        }
        Ok(known)
    }

    fn update(&self, number: u64, outputs: &[TxOutput]) -> Update {
        Update { network_id: self.params.network_id, number, outputs: Fixed::new(outputs).unwrap(), note: Hash([7; 32]) }
    }
}

/// Wie ein Guthaben ausgegeben wird.
#[derive(Clone)]
struct Way<'a> {
    coin: u32,
    conditions: &'a [Condition],
    index: usize,
    secrets: Vec<[u8; 32]>,
    signers: Vec<&'a KeyPair>,
    update: Option<(Update, Vec<Part>)>,
}

impl<'a> Way<'a> {
    fn new(coin: u32, conditions: &'a [Condition], index: usize) -> Self {
        Way { coin, conditions, index, secrets: vec![], signers: vec![], update: None }
    }
    fn signed(self, signers: &[&'a KeyPair]) -> Self {
        Way { signers: signers.to_vec(), ..self }
    }
    fn with(self, secrets: &[[u8; 32]]) -> Self {
        Way { secrets: secrets.to_vec(), ..self }
    }
    fn updated(self, update: Update, keys: &[&KeyPair]) -> Self {
        let parts = keys.iter().map(|k| update_part(&self.conditions[self.index], k, &update).unwrap()).collect();
        Way { update: Some((update, parts)), ..self }
    }
}

/// Baut die Zahlung. Teilen sich Guthaben eine Adresse, zählt die erste Freigabe.
fn build(w: &World, ways: &[Way], outputs: Vec<TxOutput>) -> Result<Transaction, &'static str> {
    let spent: Vec<_> = ways.iter().map(|x| w.coins[&x.coin].1.output).collect();
    let inputs = ways.iter().map(|x| w.coins[&x.coin].0).collect();
    let mut tx = Transaction { version: TX_VERSION, height: 0, inputs, outputs, unlocks: vec![] };
    let what = tx.spend(&w.params, &spent);
    for (i, x) in ways.iter().enumerate() {
        if spent[..i].iter().any(|o| o.to == spent[i].to) {
            continue;
        }
        tx.unlocks.push(match &x.update {
            Some((update, parts)) => assemble(x.conditions, x.index, &x.secrets, Some(update), parts.clone()),
            None => unlock(x.conditions, x.index, &x.secrets, &x.signers, &what)?,
        });
    }
    Ok(tx)
}

fn key(n: u8) -> KeyPair {
    KeyPair::ml_dsa(&[n; 32])
}
fn simple(k: &KeyPair) -> Vec<Condition> {
    vec![Condition::keys(1, vec![k.id()])]
}
fn pay(amount: u64, conditions: &[Condition]) -> TxOutput {
    TxOutput { amount, to: address_of(conditions).unwrap() }
}

const FIRST: &str = "Guthaben mit festen Outputs muss allein an erster Stelle stehen";
const FIXED: &str = "Outputs sind anders vorgeschrieben";

#[test]
fn fixed_outputs_need_no_signature_but_allow_nothing_else() {
    let (a, b, x) = (simple(&key(1)), simple(&key(2)), simple(&key(3)));
    let outs = [pay(60, &a), pay(40, &b)];
    let tree = vec![Condition::fixed(&outs).unwrap()];
    let mut w = World::new();
    let coin = w.fund(100, address_of(&tree).unwrap());
    let way = [Way::new(coin, &tree, 0)];
    let result = |outputs: Vec<TxOutput>| w.check(&build(&w, &way, outputs).unwrap());
    assert_eq!(result(outs.to_vec()), Ok(true));
    assert_eq!(result(vec![outs[1], outs[0]]), Err(FIXED));
    assert_eq!(result(vec![pay(59, &a), outs[1]]), Err(FIXED));
    assert_eq!(result(vec![outs[0], pay(40, &x)]), Err(FIXED));
    assert_eq!(result(vec![outs[0]]), Err(FIXED));
    assert_eq!(result(vec![pay(100, &x)]), Err(FIXED));

    // Fremdes Geld darf dazu, etwa für die Gebühr. Der Rest davon geht zurück.
    let own = w.fund(30, address_of(&x).unwrap());
    let k = key(3);
    let fee = Way::new(own, &x, 0).signed(&[&k]);
    let more = vec![outs[0], outs[1], pay(25, &x)];
    assert_eq!(w.check(&build(&w, &[way[0].clone(), fee.clone()], more.clone()).unwrap()), Ok(true));
    assert_eq!(w.check(&build(&w, &[fee, way[0].clone()], more).unwrap()), Err(FIRST));
}

/// Ohne die Regel „allein an erster Stelle“ zahlte eine Auszahlung für zwei Guthaben.
#[test]
fn one_payout_never_settles_two_coins() {
    let (a, x) = (simple(&key(1)), simple(&key(3)));
    let outs = [pay(100, &a)];
    let one = vec![Condition::fixed(&outs).unwrap()];
    let two = vec![Condition { salt: Some(Hash([1; 32])), ..one[0].clone() }];
    let mut w = World::new();
    let coins = [&one, &two, &one].map(|c| (w.fund(100, address_of(c).unwrap()), c));
    let steal = vec![outs[0], pay(100, &x)];
    for (i, j) in [(0, 1), (1, 0), (0, 2)] {
        let ways = [coins[i], coins[j]].map(|(coin, c)| Way::new(coin, c, 0));
        assert_eq!(w.check(&build(&w, &ways, steal.clone()).unwrap()), Err(FIRST));
    }
}

#[test]
fn newer_state_replaces_older_and_never_the_other_way() {
    let (a, b, x) = (key(1), key(2), key(3));
    let (to_a, to_x) = (simple(&a), simple(&x));
    let state = |channel: u8, above: u64| {
        let mut c = Condition::keys(2, vec![a.id(), b.id()]);
        c.state = Some(ChannelState { channel: Hash([channel; 32]), above });
        vec![c]
    };
    let mut w = World::new();
    let (s0, s5, other) = (state(1, 0), state(1, 5), state(2, 0));
    let [c0, c5, foreign] = [&s0, &s5, &other].map(|s| w.fund(100, address_of(s).unwrap()));
    let outs = vec![pay(100, &to_a)];
    let try_with = |way: Way, update: &Update, keys: &[&KeyPair], outputs: Vec<TxOutput>| {
        w.check(&build(&w, &[way.updated(*update, keys)], outputs).unwrap())
    };
    let six = w.update(6, &outs);
    // Dieselben Unterschriften gelten für jeden älteren Stand.
    assert_eq!(try_with(Way::new(c0, &s0, 0), &six, &[&a, &b], outs.clone()), Ok(true));
    assert_eq!(try_with(Way::new(c5, &s5, 0), &six, &[&a, &b], outs.clone()), Ok(true));
    let stale = "Kanalstand ist veraltet";
    for n in [0, 4, 5] {
        assert_eq!(try_with(Way::new(c5, &s5, 0), &w.update(n, &outs), &[&a, &b], outs.clone()), Err(stale));
    }

    let wrong = "Signatur falsch";
    let six_parts = || [&a, &b].map(|k| update_part(&s0[0], k, &six).unwrap()).to_vec();
    let forged = |coin, conditions, update: Update, outputs| {
        let way = Way { update: Some((update, six_parts())), ..Way::new(coin, conditions, 0) };
        w.check(&build(&w, &[way], outputs).unwrap())
    };
    assert_eq!(forged(c0, &s0, six, outs.clone()), Ok(true));
    assert_eq!(forged(foreign, &other, six, outs.clone()), Err(wrong), "anderer Kanal");
    assert_eq!(forged(c0, &s0, Update { number: 7, ..six }, outs.clone()), Err(wrong), "andere Nummer");
    assert_eq!(forged(c0, &s0, six, vec![pay(100, &to_x)]), Err(wrong), "anderes Ziel");
    assert_eq!(forged(c0, &s0, Update { note: Hash([8; 32]), ..six }, outs.clone()), Err(wrong), "andere Notiz");
    let shown = assemble(&s0, 0, &[], Some(&six), six_parts());
    assert_eq!(update_in(&shown), Some((6, Hash([7; 32]))));
    assert_eq!(update_in(&shown[..60]), None);
    // Weniger zugesagte Outputs behaupten, als unterschrieben sind.
    let two = [pay(50, &to_a), pay(50, &to_x)];
    let update = w.update(8, &two);
    let parts = [&a, &b].map(|k| update_part(&s0[0], k, &update).unwrap()).to_vec();
    let less = Update { outputs: Fixed::new(&two[..1]).unwrap(), ..update };
    let way = Way { update: Some((less, parts)), ..Way::new(c0, &s0, 0) };
    assert_eq!(w.check(&build(&w, &[way], two.to_vec()).unwrap()), Err(wrong));
    // Anderes Netz.
    let elsewhere = Update { network_id: 1, ..six };
    assert_eq!(try_with(Way::new(c0, &s0, 0), &elsewhere, &[&a, &b], outs.clone()), Err(wrong));

    // Eine gewöhnliche Unterschrift taugt hier nicht und umgekehrt.
    assert!(build(&w, &[Way::new(c0, &s0, 0).signed(&[&a, &b])], outs.clone()).is_err());
    assert!(update_part(&to_a[0], &a, &six).is_err());
    // Einer allein kann keinen Stand erfinden.
    let alone = Way { update: Some((six, vec![update_part(&s0[0], &a, &six).unwrap(); 2])), ..Way::new(c0, &s0, 0) };
    assert_eq!(w.check(&build(&w, &[alone], outs).unwrap()), Err("Freigabe hat falsche Form"));
}

#[test]
fn a_whole_group_closes_with_one_signature() {
    let (host, x) = (key(1), key(3));
    let codes: Vec<[u8; 32]> = (0..512u16).map(|n| sha256(&n.to_le_bytes()).0).collect();
    let mut sweep = Condition::keys(1, vec![host.id()]);
    sweep.secrets = codes.iter().map(|c| sha256(c)).collect();
    let all = vec![sweep.clone()];
    let mut w = World::new();
    let coin = w.fund(1000, address_of(&all).unwrap());
    let outs = vec![pay(1000, &simple(&host))];
    let result = |codes: &[[u8; 32]], k: &KeyPair| {
        build(&w, &[Way::new(coin, &all, 0).signed(&[k]).with(codes)], outs.clone()).and_then(|tx| w.check(&tx).map(|_| tx))
    };
    let good = result(&codes, &host).unwrap();
    assert!(good.encode().len() < 39_000);
    assert!(result(&codes, &x).is_err());
    assert_eq!(result(&codes[1..], &host).err(), Some("Geheimcode falsch"));
    let mut one_wrong = codes.clone();
    one_wrong[300][0] ^= 1;
    assert_eq!(result(&one_wrong, &host).err(), Some("Geheimcode falsch"));
    sweep.secrets.push(Hash([1; 32]));
    assert_eq!(address_of(&[sweep]), None, "zu viele Codes");
}

// Zufalls-Angreifer, wie in sim/layer2.py, aber gegen die echten Regeln.

struct Channel {
    tag: Hash,
    code: [u8; 32],
    user: usize,
    /// Guthaben des Nutzers je Stand, von 8.
    balances: Vec<u64>,
}

struct Cast {
    /// Gastgeber, ehrlicher Nutzer, Angreifer.
    keys: [KeyPair; 3],
}

impl Channel {
    fn state(&self, cast: &Cast, n: usize) -> Vec<Condition> {
        let (host, user) = (&cast.keys[0], &cast.keys[self.user]);
        let mut both = Condition::keys(2, vec![host.id(), user.id()]);
        both.state = Some(ChannelState { channel: self.tag, above: n as u64 });
        let mut outs = vec![pay(self.balances[n], &simple(user)), pay(8 - self.balances[n], &simple(host))];
        outs.retain(|o| o.amount > 0);
        let mut settle = Condition::fixed(&outs).unwrap();
        settle.after_ticks = DELAY;
        let mut cleared = Condition::keys(1, vec![host.id()]);
        cleared.secrets = vec![sha256(&self.code)];
        vec![both, settle, cleared]
    }
    fn last(&self) -> usize {
        self.balances.len() - 1
    }
}

/// Alles, was es an Adressen gibt: Bedingungen, feste Outputs dazu, Kanal und Stand.
#[derive(Clone)]
struct Known {
    conditions: Vec<Condition>,
    fixed: Vec<TxOutput>,
    channel: Option<(usize, usize)>,
}

fn attack_run(seed: usize, honest_host: bool) {
    let mut dice = Dice::new(if honest_host { "host" } else { "user" }, seed);
    let cast = Cast { keys: [key(1), key(2), key(3)] };
    let me = if honest_host { 0 } else { 1 };
    let mut channels: Vec<Channel> = vec![];
    for i in 0..4 {
        let user = if i < 2 && !honest_host { 1 } else { 2 };
        let mut balances = vec![0];
        (0..=dice.roll(4)).for_each(|_| balances.push([1, 4, 7, 8][dice.roll(4)]));
        if i == 1 && !honest_host && dice.roll(3) > 0 {
            balances = channels[0].balances.clone(); // gleiche Auszahlung in zwei Kanälen
        }
        let tag = sha256(&[seed as u8, i as u8]);
        channels.push(Channel { tag, code: [i as u8; 32], user, balances });
    }

    // Der Baum: Wurzel, zwei Äste, vier Kanäle.
    let mut known: Vec<Known> = vec![];
    for (i, c) in channels.iter().enumerate() {
        for n in 0..c.balances.len() {
            let mut fixed = vec![pay(c.balances[n], &simple(&cast.keys[c.user])), pay(8 - c.balances[n], &simple(&cast.keys[0]))];
            fixed.retain(|o| o.amount > 0);
            known.push(Known { conditions: c.state(&cast, n), fixed, channel: Some((i, n)) });
        }
    }
    let branch = |amount: u64, parts: [Vec<Condition>; 2], members: &[Channel]| {
        let fixed = parts.map(|p| pay(amount, &p)).to_vec();
        let mut sweep = Condition::keys(1, vec![cast.keys[0].id()]);
        sweep.secrets = members.iter().map(|c| sha256(&c.code)).collect();
        Known { conditions: vec![Condition::fixed(&fixed).unwrap(), sweep], fixed, channel: None }
    };
    let leaf = |i: usize| channels[i].state(&cast, 0);
    let left = branch(8, [leaf(0), leaf(1)], &channels[..2]);
    let right = branch(8, [leaf(2), leaf(3)], &channels[2..]);
    let root = branch(16, [left.conditions.clone(), right.conditions.clone()], &channels);
    known.extend([left, right, root.clone()]);
    for k in &cast.keys {
        known.push(Known { conditions: simple(k), fixed: vec![], channel: None });
    }
    let known: BTreeMap<_, _> = known.into_iter().map(|k| (address_of(&k.conditions).unwrap().to_bytes(), k)).collect();

    let mut w = World::new();
    w.fund(32, address_of(&root.conditions).unwrap());
    // Wer ausgezogen ist, wurde schon woanders bezahlt und hat seinen Code verraten.
    let gone: Vec<bool> = channels.iter().map(|_| honest_host && dice.roll(2) == 0).collect();
    let due: u64 = if honest_host {
        32 - channels.iter().zip(&gone).filter(|(_, g)| !**g).map(|(c, _)| c.balances[c.last()]).sum::<u64>()
    } else {
        channels[..2].iter().map(|c| c.balances[c.last()]).sum()
    };
    let states: Vec<Vec<(Update, Vec<Part>)>> = channels
        .iter()
        .map(|c| {
            let sign = |n: usize| {
                let update = w.update(n as u64, &[pay(8, &c.state(&cast, n))]);
                let keys = [&cast.keys[0], &cast.keys[c.user]];
                (update, keys.map(|k| update_part(&c.state(&cast, 0)[0], k, &update).unwrap()).to_vec())
            };
            (1..c.balances.len()).map(sign).collect()
        })
        .collect();

    let leave = dice.roll(20) as u64;
    for block in 0..leave + 35 {
        w.height += 1;
        for _ in 0..dice.roll(8) {
            // Angreifer: beliebige Guthaben, beliebige Wege, der Rest an sich selbst.
            let ids: Vec<_> = w.coins.keys().copied().collect();
            let (mut ways, mut outs, mut total): (Vec<Way>, Vec<TxOutput>, u64) = (vec![], vec![], 0);
            for _ in 0..[1, 1, 2, 3][dice.roll(4)] {
                let coin = ids[dice.roll(ids.len())];
                if ways.iter().any(|x| x.coin == coin) {
                    continue;
                }
                let k = &known[&w.coins[&coin].1.output.to.to_bytes()];
                let index = dice.roll(k.conditions.len());
                let c = &k.conditions[index];
                let mut way = Way::new(coin, &k.conditions, index);
                if c.state.is_some() {
                    let i = if dice.roll(5) == 0 { dice.roll(4) } else { k.channel.unwrap().0 };
                    let n = dice.roll(states[i].len());
                    way.update = Some(states[i][n].clone());
                    if ways.is_empty() {
                        outs.push(pay(8, &channels[i].state(&cast, n + 1)));
                    }
                } else if c.fixed.is_some() && ways.is_empty() {
                    outs.extend(&k.fixed);
                }
                // Eigene Schlüssel und die Codes der eigenen Kanäle.
                let evil = |key: &&KeyPair| key.id() != cast.keys[me].id();
                way.signers = cast.keys.iter().filter(evil).collect();
                let mine = channels.iter().filter(|c| c.user == 2).map(|c| c.code);
                way.secrets = c.secrets.iter().map(|h| mine.clone().find(|s| sha256(s) == *h).unwrap_or([99; 32])).collect();
                total += w.coins[&coin].1.output.amount;
                ways.push(way);
            }
            let used: u64 = outs.iter().map(|o| o.amount).sum();
            if total > used {
                outs.push(pay(total - used, &simple(&cast.keys[2])));
            }
            if let Ok(tx) = build(&w, &ways, outs) {
                let _ = w.apply(&tx);
            }
        }
        // Der Ehrliche schaut nur alle drei Blöcke hin.
        if block % 3 != 0 {
            continue;
        }
        for coin in w.coins.keys().copied().collect::<Vec<_>>() {
            let output = w.coins[&coin].1.output;
            let k = &known[&output.to.to_bytes()];
            let mut tries = vec![];
            if honest_host {
                let way = Way::new(coin, &k.conditions, k.conditions.len() - 1).signed(&[&cast.keys[0]]);
                let codes = channels.iter().zip(&gone).filter(|(_, g)| **g).map(|(c, _)| c.code);
                let wanted = &k.conditions[k.conditions.len() - 1].secrets;
                let shown: Vec<_> = wanted.iter().filter_map(|h| codes.clone().find(|s| sha256(s) == *h)).collect();
                if !wanted.is_empty() && shown.len() == wanted.len() {
                    tries.push((way.with(&shown), vec![pay(output.amount, &simple(&cast.keys[0]))]));
                }
            }
            match k.channel {
                Some((i, n)) if honest_host || channels[i].user == 1 => {
                    let last = channels[i].last();
                    if n < last {
                        let way = Way { update: Some(states[i][last - 1].clone()), ..Way::new(coin, &k.conditions, 0) };
                        tries.push((way, vec![pay(8, &channels[i].state(&cast, last))]));
                    } else {
                        tries.push((Way::new(coin, &k.conditions, 1), k.fixed.clone()));
                    }
                }
                None if !k.fixed.is_empty() && block >= leave => tries.push((Way::new(coin, &k.conditions, 0), k.fixed.clone())),
                _ => {}
            }
            for (way, outs) in tries {
                if build(&w, &[way], outs).and_then(|tx| w.apply(&tx)).is_ok() {
                    break;
                }
            }
        }
    }
    let mine = address_of(&simple(&cast.keys[me])).unwrap();
    let got: u64 = w.coins.values().filter(|(_, u)| u.output.to == mine).map(|(_, u)| u.output.amount).sum();
    assert!(got >= due, "Lauf {seed}: {got} statt {due} für {}", if honest_host { "Gastgeber" } else { "Nutzer" });
}

#[test]
fn random_attacker_never_steals_from_a_channel_group() {
    std::thread::scope(|s| {
        for t in 0..3 {
            s.spawn(move || {
                for r in 0..common::rounds(30) {
                    attack_run(3 * r + t, false);
                    attack_run(3 * r + t, true);
                }
            });
        }
    });
}
