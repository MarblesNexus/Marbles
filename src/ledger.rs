//! Kette, Speicherung, wartende Zahlungen und eigene Wallet als Einheit.

use crate::codec::Reader;
use crate::chain::{Accepted, Chain, Error};
use crate::conditions::update_in;
use crate::activity::{self, Activity};
use crate::book::{Book, MINING};
use crate::contacts::{self, replace};
use crate::crypto::{Address, Hash};
use crate::instant::payout::LIST;
use crate::mempool::{CALM, Mempool, rate_after};
use crate::params::{COIN, FREE_REORG, Params};
use crate::pow::Pow;
use crate::shared::{self, Account};
use crate::signer;
use crate::state::State;
use crate::store::Store;
use crate::types::{Block, Header, OutPoint, TX_OVERHEAD, Transaction};
use crate::wallet::{WalletFile, balance};
use crate::words::{self, Hint};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("Systemuhr vor 1970").as_secs()
}

pub fn format_amount(units: u64) -> String {
    format!("{}.{:08} MRBLS", units / COIN, units % COIN)
}

/// Exakt, ohne Fließkomma.
pub fn parse_amount(text: &str) -> Option<u64> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !digits(frac) || frac.len() > 8 {
        return None;
    }
    let frac: u64 = format!("{frac:0<8}").parse().ok()?;
    whole.parse::<u64>().ok()?.checked_mul(COIN)?.checked_add(frac)
}

/// So viele Bestätigungen genügen für kleine Beträge und für große. Ab `FREE_REORG`
/// Blöcken greift die Bremse gegen Umschreibungen. Wurde das Netz gerade umgeschrieben,
/// kann es wieder passieren, dann raten wir zu mehr.
pub(crate) fn enough(unrest: bool) -> (u64, u64) {
    if unrest { (60, 240) } else { (FREE_REORG + 1, 60) }
}

pub(crate) fn advice(confirmations: u64, unrest: bool) -> &'static str {
    let (small, large) = enough(unrest);
    match confirmations {
        n if n >= large => "gut bestätigt",
        n if n >= small => "reicht für kleine Beträge",
        _ => "unsicher, noch warten",
    }
}

pub struct Ledger {
    pub chain: Chain,
    pub pool: Mempool,
    /// Verdrängte Zahlungen, die noch angekündigt werden müssen.
    pub returned: Vec<Hash>,
    /// Gehen eigene Zahlungen verborgen über Tor hinaus? Das weiß nur die Node.
    pub covered: bool,
    wallet_path: PathBuf,
    dir: PathBuf,
    book: Option<Book>,
    activity: Activity,
    pending_path: PathBuf,
    hidden_path: PathBuf,
    /// Seit wann die gespeicherte Warteliste veraltet ist.
    unsaved: Option<Instant>,
    /// Eine eigene Zahlung wartet, ohne auf der Platte zu stehen.
    own_unsaved: bool,
    briefs: Briefs,
    /// Gebot nach dem Block mit dieser Kennung, siehe `rate_after`.
    crowd: (Hash, u64),
}

/// Was die Suche nach Kanälen von einem Block wissen muss.
struct Brief {
    spent: Vec<OutPoint>,
    /// Reicht darin jemand den Stand eines Kanals ein?
    updates: bool,
}

/// Die zuletzt durchsuchten Blöcke. Ein Vermittler fragt mit jedem neuen Block zu jedem Kanal,
/// der gerade schließt, nach denselben Tagen. Läse er sie jedes Mal von der Platte, stünde bei
/// hundert Schließungen alles andere still.
#[derive(Default)]
struct Briefs {
    known: HashMap<Hash, Rc<Brief>>,
    order: VecDeque<Hash>,
}

/// Rund vier Tage. Selbst mit vollen Blöcken sind das keine 100 MB.
const MAX_BRIEFS: usize = 6_000;

impl Briefs {
    fn keep(&mut self, id: Hash, block: &Block) -> Rc<Brief> {
        let updates = block.txs.iter().any(is_update);
        let brief = Rc::new(Brief { spent: block.txs.iter().flat_map(|tx| tx.inputs.iter().copied()).collect(), updates });
        if self.known.insert(id, brief.clone()).is_none() {
            self.order.push_back(id);
        }
        if self.order.len() > MAX_BRIEFS
            && let Some(old) = self.order.pop_front()
        {
            self.known.remove(&old);
        }
        brief
    }
}

