//! Die Wallet über dieselben Befehle, die auch die Kommandozeile benutzt.

use marbles::chain::Error;
use marbles::crypto::Address;
use marbles::ledger::{Ledger, format_amount, parse_amount};
use marbles::params::Params;
use marbles::pow::TestPow;
use marbles::shared::Draft;
use marbles::signer::Signer;
use marbles::types::{Block, Transaction, TxOutput};
use marbles::wallet::{Wallet, WalletFile};
use marbles::words::{Hint, UNSAVED};
use std::path::{Path, PathBuf};

const PASSWORD: &str = "nur zum Testen";

struct User {
    dir: PathBuf,
    ledger: Ledger,
    words: String,
}

fn open(dir: &Path) -> Ledger {
    Ledger::open(Params::regtest(), dir, Box::new(TestPow)).unwrap()
}
fn new_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("marbles-user-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Wie eine Node ohne Tor: Was der Nutzer einreicht, darf gleich hinaus.
fn node(ledger: &mut Ledger, line: &str) -> Result<String, String> {
    let reply = ledger.command(&line.split(' ').collect::<Vec<_>>()).expect("bekannter Befehl");
    ledger.returned.extend(ledger.pool.show_all(&ledger.chain));
    reply
}

impl User {
    fn new(name: &str) -> Self {
        let dir = new_dir(name);
        let (_, words) = WalletFile::create(&dir.join("wallet.txt"), PASSWORD).unwrap();
        User { ledger: open(&dir), dir, words: words.to_string() }
    }
    /// Neue Wallet aus den Wörtern, mit derselben Kette.
    fn restored(&self, name: &str) -> Self {
        let dir = new_dir(name);
        WalletFile::restore(&dir.join("wallet.txt"), &self.words, PASSWORD).unwrap();
        let mut ledger = open(&dir);
        let chain = &self.ledger.chain;
        for height in 1..=chain.height() {
            ledger.accept(chain.block(&chain.id_at(height).unwrap()).unwrap().unwrap()).unwrap();
        }
        User { ledger, dir, words: self.words.clone() }
    }
    fn run(&mut self, line: &str) -> Result<String, String> {
        self.sign(line, |_, reply| reply).unwrap_or_else(|| self.ask(line))
    }
    /// `lie` darf jede Antwort der Node verfälschen.
    fn sign(&mut self, line: &str, mut lie: impl FnMut(&str, Result<String, String>) -> Result<String, String>) -> Option<Result<String, String>> {
        let User { dir, ledger, .. } = self;
        let mut node = |line: &str| lie(line, node(ledger, line));
        Signer { dir, params: &Params::regtest(), node: &mut node }.line(line)
    }
    fn ask(&mut self, line: &str) -> Result<String, String> {
        node(&mut self.ledger, line)
    }
    fn secret(&mut self, line: &str) -> Result<String, String> {
        self.run(&format!("{line} {}", hex::encode(PASSWORD)))
    }
    fn address(&mut self) -> String {
        self.run("address").unwrap()
    }
    fn total(&mut self) -> u64 {
        let text = self.run("balance").unwrap();
        let amount = |l: &str| parse_amount(l.split_whitespace().nth(1)?);
        text.lines().take(3).map(|l| amount(l).unwrap()).sum()
    }
    /// Zuletzt eingereichte Zahlung.
    fn sent(&mut self) -> Transaction {
        let id = self.ledger.returned.pop().expect("Zahlung zum Ankündigen");
        self.ledger.pool.get(&id).unwrap().clone()
    }
}
impl Drop for User {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `users[miner]` findet einen Block mit allen Zahlungen, die er kennt.
fn mine(users: &mut [&mut User], miner: usize) -> Block {
    let to = users[miner].ledger.wallet().unwrap().address;
    let (_, block) = users[miner].ledger.template(to);
    for u in users.iter_mut() {
        u.ledger.accept(block.clone()).unwrap();
        // Das schnelle Aufräumen muss dasselbe übrig lassen wie das vollständige.
        let ids = |u: &User| u.ledger.pool.ids().into_iter().collect::<std::collections::BTreeSet<_>>();
        let quick = ids(u);
        let Ledger { pool, chain, .. } = &mut u.ledger;
        pool.refresh(chain);
        assert_eq!(quick, ids(u));
    }
    block
}

#[test]
fn every_payment_uses_new_addresses() {
    let (mut a, mut b) = (User::new("fresh-a"), User::new("fresh-b"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b], 0)));
    let mut seen = std::collections::HashSet::new();
    for _ in 0..3 {
        let to = b.address();
        assert_eq!(to, b.address(), "bleibt bis zur ersten Zahlung");
        assert!(seen.insert(to.clone()));
        a.secret(&format!("send {to} 2")).unwrap();
        let tx = a.sent();
        assert!(tx.outputs.iter().all(|o| seen.insert(o.to.encode("rmarble")) || o.to.encode("rmarble") == to));
        mine(&mut [&mut a, &mut b], 0);
    }
    assert_eq!(b.total(), parse_amount("6").unwrap());
    // Drei Adressen, also drei Freigaben, das Wechselgeld wieder auf eine neue.
    let to = a.address();
    b.secret(&format!("send {to} 5")).unwrap();
    let tx = b.sent();
    assert_eq!((tx.inputs.len(), tx.unlocks.len()), (3, 3));
    a.ledger.add_tx(tx).unwrap();
    mine(&mut [&mut a, &mut b], 0);
    assert_ne!(a.address(), to);
    assert!(b.secret(&format!("send {to} 1")).is_err(), "zu wenig Guthaben");
}

