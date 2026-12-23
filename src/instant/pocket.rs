//! Das Portemonnaie: ein kleiner Teil des Guthabens, mit dem es sofort geht. In den Apps heißt er
//! Marble Run und alles andere Tresor.
//!
//! Hinein kommt nur, was der Nutzer selbst auflädt. Denn hier genügen die 24 Wörter nicht immer. Auf Wunsch
//! lädt die Wallet nach, wenn fast nichts mehr da ist oder nichts mehr hineinpasst.
//!
//! Ein Kanal ändert seine Größe nicht. Wer nachlädt oder einen Teil auszahlt, bekommt deshalb einen neuen in der
//! gewünschten Größe. Der ist offen, bevor der alte schließt, so geht das Bezahlen dabei weiter. Reicht das
//! Geld im Tresor dafür nicht, schließt der alte zuerst.
//!
//! Kennt die Wallet mehrere Vermittler, liegt der größte Teil bei einem und eine Reserve bei
//! einem zweiten. Fällt einer aus, geht es beim anderen weiter, und jeder passt auf den Kanal
//! beim anderen auf. Kein Vermittler ist damit je der einzige, der einen Betrug sehen könnte.
//!
//! Das gilt nur für Kanäle zu Vermittlern. Wer im Terminal selbst einen Kanal zu einem
//! Bekannten eröffnet, behält ihn.

use super::host::{self, ROOM_FOR};
use super::service::Reply;
use super::{Bytes32, Entry, Fatal, HEADER, Run, Wish, seal};
use crate::channel::Channel;
use crate::codec::Reader;
use crate::mempool::fee_at;
use crate::params::{COIN, FREE_REORG};
use crate::wallet::is_mature;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// Mehr lädt niemand auf. Zum Start absichtlich wenig: Findet jemand in den Kanälen einen Fehler, soll er
/// niemanden viel kosten. Steigt in Schritten, wenn es sich bewährt.
pub const LIMIT: u64 = 25 * COIN;
/// Weniger ist die Netzgebühr nicht wert.
pub const LEAST: u64 = COIN;
/// So viel bleibt beim Aufladen im Tresor, für Netzgebühren und falls man sich einmal wehren muss.
pub const SPARE: u64 = COIN / 100;
/// Das meiste, was ein Vermittler auf einmal beilegt.
pub const FILL: u64 = 20 * COIN;
/// Bis hierher wächst ein Platz mit, wenn viel ankommt. Steigt zusammen mit `FILL`.
const GROW: u64 = FILL;
/// Dieser Teil davon liegt als Reserve bei einem zweiten Vermittler.
const RESERVE: u64 = 5;
/// Darunter lohnt es sich nicht.
const MIN_FILL: u64 = COIN / 10;
/// Bytes einer gewöhnlichen Zahlung.
const USUAL: usize = 5_500;
/// Jeder Tausch kostet Netzgebühren. So viele Blöcke liegen mindestens dazwischen.
const PAUSE: u64 = 30;
/// So lange legen wir nichts Neues an, wenn jemand sein ganzes Guthaben braucht.
const HOLD: Duration = Duration::from_secs(20 * 60);
/// Antwortet der Vermittler so lange nicht, schließen wir ohne ihn.
const PATIENCE: Duration = Duration::from_secs(60);
/// Nach so vielen vergeblichen Anrufen versuchen wir einen anderen.
const MISSES: u32 = 3;
/// Haben wir bei ihm schon einen Kanal, warten wir so viele Blöcke: Vielleicht startet er nur neu.
const ABSENT: u64 = 10;
/// So lange lassen wir einen in Ruhe, bei dem wir noch nichts haben.
const AGAIN: Duration = Duration::from_secs(2 * 60);
/// Als Vermittler zahlen wir einen Kunden aus, von dem wir so viele Wartezeiten lang nichts hören: 30 Tage. Danach
/// genügen ihm wieder seine 24 Wörter, auch wenn es uns einmal nicht mehr gibt.
const QUIET: u64 = 10;
/// Der wievielte Teil einer Wartezeit vergeht, bis jemand als abwesend zählt: eine Stunde.
const SOON: u64 = 72;

const PLAN: &[u8] = b"marbles-plan-v1";
const NEXT: &[u8] = b"marbles-next-v1";
/// So viel darf ein vorgemerkter Betrag schrumpfen: Die Netzgebühren des ersten Auftrags standen vorher nicht fest.
const SLACK: u64 = COIN / 10;
/// So viele Blöcke braucht ein neuer Auftrag, der einen alten Kanal ersetzt, frühestens und spätestens.
const TURN: [u64; 2] = [FREE_REORG + 2, 3 * FREE_REORG + 3];
pub const BUSY: &str = "Es ist noch etwas unterwegs. Warte, bis es angekommen ist";
const TAKEN: &str = "Es ist schon etwas vorgemerkt. Nimm es zuerst zurück, oder warte, bis es an der Reihe ist";

/// Ein Auftrag des Nutzers. Er überlebt einen Neustart.
#[derive(Clone, Copy)]
struct Order {
    /// Fertig ist er mit Kanälen, die nach dieser Höhe entstanden.
    since: u64,
    /// So viel wandert dabei, und wohin.
    step: u64,
    down: bool,
}

/// Was nach dem laufenden Auftrag kommt. Höchstens einer wartet, er überlebt einen Neustart und liegt neben dem Plan, damit
/// ältere Versionen den Plan weiter lesen können.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Next {
    amount: u64,
    down: bool,
    /// Passte nicht mehr, als er an der Reihe war. Bleibt, bis es der Nutzer gelesen hat.
    dropped: bool,
}

impl Next {
    fn read(wallet: &crate::wallet::Wallet, data: &[u8]) -> Option<Self> {
        let raw = seal::open(wallet, NEXT, data.strip_prefix(HEADER)?)?;
        let mut r = Reader::new(&raw);
        let amount = r.u64().ok()?;
        let [down, dropped] = r.array().ok()?.map(|b: u8| b == 1);
        r.finish().ok()?;
        Some(Next { amount, down, dropped })
    }

    fn encode(&self) -> Vec<u8> {
        [&self.amount.to_le_bytes()[..], &[self.down.into(), self.dropped.into()]].concat()
    }
}

/// Was in Marble Run liegen soll.
#[derive(Clone, Copy, Default)]
struct Plan {
    /// So viel insgesamt, beim letzten Auftrag.
    amount: u64,
    /// Von selbst nachladen?
    auto: bool,
    order: Option<Order>,
}