fn is_update(tx: &Transaction) -> bool {
    tx.unlocks.first().is_some_and(|u| update_in(u).is_some())
}

/// So lange dürfen fremde wartende Zahlungen ungespeichert bleiben. Schriebe jede die ganze
/// Liste neu, könnte man die Platten aller Nodes mit wenig Aufwand verschleißen.
const SAVE_PENDING_EVERY: Duration = Duration::from_secs(600);

impl Drop for Ledger {
    fn drop(&mut self) {
        if self.unsaved.is_some() && !std::thread::panicking() {
            let _ = self.save_pending();
        }
    }
}

impl Ledger {
    pub fn open(params: Params, dir: &Path, pow: Box<dyn Pow>) -> io::Result<Self> {
        let store = Store::open(&dir.join("blocks.dat"))?;
        let chain = Chain::open(params, pow, store, Some(State::open(&dir.join("state.db"))?)).map_err(|e| io::Error::other(e.to_string()))?;
        let pending_path = dir.join("pending.dat");
        let hidden_path = dir.join("pending-hidden.txt");
        let pool = load_pending(&pending_path, &hidden_path, &chain)?;
        let mut ledger = Ledger {
            chain,
            pool,
            returned: vec![],
            covered: false,
            wallet_path: dir.join("wallet.txt"),
            dir: dir.into(),
            book: None,
            activity: Activity::default(),
            pending_path,
            hidden_path,
            unsaved: None,
            own_unsaved: false,
            briefs: Briefs::default(),
            crowd: (Hash::default(), CALM),
        };
        // Setzt die Uhr wartender Umschreibungen in Gang.
        ledger.settle().map_err(|e| io::Error::other(e.to_string()))?;
        Ok(ledger)
    }

    /// Prüft und speichert einen Block. Zahlungen aus verdrängten Blöcken warten
    /// danach wieder auf Bestätigung.
    pub fn accept(&mut self, block: Block) -> Result<Accepted, Error> {
        let old_tip = self.chain.tip();
        let accepted = self.chain.accept(block, now())?;
        if accepted == Accepted::NewTip {
            self.tip_moved(old_tip)?;
        }
        Ok(accepted)
    }

    /// Übernimmt einen Zweig, dessen Wartezeit um ist.
    pub fn settle(&mut self) -> Result<bool, Error> {
        let old_tip = self.chain.tip();
        let changed = self.chain.settle(now())?;
        if changed {
            self.tip_moved(old_tip)?;
        }
        Ok(changed)
    }

    fn tip_moved(&mut self, old_tip: Hash) -> Result<(), Error> {
        let (mut displaced, mut rewritten) = (Vec::new(), false);
        let mut at = old_tip;
        while let Some(b) = self.chain.block(&at)? {
            if self.chain.id_at(b.header.height) == Some(at) {
                break;
            }
            rewritten = true;
            displaced.extend(b.txs.iter().skip(1).cloned());
            at = b.header.prev;
        }
        let had_pending = !self.pool.is_empty();
        if rewritten {
            self.pool.refresh(&self.chain);
        } else {
            self.pool.extended(&self.chain);
        }
        for tx in displaced {
            if let Ok(id) = self.pool.add(&self.chain, tx) {
                self.returned.push(id);
            }
        }
        if had_pending || !self.pool.is_empty() {
            self.save_pending_later();
        }
        if self.own_unsaved {
            let _ = self.save_pending();
        }
        // Benutzte Adressen laufend erkennen. Ohne Wallet gibt es nichts zu tun.
        if let Some(book) = &mut self.book {
            book.scan(&self.chain).map_err(Error::Internal)?;
        }
        Ok(())
    }

    pub fn add_tx(&mut self, tx: Transaction) -> Result<Hash, Error> {
        let id = self.pool.add(&self.chain, tx)?;
        self.save_pending_later();
        Ok(id)
    }