/// Fremde Zahlungen dürfen nicht jedes Mal die ganze Warteliste auf die Platte schreiben,
/// eigene müssen sofort dort stehen. Eine beschädigte Liste hält keine Node auf.
#[test]
fn the_waiting_list_is_saved_sparingly_but_safely() {
    let (mut a, mut b) = (User::new("wait-a"), User::new("wait-b"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b], 0)));
    let to = b.address();
    a.secret(&format!("send {to} 1")).unwrap();
    let first = a.sent();
    let saved = |u: &User| std::fs::read(u.dir.join("pending.dat")).unwrap_or_default();
    assert!(saved(&a).len() > 1000, "eigene sofort");
    b.ledger.add_tx(first.clone()).unwrap();
    assert!(saved(&b).is_empty(), "fremde später");

    // Beim Beenden kommt sie doch auf die Platte.
    let other = new_dir("wait-other");
    let dir = b.dir.clone();
    b.ledger = open(&other);
    assert!(saved(&b).len() > 1000);
    b.ledger = open(&dir);
    assert!(b.ledger.pool.get(&first.txid()).is_some());

    let whole = saved(&b);
    for damaged in [vec![], whole[..whole.len() - 9].to_vec(), vec![0xff; 50]] {
        b.ledger = open(&other);
        std::fs::write(dir.join("pending.dat"), &damaged).unwrap();
        b.ledger = open(&dir);
        assert!(b.ledger.pool.is_empty());
        b.ledger.add_tx(first.clone()).unwrap();
    }
    std::fs::remove_dir_all(other).unwrap();
    // Nach dem Block ist die Liste leer, ohne dass jemand Signaturen neu prüft.
    mine(&mut [&mut a, &mut b], 0);
    assert!(a.ledger.pool.is_empty() && b.ledger.pool.is_empty());
    assert!(b.ledger.add_tx(first).is_err());
}

/// Zufällige Zahlungen: Kein Marble darf entstehen oder verschwinden.
#[test]
fn money_is_conserved_and_words_restore_everything() {
    let mut users = [User::new("rnd-0"), User::new("rnd-1"), User::new("rnd-2")];
    let mut x = 7u64;
    let mut random = |n: u64| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (x >> 33) % n
    };
    for _ in 0..12 {
        let [a, b, c] = &mut users;
        mine(&mut [a, b, c], 0);
    }
    let mut paid = 0;
    for _ in 0..30 {
        let (from, to) = (random(3) as usize, random(3) as usize);
        let address = users[to].address();
        let amount = format_amount(random(900_000_000) + 1).replace(" MRBLS", "");
        if users[from].secret(&format!("send {address} {amount}")).is_ok() {
            paid += 1;
            let tx = users[from].sent();
            for (i, u) in users.iter_mut().enumerate() {
                if i != from {
                    u.ledger.add_tx(tx.clone()).unwrap();
                }
            }
        }
        if random(2) == 0 {
            let [a, b, c] = &mut users;
            mine(&mut [a, b, c], random(3) as usize);
        }
    }
    let [a, b, c] = &mut users;
    mine(&mut [a, b, c], 1);
    assert!(paid > 10, "{paid}");
    let supply = users[0].ledger.chain.supply();
    assert_eq!(users.iter_mut().map(User::total).sum::<u64>(), supply);

    for (i, user) in users.iter_mut().enumerate() {
        let mut again = user.restored(&format!("rnd-again-{i}"));
        assert_eq!(again.total(), user.total());
        let address = again.address();
        assert!(!user.ledger.chain.utxos_of(address_of(&address)).iter().any(|_| true), "schon benutzt");
    }
}
fn address_of(text: &str) -> marbles::crypto::Address {
    marbles::crypto::Address::decode(text, "rmarble").unwrap()
}