impl Plan {
    fn read(wallet: &crate::wallet::Wallet, data: &[u8]) -> Option<Self> {
        let raw = seal::open(wallet, PLAN, data.strip_prefix(HEADER)?)?;
        let mut r = Reader::new(&raw);
        let (amount, since, step) = (r.u64().ok()?, r.u64().ok()?, r.u64().ok()?);
        let [auto, down] = r.array().ok()?.map(|b: u8| b == 1);
        r.finish().ok()?;
        Some(Plan { amount, auto, order: (step > 0).then_some(Order { since, step, down }) })
    }

    fn encode(&self) -> Vec<u8> {
        let o = self.order.unwrap_or(Order { since: 0, step: 0, down: false });
        let mut b: Vec<u8> = [self.amount, o.since, o.step].iter().flat_map(|n| n.to_le_bytes()).collect();
        b.extend([self.auto, o.down].map(u8::from));
        b
    }
}

#[derive(Default)]
pub struct Pocket {
    /// `None`: Der Nutzer hat noch nichts bestellt, oder er kommt von einer Version vor 0.7.1.
    plan: Option<Plan>,
    next: Option<Next>,
    /// Auf dieser Höhe war der vorgemerkte Auftrag zum ersten Mal an der Reihe.
    due: Option<u64>,
    /// Der letzte Auftrag scheiterte, weil sich kein Vermittler meldete.
    failed: bool,
    /// Hinweise zu viel Guthaben oder langem Warten sind gelesen, bis zum nächsten Start.
    hushed: bool,
    /// Als Vermittler: auf dieser Höhe zuletzt nach stillen Kunden gesehen.
    checked: u64,
    /// Bei diesen Vermittlern füllen wir selbst auf. `None`: gar nicht.
    hosts: Option<Vec<String>>,
    /// Auf dieser Höhe zuletzt nachgesehen.
    tended: u64,
    hold: Option<Instant>,
    /// Diese Kanäle sollen weg, sobald es geht. Plätze in Gruppen ziehen vorher um.
    ending: Vec<Bytes32>,
    /// Seit wann alles zurück auf die Kette soll.
    pub leaving: Option<Instant>,
    /// Wer sich nicht meldet: vergebliche Anrufe und der Zeitpunkt des ersten.
    missed: HashMap<Bytes32, (u32, Instant)>,
}

/// Was wir bei einem Vermittler haben.
struct Place {
    print: Bytes32,
    /// Das meiste eigene Geld in einem Kanal, in allen zusammen, und so viel passt noch hinein.
    best: u64,
    mine: u64,
    room: u64,
    /// So viel haben wir eingezahlt.
    total: u64,
    born: u64,
    away: Option<u64>,
    /// Neuester Kanal zurück.
    last: Option<usize>,
    /// Wir haben um einen größeren gebeten.
    grows: bool,
}

/// Teilt `amount` in den großen Teil und die Reserve.
fn targets(amount: u64, hosts: usize) -> [u64; 2] {
    let reserve = amount / RESERVE;
    // Zu klein für zwei: dann lieber ganz bei einem.
    if hosts < 2 || reserve < MIN_FILL { [amount, 0] } else { [amount - reserve, reserve] }
}

/// Lohnt sich ein neuer Kanal? `best`: das meiste eigene Geld in einem Kanal, `mine`: in
/// beiden, `room`: so viel passt noch hinein, `free`: verfügbar auf der Kette.
fn refill(target: u64, [best, mine, room]: [u64; 3], free: u64) -> Option<u64> {
    // Genau ein Viertel ist die Reserve, wenn sie nun allein alles tragen muss.
    let is_empty = best <= target / 4;
    // Deutlich mehr als eingezahlt: Es kam etwas an. Der Vermittler legt oft nur einen Teil
    // bei, manchmal nichts. Dann wäre ein frisches sofort „voll“.
    let is_full = mine > target + target / 10 && room < target / 10;
    let amount = target.min(free.saturating_sub(SPARE));
    ((is_empty || is_full) && amount >= MIN_FILL).then_some(amount)
}

impl Entry {
    /// Zahlen wir hier in einen Kanal bei einem Vermittler ein?
    fn is_pocket(&self) -> bool {
        self.met && self.print.is_some() && self.is_live()
    }

    /// Wartet unsere Einzahlung dort nur noch auf die Unterschrift des Vermittlers?
    pub(super) fn is_prepared(&self) -> bool {
        self.met && self.print.is_some() && self.deposit.is_some() && self.channel.as_ref().is_some_and(|c| c.me() == 0 && !c.is_started() && !c.is_lost())
    }

    fn is_live(&self) -> bool {
        let running = |c: &Channel| c.is_started() && !c.is_closing();
        !self.closed && !self.gone && !self.leaving && !self.spent && self.channel.as_ref().is_some_and(running)
    }

    fn is_closing(&self) -> bool {
        self.wishes.iter().any(Wish::closes) || self.channel.as_ref().is_some_and(Channel::is_closing)
    }

    fn sides(&self) -> [u64; 2] {
        self.channel.as_ref().map_or([0; 2], |c| [c.balance(), c.state().balance[1 - c.me()]])
    }

    pub(super) fn wish_to_close(&mut self) {
        if !self.wishes.iter().any(Wish::closes) {
            self.wishes.push_back(Wish::Close);
        }
    }
}

