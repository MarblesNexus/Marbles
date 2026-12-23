//! Alles, wofür das Passwort nötig ist. Läuft auf der Seite der Wallet, nie in der Node:
//! Die spricht mit Fremden und soll weder Passwort noch Schlüssel je zu sehen bekommen.
//!
//! Von der Node kommen nur Auskünfte, sie muss dafür nicht vertrauenswürdig sein. Beträge,
//! die sie falsch angibt, machen die Unterschrift ungültig. Empfänger und Betrag kommen
//! vom Benutzer, die Adresse fürs Wechselgeld leiten wir selbst ab. Beschleunigt wird nur,
//! was nachweislich schon einmal mit unserem Schlüssel unterschrieben wurde.

use crate::book::{Book, Form, Own, Row, STOCK};
use crate::codec::Reader;
use crate::channel::FINAL;
use crate::coins::{Utxo, point_bytes, read_point};
use crate::chain::{When, check_tx};
use crate::conditions::update_in;
use crate::contacts::{Contacts, Known};
use crate::crypto::{Address, Hash};
use crate::instant::moves;
use crate::mailbox::Recipient;
use crate::ledger::{format_amount, parse_amount};
use crate::mempool::{MAX_TX_SIZE, Mempool, min_fee};
use crate::params::{MAX_MONEY, Params};
use crate::shared::{Account, Draft, accounts, save_accounts};
use crate::types::{Header, INPUT_SIZE, OutPoint, Transaction, TxOutput};
use crate::wallet::{Funds, Key, Wallet, WalletFile};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use zeroize::Zeroizing;

pub const NEEDS_PASSWORD: [&str; 9] =
    ["send", "rescue", "speedup", "wallet-refill", "shared-key", "shared-new", "shared-send", "shared-rescue", "shared-sign"];

const NO_DRAFT: &str = "Das ist kein gültiger Entwurf";
const UNCLEAR: &str = "Die Node antwortet unverständlich";

/// Guthaben nach Auskunft der Node, ohne die schon ausgegebenen.
pub(crate) struct Purse {
    pub params: Params,
    pub height: u64,
    /// Stand der ruhigen Uhr.
    pub clock: u64,
    /// Zeitstempel des neuesten Blocks.
    pub time: u64,
    /// Was man gerade bieten muss, siehe `mempool::fee_at`.
    pub rate: u64,
    pub coins: Vec<(OutPoint, Utxo)>,
    /// Hierüber weiß die leichte Wallet nichts. Fehlt so ein Guthaben, heißt das nicht, dass es ausgegeben ist.
    pub unclear: Vec<OutPoint>,
    /// Siehe `Funds::must` und `Funds::avoids`.
    pub must: Option<OutPoint>,
    pub avoid: HashSet<OutPoint>,
}

/// Wo ein fremdes Guthaben liegt: der Punkt, seine Adresse und ab welchem Block man es suchen muss.
pub(crate) type Spot = (OutPoint, Address, u64);

/// Dasselbe, wie es die Node liest: Ohne Adresse liegt es auf einer eigenen.
type Place = (OutPoint, Option<(Address, u64)>);

const UNSURE: &str = "Der Stand des Kanals ließ sich noch nicht prüfen";

impl Purse {
    /// Dieselbe Auskunft, aber nur über dieses eine Guthaben. Ein ungeklärtes hält die anderen nicht auf.
    pub(crate) fn only(&self, at: &OutPoint, coin: Option<Utxo>) -> Result<Self, String> {
        if self.unclear.contains(at) {
            return Err(UNSURE.into());
        }
        let coins = coin.map(|u| (*at, u)).into_iter().collect();
        Ok(Purse { params: self.params.clone(), height: self.height, clock: self.clock, time: self.time, rate: self.rate, coins, unclear: vec![], must: None, avoid: HashSet::new() })
    }
}