    /// Wartende Zahlungen sind nur ein Merkzettel. Lässt er sich nicht schreiben, versuchen wir es
    /// später wieder. Sonst hielte bei voller Platte die nächste fremde Zahlung die Node an.
    fn save_pending_later(&mut self) {
        if self.unsaved.get_or_insert_with(Instant::now).elapsed() > SAVE_PENDING_EVERY && self.save_pending().is_err() {
            self.unsaved = Some(Instant::now());
        }
    }

    pub fn wallet(&self) -> Result<WalletFile, String> {
        WalletFile::open(&self.wallet_path).map_err(|e| {
            format!("{}: {e} (neue Wallet: marbles wallet-new)", self.wallet_path.display())
        })
    }

    /// Nächster Block für die eigene Adresse und der passende RandomX-Schlüssel.
    pub fn template(&self, to: Address) -> (Hash, Block) {
        let (txs, fees) = self.pool.select();
        (self.chain.seed_for_child(self.chain.tip()), self.chain.template(txs, fees, to, now()))
    }

    /// Adressbuch auf dem Stand der Kette.
    fn book(&mut self) -> Result<&mut Book, String> {
        let main = self.wallet()?.address;
        let mut book = match self.book.take() {
            Some(b) if b.find(&main) == Some(MINING) => b,
            _ => Book::open(&self.wallet_path).map_err(|e| e.to_string())?,
        };
        if book.find(&main) != Some(MINING) {
            return Err("Adressbuch gehört zu einer anderen Wallet, neu erzeugen mit: marbles wallet-refill".into());
        }
        let result = book.scan(&self.chain);
        let book = self.book.insert(book);
        result.map(|()| book)
    }

    fn address(&self, text: &str) -> Result<Address, String> {
        Address::decode(text, self.chain.params.address_prefix).ok_or("ungültige Adresse".into())
    }

    fn show(&self, address: &Address) -> String {
        address.encode(self.chain.params.address_prefix)
    }

    /// Eigene Zahlungen, die noch in keinem Block stehen.
    fn waiting(&mut self) -> Result<String, String> {
        self.book()?;
        let book = self.book.as_ref().expect("eben geladen");
        let mut lines = vec![];
        for (tx, fee) in self.pool.listed() {
            let mine = |at: &OutPoint| self.chain.utxo(at).is_some_and(|u| book.find(&u.output.to).is_some());
            let sum = |own: bool| {
                tx.outputs.iter().filter(|o| book.find(&o.to).is_some() == own).map(|o| o.amount).sum::<u64>()
            };
            let id = tx.txid();
            if tx.inputs.iter().any(mine) {
                let fee = format_amount(fee);
                lines.push(format!("{id}  ausgehend {}, Gebühr {fee}", format_amount(sum(false))));
            } else if sum(true) > 0 {
                lines.push(format!("{id}  eingehend {}, noch unsicher", format_amount(sum(true))));
            }
        }
        lines.sort();
        Ok(if lines.is_empty() { "keine wartenden Zahlungen".into() } else { lines.join("\n") })
    }

    fn accounts(&self) -> Result<Vec<Account>, String> {
        shared::accounts(&self.dir, &self.chain.params)
    }

    /// Nimmt eine fertig unterschriebene Zahlung an. Verborgen, bis die Node entscheidet, auf
    /// welchem Weg sie hinausgeht.
    fn submit(&mut self, raw: &str) -> Result<String, String> {
        let tx = signer::read_tx(raw)?;
        let id = if self.covered { self.pool.cover(&self.chain, tx) } else { self.pool.add(&self.chain, tx) };
        let id = id.map_err(|e| e.to_string())?;
        Ok(self.sent(id))
    }

    /// Wie `submit`, aber für einen Schritt eines Kanals: Den bekommen die Peers auch, wenn hier etwas Fremdes im Weg liegt.
    /// Bei einer gewöhnlichen Zahlung wäre das falsch: Der Nutzer sähe einen Fehler, und trotzdem käme sie an.
    fn insist(&mut self, raw: &str) -> Result<String, String> {
        let (id, _) = self.pool.insist(&self.chain, signer::read_tx(raw)?, self.covered).map_err(|e| e.to_string())?;
        Ok(self.sent(id))
    }