#[test]
fn many_unused_addresses_need_a_refill_after_restore() {
    let (mut a, mut b) = (User::new("many-a"), User::new("many-b"));
    (0..6).for_each(|_| drop(mine(&mut [&mut a, &mut b], 0)));
    for _ in 0..998 {
        b.run("address new").unwrap();
    }
    assert!(b.run("address new").unwrap_err().contains("wallet-refill"));
    assert!(b.run("balance").unwrap().contains("wallet-refill"));
    let last = b.address();
    b.secret("wallet-refill").unwrap();
    assert_ne!(b.address(), last);
    for _ in 0..300 {
        b.run("address new").unwrap();
    }
    let to = b.address();
    a.secret(&format!("send {to} 3")).unwrap();
    mine(&mut [&mut a, &mut b], 0);
    assert_eq!(b.total(), 300_000_000);

    let mut again = b.restored("many-again");
    assert_eq!(again.total(), 0, "liegt hinter dem Vorrat");
    again.secret("wallet-refill").unwrap();
    assert_eq!(again.total(), 300_000_000);
}

#[test]
fn swapped_addresses_are_noticed() {
    let (mut a, mut evil) = (User::new("swap-a"), User::new("swap-evil"));
    let (own, foreign) = (a.address(), evil.address());
    let raw = |t: &str| hex::encode(address_of(t).to_bytes());
    let file = a.dir.join("wallet.addresses");
    let text = std::fs::read_to_string(&file).unwrap().replace(&raw(&own), &raw(&foreign));
    std::fs::write(&file, text).unwrap();
    let dir = a.dir.clone();
    let spare = User::new("swap-spare");
    a.ledger = open(&new_dir("swap-spare/x")); // Sperre lösen
    a.ledger = open(&dir);
    drop(spare);
    assert!(a.secret(&format!("send {foreign} 1")).unwrap_err().contains("ACHTUNG"));
    assert!(a.secret("shared-key").is_err());
    a.secret("wallet-refill").unwrap();
    assert_eq!(a.address(), own);
}

#[test]
fn stuck_payment_can_be_sped_up() {
    let (mut a, mut b) = (User::new("fast-a"), User::new("fast-b"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b], 0)));
    let to = b.address();
    a.secret(&format!("send {to} 2")).unwrap();
    let slow = a.sent();
    b.ledger.add_tx(slow.clone()).unwrap();
    assert!(b.secret(&format!("speedup {}", slow.txid())).unwrap_err().contains("keine Zahlung aus dieser Wallet"));

    let mut last = slow.clone();
    for _ in 0..3 {
        a.secret(&format!("speedup {}", last.txid())).unwrap();
        let next = a.sent();
        assert_eq!(next.inputs, slow.inputs);
        assert!(a.ledger.pool.fee(&next.txid()) >= Some(2 * 4000));
        assert!(a.ledger.pool.get(&last.txid()).is_none(), "alte Fassung ist weg");
        assert!(a.secret(&format!("speedup {}", last.txid())).is_err());
        b.ledger.add_tx(next.clone()).unwrap();
        assert!(b.ledger.add_tx(last).is_err(), "darf die teurere nicht verdrängen");
        last = next;
    }
    assert_eq!(b.ledger.pool.transactions().count(), 1);
    assert!(b.run("waiting").unwrap().contains("eingehend 2.00000000"));
    mine(&mut [&mut a, &mut b], 1);
    assert_eq!(b.run("waiting").unwrap(), "keine wartenden Zahlungen");
    let paid = b.ledger.chain.utxos_of(address_of(&to));
    assert_eq!(paid[0].1.output.amount, 200_000_000);
}

#[test]
fn backup_key_pays_from_all_addresses() {
    let (mut a, mut b) = (User::new("resc-a"), User::new("resc-b"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b], 0)));
    for _ in 0..2 {
        let to = b.address();
        a.secret(&format!("send {to} 2")).unwrap();
        mine(&mut [&mut a, &mut b], 0);
    }
    let to = a.address();
    b.secret(&format!("rescue {to} 3.5")).unwrap();
    let tx = b.sent();
    assert_eq!(tx.unlocks.len(), 2);
    assert!(tx.unlocks.iter().all(|u| u.len() > 7856));
    a.ledger.add_tx(tx).unwrap();
    mine(&mut [&mut a, &mut b], 0);
    assert_eq!(a.ledger.chain.utxos_of(address_of(&to)).len(), 1);
}

