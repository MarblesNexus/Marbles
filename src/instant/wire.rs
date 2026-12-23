//! Alle angemeldeten Leitungen, von wenigen Threads bedient.
//!
//! Früher hatte jede Leitung zwei eigene, und bei ein paar tausend Kunden ging einem Server der Speicher aus. Jetzt
//! sagt das System, wo etwas ankam oder wieder Platz zum Senden ist. Wer nichts tut, kostet fast nichts.
//!
//! Kein Thread hier darf auf jemanden warten, sonst stehen alle anderen Leitungen still. Ist die Schlange der Wallet
//! voll, bleibt die Nachricht deshalb liegen, und von dieser Leitung lesen wir nichts mehr, bis sie uns weckt.

use super::link::{Half, LAST_WORDS, Link, MAX_FRAME, MAX_WAITING, SILENCE, STUCK, start};
use super::post::{Offered, Sender};
use super::{Event, Packet};
use mio::net::TcpStream;
use mio::{Events, Interest, Poll, Token, Waker};
use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Mehr Threads als so viele bringen nichts: Entschlüsseln geht schneller als Unterschreiben.
const MAX_HUBS: usize = 4;
/// So viel liest eine Leitung höchstens am Stück, dann sind die anderen dran.
const TURN: usize = 64 * 1024;
/// So oft sehen wir nach, wessen Zeit um ist.
const SWEEP: Duration = Duration::from_millis(500);
const WAKE: Token = Token(usize::MAX);

static NUMBER: AtomicU64 = AtomicU64::new(1);
static HUBS: Mutex<Vec<Arc<Hub>>> = Mutex::new(Vec::new());

/// Ein Thread, der viele Leitungen bedient.
struct Hub {
    waker: Waker,
    /// Schon geweckt? Dann reicht das.
    awake: AtomicBool,
    orders: Mutex<Vec<Order>>,
}

enum Order {
    New(Box<Line>),
    /// Hier gibt es etwas zu senden, oder jemand hat aufgelegt.
    Look(usize),
    /// Die Wallet hat wieder Platz.
    Retry(usize),
}

impl Hub {
    /// Der Thread für diese Leitung. Erst wenn sie gebraucht werden, starten sie.
    fn of(number: u64) -> io::Result<Arc<Hub>> {
        let mut hubs = HUBS.lock().expect("kein Absturz");
        let most = std::thread::available_parallelism().map_or(1, usize::from).clamp(1, MAX_HUBS);
        if hubs.len() < most {
            match Hub::launch() {
                Ok(hub) => hubs.push(hub),
                Err(e) if hubs.is_empty() => return Err(e),
                Err(_) => {}
            }
        }
        Ok(hubs[number as usize % hubs.len()].clone())
    }

    fn launch() -> io::Result<Arc<Hub>> {
        let poll = Poll::new()?;
        let hub = Arc::new(Hub { waker: Waker::new(poll.registry(), WAKE)?, awake: AtomicBool::new(false), orders: Mutex::default() });
        let own = hub.clone();
        start(move || Desk::new(poll, own).serve())?;
        Ok(hub)
    }

    fn tell(&self, order: Order) {
        self.orders.lock().expect("kein Absturz").push(order);
        if !self.awake.swap(true, Ordering::SeqCst) {
            let _ = self.waker.wake();
        }
    }
}

/// Was auf den Versand wartet. Gehört der Wallet und dem Thread gemeinsam.
pub(super) struct Outbox {
    number: usize,
    hub: Arc<Hub>,
    waiting: Mutex<Waiting>,
    gone: Condvar,
}

#[derive(Default)]
struct Waiting {
    packets: VecDeque<Packet>,
    /// Weiß der Thread schon, dass hier etwas liegt?
    noted: bool,
    /// Wir haben aufgelegt. Was wartet, geht noch hinaus.
    over: bool,
    /// Die Leitung gibt es nicht mehr.
    gone: bool,
}

enum Next {
    Packet(Packet),
    Nothing,
    Over,
}