    fn sent(&mut self, id: Hash) -> String {
        self.pool.hide(id);
        let sent = signer::sent(&id, self.pool.find(&id).expect("eben angenommen").1);
        // Eigene Zahlungen sollen auch einen Absturz überstehen. Klappt das nicht, sind sie
        // trotzdem unterwegs: Ein Fehler verleitete dazu, noch einmal zu bezahlen.
        if self.save_pending().is_ok() {
            return sent;
        }
        self.unsaved.get_or_insert_with(Instant::now);
        self.own_unsaved = true;
        format!("{sent}\n{}", words::UNSAVED)
    }

    /// Freie Guthaben für `signer`: eigene, oder die einer bestimmten Adresse.
    fn funds(&mut self, of: Option<&str>) -> Result<String, String> {
        let addresses: Vec<_> = match of {
            Some(text) => vec![self.address(text)?],
            None => self.book()?.addresses().map(|(_, a)| a).collect(),
        };
        let tip = self.tip();
        let coins = addresses.into_iter().flat_map(|a| self.chain.utxos_of(a)).filter(|(at, _)| !self.pool.is_spent(at));
        Ok(signer::write_funds(tip, coins))
    }

    /// Stand des neuesten Blocks und was gerade zu bieten ist: Entweder drängt es sich bei uns,
    /// oder es war zuletzt voll und wir wissen nur noch nicht, wer alles wartet.
    fn tip(&mut self) -> signer::Tip {
        let id = self.chain.tip();
        if self.crowd.0 != id {
            self.crowd = (id, self.chain.block(&id).ok().flatten().map_or(CALM, |b| rate_after(&b)));
        }
        let time = self.chain.header(&id).map_or(0, |h| h.time);
        signer::Tip { height: self.chain.height(), clock: self.chain.clock(), time, rate: self.pool.rate().max(self.crowd.1) }
    }

    /// Bestimmte Guthaben, auch schon verplante. Unbekannte fehlen in der Antwort.
    fn utxos(&mut self, points: &[&str]) -> Result<String, String> {
        let tip = self.tip();
        let coins = signer::read_places(points)?.into_iter().filter_map(|(at, _)| Some((at, self.chain.utxo(&at)?)));
        Ok(signer::write_coins(tip, coins))
    }

    /// Wartet hier schon eine Zahlung, die dieses Guthaben ausgibt? Ihre Gebühr, die Mindestgebühr und sie selbst.
    fn rival(&self, point: &str) -> Result<String, String> {
        let at = signer::read_points(&[point])?[0];
        Ok(self.pool.spender(&at).map_or(String::new(), |(tx, fee, least)| format!("{fee} {least} {}", hex::encode(tx.encode()))))
    }

    /// Verfolgt die Einzahlung eines Kanals, siehe `signer::follow`. Erste Zeile der Antwort: Ab
    /// dieser Höhe geht es weiter.
    fn spends(&mut self, from: &str, points: &[&str]) -> Result<String, String> {
        let mut follow = signer::Follow::new(points)?;
        let cares = |follow: &signer::Follow, brief: &Brief| brief.spent.iter().any(|at| follow.cares(at));
        self.search(from, &mut follow, cares, signer::Follow::takes, signer::write_found)
    }

    /// Alle eingereichten Stände irgendwelcher Kanäle, für Wächter.
    fn updates(&mut self, from: &str) -> Result<String, String> {
        self.search(from, &mut (), |(), brief| brief.updates, |(), tx| is_update(tx), |tx, _| format!("\n{}", hex::encode(tx.encode())))
    }

    /// `cares`: Kann in so einem Block etwas Gesuchtes stehen? Nur dann lesen wir ihn.
    fn search<T>(&mut self, from: &str, what: &mut T, cares: impl Fn(&T, &Brief) -> bool, takes: impl Fn(&mut T, &Transaction) -> bool, write: impl Fn(&Transaction, &Header) -> String) -> Result<String, String> {
        const STEP: u64 = 200;
        let from: u64 = from.parse().map_err(|_| "unlesbare Anfrage")?;
        let end = (self.chain.height() + 1).min(from.saturating_add(STEP));
        let mut found = String::new();
        for height in from..end {
            let id = self.chain.id_at(height).ok_or("unlesbare Anfrage")?;
            if self.briefs.known.get(&id).is_some_and(|brief| !cares(what, brief)) {
                continue;
            }
            let block = self.chain.block(&id).map_err(|e| e.to_string())?;
            let block = block.ok_or("Dafür fehlen dieser Node alte Signaturen. Starte sie ohne --prune")?;
            let brief = self.briefs.keep(id, &block);
            if !cares(what, &brief) {
                continue;
            }
            for tx in &block.txs {
                if takes(what, tx) {
                    found += &write(tx, &block.header);
                }
            }
        }
        Ok(format!("{end}{found}"))
    }