#[test]
fn shared_account_needs_enough_people() {
    let (mut a, mut b, mut c) = (User::new("sh-a"), User::new("sh-b"), User::new("sh-c"));
    let mut d = User::new("sh-d");
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b, &mut c, &mut d], 0)));
    let codes: Vec<_> = [&mut a, &mut b, &mut c].map(|u| u.secret("shared-key").unwrap()).into();
    let account = |text: String| text.lines().nth(1).unwrap().to_string();
    let x = account(a.secret(&format!("shared-new 2 {} {} {}", codes[0], codes[1], codes[2])).unwrap());
    let y = account(b.secret(&format!("shared-new 2 {} {} {}", codes[2], codes[0], codes[1])).unwrap());
    assert_eq!(x, y, "Reihenfolge egal");
    c.secret(&format!("shared-new 2 {} {} {}", codes[1], codes[0], codes[2])).unwrap();
    for bad in ["0", "4", "x"] {
        assert!(a.secret(&format!("shared-new {bad} {} {} {}", codes[0], codes[1], codes[2])).is_err());
    }
    assert!(a.secret(&format!("shared-new 2 {} {}", codes[0], codes[0])).is_err(), "doppelter Teilnehmer");
    assert!(d.secret(&format!("shared-new 2 {} {}", codes[0], codes[1])).is_err(), "eigener Code fehlt");
    let mut typo = codes[0].clone().into_bytes();
    typo[40] = if typo[40] == b'0' { b'1' } else { b'0' };
    assert!(a.secret(&format!("shared-new 1 {} {}", codes[0], String::from_utf8(typo).unwrap())).is_err());

    a.secret(&format!("send {x} 10")).unwrap();
    mine(&mut [&mut a, &mut b, &mut c, &mut d], 0);
    assert!(c.run("shared").unwrap().contains("2 von 3, verfügbar 10.00000000"));

    let to = d.address();
    let draft = a.secret(&format!("shared-send {x} {to} 4")).unwrap();
    let shown = b.run(&format!("shared-show {draft}")).unwrap();
    assert!(shown.contains(&format!("4.00000000 MRBLS an {to}")) && shown.contains("1 von 2"), "{shown}");
    assert!(a.secret(&format!("shared-sign {draft}")).unwrap_err().contains("schon unterschrieben"));
    assert!(d.secret(&format!("shared-sign {draft}")).is_err(), "Fremder");

    // Jede Änderung an Betrag, Empfänger oder Unterschrift fällt auf.
    let text = draft.as_bytes();
    for i in (17..text.len()).step_by(211) {
        let mut bad = text.to_vec();
        bad[i] = if bad[i] == b'0' { b'1' } else { b'0' };
        let bad = String::from_utf8(bad).unwrap();
        assert!(b.secret(&format!("shared-sign {bad}")).is_err(), "Zeichen {i}");
    }
    assert!(b.ledger.pool.is_empty());
    assert!(Draft::decode(&draft[..draft.len() - 2]).is_none());

    b.secret(&format!("shared-sign {draft}")).unwrap();
    let tx = b.sent();
    a.ledger.add_tx(tx).unwrap();
    mine(&mut [&mut a, &mut b, &mut c, &mut d], 0);
    assert_eq!(d.total(), 400_000_000);
    assert!(c.secret(&format!("shared-sign {draft}")).is_err(), "schon bezahlt");
}

/// ML-DSA ist gefallen: Dieselben Leute kommen mit ihren Ersatzschlüsseln an ihr gemeinsames Geld.
#[test]
fn shared_account_pays_with_backup_keys() {
    let (mut a, mut b, mut c) = (User::new("shr-a"), User::new("shr-b"), User::new("shr-c"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b, &mut c], 0)));
    let codes: Vec<_> = [&mut a, &mut b, &mut c].map(|u| u.secret("shared-key").unwrap()).into();
    let new = format!("shared-new 2 {}", codes.join(" "));
    let x = [&mut a, &mut b, &mut c].map(|u| u.secret(&new).unwrap().lines().nth(1).unwrap().to_string())[0].clone();
    a.secret(&format!("send {x} 10")).unwrap();
    mine(&mut [&mut a, &mut b, &mut c], 0);

    let to = c.address();
    let draft = a.secret(&format!("shared-rescue {x} {to} 4")).unwrap();
    assert!(Draft::is(&draft) && Draft::decode(&draft).unwrap().encode() == draft);
    let shown = b.run(&format!("shared-show {draft}")).unwrap();
    assert!(shown.contains("Ersatzschlüssel") && shown.contains("4.00000000 MRBLS") && shown.contains("1 von 2"), "{shown}");
    assert!(!b.run(&format!("shared-show {}", a.secret(&format!("shared-send {x} {to} 4")).unwrap())).unwrap().contains("Ersatzschlüssel"));
    assert!(a.secret(&format!("shared-sign {draft}")).unwrap_err().contains("schon unterschrieben"));
    // Der Weg gehört zur Unterschrift: Als gewöhnlicher Entwurf gilt sie nicht.
    let (_, body) = draft.split_once(':').unwrap();
    assert!(b.secret(&format!("shared-sign marbles-draft-v1:{body}")).is_err());
    b.secret(&format!("shared-sign {draft}")).unwrap();
    let tx = b.sent();
    let (key, signature) = marbles::crypto::key_sizes(2).unwrap();
    assert!(tx.unlocks.iter().all(|u| u.len() > 2 * (key + signature)));
    let before = c.total();
    a.ledger.add_tx(tx).unwrap();
    mine(&mut [&mut a, &mut b, &mut c], 0);
    assert_eq!(c.total() - before, 400_000_000);

    // Ab 13 nötigen Unterschriften gibt keine Node die Zahlung weiter. Das erfährt schon der Erste.
    let others: Vec<_> = (0..12).map(|n| Wallet::from_seed(&[100 + n; 32]).member().encode(&Params::regtest())).collect();
    for (required, fits) in [(12, true), (13, false)] {
        let new = format!("shared-new {required} {} {}", codes[0], others.join(" "));
        let y = a.secret(&new).unwrap().lines().nth(1).unwrap().to_string();
        let why = a.secret(&format!("shared-rescue {y} {to} 1")).unwrap_err();
        assert_eq!(why.contains("nicht genug"), fits, "{why}");
        assert!(a.secret(&format!("shared-send {y} {to} 1")).unwrap_err().contains("nicht genug"));
    }
}