impl Funds for Purse {
    fn params(&self) -> &Params {
        &self.params
    }
    fn height(&self) -> u64 {
        self.height
    }
    fn clock(&self) -> u64 {
        self.clock
    }
    fn utxos_of(&self, address: Address) -> Vec<(OutPoint, Utxo)> {
        self.coins.iter().filter(|(_, u)| u.output.to == address).copied().collect()
    }
    fn utxo(&self, at: &OutPoint) -> Option<Utxo> {
        self.coins.iter().find(|(p, _)| p == at).map(|(_, u)| *u)
    }
    fn rate(&self) -> u64 {
        self.rate
    }
    fn must(&self) -> Option<OutPoint> {
        self.must
    }
    fn avoids(&self, at: &OutPoint) -> bool {
        self.avoid.contains(at)
    }
}

/// Stand der Kette in jeder Auskunft über Guthaben.
#[derive(Clone, Copy)]
pub(crate) struct Tip {
    pub height: u64,
    pub clock: u64,
    pub time: u64,
    pub rate: u64,
}

/// Antwort der Node auf `funds` und `utxos`: Höhe, Zeit und Uhr des neuesten Blocks und das Gebot, dann je
/// Zeile ein Guthaben.
pub(crate) fn write_coins(tip: Tip, coins: impl IntoIterator<Item = (OutPoint, Utxo)>) -> String {
    let line = |(at, utxo): (OutPoint, Utxo)| format!("\n{}{}", hex::encode(point_bytes(&at)), hex::encode(utxo.encode()));
    format!("{} {} {} {}", tip.height, tip.time, tip.clock, tip.rate) + &coins.into_iter().map(line).collect::<String>()
}

/// Steht hinter `write_coins`: worüber die leichte Wallet gerade nichts weiß.
pub(crate) fn write_unclear(points: &[OutPoint]) -> String {
    points.iter().map(|at| format!("\n?{}", hex::encode(point_bytes(at)))).collect()
}

/// Mehr Guthaben passen in keine Zahlung.
const MAX_FUNDS: usize = MAX_TX_SIZE / INPUT_SIZE;

/// Antwort auf `funds`: die größten Beträge. Kleinstbeträge, die ihre eigene Gebühr nicht wert
/// sind, und alles, was in keine Zahlung mehr passt, hielten nur auf.
pub(crate) fn write_funds(tip: Tip, coins: impl IntoIterator<Item = (OutPoint, Utxo)>) -> String {
    let worthy = |(_, u): &(OutPoint, Utxo)| u.output.amount > min_fee(INPUT_SIZE, 0, 0);
    let mut coins: Vec<_> = coins.into_iter().filter(worthy).collect();
    coins.sort_by_key(|(_, u)| std::cmp::Reverse(u.output.amount));
    coins.truncate(MAX_FUNDS);
    write_coins(tip, coins)
}

pub(crate) fn read_points(points: &[&str]) -> Result<Vec<OutPoint>, String> {
    let read = |text: &&str| read_point(&mut Reader::new(&hex::decode(text).ok()?)).ok();
    points.iter().map(read).collect::<Option<_>>().ok_or("unlesbare Anfrage".into())
}

/// Punkte aus `utxos`, dahinter steht nach `:` vielleicht ihre Adresse und nach einem weiteren `:`, ab welchem Block man
/// sie suchen muss. Beides braucht nur, wer die Kette nicht selbst hat.
pub(crate) fn read_places(points: &[&str]) -> Result<Vec<Place>, String> {
    let read = |text: &&str| {
        let mut parts = text.split(':');
        let at = read_points(&[parts.next()?]).ok()?[0];
        let place = match parts.next() {
            Some(a) => {
                let from = parts.next().map_or(Some(0), |from| from.parse().ok())?;
                Some((Address::from_bytes(hex::decode(a).ok()?.try_into().ok()?), from))
            }
            None => None,
        };
        parts.next().is_none().then_some((at, place))
    };
    points.iter().map(read).collect::<Option<_>>().ok_or("unlesbare Anfrage".into())
}

/// Erkennt der Reihe nach alles, was an der Einzahlung eines Kanals hängt: jeden eingereichten
/// Stand, die Auszahlung und wer von ihr etwas abholte. `points`: erst das Guthaben, dem wir
/// folgen, dann die einer schon gefundenen Auszahlung.
#[derive(Clone)]
pub(crate) struct Follow {
    trail: OutPoint,
    leaves: HashSet<OutPoint>,
}