impl Outbox {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().expect("kein Absturz")
    }

    /// `false`: Der andere holt nichts mehr ab, oder die Leitung ist weg.
    pub(super) fn push(&self, packet: Packet) -> bool {
        let mut waiting = self.lock();
        if waiting.gone || waiting.packets.len() >= MAX_WAITING {
            return false;
        }
        waiting.packets.push_back(packet);
        let noted = std::mem::replace(&mut waiting.noted, true);
        drop(waiting);
        if !noted {
            self.hub.tell(Order::Look(self.number));
        }
        true
    }

    pub(super) fn hang_up(&self) {
        self.lock().over = true;
        self.hub.tell(Order::Look(self.number));
    }

    /// Wartet, bis alles hinaus und die Leitung zu ist.
    pub(super) fn wait(&self, until: Instant) {
        let mut waiting = self.lock();
        while !waiting.gone {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            waiting = self.gone.wait_timeout(waiting, left).expect("kein Absturz").0;
        }
    }

    fn next(&self) -> Next {
        let mut waiting = self.lock();
        match waiting.packets.pop_front() {
            Some(packet) => Next::Packet(packet),
            None if waiting.over => Next::Over,
            None => {
                waiting.noted = false;
                Next::Nothing
            }
        }
    }

    fn close(&self) {
        let mut waiting = self.lock();
        waiting.gone = true;
        waiting.packets.clear();
        self.gone.notify_all();
    }
}

/// Eine angemeldete Leitung, die noch niemand bedient.
pub(super) struct Wire {
    stream: std::net::TcpStream,
    out: Half,
    inward: Half,
    outbox: Arc<Outbox>,
}

/// Macht aus einer fertigen Anmeldung eine Leitung. Sie läuft erst mit `Wire::start`.
pub(super) fn link(door: super::Bytes32, stream: std::net::TcpStream, out: Half, inward: Half) -> io::Result<(Link, Wire)> {
    stream.set_nonblocking(true)?;
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let outbox = Arc::new(Outbox { number: number as usize, hub: Hub::of(number)?, waiting: Mutex::default(), gone: Condvar::new() });
    Ok((Link { number, door, outbox: outbox.clone() }, Wire { stream, out, inward, outbox }))
}

impl Wire {
    /// Ab jetzt landet alles, was ankommt, in `events`, und zuletzt `Lost`.
    pub(super) fn start(self, events: Sender) {
        let hub = self.outbox.hub.clone();
        let line = Line {
            stream: TcpStream::from_std(self.stream),
            out: self.out,
            inward: self.inward,
            outbox: self.outbox,
            events,
            raw: vec![],
            kept: VecDeque::new(),
            mute: false,
            closed: false,
            sending: vec![],
            sent: 0,
            until: None,
            last: None,
            heard: Instant::now(),
        };
        hub.tell(Order::New(Box::new(line)));
    }
}

struct Line {
    stream: TcpStream,
    out: Half,
    inward: Half,
    outbox: Arc<Outbox>,
    events: Sender,
    /// Angekommen, aber noch keine ganze Nachricht.
    raw: Vec<u8>,
    /// Dafür war in der Schlange der Wallet kein Platz.
    kept: VecDeque<Event>,
    /// Senden geht nicht mehr. Was schon ankam, lesen wir noch zu Ende.
    mute: bool,
    /// Zu. Die Wallet weiß es nur noch nicht.
    closed: bool,
    /// Die Nachricht im Versand, wie viel davon hinaus ist, und bis wann sie es ganz sein muss.
    sending: Vec<u8>,
    sent: usize,
    until: Option<Instant>,
    /// Nach dem Auflegen: bis dahin noch.
    last: Option<Instant>,
    /// Da kam zuletzt etwas an.
    heard: Instant,
}

/// Wie es nach dem Lesen steht.
enum Then {
    /// Alles gelesen.
    Wait,
    /// Da ist noch mehr.
    Again,
    /// Die Wallet kommt nicht nach.
    Full,
    Ended,
}

impl Line {
    /// Gibt weiter, was für die Wallet bereitliegt. `false`: gerade kein Platz.
    fn pass(&mut self) -> io::Result<bool> {
        while let Some(event) = self.kept.pop_front() {
            let (hub, n) = (self.outbox.hub.clone(), self.outbox.number);
            match self.events.offer(event, move || hub.tell(Order::Retry(n))) {
                Offered::Taken => {}
                Offered::Full(event) => {
                    self.kept.push_front(event);
                    return Ok(false);
                }
                Offered::Gone => return Err(ErrorKind::BrokenPipe.into()),
            }
        }
        Ok(true)
    }