/// Die Node spricht mit Fremden. Was sie nie erfährt, kann ihr niemand stehlen.
#[test]
fn the_node_never_sees_password_or_words() {
    let (mut a, mut b) = (User::new("sep-a"), User::new("sep-b"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b], 0)));
    let to = b.address();
    let password = hex::encode(PASSWORD);
    let mut heard = vec![];
    let mut secret = |user: &mut User, line: &str| {
        user.sign(&format!("{line} {password}"), |line, reply| {
            heard.push(line.to_string());
            reply
        })
        .expect("braucht ein Passwort")
        .unwrap()
    };
    let codes = [secret(&mut a, "shared-key"), secret(&mut b, "shared-key")];
    let account = secret(&mut a, &format!("shared-new 1 {} {}", codes[0], codes[1]));
    let account = account.lines().nth(1).unwrap().to_string();
    secret(&mut a, &format!("send {account} 2"));
    let id = a.sent().txid();
    secret(&mut a, &format!("speedup {id}"));
    a.sent();
    mine(&mut [&mut a, &mut b], 0);
    secret(&mut a, &format!("rescue {to} 1"));
    secret(&mut a, &format!("shared-send {account} {to} 1"));
    secret(&mut a, "wallet-refill");
    assert!(heard.len() > 10);
    let words: Vec<_> = a.words.split(' ').collect();
    for line in heard {
        assert!(!line.contains(&password) && !line.contains(PASSWORD), "{line}");
        // Vorn steht der Befehl, und mancher davon ist selbst eines der 2.048 Wörter.
        assert!(!line.split(' ').skip(1).any(|w| words.contains(&w)), "{line}");
    }
}

/// Eine übernommene Node darf stören, aber nichts umleiten.
#[test]
fn a_lying_node_cannot_redirect_money() {
    let (mut a, mut b, mut evil) = (User::new("liar-a"), User::new("liar-b"), User::new("liar-evil"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b, &mut evil], 0)));
    let (to, thief) = (b.address(), address_of(&evil.address()));
    let password = hex::encode(PASSWORD);
    a.secret(&format!("send {to} 2")).unwrap();
    let real = a.sent();

    // Statt der eigenen Zahlung eine, die alles an den Dieb schickt, mit passender Kennung.
    let mut fake = real.clone();
    let sent = fake.outputs.iter().position(|o| o.to == address_of(&to)).unwrap();
    fake.outputs[sent].to = thief;
    let mut seen = vec![];
    let result = a.sign(&format!("speedup {} {password}", fake.txid()), |line, reply| {
        seen.push(line.to_string());
        if line.starts_with("pending") { Ok(hex::encode(fake.encode())) } else { reply }
    });
    assert!(result.unwrap().is_err());
    assert!(!seen.iter().any(|l| l.starts_with("submit")), "nichts unterschrieben");
    // Mit der falschen Kennung fällt es noch früher auf.
    let result = a.sign(&format!("speedup {} {password}", real.txid()), |line, reply| {
        if line.starts_with("pending") { Ok(hex::encode(fake.encode())) } else { reply }
    });
    assert!(result.unwrap().unwrap_err().contains("unverständlich"));

    // Falsche Beträge sollen nicht als riesige Gebühr enden: Die Unterschrift gilt nicht.
    mine(&mut [&mut a, &mut b, &mut evil], 0);
    let mut submitted = None;
    let result = a.sign(&format!("send {to} 2 {password}"), |line, reply| {
        if let Some(raw) = line.strip_prefix("submit ") {
            submitted = Some(raw.to_string());
        }
        let text = reply?;
        if line != "funds" {
            return Ok(text);
        }
        // Betrag jedes Guthabens: 8 Bytes hinter der Fundstelle.
        let halve = |l: &str| {
            let mut raw = hex::decode(l).unwrap();
            let amount = u64::from_le_bytes(raw[36..44].try_into().unwrap()) - 100_000_000;
            raw[36..44].copy_from_slice(&amount.to_le_bytes());
            hex::encode(raw)
        };
        let (height, coins) = text.split_once('\n').unwrap();
        Ok(format!("{height}\n{}", coins.lines().map(halve).collect::<Vec<_>>().join("\n")))
    });
    assert!(submitted.is_some() && result.unwrap().is_err());

    // Wechselgeld außerhalb des Vorrats wäre nach einer Wiederherstellung unauffindbar.
    let result = a.sign(&format!("send {to} 2 {password}"), |line, reply| {
        if line == "change" { Ok("4000000000".into()) } else { reply }
    });
    assert!(result.unwrap().unwrap_err().contains("Wechselgeld"));
    a.secret(&format!("send {to} 2")).unwrap();
}