impl Run<'_> {
    /// Bei diesen Vermittlern lädt der Nutzer auf.
    pub(super) fn keep_filled(&mut self, hosts: Vec<String>) -> Reply {
        // Mitgelieferte haben eine offene und eine Onion-Adresse, sind aber nur einer.
        let mut prints = vec![];
        let is_new = |h: &String| host::read(self.params, h).is_some_and(|(_, p)| !prints.contains(&p) && (prints.push(p), true).1);
        let hosts = hosts.into_iter().filter(is_new).collect();
        self.pocket = Pocket { hosts: Some(hosts), plan: self.stored_plan()?, next: self.stored_next()?, ..Pocket::default() };
        Ok(String::new())
    }

    fn stored_plan(&self) -> Result<Option<Plan>, String> {
        let Some(data) = self.vault.get("plan")? else { return Ok(None) };
        // Unlesbar heißt: Wir wissen nicht, was er wollte, und lassen alles, wie es ist.
        Ok(Some(Plan::read(&self.wallet, &data).unwrap_or_default()))
    }

    /// Unlesbar heißt hier: nichts vorgemerkt. Dann bewegt sich auch nichts.
    fn stored_next(&self) -> Result<Option<Next>, String> {
        Ok(self.vault.get("next")?.and_then(|data| Next::read(&self.wallet, &data)))
    }

    fn set_next(&mut self, next: Option<Next>) -> Fatal {
        match next {
            Some(next) => self.vault.put("next", [HEADER, &seal::close(&self.wallet, NEXT, &next.encode())?].concat()),
            None if self.pocket.next.is_some() => self.vault.remove("next"),
            None => {}
        }
        (self.pocket.next, self.pocket.due) = (next, None);
        Ok(())
    }

    /// Was wartet.
    fn waiting(&self) -> Option<Next> {
        self.pocket.next.filter(|n| !n.dropped && self.pocket.leaving.is_none())
    }

    /// Nimmt zurück, was noch nicht begonnen hat.
    pub(super) fn undo(&mut self) -> Result<Reply, String> {
        if self.waiting().is_none() {
            return Ok(Err("Es hat schon begonnen und lässt sich nicht mehr zurücknehmen".into()));
        }
        self.set_next(None)?;
        Ok(Ok(String::new()))
    }

    /// Der laufende Auftrag ist fertig, der vorgemerkte kommt dran. Passt er nicht mehr, entfällt er, und die App sagt es.
    fn start_next(&mut self) -> Fatal {
        let Some(next) = self.waiting().filter(|_| self.height > 0 && !self.is_shifting()) else { return Ok(()) };
        let mut amount = next.amount;
        if !next.down {
            // Ohne Antwort der Node eben beim nächsten Mal.
            let Some(free) = self.free_money() else { return Ok(()) };
            let most = LIMIT.saturating_sub(self.inside()).min(free.saturating_sub(SPARE));
            let since = *self.pocket.due.get_or_insert(self.height);
            if most + SLACK < amount && self.height < since + FREE_REORG {
                // Vielleicht wartet nur Wechselgeld auf seinen Block.
                return Ok(());
            }
            if most + SLACK >= amount {
                amount = amount.min(most);
            }
        }
        let fits = self.start_order(amount, next.down)?.is_ok_and(|answer| answer.is_empty());
        if fits { Ok(()) } else { self.set_next(Some(Next { dropped: true, ..next })) }
    }

    fn set_plan(&mut self, plan: Plan) -> Fatal {
        self.vault.put("plan", [HEADER, &seal::close(&self.wallet, PLAN, &plan.encode())?].concat());
        self.pocket.plan = Some(plan);
        Ok(())
    }

    /// Eigenes Geld, mit dem es sofort geht.
    fn inside(&self) -> u64 {
        self.entries.iter().filter(|e| e.is_open()).map(|e| e.sides()[0]).sum()
    }

    /// Wechselt gerade eigenes Geld seinen Platz?
    fn is_shifting(&self) -> bool {
        let shifts = |e: &Entry| e.channel.as_ref().is_some_and(Channel::is_started) && !e.closed && !e.gone && e.over.is_none() && e.own() > 0 && (!e.funded || !e.is_open() || e.is_closing());
        self.pocket.plan.is_some_and(|p| p.order.is_some()) || self.seeking.iter().any(|s| s.amount.is_some()) || !self.pocket.ending.is_empty() || self.entries.iter().any(shifts)
    }

    /// Lädt `amount` auf oder zahlt so viel aus. Antwort `all`: Bliebe zu wenig übrig, dann lieber alles. Läuft noch ein
    /// Auftrag, kommt dieser danach.
    pub(super) fn order(&mut self, amount: u64, down: bool) -> Result<Reply, String> {
        if self.pocket.leaving.is_some() {
            return Ok(Err(BUSY.into()));
        }
        if self.waiting().is_some() {
            return Ok(Err(TAKEN.into()));
        }
        if !self.is_shifting() {
            return self.start_order(amount, down);
        }
        // Gerechnet wird mit dem, was am Ende des laufenden Auftrags dort liegt.
        let state = self.overview();
        let after = state.lines().find_map(|l| l.strip_prefix("after ")?.split(' ').next()?.parse().ok()).unwrap_or_else(|| self.inside());
        if let Err(answer) = self.may_order(after, amount, down) {
            return Ok(answer);
        }
        self.set_next(Some(Next { amount, down, dropped: false }))?;
        Ok(Ok(String::new()))
    }

    /// Passt der Auftrag, wenn `inside` in Marble Run liegt? Liefert, was danach dort liegt, oder die Antwort.
    fn may_order(&self, inside: u64, amount: u64, down: bool) -> Result<u64, Reply> {
        let total = if down { inside.saturating_sub(amount) } else { inside.saturating_add(amount) };
        if down && total < LEAST {
            return Err(Ok("all".into()));
        }
        if self.pocket.hosts.as_ref().is_none_or(Vec::is_empty) {
            return Err(Err("Es ist noch kein Vermittler bekannt".into()));
        }
        if !down {
            if amount < LEAST {
                return Err(Err("Lade mindestens 1 Marble auf, sonst lohnt sich die Netzgebühr nicht".into()));
            }
            if total > LIMIT {
                return Err(Err("So viel geht vorerst nicht in Marble Run".into()));
            }
        }
        Ok(total)
    }

    fn start_order(&mut self, amount: u64, down: bool) -> Result<Reply, String> {
        let total = match self.may_order(self.inside(), amount, down) {
            Ok(total) => total,
            Err(answer) => return Ok(answer),
        };
        if !down && self.free_money().is_none_or(|free| amount.saturating_add(SPARE) > free) {
            return Ok(Err(crate::words::TOO_MUCH.into()));
        }
        let auto = self.pocket.plan.is_some_and(|p| p.auto);
        self.set_plan(Plan { amount: total, auto, order: Some(Order { since: self.height, step: amount.max(1), down }) })?;
        // Beides kommt zusammen auf die Platte: Nach einem Absturz läuft er nicht zweimal.
        self.set_next(None)?;
        (self.pocket.failed, self.pocket.hold, self.pocket.tended) = (false, None, 0);
        // Wer vorhin nicht antwortete, bekommt eine neue Gelegenheit. Bei wem schon etwas liegt, den rufen wir ohnehin an.
        let known: Vec<_> = self.entries.iter().filter(|e| e.is_pocket()).filter_map(|e| e.print).collect();
        self.pocket.missed.retain(|print, _| known.contains(print));
        Ok(Ok(String::new()))
    }

    /// Schaltet das Nachladen um. Wer das tut, kennt den neuen Weg.
    pub(super) fn set_auto(&mut self, auto: bool) -> Fatal {
        let plan = self.pocket.plan.unwrap_or(Plan { amount: self.inside().min(LIMIT), ..Plan::default() });
        self.set_plan(Plan { auto, ..plan })
    }

    /// Der Hinweis auf den neuen Weg ist gelesen.
    pub(super) fn noted(&mut self) -> Fatal {
        if self.pocket.next.is_some_and(|n| n.dropped) && !self.pocket.failed {
            return self.set_next(None);
        }
        if self.direct.aged && !self.pocket.failed {
            self.is_aged(false);
            return Ok(());
        }
        // Der Hinweis auf den neuen Weg kommt nur einmal, danach darf ein anderer erscheinen.
        self.pocket.hushed = !self.pocket.failed && self.pocket.plan.is_some();
        self.pocket.failed = false;
        if self.pocket.plan.is_none() { self.set_auto(false) } else { Ok(()) }
    }

    fn end_order(&mut self, failed: bool) -> Fatal {
        self.pocket.failed = failed;
        if failed {
            // Meldet sich kein Vermittler, ginge auch der nächste nicht. Der Hinweis gilt für beide.
            self.set_next(None)?;
        }
        let plan = self.pocket.plan.unwrap_or_default();
        self.set_plan(Plan { order: None, ..plan })
    }

    /// Für die Anzeige: `GUTHABEN UNTERWEGS up|down REST DAUER NACHLADEN HINWEIS`. Während ein Auftrag läuft, gibt es
    /// alte und neue Kanäle nebeneinander. Das soll niemand sehen, sondern nur, was er bestellt hat. Ist etwas unterwegs,
    /// folgt `after GUTHABEN FRÜHESTENS SPÄTESTENS`: So viel liegt am Ende hier, und in so vielen Blöcken ist es so weit.
    /// `next BETRAG up|down` ist vorgemerkt und darin schon enthalten.
    pub(super) fn show(&self, [opening, closing]: [u64; 2]) -> String {
        let order = self.pocket.plan.and_then(|p| p.order);
        let live = || self.entries.iter().filter(|e| !e.closed && !e.gone && e.over.is_none());
        // So lange dauert es noch, bis ein neuer Kanal sicher in der Kette liegt.
        let wait = |e: &Entry| if e.born == 0 { FREE_REORG } else { (e.born + FREE_REORG).saturating_sub(self.height + 1) };
        let new = live().filter(|e| e.met && e.print.is_some() && !e.funded && !e.spent && e.channel.as_ref().is_some_and(Channel::is_started)).map(wait).max();
        let delay = u64::from(self.params.channel_delay);
        let alone = live().filter(|e| e.leaving).map(|e| e.due.map_or(delay, |due| (due + 1).saturating_sub(self.clock))).max();
        let inside: u64 = live().filter(|e| e.is_open() || e.is_moving()).map(Entry::own).sum();
        let (mut inside, mut moving, mut down) = (inside, opening + closing, closing > 0);
        let roots = self.roots();
        let root = |i: usize| &self.entries[roots[i].unwrap_or(i)];
        // Beim Nachladen ersetzt der neue Kanal, was beim selben Vermittler schon liegt.
        let renewed: Vec<_> = live().filter(|e| e.is_pocket() && !e.funded).filter_map(|e| e.print).collect();
        let stays = |i: &usize| {
            let e = &self.entries[*i];
            !e.closed && !e.gone && e.over.is_none() && (e.is_open() || e.is_moving()) && root(*i).print.is_none_or(|p| !renewed.contains(&p))
        };
        let mut after = opening + (0..self.entries.len()).filter(stays).map(|i| self.entries[i].own()).sum::<u64>();
        let is_old = |e: &&Entry| e.is_pocket() && e.funded && order.is_none_or(|o| e.born <= o.since);
        let has_old = live().any(|e| is_old(&e) && (order.is_some() || e.print.is_some_and(|p| renewed.contains(&p))));
        let (mut left, mut whole) = match (new, alone) {
            (Some(left), _) => (left, FREE_REORG),
            (_, Some(left)) => (left.min(delay), delay),
            _ => (1, 2),
        };
        // Der alte Kanal schließt, sobald über den neuen auch etwas ankommen kann, spätestens nach der Zeit in `swap`.
        let latest = |born: u64| (born + 3 * FREE_REORG + 2).saturating_sub(self.height);
        let mut span = match new {
            Some(left) if has_old => [left + 2, latest(live().filter(|e| e.is_pocket() && !e.funded && e.born > 0).map(|e| e.born).max().unwrap_or(self.height + 1))],
            _ => [left, left],
        };
        if let Some(o) = order {
            let born = |i: usize| root(i).born;
            let of = |fresh: bool| (0..self.entries.len()).filter(|i| self.entries[*i].is_open() && (born(*i) > o.since) == fresh).map(|i| self.entries[i].sides()[0]).sum::<u64>();
            let (fresh, old) = (of(true), of(false));
            inside = match (old, o.down) {
                (0, _) => fresh,
                (_, true) => old.saturating_sub(o.step),
                (_, false) => old,
            };
            (moving, down) = (o.step, o.down);
            let plan = self.pocket.plan.unwrap_or_default().amount;
            // Die Reserve beim zweiten Vermittler kommt erst nach dem großen Teil.
            let places = self.entries.iter().filter(|e| e.is_pocket() && (!e.funded || e.born > o.since)).count();
            let reserve = if places < 2 { targets(plan, self.pocket.hosts.as_ref().map_or(0, Vec::len))[1] } else { 0 };
            after = if fresh > 0 { fresh + opening + reserve } else { plan };
            if fresh > 0 && new.is_none() {
                let born = live().filter(|e| e.is_pocket() && e.funded).map(|e| e.born).max().unwrap_or(self.height);
                span = if has_old { [2, latest(born)] } else { [1, 2] };
            } else if new.is_none() {
                span = [FREE_REORG + 2, if has_old { 3 * FREE_REORG + 3 } else { FREE_REORG + 2 }];
            }
            // Am Ende schließt noch der alte Kanal.
            (left, whole) = if fresh > 0 { (0, FREE_REORG) } else { (new.unwrap_or(FREE_REORG), FREE_REORG) };
        }
        if moving == 0 {
            (left, whole) = (0, 0);
        }
        let away = live().filter_map(|e| e.away.filter(|_| e.print.is_some() && e.is_live())).min();
        let note = match () {
            () if self.pocket.failed => "failed",
            () if self.pocket.next.is_some_and(|n| n.dropped) => "dropped",
            () if self.direct.aged => "copy",
            () if self.pocket.leaving.is_some() => "-",
            () if !self.pocket.hushed && away.is_some_and(|since| self.height >= since + delay) && !live().any(Entry::is_ready) => "away",
            () if order.is_some() => "-",
            () if self.pocket.plan.is_none() && self.entries.iter().any(Entry::is_pocket) => "manual",
            () if !self.pocket.hushed && inside > LIMIT && moving == 0 => "much",
            () => "-",
        };
        let auto = u8::from(self.pocket.plan.is_some_and(|p| p.auto));
        // Alles soll hinaus: Die Anzeige wartet nicht, bis der erste Kanal wirklich schließt.
        if self.pocket.leaving.is_some() && inside > 0 {
            (moving, inside, after, down) = (moving + inside, 0, 0, true);
        }
        let next = self.waiting();
        if let Some(n) = next {
            // Auch er zählt vom Klick an. Zwischen den beiden Aufträgen sieht es schon aus, als liefe er.
            if moving == 0 {
                (after, moving, down, left, whole, span) = (inside, n.amount, n.down, FREE_REORG, FREE_REORG, [0, 0]);
                if down {
                    moving = moving.min(inside);
                    inside -= moving;
                }
            }
            after = if n.down { after.saturating_sub(n.amount) } else { after + n.amount };
            span = [span[0] + TURN[0], span[1] + TURN[1]];
        }
        let mut text = format!("{inside} {moving} {} {left} {whole} {auto} {note}", if down { "down" } else { "up" });
        if moving > 0 {
            let soonest = span[0].max(1);
            text += &format!("\nafter {after} {soonest} {}", span[1].max(soonest));
        }
        if let Some(n) = next {
            text += &format!("\nnext {} {}", n.amount, if n.down { "down" } else { "up" });
        }
        text
    }

    /// Schließt alles gemeinsam, was gerade geht, und sagt, wie viel dadurch frei wird. Läuft ein Auftrag, nichts: Sonst
    /// ginge der alte Kanal zu, bevor der neue da ist, und das meiste läge schon im neuen.
    pub(super) fn collect(&mut self) -> Reply {
        if self.waiting().is_some() || self.pocket.plan.is_some_and(|p| p.order.is_some()) {
            return Ok("0".into());
        }
        self.pocket.hold = Some(Instant::now() + HOLD);
        let ready: Vec<_> = self.entries.iter().filter(|e| e.is_ready() && e.sides()[0] > 0).map(|e| (e.secret, e.sides()[0])).collect();
        self.pocket.ending.extend(ready.iter().map(|(secret, _)| *secret));
        Ok(ready.iter().map(|(_, own)| own).sum::<u64>().to_string())
    }

    /// Alles zurück auf die Kette, notfalls ohne den Vermittler.
    pub(super) fn turn_off(&mut self) -> Result<Reply, String> {
        self.set_plan(Plan::default())?;
        self.set_next(None)?;
        self.pocket = Pocket { leaving: Some(Instant::now()), plan: self.pocket.plan, ..Pocket::default() };
        self.seeking.retain(|s| s.amount.is_none());
        Ok(Ok(String::new()))
    }

    /// Ist nach `turn_off` alles ausgezahlt?
    pub(super) fn is_settled(&self) -> bool {
        self.teams.is_empty() && self.entries.iter().all(|e| e.closed || e.gone || !e.channel.as_ref().is_some_and(Channel::is_started))
    }

    pub(super) fn tend_pocket(&mut self) -> Fatal {
        if let Some(since) = self.pocket.leaving {
            return self.empty_pocket(since);
        }
        self.start_next()?;
        self.end_channels()?;
        self.move_up()?;
        self.close_orphans()?;
        self.settle_quiet()?;
        let Some(hosts) = self.pocket.hosts.clone() else { return Ok(()) };
        self.leave_absent()?;
        self.change_host(&hosts)?;
        let busy = self.seeking.iter().any(|s| s.amount.is_some() || s.misses < MISSES) || self.entries.iter().any(|e| e.is_lost() || e.is_prepared());
        if busy || self.height == 0 || self.pocket.tended == self.height || self.pocket.hold.is_some_and(|t| t > Instant::now()) {
            return Ok(());
        }
        let own: Vec<_> = (0..self.entries.len()).filter(|i| self.entries[*i].is_pocket()).collect();
        if own.iter().any(|i| !self.entries[*i].funded) {
            return Ok(());
        }
        self.pocket.tended = self.height;
        let mut groups: BTreeMap<Bytes32, Vec<usize>> = BTreeMap::new();
        own.iter().for_each(|i| groups.entry(self.entries[*i].print.expect("eben geprüft")).or_default().push(*i));
        let (mut places, mut is_changing) = (vec![], false);
        for (print, own) in groups {
            is_changing |= own.len() > 1;
            places.extend(self.swap(print, &own));
        }
        self.grow(&mut places)?;
        // Eins nach dem anderen: Erst wenn der alte Kanal zu ist, kommt der nächste dran.
        let plan = self.pocket.plan.unwrap_or_default();
        match plan.order {
            _ if is_changing => Ok(()),
            Some(order) => self.fulfil_order(&hosts, places, plan.amount, order),
            None if plan.auto => self.fill(&hosts, &places, plan.amount),
            None => Ok(()),
        }
    }

    /// Ein Schritt weiter mit dem Auftrag. Neue Kanäle entstehen einer nach dem anderen, den alten beim selben
    /// Vermittler schließt `swap`.
    fn fulfil_order(&mut self, hosts: &[String], places: Vec<Place>, amount: u64, order: Order) -> Fatal {
        let Ok(funds) = self.signer().coins("funds") else { return Ok(()) };
        let free: u64 = funds.coins.iter().filter(|(_, u)| is_mature(&funds, u)).map(|(_, u)| u.output.amount).sum();
        let prints: Vec<_> = hosts.iter().filter_map(|h| Some((host::read(self.params, h)?.1, h))).collect();
        let (fresh, mut old): (Vec<_>, Vec<_>) = places.into_iter().partition(|p| p.born > order.since);
        old.sort_by_key(|p| std::cmp::Reverse(p.total));
        let ends = self.entries.iter().any(|e| e.channel.as_ref().is_some_and(Channel::is_started) && !e.closed && !e.gone && e.over.is_none() && e.funded && !e.is_open());
        let target = targets(amount, prints.len()).get(fresh.len()).copied().filter(|t| *t > 0);
        let usable = |(p, h): &&(Bytes32, &String)| !self.is_unread(h) && !self.is_silent(p) && fresh.iter().all(|f| f.print != *p);
        let same = prints.iter().filter(usable).find(|(p, _)| old.iter().any(|o| o.print == *p));
        let host = same.or_else(|| prints.iter().filter(usable).find(|_| true)).map(|(_, code)| code.to_string());
        // Meldet sich keiner, bleibt alles, wie es war. Fehlt nur die Reserve, geht es auch so.
        let (Some(target), Some(host)) = (target, host) else {
            let failed = target.is_some() && fresh.is_empty();
            if !failed && !old.is_empty() {
                self.end_places(&old);
            } else if failed || !ends {
                return self.end_order(failed);
            }
            return Ok(());
        };
        let most = free.saturating_sub(SPARE);
        let amount = if target <= most {
            target
        } else if !old.is_empty() {
            self.end_places(&old);
            return Ok(());
        } else if ends {
            return Ok(());
        } else {
            most
        };
        if amount < MIN_FILL {
            return self.end_order(false);
        }
        // Ist gerade viel los, warten wir lieber: Mehr als ein Hundertstel soll es nie kosten.
        if fee_at(funds.rate, USUAL, 1, 2) <= amount / 100
            && let Err(why) = self.look_for(&host, amount)
        {
            self.said.push(format!("Fehler: {why}"));
        }
        Ok(())
    }

    /// Schließt alles, was bei diesen Vermittlern offen ist.
    fn end_places(&mut self, places: &[Place]) {
        let gone = |e: &&Entry| e.is_open() && places.iter().any(|p| self.entries.iter().any(|r| r.print == Some(p.print) && r.is_pocket() && Self::kin(&r.secret).contains(&e.secret)));
        let ending: Vec<_> = self.entries.iter().filter(gone).map(|e| e.secret).collect();
        self.pocket.ending.extend(ending);
    }

    /// Gibt es bei einem Vermittler zwei, schließt der alte, sobald der neue ihn ganz ersetzt.
    fn swap(&mut self, print: Bytes32, own: &[usize]) -> Option<Place> {
        let newest = *own.iter().max_by_key(|i| self.entries[**i].born)?;
        // Alle Kanäle zurück, die zu diesem gehören. Meist einer, beim Vergrößern kurz zwei.
        let back = |run: &Self, i: usize| {
            let kin = Self::kin(&run.entries[i].secret).split_off(1);
            (0..run.entries.len()).filter(|j| kin.contains(&run.entries[*j].secret) && run.entries[*j].is_open()).collect::<Vec<_>>()
        };
        let (born, second) = (self.entries[newest].born, back(self, newest));
        // Erst wenn man über das neue auch empfangen kann. Hat der Vermittler dafür kein
        // Geld, warten wir nicht ewig.
        if own.len() > 1 && (!second.is_empty() || self.height > born + 3 * FREE_REORG) {
            let old: Vec<_> = own.iter().filter(|i| **i != newest).flat_map(|i| [vec![*i], back(self, *i)].concat()).collect();
            self.pocket.ending.extend(old.iter().map(|i| self.entries[*i].secret));
        }
        let sides: Vec<_> = [newest].iter().chain(&second).map(|i| self.entries[*i].sides()).collect();
        let most = |side: usize| sides.iter().map(|s| s[side]).max().unwrap_or(0);
        let total = self.entries[newest].channel.as_ref().map_or(0, Channel::total);
        let away = self.entries[newest].away;
        Some(Place { grows: false, last: second.into_iter().max_by_key(|i| self.entries[*i].born), away, print, best: most(0), mine: sides.iter().map(|s| s[0]).sum(), room: most(1), total, born })
    }

    /// Ist für diesen Kanal schon ein neuer offen? Dann schließt er gleich, und bezahlt wird lieber aus dem neuen. Sonst
    /// bliebe Marble Run stehen, und die Zahlung fehlte am Ende im Tresor.
    pub(super) fn is_replaced(&self, i: usize) -> bool {
        let root = &self.entries[self.root_of(i).unwrap_or(i)];
        let Some(print) = root.print else { return false };
        // Bei einem Auftrag ersetzt auch ein Kanal zu einem anderen Vermittler den alten.
        let since = self.pocket.plan.and_then(|p| p.order).map_or(u64::MAX, |o| o.since);
        let replaces = |e: &Entry| e.born > root.born && (e.print == Some(print) || root.born <= since && e.born > since);
        self.entries.iter().any(|e| e.is_pocket() && e.is_open() && replaces(e))
    }

    /// Kam so viel an, dass kaum noch etwas passt? Dann bitten wir um einen größeren Platz, statt
    /// alles über die Kette zu tauschen. Ist er da, zieht der alte dorthin um. So wächst ein Laden mit
    /// seinem Umsatz, und sein Geld bleibt sofort verfügbar.
    fn grow(&mut self, places: &mut [Place]) -> Fatal {
        let all = places.iter().map(|p| p.mine).sum::<u64>() + self.free_money().unwrap_or(0);
        for p in places.iter_mut() {
            let Some(last) = p.last.filter(|i| self.entries[*i].is_guest()) else { continue };
            let [mine, theirs] = self.entries[last].sides();
            // Zu viel soll nicht sofort verfügbar sein: Der Schlüssel dafür liegt auf dem Gerät.
            if theirs >= mine / 4 || p.mine > GROW.min(all / 2).max(FILL) {
                continue;
            }
            self.ask_room(last)?;
            let next = self.entries[last].next;
            p.grows = self.entries.iter().any(|e| e.secret == next && self.height <= e.alive + ROOM_FOR);
        }
        Ok(())
    }

    /// Ist ein größerer Platz da, zieht der alte dorthin um, am besten bevor die nächste Zahlung ihn
    /// füllt. Passt es gerade nicht, bleibt er einfach stehen: Auch dieses Geld ist sofort verfügbar.
    fn move_up(&mut self) -> Fatal {
        for i in 0..self.entries.len() {
            let next = self.entries[i].next;
            let is_old = |run: &Self| run.entries[i].is_guest() && run.entries[i].is_ready() && run.entries.iter().any(|e| e.secret == next && e.is_guest() && e.is_open());
            if is_old(self) && self.can_move(i) {
                self.move_out(i)?;
            }
        }
        Ok(())
    }

    /// Schließt, was wir nicht mehr brauchen, in der richtigen Reihenfolge: erst die Plätze in
    /// Gruppen, denn die ziehen am liebsten in einen Kanal um, der noch offen ist.
    fn end_channels(&mut self) -> Fatal {
        let mut ending = std::mem::take(&mut self.pocket.ending);
        ending.sort();
        ending.dedup();
        ending.retain(|s| self.entries.iter().any(|e| e.secret == *s && (e.is_open() || e.is_moving())));
        for guest in [true, false] {
            for secret in &ending {
                let Some(i) = self.entries.iter().position(|e| e.secret == *secret && e.is_guest() == guest) else { continue };
                if guest {
                    self.retire(i)?;
                    continue;
                }
                let kin = Self::kin(secret);
                let first = |e: &&Entry| e.is_guest() && kin.contains(&e.secret) && ending.contains(&e.secret);
                if !self.entries.iter().filter(first).any(|e| e.is_moving() || e.is_open() && !e.is_closing()) {
                    self.entries[i].wish_to_close();
                }
            }
        }
        self.pocket.ending.extend(ending);
        Ok(())
    }

    /// Lädt von selbst nach: beim ersten Vermittler den großen Teil und beim zweiten die Reserve.
    fn fill(&mut self, hosts: &[String], places: &[Place], amount: u64) -> Fatal {
        // Ohne Antwort der Node eben beim nächsten Block.
        let Ok(funds) = self.signer().coins("funds") else { return Ok(()) };
        let free: u64 = funds.coins.iter().filter(|(_, u)| is_mature(&funds, u)).map(|(_, u)| u.output.amount).sum();
        self.pocket.missed.retain(|print, (_, since)| since.elapsed() < AGAIN || places.iter().any(|p| p.print == *print));
        let prints: Vec<_> = hosts.iter().filter_map(|h| Some((host::read(self.params, h)?.1, h))).collect();
        let mut here: Vec<_> = places.iter().filter(|p| !self.is_away(p, ABSENT)).collect();
        here.sort_by_key(|p| std::cmp::Reverse(p.total));
        for (n, target) in targets(amount, prints.len()).into_iter().enumerate().filter(|(_, t)| *t > 0) {
            let (amount, print) = match here.get(n) {
                // Jeder Tausch kostet Gebühren.
                Some(p) if p.grows || self.height < p.born + PAUSE => continue,
                Some(p) => (refill(target, [p.best, p.mine, p.room], free), Some(p.print)),
                None => (refill(target, [0; 3], free), None),
            };
            // Ist gerade viel los, warten wir lieber: Mehr als ein Hundertstel soll es nie kosten.
            let Some(amount) = amount.filter(|a| fee_at(funds.rate, USUAL, 1, 2) <= a / 100) else { continue };
            // Am liebsten dort, wo der alte ist. Sonst bei einem, bei dem wir noch nichts haben.
            let usable = |(p, h): &&(Bytes32, &String)| !self.is_unread(h) && !self.is_silent(p);
            let fresh = |(p, _): &&(Bytes32, &String)| places.iter().all(|place| place.print != *p);
            let same = prints.iter().filter(usable).find(|(p, _)| Some(*p) == print);
            let Some((_, code)) = same.or_else(|| prints.iter().filter(usable).find(fresh)) else { continue };
            if let Err(why) = self.look_for(code, amount) {
                self.said.push(format!("Fehler: {why}"));
            }
            break;
        }
        Ok(())
    }

    /// Ein Vermittler ging nicht ran.
    pub(super) fn missed(&mut self, print: Bytes32) {
        let (count, _) = self.pocket.missed.entry(print).and_modify(|(n, _)| *n += 1).or_insert((1, Instant::now()));
        if *count < MISSES || self.height == 0 {
            return;
        }
        let height = self.height;
        let new: Vec<_> = (0..self.entries.len()).filter(|i| self.entries[*i].print == Some(print) && self.entries[*i].away.is_none()).collect();
        for i in new {
            self.entries[i].away = Some(height);
            // Ging das nicht, beginnt die Zeit beim nächsten Start eben von vorn.
            let _ = self.save(i);
        }
    }

    /// Er ist wieder da.
    pub(super) fn answered(&mut self, i: usize) -> Fatal {
        let Some(print) = self.entries[i].print else { return Ok(()) };
        self.pocket.missed.remove(&print);
        if self.entries[i].away.take().is_some() { self.save(i) } else { Ok(()) }
    }

    fn is_silent(&self, print: &Bytes32) -> bool {
        self.pocket.missed.get(print).is_some_and(|(n, _)| *n >= MISSES)
    }

    fn is_away(&self, place: &Place, blocks: u64) -> bool {
        self.is_silent(&place.print) && place.away.is_some_and(|since| self.height >= since + blocks)
    }

    /// Meldet sich ein Vermittler so lange nicht, wie die Auszahlung ohne ihn dauert, holen wir
    /// unser Geld dort weg. Aber nur, wenn ein anderer da ist: Sonst liegt es vielleicht an uns.
    fn leave_absent(&mut self) -> Fatal {
        let delay = u64::from(self.params.channel_delay);
        let late = |e: &Entry| e.is_pocket() && e.link.is_none() && e.away.is_some_and(|since| self.height > since + delay);
        let gone: Vec<_> = self.entries.iter().filter(|e| late(e) && e.print.is_some_and(|p| self.is_silent(&p))).map(|e| e.secret).collect();
        if gone.is_empty() || !self.entries.iter().any(|e| e.is_pocket() && e.is_ready()) {
            return Ok(());
        }
        for i in 0..self.entries.len() {
            let e = &mut self.entries[i];
            if e.is_live() && e.funded && gone.iter().any(|s| Self::kin(s).contains(&e.secret)) {
                e.leaving = true;
                self.save(i)?;
                let _ = self.leave(i);
                self.said.push(format!("Kanal {}: Der Vermittler meldet sich nicht mehr, dein Geld kommt ohne ihn zurück", self.entries[i].name()));
            }
        }
        Ok(())
    }

    /// Meldet sich ein Vermittler nicht, ist der nächste dran.
    fn change_host(&mut self, hosts: &[String]) -> Fatal {
        let ordered = self.pocket.plan.is_some_and(|p| p.order.is_some());
        let Some(at) = self.seeking.iter().position(|s| s.amount.is_some() && s.misses >= MISSES).filter(|_| hosts.len() > 1 || ordered) else { return Ok(()) };
        if self.seeking[at].search {
            self.seeking[at].amount = None;
        } else {
            self.seeking.remove(at);
        }
        self.pocket.tended = 0;
        Ok(())
    }

    /// Als Vermittler: Wer sich 30 Tage nicht meldet, dessen Geld zahlen wir auf seine Adresse aus. Vielleicht hat er
    /// sein Gerät verloren, und wer weiß, ob es uns gibt, wenn er seine 24 Wörter wieder findet.
    fn settle_quiet(&mut self) -> Fatal {
        // Ohne den neuesten Block wissen wir nicht, wie lange wir selbst weg waren.
        if !self.hosting || self.is_stale() || std::mem::replace(&mut self.pocket.checked, self.height) == self.height {
            return Ok(());
        }
        let delay = u64::from(self.params.channel_delay);
        let (soon, height) = ((delay / SOON).max(1), self.height);
        for i in 0..self.entries.len() {
            let e = &self.entries[i];
            if !e.met || e.print.is_some() || !e.is_open() {
                continue;
            }
            let (here, away, idle) = (e.link.is_some(), e.away, e.idle);
            if here {
                if idle.is_some() || away.is_some() {
                    let e = &mut self.entries[i];
                    (e.idle, e.away) = (None, None);
                    if away.is_some() {
                        self.save(i)?;
                    }
                }
                continue;
            }
            // Auch nach einem Neustart bekommt jeder erst Zeit, sich zu melden.
            let Some(since) = idle else {
                self.entries[i].idle = Some(height);
                continue;
            };
            if height < since + soon {
                continue;
            }
            match away {
                None => self.entries[i].away = Some(since),
                // Waren wir selbst lange weg, zählt das nicht: Einen Tag muss er auch jetzt noch fehlen.
                Some(away) if height >= away + QUIET * delay && height >= since + delay / 3 => {
                    self.entries[i].leaving = true;
                    self.said.push(format!("Kanal {}: Der Kunde meldet sich lange nicht mehr, sein Geld geht an seine Adresse", self.entries[i].name()));
                }
                Some(_) => continue,
            }
            self.save(i)?;
            if self.entries[i].leaving {
                // Geht es jetzt nicht, versucht es `watch` mit jedem Block wieder.
                let _ = self.leave(i);
            }
        }
        Ok(())
    }

    /// Als Vermittler: Hat der Kunde seinen Kanal geschlossen, holen wir unser Geld aus dem
    /// zweiten zurück, statt es dort liegen zu lassen.
    fn close_orphans(&mut self) -> Fatal {
        if !self.hosting {
            return Ok(());
        }
        let late = 2 * u64::from(self.params.channel_delay);
        let roots = self.roots();
        for (i, root) in roots.into_iter().enumerate() {
            let is_open = self.entries[i].is_open();
            if !is_open || !root.is_some_and(|p| self.entries[p].spent || self.entries[p].closed) {
                continue;
            }
            if self.entries[i].seat.is_none() {
                if self.entries[i].is_ready() {
                    self.entries[i].wish_to_close();
                }
            } else if self.height > self.entries[i].born + late {
                // Einen Platz in einer Gruppe räumt sonst der Code des Kunden. Kam der so lange
                // nicht, gehen wir den teuren Weg.
                self.entries[i].leaving = true;
                self.save(i)?;
            }
        }
        Ok(())
    }

    fn empty_pocket(&mut self, since: Instant) -> Fatal {
        self.pocket.ending = self.entries.iter().filter(|e| e.is_open()).map(|e| e.secret).collect();
        self.end_channels()?;
        for i in 0..self.entries.len() {
            let e = &mut self.entries[i];
            // Gemeinsam geschlossen fehlt nur noch der Block. Sonst geht es nach einer Weile allein.
            let agreed = e.channel.as_ref().is_none_or(|c| !c.is_started() || c.finished().is_some());
            if since.elapsed() < PATIENCE || agreed || !e.funded || e.spent || e.closed || e.leaving {
                continue;
            }
            e.leaving = true;
            self.save(i)?;
            // Geht es jetzt nicht, versucht es `watch` mit jedem Block wieder.
            let _ = self.leave(i);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wie `refill` bei einem einzigen Vermittler.
    fn alone(target: u64, [best, mine, room]: [u64; 3], free: u64) -> Option<u64> {
        refill(targets(target, 1)[0], [best, mine, room], free)
    }

    #[test]
    fn it_reloads_what_was_ordered_last() {
        let ten = 10 * COIN;
        // Frisch gefüllt ist es weder leer noch voll, auch wenn der Vermittler nichts beilegt.
        for target in [LEAST, ten, LIMIT] {
            assert_eq!(alone(target, [target, target, 0], 1_000 * COIN), None, "{target}");
        }
        assert_eq!(alone(ten, [COIN, COIN, 9 * COIN], 1_000 * COIN), Some(ten), "fast leer");
        assert_eq!(alone(ten, [ten, ten + 2 * COIN, 0], 1_000 * COIN), Some(ten), "nichts passt mehr hinein");
        assert_eq!(alone(ten, [ten, ten + 2 * COIN, 2 * COIN], 1_000 * COIN), None);
        assert_eq!(alone(ten, [0, 0, ten], 4 * COIN), Some(4 * COIN - SPARE), "so viel wie da ist");
        assert_eq!(alone(ten, [0, 0, ten], MIN_FILL), None, "zu wenig Geld im Tresor");
    }

    #[test]
    fn two_hosts_share_what_one_had() {
        for amount in [COIN, 9 * COIN + 7, LIMIT] {
            let [main, reserve] = targets(amount, 2);
            assert_eq!((main + reserve, reserve), (amount, amount / RESERVE));
            assert_eq!(targets(amount, 1), [amount, 0]);
        }
        assert_eq!(targets(LIMIT, 7), [FILL, FILL / 4]);
        // Für zwei zu wenig: Dann bleibt alles bei einem.
        assert_eq!(targets(COIN / 4, 2), [COIN / 4, 0]);
        // Fällt der große weg, trägt die Reserve nicht mehr allein, sondern wird aufgefüllt.
        let [main, reserve] = targets(LIMIT, 2);
        assert_eq!(refill(main, [reserve; 3], 80 * COIN), Some(main));
        assert_eq!(refill(reserve, [reserve; 3], 80 * COIN), None);
    }

    #[test]
    fn a_plan_survives_and_belongs_to_one_wallet() {
        let wallet = |n: u8| crate::wallet::Wallet::from_seed(&[n; 32]);
        let plan = Plan { amount: 7, auto: true, order: Some(Order { since: 3, step: 5, down: true }) };
        let data = [HEADER, &seal::close(&wallet(1), PLAN, &plan.encode()).unwrap()].concat();
        let read = Plan::read(&wallet(1), &data).unwrap();
        let o = read.order.unwrap();
        assert_eq!((read.amount, read.auto, o.since, o.step, o.down), (7, true, 3, 5, true));
        assert!(Plan::read(&wallet(2), &data).is_none());
    }
}