    /// Gibt alle ganzen Nachrichten aus `raw` weiter. Eine verfälschte Länge fällt auf, weil dann der Inhalt nicht
    /// mehr stimmt.
    fn unpack(&mut self) -> io::Result<bool> {
        let (raw, mut at) = (std::mem::take(&mut self.raw), 0);
        let mut room = true;
        while let Some((len, rest)) = raw[at..].split_first_chunk::<4>().filter(|_| room) {
            let len = u32::from_le_bytes(*len) as usize;
            if len > MAX_FRAME {
                return Err(ErrorKind::InvalidData.into());
            }
            let Some(sealed) = rest.get(..len) else { break };
            let packet = self.inward.open(sealed)?;
            at += 4 + len;
            self.kept.push_back(Event::Packet(self.outbox.number as u64, packet));
            room = self.pass()?;
        }
        // Leer kostet eine untätige Leitung nichts.
        self.raw = if at == raw.len() { vec![] } else { raw[at..].to_vec() };
        Ok(room)
    }

    fn read(&mut self, buffer: &mut [u8]) -> io::Result<Then> {
        if !self.kept.is_empty() {
            self.heard = Instant::now();
            if !self.pass()? {
                return Ok(Then::Full);
            }
        }
        let mut left = TURN;
        loop {
            if !self.unpack()? {
                return Ok(Then::Full);
            }
            if left == 0 {
                return Ok(Then::Again);
            }
            let most = left.min(buffer.len());
            match self.stream.read(&mut buffer[..most]) {
                Ok(0) => return Ok(Then::Ended),
                Ok(n) => {
                    self.raw.extend(&buffer[..n]);
                    self.heard = Instant::now();
                    left -= n;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(Then::Wait),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Sendet, so viel gerade geht. `false`: Wir haben aufgelegt, und alles ist hinaus.
    fn write(&mut self) -> io::Result<bool> {
        loop {
            if self.sent == self.sending.len() {
                (self.sending, self.sent, self.until) = (vec![], 0, None);
                match self.outbox.next() {
                    Next::Packet(packet) => self.sending = self.out.seal(&packet)?,
                    Next::Nothing => return Ok(true),
                    Next::Over => return Ok(false),
                }
                self.until = Some(Instant::now() + STUCK);
            }
            match self.stream.write(&self.sending[self.sent..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => self.sent += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if self.outbox.lock().over {
                        self.last.get_or_insert_with(|| Instant::now() + LAST_WORDS);
                    }
                    return Ok(true);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn is_late(&self, now: Instant) -> bool {
        // Solange wir selbst nicht lesen, liegt die Stille nicht am anderen.
        let is_silent = self.kept.is_empty() && self.heard + SILENCE < now;
        !self.closed && (is_silent || self.until.is_some_and(|t| t < now) || self.last.is_some_and(|t| t < now))
    }
}

/// Der Thread und alles, was er im Blick hat.
struct Desk {
    poll: Poll,
    hub: Arc<Hub>,
    lines: HashMap<usize, Line>,
    /// Hier war noch nicht alles gelesen.
    again: Vec<usize>,
    buffer: Vec<u8>,
}

/// Bringt eine Leitung den Ablauf durcheinander, trifft es nur sie.
fn alone<T>(work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(ErrorKind::Other.into()))
}

impl Desk {
    fn new(poll: Poll, hub: Arc<Hub>) -> Self {
        Desk { poll, hub, lines: HashMap::new(), again: vec![], buffer: vec![0; TURN] }
    }

    fn serve(mut self) {
        let mut ready = Events::with_capacity(1024);
        let mut swept = Instant::now();
        loop {
            let wait = match self.lines.is_empty() {
                _ if !self.again.is_empty() => Some(Duration::ZERO),
                true => None,
                false => Some(SWEEP),
            };
            if let Err(e) = self.poll.poll(&mut ready, wait) {
                ready.clear();
                if e.kind() != ErrorKind::Interrupted {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            let (mut write, mut read) = (vec![], std::mem::take(&mut self.again));
            for event in ready.iter().filter(|e| e.token() != WAKE) {
                if event.is_writable() || event.is_error() {
                    write.push(event.token().0);
                }
                if event.is_readable() || event.is_read_closed() || event.is_error() {
                    read.push(event.token().0);
                }
            }
            // Erst abhaken, dann nachsehen: Was danach kommt, weckt uns wieder.
            self.hub.awake.store(false, Ordering::SeqCst);
            let orders = std::mem::take(&mut *self.hub.orders.lock().expect("kein Absturz"));
            for order in orders {
                match order {
                    Order::Look(n) => write.push(n),
                    Order::Retry(n) => self.retry(n),
                    Order::New(line) => {
                        let n = line.outbox.number;
                        self.add(n, *line);
                        // Was schon da ist, meldet das System vielleicht nicht noch einmal.
                        write.push(n);
                        read.push(n);
                    }
                }
            }
            [&mut write, &mut read].iter_mut().for_each(|list| {
                list.sort_unstable();
                list.dedup();
            });
            write.into_iter().for_each(|n| self.write(n));
            read.into_iter().for_each(|n| self.read(n));
            if swept.elapsed() >= SWEEP {
                swept = Instant::now();
                let late: Vec<_> = self.lines.iter().filter(|(_, l)| l.is_late(swept)).map(|(n, _)| *n).collect();
                late.into_iter().for_each(|n| self.end(n));
            }
        }
    }

    fn add(&mut self, n: usize, mut line: Line) {
        let added = self.poll.registry().register(&mut line.stream, Token(n), Interest::READABLE | Interest::WRITABLE);
        self.lines.insert(n, line);
        if added.is_err() {
            self.end(n);
        }
    }

    fn write(&mut self, n: usize) {
        let Some(line) = self.lines.get_mut(&n).filter(|l| !l.closed && !l.mute) else { return };
        if alone(|| line.write()).unwrap_or(false) {
            return;
        }
        // Damit endet auch das Lesen, sobald alles gelesen ist, was schon da war.
        let _ = line.stream.shutdown(Shutdown::Both);
        line.outbox.close();
        (line.mute, line.until, line.last) = (true, None, None);
        self.read(n);
    }

    fn read(&mut self, n: usize) {
        // Wartet sie auf Platz bei der Wallet, weckt die uns.
        let Some(line) = self.lines.get_mut(&n).filter(|l| !l.closed && l.kept.is_empty()) else { return };
        let then = alone(|| line.read(&mut self.buffer));
        self.settle(n, then);
    }

    fn settle(&mut self, n: usize, then: io::Result<Then>) {
        match then.unwrap_or(Then::Ended) {
            Then::Wait if self.lines.get(&n).is_some_and(|l| l.mute) => self.end(n),
            Then::Wait => {}
            Then::Again => self.again.push(n),
            Then::Full => {}
            Then::Ended => self.end(n),
        }
    }

    /// Vielleicht hat die Wallet jetzt Platz.
    fn retry(&mut self, n: usize) {
        let Some(line) = self.lines.get_mut(&n) else { return };
        if line.closed {
            if line.pass().unwrap_or(true) {
                self.lines.remove(&n);
            }
        } else {
            let then = alone(|| line.read(&mut self.buffer));
            self.settle(n, then);
        }
    }

    /// Schließt eine Leitung. Was noch ankam, erfährt die Wallet vorher.
    fn end(&mut self, n: usize) {
        let Some(line) = self.lines.get_mut(&n).filter(|l| !l.closed) else { return };
        let _ = line.stream.shutdown(Shutdown::Both);
        let _ = self.poll.registry().deregister(&mut line.stream);
        line.outbox.close();
        line.kept.push_back(Event::Lost(n as u64));
        line.closed = true;
        self.retry(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Hash;
    use std::net::TcpListener;
    use super::super::post::{Receiver, post};

    type Plain = std::net::TcpStream;

    fn pair() -> (Plain, Plain) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = Plain::connect(listener.local_addr().unwrap()).unwrap();
        (a, listener.accept().unwrap().0)
    }

    fn halves(calling: bool) -> (Half, Half) {
        let nonces = [&[1; 32], &[2; 32]];
        (Half::new(&[5; 32], nonces, calling), Half::new(&[5; 32], nonces, !calling))
    }

    /// Eine laufende Leitung. In die Schlange der Wallet passen nur `room` Ereignisse.
    fn run(stream: Plain, calling: bool, room: usize) -> (Link, Receiver) {
        let (events, inbox) = post(room);
        let (out, inward) = halves(calling);
        let (link, wire) = link([0; 32], stream, out, inward).unwrap();
        wire.start(events);
        (link, inbox)
    }

    fn numbered(n: u32) -> Packet {
        let mut hash = [0; 32];
        hash[..4].copy_from_slice(&n.to_le_bytes());
        Packet::Waits(Hash(hash))
    }

    fn next(inbox: &Receiver) -> Option<u32> {
        match inbox.recv_timeout(Duration::from_secs(20)).unwrap() {
            Event::Packet(_, Packet::Waits(hash)) => Some(u32::from_le_bytes(*hash.0.first_chunk().unwrap())),
            Event::Lost(_) => None,
            _ => panic!("unerwartet"),
        }
    }

    /// Auch wenn die Wallet viel langsamer liest, als Nachrichten kommen, fehlt keine, und alle sind in der
    /// richtigen Reihenfolge. Was vor dem Auflegen gesendet wurde, kommt noch an.
    #[test]
    fn nothing_is_lost_or_mixed_up_when_the_wallet_is_slow() {
        let count = 5_000;
        let lines: Vec<_> = (0..8)
            .map(|_| {
                let (a, b) = pair();
                let ((mut from, _own), (_to, inbox)) = (run(a, true, 1), run(b, false, 1));
                let sender = std::thread::spawn(move || {
                    for n in 0..count {
                        while from.send(&numbered(n)).is_err() {
                            assert!(!from.outbox.lock().gone, "darf nicht abreißen");
                            std::thread::sleep(Duration::from_micros(200));
                        }
                    }
                    // Hier legt er auf.
                });
                (sender, inbox, _to)
            })
            .collect();
        for (sender, inbox, _to) in lines {
            for n in 0..count {
                if n % 1_000 == 0 {
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(next(&inbox), Some(n));
            }
            assert_eq!(next(&inbox), None, "zuletzt das Ende");
            sender.join().unwrap();
        }
    }

    /// Nachrichten kommen in beliebigen Stücken an, und nach einer verfälschten ist Schluss.
    #[test]
    fn pieces_are_put_together_and_garbage_ends_the_line() {
        let (mut raw, b) = pair();
        raw.set_nodelay(true).unwrap();
        let (_to, inbox) = run(b, false, 8);
        let mut out = halves(true).0;
        let mut data = [numbered(1), Packet::Safe(vec![7; 14_000]), numbered(2)].iter().flat_map(|p| out.seal(p).unwrap()).collect::<Vec<_>>();
        for piece in [data.drain(..1).collect::<Vec<_>>(), data.drain(..5).collect(), data.drain(..60).collect(), data] {
            raw.write_all(&piece).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(next(&inbox), Some(1));
        assert!(matches!(inbox.recv_timeout(STUCK).unwrap(), Event::Packet(_, Packet::Safe(s)) if s.len() == 14_000));
        assert_eq!(next(&inbox), Some(2));
        let mut bad = out.seal(&numbered(3)).unwrap();
        bad[9] ^= 1;
        raw.write_all(&bad).unwrap();
        assert_eq!(next(&inbox), None);
        assert_eq!(raw.read(&mut [0; 9]).unwrap_or(0), 0, "aufgelegt");
    }

    /// Wer nie etwas abholt, bekommt bald nichts mehr, stört die anderen nicht und hält das Beenden nicht auf.
    #[test]
    fn a_deaf_line_disturbs_nobody() {
        let ((a, _deaf), (c, d)) = (pair(), pair());
        let ((mut to_deaf, _own), (mut from, _rest), (_to, inbox)) = (run(a, true, 1), run(c, true, 1), run(d, false, 1));
        let start = Instant::now();
        while to_deaf.send(&Packet::Safe(vec![7; 14_000])).is_ok() {
            assert!(start.elapsed() < Duration::from_secs(20), "die Schlange wird nie voll");
            std::thread::yield_now();
        }
        for n in 0..50 {
            from.send(&numbered(n)).unwrap();
            assert_eq!(next(&inbox), Some(n));
        }
        let start = Instant::now();
        from.send(&numbered(99)).unwrap();
        let ended = std::thread::spawn(move || Link::finish(vec![to_deaf, from]));
        assert_eq!((next(&inbox), next(&inbox)), (Some(99), None));
        ended.join().unwrap();
        assert!(start.elapsed() < LAST_WORDS + Duration::from_secs(2));
    }

    /// Verschwindet die Wallet, geht auch die Leitung zu.
    #[test]
    fn a_line_without_a_wallet_is_closed() {
        let (a, b) = pair();
        let ((mut from, _own), (_to, inbox)) = (run(a, true, 1), run(b, false, 1));
        drop(inbox);
        let start = Instant::now();
        while from.send(&Packet::Ping).is_ok() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