impl Follow {
    pub fn new(points: &[&str]) -> Result<Self, String> {
        let points = read_points(points)?;
        Ok(Follow { trail: *points.first().ok_or("unlesbare Anfrage")?, leaves: points[1..].iter().copied().collect() })
    }

    pub fn points(&self) -> impl Iterator<Item = &OutPoint> {
        self.leaves.iter().chain([&self.trail])
    }

    /// Geht es in einer Zahlung, die `at` ausgibt, um diesen Kanal?
    pub fn cares(&self, at: &OutPoint) -> bool {
        *at == self.trail || self.leaves.contains(at)
    }

    /// Alles, was ein gefolgtes Guthaben ausgibt. Fehlt es in der Antwort, ist das Guthaben also noch da.
    pub fn takes(&mut self, tx: &Transaction) -> bool {
        if tx.inputs.first() == Some(&self.trail) {
            let at = |index| OutPoint { txid: tx.txid(), index };
            match tx.unlocks.first().and_then(|u| update_in(u)) {
                Some((number, _)) if number != FINAL => self.trail = at(0),
                _ => self.leaves.extend((0..tx.outputs.len() as u32).map(at)),
            }
            return true;
        }
        tx.inputs.iter().any(|at| self.cares(at))
    }
}

/// Eine Zahlung aus der Antwort auf `spends` und der Block, in dem sie steht.
pub(crate) struct Found {
    pub tx: Transaction,
    pub height: u64,
    /// Stand der ruhigen Uhr in diesem Block.
    pub clock: u64,
}

pub(crate) fn write_found(tx: &Transaction, block: &Header) -> String {
    format!("\n{} {} {}", block.height, block.clock, hex::encode(tx.encode()))
}

pub(crate) fn read_found(line: &str) -> Result<Found, String> {
    let mut words = line.splitn(3, ' ');
    let mut number = || words.next().and_then(|w| w.parse().ok()).ok_or(UNCLEAR);
    let (height, clock) = (number()?, number()?);
    Ok(Found { tx: read_tx(words.next().ok_or(UNCLEAR)?)?, height, clock })
}

/// Zahlung aus `submit`.
pub(crate) fn read_tx(raw: &str) -> Result<Transaction, String> {
    let read = || {
        let raw = hex::decode(raw).ok()?;
        let mut r = Reader::new(&raw);
        let tx = Transaction::read(&mut r).ok()?;
        r.finish().ok().map(|()| tx)
    };
    read().ok_or("Zahlung unlesbar".into())
}

pub(crate) fn read_seal(seal: &str) -> Result<Hash, String> {
    hex::decode(seal).ok().and_then(|b| b.try_into().ok()).map(Hash).ok_or("Siegel unlesbar".into())
}

/// Adressen aus `stock-more` und `stock-new`.
pub(crate) fn read_rows(rows: &[&str]) -> Result<Vec<Row>, String> {
    let read = |row: &&str| Some(Row::from_bytes(&hex::decode(row).ok()?.try_into().ok()?));
    rows.iter().map(read).collect::<Option<_>>().ok_or("Adressen unlesbar".into())
}

fn read_coins(text: &str, params: &Params) -> Option<Purse> {
    let mut lines = text.lines();
    let first: Vec<u64> = lines.next()?.split(' ').map(|w| w.parse().ok()).collect::<Option<_>>()?;
    let [height, time, clock, rate] = first.try_into().ok()?;
    let coin = |line: &str| {
        let raw = hex::decode(line).ok()?;
        let mut r = Reader::new(&raw);
        let coin = (read_point(&mut r).ok()?, Utxo::read(&mut r).ok()?);
        r.finish().ok()?;
        Some(coin)
    };
    let (unclear, coins): (Vec<_>, Vec<_>) = lines.partition(|line| line.starts_with('?'));
    let unclear = read_points(&unclear.iter().map(|line| &line[1..]).collect::<Vec<_>>()).ok()?;
    Some(Purse { params: params.clone(), height, clock, time, rate, coins: coins.into_iter().map(coin).collect::<Option<_>>()?, unclear, must: None, avoid: HashSet::new() })
}