    /// Nummer einer frischen Adresse fürs Wechselgeld.
    fn change(&mut self) -> Result<String, String> {
        let book = self.book()?;
        let change = book.fresh()?;
        // Erst merken, dann benutzen: Keine Adresse soll zweimal dienen.
        book.save().map_err(|e| e.to_string())?;
        Ok(change.to_string())
    }

    fn pending(&self, id: &str) -> Result<String, String> {
        let raw = hex::decode(id).ok().and_then(|b| b.try_into().ok()).ok_or("ungültige Kennung")?;
        let (tx, _) = self.pool.find(&Hash(raw)).ok_or("Diese Zahlung wartet nicht (mehr)")?;
        Ok(hex::encode(tx.encode()))
    }

    /// Mehr Adressen von `signer`, siehe `Book::fill`.
    fn stock_more(&mut self, seal: &str, rows: &[&str]) -> Result<String, String> {
        let (seal, rows) = (signer::read_seal(seal)?, signer::read_rows(rows)?);
        self.book()?.adopt(&rows, seal).map(|()| String::new())
    }

    /// Ganz neuer Adressvorrat von `signer`.
    fn stock_new(&mut self, seals: [&str; 2], rows: &[&str]) -> Result<String, String> {
        let ([seal, old_seal], rows) = ([signer::read_seal(seals[0])?, signer::read_seal(seals[1])?], signer::read_rows(rows)?);
        if rows.first().map(|r| r.short) != Some(self.wallet()?.address) {
            return Err("Die Adressen gehören zu einer anderen Wallet".into());
        }
        let next = self.book().map_or(0, |b| b.next());
        let mut book = Book::with_stock(&self.wallet_path, &rows, seal).ok_or("Adressen unbrauchbar")?;
        book.skip_to(next);
        // Schon vor der Suche, denn die speichert unterwegs: Eine fremde Datei soll vorher zur Seite.
        book.save_both(old_seal).map_err(|e| e.to_string())?;
        book.scan(&self.chain)?;
        book.save_both(old_seal).map_err(|e| e.to_string())?;
        let text = format!("{} Adressen, Kette bis Höhe {} durchsucht", book.len(), self.chain.height());
        let low = book.is_low();
        self.activity = Activity::default();
        self.book = Some(book);
        Ok(if low { "low".into() } else { text })
    }

    fn shared_list(&self) -> Result<String, String> {
        let lines: Vec<_> = self
            .accounts()?
            .iter()
            .map(|a| {
                let b = balance(&self.chain, &self.pool, [a.address()]);
                let (address, amount) = (self.show(&a.address()), format_amount(b.spendable));
                format!("{address}\n  {} von {}, verfügbar {amount}", a.required, a.members().len())
            })
            .collect();
        Ok(if lines.is_empty() { "keine gemeinsamen Konten".into() } else { lines.join("\n") })
    }

    /// Befehle rund um die Wallet. Was ein Passwort braucht, erledigt `signer` und fragt
    /// hier nur nach, was es dafür wissen muss.
    pub fn command(&mut self, words: &[&str]) -> Option<Result<String, String>> {
        Some(match words {
            ["status"] => Ok(self.status()),
            ["view"] => self.view(),
            ["balance"] => self.balance(),
            ["coins"] => self.coins(),
            ["waiting"] => self.waiting(),
            ["address"] => self.book().map(|b| b.receive()).map(|a| self.show(&a)),
            // Nur zum Testen: Noch nimmt kein Vermittler ein Postfach an.
            ["address", "long", host] if self.chain.params.name == "regtest" => self.long_address(host),
            ["address", "new"] => self.new_address(),
            ["address", "list"] => self.address_list(),
            // Eine leichte Wallet fragt für das eine das Netz und für das andere nicht.
            ["funds" | "funds-now"] => self.funds(None),
            ["funds", address] => self.funds(Some(address)),
            ["utxos", points @ ..] => self.utxos(points),
            ["spends", from, points @ ..] => self.spends(from, points),
            ["updates", from] => self.updates(from),
            ["rival", point] => self.rival(point),
            ["change"] => self.change(),
            ["pending", id] => self.pending(id),
            ["submit", raw] => self.submit(raw),
            ["insist", raw] => self.insist(raw),
            ["stock-more", seal, rows @ ..] => self.stock_more(seal, rows),
            ["stock-new", seal, old, rows @ ..] => self.stock_new([seal, old], rows),
            ["shared"] => self.shared_list(),
            _ => return contacts::command(&self.dir, self.chain.params.address_prefix, words),
        })
    }