#[test]
fn a_swapped_contact_is_noticed() {
    let (mut a, mut b, mut evil) = (User::new("con-a"), User::new("con-b"), User::new("con-evil"));
    (0..12).for_each(|_| drop(mine(&mut [&mut a, &mut b, &mut evil], 0)));
    let (to, thief) = (b.address(), evil.address());
    a.run(&format!("contact-add {to} Oma Erna")).unwrap();
    assert!(a.run("view").unwrap().contains(&format!("unpaid {to}")));
    let warned = |a: &User, to: &str| marbles::contacts::first_time(&a.dir, Params::regtest().address_prefix, to);
    assert!(warned(&a, &to).is_some_and(|w| w.contains("Oma Erna") && w.ends_with(&to)));
    assert!(a.secret(&format!("send {to} 1")).unwrap().contains("erste Zahlung an Oma Erna"));
    assert!(!a.run("view").unwrap().contains("unpaid") && warned(&a, &to).is_none());
    assert!(!a.secret(&format!("send {to} 1")).unwrap().contains("erste Zahlung"));

    let file = a.dir.join("contacts.txt");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("Oma Erna", "oma erna")).unwrap();
    a.secret(&format!("send {to} 1")).expect("anders geschrieben, gleicher Kontakt");
    std::fs::write(&file, text).unwrap();

    // Ein Schadprogramm trägt seine Adresse ein und versucht, das Siegel zu fälschen.
    let text = std::fs::read_to_string(&file).unwrap().replace(&to, &thief);
    std::fs::write(&file, text).unwrap();
    let error = a.secret(&format!("send {thief} 1")).unwrap_err();
    assert!(error.contains("ACHTUNG: Oma Erna"), "{error}");
    let known = a.dir.join("contacts.known");
    let sealed = std::fs::read_to_string(&known).unwrap();
    std::fs::write(&known, format!("{sealed}{} Oma Erna\n", "ab".repeat(32))).unwrap();
    assert!(a.secret(&format!("send {thief} 1")).is_err());
    // Groß und klein geschrieben ist derselbe Kontakt.
    let text = std::fs::read_to_string(&file).unwrap().replace("Oma Erna", "oma erna");
    std::fs::write(&file, text).unwrap();
    assert!(a.secret(&format!("send {thief} 1")).is_err());

    // Löscht es auch das Siegel, steht die falsche Adresse vor dem Passwort auf dem Schirm.
    let kept = std::fs::read(&known).unwrap();
    std::fs::remove_file(&known).unwrap();
    assert!(warned(&a, &thief).is_some_and(|w| w.contains("oma erna") && w.ends_with(&thief)));
    std::fs::write(&known, kept).unwrap();

    // Wer die neue Adresse geprüft hat, legt den Kontakt neu an.
    a.run("contact-remove oma erna").unwrap();
    a.run(&format!("contact-add {thief} Oma Erna")).unwrap();
    assert!(a.secret(&format!("send {thief} 1")).unwrap().contains("erste Zahlung"));
}

/// Der Vorrat wird beim Entsperren aufgefüllt, ohne dass jemand daran denken muss.
#[test]
fn a_low_stock_is_filled_while_paying() {
    let (mut a, mut b) = (User::new("low-a"), User::new("low-b"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b], 0)));
    (0..600).for_each(|_| drop(a.run("address new").unwrap()));
    assert!(a.run("view").unwrap().contains("\nhint warn low "));
    let to = b.address();
    a.secret(&format!("send {to} 1")).unwrap();
    assert!(!a.run("view").unwrap().contains("\nhint warn low "));
    mine(&mut [&mut a, &mut b], 0);
    let again = a.address();
    a.secret(&format!("send {to} 1")).unwrap();
    assert_eq!(again, a.address(), "Siegel und Vorrat passen noch");
}