pub struct Signer<'a> {
    pub dir: &'a Path,
    pub params: &'a Params,
    /// Schickt der Node einen Befehl.
    pub node: &'a mut dyn FnMut(&str) -> Result<String, String>,
}

impl Signer<'_> {
    /// Wie `run`, das hexkodierte Passwort ist das letzte Wort. `None`: Der Befehl braucht
    /// keins und geht unverändert an die Node.
    pub fn line(&mut self, line: &str) -> Option<Result<String, String>> {
        let words: Vec<_> = line.split(' ').collect();
        if words[0] == "shared-show" {
            return Some(self.run(&words, ""));
        }
        if !NEEDS_PASSWORD.contains(&words[0]) {
            return None;
        }
        let password = words.last().and_then(|w| String::from_utf8(hex::decode(w).ok()?).ok()).map(Zeroizing::new);
        let (Some(password), true) = (password, words.len() > 1) else { return Some(Err("Passwort fehlt".into())) };
        Some(self.run(&words[..words.len() - 1], &password))
    }

    pub fn run(&mut self, words: &[&str], password: &str) -> Result<String, String> {
        match words {
            ["send", to, amount] => self.send(Key::Everyday, to, amount, u64::MAX, password),
            // Höchstens mit diesem Gebot, etwa weil der Nutzer es so gesehen hat.
            ["send", to, amount, rate] => self.send(Key::Everyday, to, amount, rate.parse().map_err(|_| "unlesbare Anfrage")?, password),
            ["rescue", to, amount] => self.send(Key::Backup, to, amount, u64::MAX, password),
            ["speedup", id] => self.speed_up(id, password),
            ["wallet-refill"] => self.refill(password),
            ["shared-key"] => self.unlock(password).map(|(w, _)| w.member().encode(self.params)),
            ["shared-new", rest @ ..] => self.shared_new(rest, password),
            ["shared-send", account, to, amount] => self.shared_send(Key::Everyday, account, to, amount, password),
            ["shared-rescue", account, to, amount] => self.shared_send(Key::Backup, account, to, amount, password),
            ["shared-show", text] => {
                let draft = Draft::decode(text).ok_or(NO_DRAFT)?;
                let purse = self.utxos(draft.inputs())?;
                describe(&purse, &accounts(self.dir, self.params)?, &draft)
            }
            ["shared-sign", text] => self.shared_sign(Draft::decode(text).ok_or(NO_DRAFT)?, password),
            _ => Err("unbekannter Befehl".into()),
        }
    }

    fn ask(&mut self, line: &str) -> Result<String, String> {
        (self.node)(line)
    }

    pub(crate) fn coins(&mut self, line: &str) -> Result<Purse, String> {
        let text = self.ask(line)?;
        let mut purse = read_coins(&text, self.params).ok_or("Die Node antwortet unverständlich. Läuft noch eine ältere Version?")?;
        if line.starts_with("funds") {
            purse.avoid = moves::pledged(&self.dir.join("instant"));
        }
        Ok(purse)
    }

    fn address(&self, text: &str) -> Result<Address, String> {
        self.recipient(text).map(|to| to.address)
    }

    fn recipient(&self, text: &str) -> Result<Recipient, String> {
        Recipient::decode(text, self.params.address_prefix).ok_or("ungültige Adresse".into())
    }

    fn open(&self, password: &str) -> Result<Wallet, String> {
        let path = self.dir.join("wallet.txt");
        let file = WalletFile::open(&path).map_err(|e| format!("{}: {e} (neue Wallet: marbles wallet-new)", path.display()))?;
        file.unlock(password).map_err(|e| e.to_string())
    }

    fn book(&self) -> Result<Book, String> {
        Book::open(&self.dir.join("wallet.txt")).map_err(|e| e.to_string())
    }

    /// Prüft, ob jemand Adressen ausgetauscht hat, und ergänzt, was im Vorrat fehlt. Die Datei selbst schreibt die Node.
    pub(crate) fn checked_book(&mut self, wallet: &Wallet) -> Result<Book, String> {
        let mut book = self.book()?;
        book.check_seal(wallet)?;
        let is_low = book.is_low();
        let rows = book.fill(wallet)?;
        if !rows.is_empty() {
            let told = self.ask(&stock_line("stock-more", &[book.seal()], &rows));
            // Fehlen nur die langen Adressen, eilt es nicht: Eine Zahlung darf daran nicht scheitern.
            if is_low {
                told?;
            }
        }
        Ok(book)
    }

    /// Entsperrt und prüft das Adressbuch.
    pub(crate) fn unlock(&mut self, password: &str) -> Result<(Wallet, Book), String> {
        let wallet = self.open(password)?;
        let book = self.checked_book(&wallet)?;
        Ok((wallet, book))
    }

    fn send(&mut self, key: Key, to: &str, amount: &str, most: u64, password: &str) -> Result<String, String> {
        let to = self.recipient(to)?;
        let amount = parse_amount(amount).ok_or("ungültiger Betrag")?;
        let contacts = Contacts::open(self.dir, self.params.address_prefix)?;
        let name = contacts.name_of(&to)?.map(String::from);
        let (wallet, book) = self.unlock(password)?;
        let mut known = Known::open(self.dir)?;
        let first = match &name {
            Some(name) => known.check(&wallet, name, &to)?,
            None => false,
        };
        let tx = self.prepare(&wallet, &book, key, to.address, amount, most)?;
        let mut reply = self.submit(&tx)?;
        if let Some(name) = name.filter(|_| first) {
            // Nur ein Merkzettel: Ist er nicht zu schreiben, ist trotzdem bezahlt.
            let _ = known.add(&wallet, &name, &to);
            reply += &format!("\nHinweis:  erste Zahlung an {name} von diesem Gerät");
        }
        Ok(reply)
    }

    /// Unterschreibt eine Zahlung, ohne sie zu verschicken. `most`: höchstes Gebot.
    pub(crate) fn prepare(&mut self, wallet: &Wallet, book: &Book, key: Key, to: Address, amount: u64, most: u64) -> Result<Transaction, String> {
        let purse = self.coins("funds")?;
        self.prepare_from(purse, wallet, book, key, to, amount, most)
    }

    /// Dasselbe, aber die Zahlung gibt auf jeden Fall das Guthaben `must` aus. Dazu ihre Gebühr.
    pub(crate) fn prepare_with(&mut self, must: OutPoint, wallet: &Wallet, book: &Book, to: Address, amount: u64) -> Result<(Transaction, u64), String> {
        let mut purse = self.coins("funds")?;
        // `funds` nennt bei sehr vielen Guthaben nur die größten.
        if purse.utxo(&must).is_none() {
            purse.coins.extend(self.utxos(&[must])?.coins);
        }
        purse.must = Some(must);
        let worth: HashMap<_, _> = purse.coins.iter().map(|(at, u)| (*at, u.output.amount)).collect();
        let tx = self.prepare_from(purse, wallet, book, Key::Everyday, to, amount, u64::MAX)?;
        let paid: u64 = tx.inputs.iter().filter_map(|at| worth.get(at)).sum();
        let fee = paid.saturating_sub(tx.outputs.iter().map(|o| o.amount).sum());
        Ok((tx, fee))
    }

    #[expect(clippy::too_many_arguments)]
    fn prepare_from(&mut self, mut purse: Purse, wallet: &Wallet, book: &Book, key: Key, to: Address, amount: u64, most: u64) -> Result<Transaction, String> {
        purse.rate = purse.rate.min(most);
        let change = self.change(book)?;
        wallet.pay_from(key, &purse, &Mempool::default(), book.addresses(), change, to, amount)
    }

    pub(crate) fn change(&mut self, book: &Book) -> Result<Own, String> {
        let change: u32 = self.ask("change")?.parse().map_err(|_| "Die Node nennt keine Adresse fürs Wechselgeld")?;
        // Weiter hinten sucht nach einer Wiederherstellung niemand mehr.
        if change as usize >= book.len() {
            return Err("Die Node nennt eine unbekannte Adresse fürs Wechselgeld".into());
        }
        Ok(Own::short(change))
    }

    pub(crate) fn submit(&mut self, tx: &Transaction) -> Result<String, String> {
        self.ask(&format!("submit {}", hex::encode(tx.encode())))
    }

    /// Wie `submit`, für einen Schritt eines Kanals, siehe `Mempool::insist`.
    pub(crate) fn insist(&mut self, tx: &Transaction) -> Result<String, String> {
        self.ask(&format!("insist {}", hex::encode(tx.encode())))
    }

    pub(crate) fn utxos(&mut self, inputs: &[OutPoint]) -> Result<Purse, String> {
        let line: String = inputs.iter().map(|at| format!(" {}", hex::encode(point_bytes(at)))).collect();
        self.coins(&format!("utxos{line}"))
    }

    /// Guthaben auf Adressen, die nicht unsere sind, etwa die Einzahlung eines Kanals. Manche können `unclear` sein.
    pub(crate) fn places(&mut self, places: &[Spot]) -> Result<Purse, String> {
        let line: String = places.iter().map(|(at, to, from)| format!(" {}:{}:{from}", hex::encode(point_bytes(at)), hex::encode(to.to_bytes()))).collect();
        self.coins(&format!("utxos{line}"))
    }

    /// Wie `places`, aber alle müssen geklärt sein.
    pub(crate) fn outputs(&mut self, places: &[Spot]) -> Result<Purse, String> {
        self.places(places).and_then(|p| if p.unclear.is_empty() { Ok(p) } else { Err(UNSURE.into()) })
    }

    fn speed_up(&mut self, id: &str, password: &str) -> Result<String, String> {
        // Der Kanal wartet genau auf diese Kennung, siehe `moves`.
        if moves::all(&self.dir.join("instant"))?.iter().any(|own| own == id) {
            return Err("Diese Einzahlung gehört zu Marble Run und lässt sich nicht beschleunigen. Sie kommt von selbst an, sobald ein Block Platz hat".into());
        }
        let raw = self.ask(&format!("pending {id}"))?;
        let raw = hex::decode(raw).map_err(|_| UNCLEAR)?;
        let tx = Transaction::read(&mut Reader::new(&raw)).map_err(|_| UNCLEAR)?;
        if tx.txid().to_string() != id {
            return Err(UNCLEAR.into());
        }
        let (wallet, book) = self.unlock(password)?;
        let purse = self.utxos(&tx.inputs)?;
        let coins: Vec<_> = tx.inputs.iter().filter_map(|at| purse.utxo(at)).collect();
        let owners: Vec<_> = coins.iter().filter_map(|u| book.find(&u.output.to)).collect();
        if owners.len() != tx.inputs.len() {
            return Err("Das ist keine Zahlung aus dieser Wallet".into());
        }
        // Ohne diese Prüfung könnte uns die Node eine Zahlung an jemand anderen unterschieben.
        let checked = check_tx(self.params, &tx, When::after(purse.height, purse.clock), |at| purse.utxo(at)).map_err(|e| e.to_string())?;
        if !checked.known {
            return Err(UNCLEAR.into());
        }
        // Wechselgeld geht immer an die jüngste eigene kurze Adresse.
        let own = |o: &TxOutput| book.find(&o.to).filter(|own| own.form == Form::Short);
        let change = (0..tx.outputs.len()).filter(|i| own(&tx.outputs[*i]).is_some()).max_by_key(|i| own(&tx.outputs[*i]));
        let change = change.ok_or("Ohne Wechselgeld lässt sich die Gebühr nicht erhöhen")?;
        let faster = wallet.speed_up(&purse, &tx, &owners, change, checked.fee)?;
        self.submit(&faster)
    }

    /// Erzeugt die Adressen neu, die Node sucht damit die ganze Kette ab. Liegt etwas weit
    /// hinten, braucht es mehr.
    fn refill(&mut self, password: &str) -> Result<String, String> {
        let wallet = self.open(password)?;
        let mut all = vec![];
        let mut count = self.book().map_or(0, |b| b.len()).max(STOCK) + STOCK;
        loop {
            all.extend(wallet.rows(all.len() as u32..count as u32));
            let reply = self.ask(&stock_line("stock-new", &[wallet.seal_rows(&all), wallet.seal_old(&all)], &all))?;
            if reply != "low" {
                return Ok(reply);
            }
            count += STOCK;
        }
    }

    fn shared_new(&mut self, words: &[&str], password: &str) -> Result<String, String> {
        let bad = "ungültig: Erst die Zahl nötiger Unterschriften, dann die Codes aller Teilnehmer (höchstens 15, keiner doppelt)";
        let account = Account::decode(&words.join(" "), self.params).ok_or(bad)?;
        if !account.contains(&self.unlock(password)?.0.member()) {
            return Err("Dein eigener Code fehlt (anzeigen mit: marbles shared-key)".into());
        }
        let mut all = accounts(self.dir, self.params)?;
        if !all.contains(&account) {
            all.push(account.clone());
            save_accounts(self.dir, self.params, &all)?;
        }
        Ok(format!(
            "Gemeinsames Konto ({} von {} müssen unterschreiben):\n{}\n\n\
             Vergleicht die Adresse, sie muss bei allen gleich sein.\n\
             WICHTIG: Hebt die Codes aller Teilnehmer auf (Datei {}).\n\
             Die 24 Wörter allein stellen dieses Konto nicht wieder her.",
            account.required,
            account.members().len(),
            account.address().encode(self.params.address_prefix),
            self.dir.join("shared.txt").display()
        ))
    }

    fn shared_send(&mut self, key: Key, account: &str, to: &str, amount: &str, password: &str) -> Result<String, String> {
        let (home, to) = (self.address(account)?, self.address(to)?);
        let account = accounts(self.dir, self.params)?.into_iter().find(|a| a.address() == home);
        let account = account.ok_or("Dieses gemeinsame Konto ist hier nicht angelegt")?;
        let amount = parse_amount(amount).filter(|a| (1..=MAX_MONEY).contains(a)).ok_or("ungültiger Betrag")?;
        let purse = self.coins(&format!("funds {}", home.encode(self.params.address_prefix)))?;
        let draft = Draft::new(key, &purse, &Mempool::default(), account, to, amount)?;
        self.shared_sign(draft, password)
    }

    /// Reicht es noch nicht, enthält die Antwort den neuen Stand zum Weitergeben.
    fn shared_sign(&mut self, mut draft: Draft, password: &str) -> Result<String, String> {
        let purse = self.utxos(draft.inputs())?;
        describe(&purse, &accounts(self.dir, self.params)?, &draft)?;
        let (wallet, _) = self.unlock(password)?;
        match draft.sign(&purse, &wallet)? {
            Some(tx) => self.submit(&tx),
            None => Ok(draft.encode()),
        }
    }
}