    /// Alles für die Oberfläche auf einmal, je Zeile ein Schlüsselwort und Werte.
    fn view(&mut self) -> Result<String, String> {
        self.book()?;
        let book = self.book.as_ref().expect("eben geladen");
        let history: Vec<_> = self.activity.update(&self.chain, book)?.iter().rev().map(activity::Entry::line).collect();
        let b = balance(&self.chain, &self.pool, book.addresses().map(|(_, a)| a));
        let tip = self.chain.header(&self.chain.tip()).expect("Spitze ist bekannt");
        let mut lines = vec![
            // Dahinter die Sekunden je Block, solange sie sich sagen lassen.
            format!("chain {} {}{}", tip.height, tip.time, self.chain.pace(now()).map(|p| format!(" {p}")).unwrap_or_default()),
            format!("balance {} {} {}", b.spendable, b.immature, b.pending),
            format!("receive {}", self.show(&book.receive())),
        ];
        let (rival, unrest) = (self.chain.rival(), self.chain.unrest(now()));
        let (safe, maturity, pace) = (enough(unrest.is_some()).0, self.chain.params.coinbase_maturity, self.chain.pace(now()));
        let judge = words::Judge { tip: tip.height, safe, unrest: unrest.is_some(), maturity, pace, target: self.chain.params.target_secs };
        let mut announced = 0;
        let mut waits = |kind: &str, amount: u64, fee: u64, id: Hash| {
            let state = judge.standing(kind, 0);
            lines.push(format!("wait {kind} {amount} {fee} {id} {state}"));
        };
        for (tx, fee) in self.pool.listed() {
            let id = tx.txid();
            let own = |own: bool| {
                tx.outputs.iter().filter(|o| book.find(&o.to).is_some() == own).map(|o| o.amount).sum::<u64>()
            };
            let outgoing = tx.inputs.iter().any(|at| self.chain.utxo(at).is_some_and(|u| book.find(&u.output.to).is_some()));
            match (outgoing, own(false), own(true)) {
                (true, 0, own) => waits("self", own, fee, id),
                (true, sent, _) => waits("out", sent, fee, id),
                (false, _, 0) => {}
                (false, _, own) => {
                    announced += own;
                    waits("in", own, 0, id);
                }
            }
        }
        lines.extend(activity::tell(&history, &judge));
        lines.extend(contacts::unpaid(&self.dir, self.chain.params.address_prefix)?.iter().map(|to| format!("unpaid {}", to.encode(self.chain.params.address_prefix))));
        for a in self.accounts()? {
            let b = balance(&self.chain, &self.pool, [a.address()]);
            lines.push(format!("shared {} {} {} {}", self.show(&a.address()), a.required, a.members().len(), b.spendable));
        }
        let mut hints = match (rival, unrest) {
            (Some(rival), _) => vec![Hint::rival(rival.depth, rival.ready.saturating_sub(now()).div_ceil(60))],
            (None, Some((depth, _))) => vec![Hint::unrest(depth)],
            (None, None) => vec![],
        };
        if book.is_low() {
            hints.push(Hint::low());
        }
        if self.own_unsaved && !self.pool.is_empty() {
            hints.push(Hint::unsaved());
        }
        hints.extend(Hint::amounts(announced, b.pending, b.immature));
        lines.extend(hints.iter().map(Hint::line));
        Ok(lines.join("\n"))
    }