/// Aus alten Wallets kämen falsche Adressen: Die Schlüssel haben jetzt eine andere Stufe.
#[test]
fn wallets_from_older_test_networks_are_refused() {
    let user = User::new("old-wallet");
    let file = user.dir.join("wallet.txt");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(WalletFile::open(&file).is_ok());
    for old in ["marbles-wallet-v1", "marbles-wallet-v2"] {
        std::fs::write(&file, text.replace("marbles-wallet-v3", old)).unwrap();
        let why = WalletFile::open(&file).err().unwrap().to_string();
        assert!(why.contains("älteren Testversion"), "{why}");
    }
}

/// Nur wer alte Wörter eingibt, kann noch Kanäle bei Vermittlern haben.
#[test]
fn only_old_words_start_a_search_for_channels() {
    let words = WalletFile::new_words().unwrap();
    for (name, old) in [("fresh-words", false), ("old-words", true)] {
        let dir = new_dir(name);
        WalletFile::restore(&dir.join("wallet.txt"), &words, PASSWORD).unwrap();
        assert_eq!(dir.join("instant/search").exists(), old, "{name}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Was die Node einmal angenommen hat, geht hinaus. Ein Fehler beim Speichern darf dann nicht
/// so aussehen, als wäre nichts bezahlt: Wer es glaubt, zahlt doppelt.
#[test]
fn a_payment_that_cannot_be_saved_is_not_called_failed() {
    let (mut a, mut b) = (User::new("unsaved-a"), User::new("unsaved-b"));
    (0..8).for_each(|_| drop(mine(&mut [&mut a, &mut b], 0)));
    let (to, hint) = (b.address(), Hint::unsaved().line());
    let blocked = a.dir.join("pending.tmp");
    std::fs::create_dir(&blocked).unwrap();
    let said = a.secret(&format!("send {to} 1")).unwrap();
    assert!(said.contains("gesendet: ") && said.ends_with(UNSAVED), "{said}");
    let first = a.sent();
    assert!(a.run("view").unwrap().contains(&hint));

    // Beschleunigen ersetzt dieselbe Zahlung, auch ohne Platte.
    let said = a.secret(&format!("speedup {}", first.txid())).unwrap();
    assert!(said.ends_with(UNSAVED), "{said}");
    let second = a.sent();
    assert_eq!((second.inputs, a.ledger.pool.ids().len()), (first.inputs, 1));

    // Geht das Schreiben wieder, holt der nächste Block es nach.
    let before = b.total();
    std::fs::remove_dir(&blocked).unwrap();
    let block = mine(&mut [&mut a, &mut b], 0);
    assert_eq!((block.txs.len(), b.total() - before), (2, 100_000_000), "genau einmal");
    assert!(!a.run("view").unwrap().contains(&hint));
    let said = a.secret(&format!("send {to} 1")).unwrap();
    assert!(!said.contains(UNSAVED), "{said}");
}

/// Eine Wallet entsteht ganz oder gar nicht, und nie über einer anderen.
#[test]
fn restoring_can_be_tried_again() {
    let words = User::new("retry-source").words.clone();
    for blocked in ["wallet.addresses.tmp", "instant"] {
        let dir = new_dir("retry");
        let (wallet, blocked) = (dir.join("wallet.txt"), dir.join(blocked));
        // Einmal steht ein Ordner im Weg, einmal eine Datei.
        if blocked.ends_with("instant") { std::fs::write(&blocked, "").unwrap() } else { std::fs::create_dir(&blocked).unwrap() }
        assert!(WalletFile::restore(&wallet, &words, PASSWORD).is_err());
        assert!(!wallet.exists() && !dir.join("wallet.txt.new").exists());
        if blocked.is_dir() { std::fs::remove_dir(&blocked).unwrap() } else { std::fs::remove_file(&blocked).unwrap() }
        // Ein Rest von einem Absturz stört auch nicht.
        std::fs::write(dir.join("wallet.txt.new"), "x".repeat(9_000)).unwrap();
        WalletFile::restore(&wallet, &words, PASSWORD).unwrap();
        assert!(WalletFile::open(&wallet).unwrap().unlock(PASSWORD).is_ok());
        assert!(dir.join("instant/search").exists() && !dir.join("wallet.txt.new").exists());
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&wallet).unwrap().permissions()) & 0o777, 0o600);
        let all = || ["wallet.txt", "wallet.addresses"].map(|f| std::fs::read(dir.join(f)).unwrap());
        let before = all();
        assert_eq!(WalletFile::create(&wallet, PASSWORD).err().unwrap().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(all(), before);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Zwei Programme legen zugleich eine Wallet an: Eine gewinnt, und zu ihr passt alles.
#[test]
fn two_new_wallets_do_not_mix() {
    let dir = new_dir("race");
    let made: Vec<_> = std::thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|_| s.spawn(|| WalletFile::create(&dir.join("wallet.txt"), PASSWORD).ok())).collect();
        all.into_iter().filter_map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(made.len(), 1);
    let mut user = User { ledger: open(&dir), dir, words: made[0].1.to_string() };
    assert_eq!(user.ledger.wallet().unwrap().address, made[0].0.address);
    (0..8).for_each(|_| drop(mine(&mut [&mut user], 0)));
    let to = user.address();
    user.secret(&format!("send {to} 1")).unwrap();
}

/// Jeder sieht in der Kette, wo Geld liegt, und kann dorthin tausende Kleinstbeträge schicken.
#[test]
fn dust_from_strangers_does_not_lock_the_money() {
    let (mut a, mut b) = (User::new("dust-a"), User::new("dust-b"));
    for _ in 0..12 {
        mine(&mut [&mut a, &mut b], 0);
    }
    let [one, two] = [(); 2].map(|()| b.run("address new").unwrap());
    // Fünf und zwei auf der einen, drei auf der anderen Adresse.
    for (to, amount) in [(&one, 5), (&two, 3), (&one, 2)] {
        a.secret(&format!("send {to} {amount}")).unwrap();
        mine(&mut [&mut a, &mut b], 0);
    }
    let attacker = a.ledger.wallet().unwrap().unlock(PASSWORD).unwrap();
    let mut spent = 0;
    for to in [&one, &one, &one, &two, &two, &two] {
        let to = Address::decode(to, Params::regtest().address_prefix).unwrap();
        let dust = vec![TxOutput { amount: 40, to }; 990];
        let tx = attacker.pay_many(&a.ledger.chain, 0, &dust).unwrap();
        spent += tx.outputs.len();
        // Warten dürfte sie nicht, aber der Angreifer mint sie selbst.
        let brought = a.ledger.chain.utxo(&tx.inputs[0]).unwrap().output.amount;
        let fee = brought - tx.outputs.iter().map(|o| o.amount).sum::<u64>();
        let block = a.ledger.chain.template(vec![tx], fee, attacker.address(), std::time::UNIX_EPOCH.elapsed().unwrap().as_secs());
        [&mut a, &mut b].into_iter().for_each(|u| _ = u.ledger.accept(block.clone()).unwrap());
    }
    assert!(spent > 5900 && b.total() > 1_000_000_000);
    let to = a.address();
    // Erst ein kleiner Betrag, dann fast alles von beiden Adressen zusammen.
    for amount in ["1", "8.9"] {
        b.secret(&format!("send {to} {amount}")).unwrap();
        let size = b.sent().encode().len();
        assert!(size < 13_000, "{amount}: {size} Bytes, die Krümel trieben die Gebühr hoch");
        let id = b.ledger.pool.ids()[0];
        let tx = b.ledger.pool.get(&id).unwrap().clone();
        a.ledger.pool.add(&a.ledger.chain, tx).unwrap();
        mine(&mut [&mut a, &mut b], 0);
        assert!(b.ledger.pool.is_empty(), "nicht bestätigt");
    }
}

/// Hinter Tor liegt ein Kanalschritt neben dem Wartebereich. Schickt ihn uns jemand zurück, geben wir ihn weder zu noch hören
/// wir auf, ihn zuzustellen: Sonst verriete er uns, oder er brächte uns mit einer Nachricht zum Schweigen.
#[test]
fn a_step_sent_back_to_us_is_still_delivered() {
    let mut a = User::new("back");
    (0..8).for_each(|_| drop(mine(&mut [&mut a], 0)));
    let wallet = a.ledger.wallet().unwrap().unlock(PASSWORD).unwrap();
    let [block, step] = [1000, 2000].map(|amount| wallet.pay_many(&a.ledger.chain, 0, &[TxOutput { amount, to: wallet.address() }]).unwrap());
    a.ledger.add_tx(block).unwrap();
    let raw = hex::encode(step.encode());
    // Ohne `ask`, das gäbe wie eine Node ohne Tor gleich alles frei.
    a.ledger.command(&["insist", &raw]).unwrap().unwrap();
    for _ in 0..2 {
        let secret: Vec<_> = a.ledger.pool.secret().map(|(id, _)| id).collect();
        assert_eq!(secret, [step.txid()]);
        assert!(a.ledger.pool.offer(&step.txid()).is_none() && !a.ledger.pool.ids().contains(&step.txid()));
        assert_eq!(a.ledger.add_tx(step.clone()), Err(Error::Conflict));
    }
}