/// Was ein Entwurf bezahlt, zum Vergleichen vor der Unterschrift.
fn describe(chain: &impl Funds, accounts: &[Account], draft: &Draft) -> Result<String, String> {
    let home = draft.account().address();
    if !accounts.contains(draft.account()) {
        return Err("Der Entwurf gehört zu keinem deiner gemeinsamen Konten".into());
    }
    let show = |a: &Address| a.encode(chain.params().address_prefix);
    let mut text = format!("Zahlung aus {}\n", show(&home));
    for o in draft.outputs() {
        if o.to == home {
            text += &format!("  zurück ans Konto: {}\n", format_amount(o.amount));
        } else {
            text += &format!("  {} an {}\n", format_amount(o.amount), show(&o.to));
        }
    }
    text += &format!("  Gebühr: {}\n", format_amount(draft.fee(chain)?));
    if draft.key() == Key::Backup {
        text += "Unterschrieben wird mit dem Ersatzschlüssel. Das ist nur nötig, wenn ML-DSA gebrochen ist\n";
    }
    Ok(text + &format!("Unterschriften: {} von {}", draft.signatures(), draft.account().required))
}

fn stock_line(command: &str, seals: &[Hash], rows: &[Row]) -> String {
    let seals: String = seals.iter().map(|s| format!(" {s}")).collect();
    let rows: String = rows.iter().map(|r| format!(" {}", hex::encode(r.to_bytes()))).collect();
    format!("{command}{seals}{rows}")
}

/// Bestätigung für den Benutzer.
pub(crate) fn sent(id: &Hash, fee: u64) -> String {
    format!("gesendet: {id}\nGebühr:   {}", format_amount(fee))
}