    /// Frische Adressen auf einmal, für den eigenen Vermittler: Er zahlt jedes Mal an eine andere.
    fn address_list(&mut self) -> Result<String, String> {
        let fresh = self.book()?.fresh_list(LIST)?;
        Ok(fresh.iter().map(|a| self.show(a)).collect::<Vec<_>>().join(" "))
    }

    fn new_address(&mut self) -> Result<String, String> {
        let book = self.book()?;
        let address = book.new_receive()?;
        book.save().map_err(|e| e.to_string())?;
        Ok(self.show(&address))
    }

    fn long_address(&mut self, host: &str) -> Result<String, String> {
        let host = hex::decode(host).ok().and_then(|h| h.try_into().ok()).ok_or("unlesbare Anfrage")?;
        let prefix = self.chain.params.address_prefix;
        let to = self.book()?.receive_long(vec![host]).ok_or("Dafür fehlt noch das Passwort: marbles wallet-refill")?;
        Ok(to.encode(prefix))
    }

    fn balance(&mut self) -> Result<String, String> {
        self.book()?;
        let book = self.book.as_ref().expect("eben geladen");
        let b = balance(&self.chain, &self.pool, book.addresses().map(|(_, a)| a));
        let hint = if book.is_low() { "\n\nAdressvorrat wird knapp, auffüllen mit: marbles wallet-refill" } else { "" };
        Ok(format!(
            "verfügbar: {}\nreifend:   {}\ngebunden:  {}{hint}{}",
            format_amount(b.spendable),
            format_amount(b.immature),
            format_amount(b.pending),
            self.warning()
        ))
    }

    /// Hinweis auf eine laufende Umschreibung, sonst leer.
    fn warning(&self) -> String {
        let Some(rival) = self.chain.rival() else { return self.chain.unrest(now()).map_or(String::new(), unrest_text) };
        format!(
            "\n\nACHTUNG: Eine stärkere Kette würde die letzten {} Blöcke ersetzen.\n\
             Das kann ein Angriff oder eine Netzstörung sein. Nimm vorerst keine Zahlungen an.\n\
             Übernahme in frühestens {} Minuten.",
            rival.depth,
            rival.ready.saturating_sub(now()).div_ceil(60)
        )
    }

    /// Eigene Coins, neueste zuerst, mit Einschätzung der Sicherheit.
    fn coins(&mut self) -> Result<String, String> {
        self.book()?;
        let book = self.book.as_ref().expect("eben geladen");
        let unrest = self.chain.unrest(now()).is_some();
        let mut coins: Vec<_> = book.addresses().flat_map(|(_, a)| self.chain.utxos_of(a)).collect();
        coins.sort_by_key(|(_, u)| std::cmp::Reverse(u.height));
        let lines: Vec<_> = coins
            .iter()
            .take(50)
            .map(|(_, u)| {
                let confirmations = self.chain.height() - u.height + 1;
                let kind = if u.coinbase { "gemint " } else { "Zahlung" };
                format!("{kind}  {:>24}  {confirmations:>6} Blöcke  {}", format_amount(u.output.amount), advice(confirmations, unrest))
            })
            .collect();
        Ok(format!("{}{}", lines.join("\n"), self.warning()))
    }

    pub fn status(&self) -> String {
        let c = &self.chain;
        format!(
            "Netz:           {}\nHöhe:           {}\nSpitze:         {}\nSchwierigkeit:  {}\nCoins im Umlauf: {}\nWartende Txs:   {}{}",
            c.params.name,
            c.height(),
            c.tip(),
            c.next_difficulty(c.tip()),
            format_amount(c.supply()),
            self.pool.transactions().count(),
            self.warning()
        )
    }

    fn save_pending(&mut self) -> io::Result<()> {
        // Zuerst, welche verborgen sind: Ein Absturz dazwischen soll keine verraten.
        let secret: Vec<_> = self.pool.secret().collect();
        let hidden: String = secret.iter().map(|(id, _)| format!("{id}\n")).collect();
        if !hidden.is_empty() || self.hidden_path.exists() {
            replace(&self.hidden_path, hidden.as_bytes())?;
        }
        // Was danebenliegt, zum Schluss: Beim Laden muss schon da sein, was es einmal verdrängt.
        let aside = secret.iter().filter(|(id, _)| self.pool.get(id).is_none()).map(|(_, tx)| *tx);
        let txs: Vec<_> = self.pool.transactions().chain(aside).collect();
        let mut data = (txs.len() as u32).to_le_bytes().to_vec();
        txs.iter().for_each(|tx| data.extend(tx.encode()));
        let tmp = self.pending_path.with_extension("tmp");
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&data)?;
        // Sonst kann nach einem Stromausfall eine leere Datei den Platz der alten einnehmen.
        file.sync_all()?;
        crate::contacts::move_over(&tmp, &self.pending_path)?;
        (self.unsaved, self.own_unsaved) = (None, false);
        Ok(())
    }
}

fn unrest_text((depth, age): (u64, u64)) -> String {
    let when = if age < 7200 { format!("{} Minuten", age / 60) } else { format!("{} Stunden", age / 3600) };
    let (small, large) = enough(true);
    format!(
        "\n\nHINWEIS: Vor {when} wurden die letzten {depth} Blöcke ersetzt. Warte bis auf Weiteres auf\n\
         {small} Bestätigungen, bei größeren Beträgen auf {large}."
    )
}

fn load_pending(path: &Path, hidden: &Path, chain: &Chain) -> io::Result<Mempool> {
    let mut pool = Mempool::default();
    let secret: Option<HashSet<Hash>> = match std::fs::read_to_string(hidden) {
        Ok(text) => Some(text.lines().filter_map(|l| Some(Hash(hex::decode(l).ok()?.try_into().ok()?))).collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(HashSet::new()),
        // Lieber eine fremde zu viel verbergen als eine eigene verraten.
        Err(_) => None,
    };
    if path.exists() {
        let data = std::fs::read(path)?;
        let mut r = Reader::new(&data);
        // Ist die Datei beschädigt, gilt, was noch lesbar ist. Deswegen soll keine Node stehen
        // bleiben: Zahlungen, die fehlen, kennen die anderen noch.
        for _ in 0..r.count(TX_OVERHEAD).unwrap_or(0) {
            let Ok(tx) = Transaction::read(&mut r) else { break };
            // Inzwischen Bestätigtes oder Ungültiges fällt hier raus. Ob wir verborgen senden, entscheidet gleich die Node.
            let is_secret = secret.as_ref().is_none_or(|s| s.contains(&tx.txid()));
            let _ = if is_secret { pool.cover(chain, tx) } else { pool.add(chain, tx) };
        }
    }
    Ok(pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bei voller Platte hielt die nächste fremde Zahlung die Node an.
    #[test]
    fn a_full_disk_does_not_stop_the_node() {
        let dir = std::env::temp_dir().join(format!("marbles-ledger-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("pending.tmp")).unwrap();
        let mut ledger = Ledger::open(Params::regtest(), &dir, Box::new(crate::pow::TestPow)).unwrap();
        ledger.unsaved = Instant::now().checked_sub(2 * SAVE_PENDING_EVERY);
        ledger.save_pending_later();
        assert!(ledger.unsaved.is_some_and(|t| t.elapsed() < SAVE_PENDING_EVERY), "später noch einmal");
        std::fs::remove_dir(dir.join("pending.tmp")).unwrap();
        ledger.unsaved = Instant::now().checked_sub(2 * SAVE_PENDING_EVERY);
        ledger.save_pending_later();
        assert!(ledger.unsaved.is_none() && dir.join("pending.dat").exists());
        drop(ledger);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unrest_asks_for_more_patience() {
        let words = [0, 10, 11, 59, 60, 240].map(|n| (advice(n, false), advice(n, true)));
        let (wait, small, good) = ("unsicher, noch warten", "reicht für kleine Beträge", "gut bestätigt");
        assert_eq!(words, [(wait, wait), (wait, wait), (small, wait), (small, wait), (good, small), (good, good)]);
    }

    #[test]
    fn amounts() {
        assert_eq!(parse_amount("1.5"), Some(150_000_000));
        assert_eq!(parse_amount("0.00000001"), Some(1));
        assert_eq!(parse_amount("7"), Some(7 * COIN));
        for bad in ["", ".", "1.", ".5", "-1", "+1", "1e3", "0.000000001", "999999999999999"] {
            assert_eq!(parse_amount(bad), None, "{bad}");
        }
    }
}
