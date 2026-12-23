//! Verschlüsselte Leitung zwischen zwei Wallets.
//!
//! Beide kennen das Geheimnis aus der Einladung und beweisen das mit der ersten Nachricht.
//! Die Schlüssel sind je Verbindung und Richtung neu, die Nachrichten durchgezählt: Nichts
//! lässt sich wiederholen, vertauschen oder zurückspielen. Weil nur gemeinsame Geheimnisse
//! und keine öffentlichen Schlüssel im Spiel sind, hilft ein Quantencomputer hier nicht.
//!
//! Grenze: Wer die Einladung später erbeutet, kann mitgeschnittene Verbindungen lesen.
//! Bezahlen kann er damit nicht, dafür braucht es den Schlüssel des Kanals.
//!
//! Zu einem öffentlichen Vermittler gibt es keine Einladung, nur den Fingerabdruck seines
//! Schlüssels. Beim ersten Anruf entsteht mit ML-KEM-768 (FIPS 203) ein gemeinsames
//! Geheimnis, danach läuft alles wie mit einer Einladung.

use super::post::Sender;
use super::wire::{self, Outbox, Wire};
use super::{Bytes32, Event, Packet};
use crate::crypto::tagged_hash;
use crate::dial::{Links, Target};
use crate::net::host;
use crate::wallet::Wallet;
use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit};
use fips203::ml_kem_768::{CT_LEN, CipherText, DecapsKey, EK_LEN, EncapsKey, KG};
use fips203::traits::{Decaps, Encaps, KeyGen, SerDes};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Mehr als zwei Unterschriften und ein Stand passen nie in eine Nachricht.
pub(super) const MAX_FRAME: usize = 24_000;
/// So lange darf die Anmeldung dauern, über Tor braucht sie eine Weile.
const GREETING: Duration = Duration::from_secs(20);
/// Alle 15 Sekunden kommt mindestens ein Ping.
pub(super) const SILENCE: Duration = Duration::from_secs(60);
/// So lange darf eine Nachricht im Versand hängen, auch wenn der andere jedes Byte einzeln holt.
pub(super) const STUCK: Duration = Duration::from_secs(10);
/// So lange versenden wir nach dem Auflegen noch, was schon wartet.
pub(super) const LAST_WORDS: Duration = Duration::from_secs(3);
/// So viele Nachrichten dürfen auf den Versand warten.
pub(super) const MAX_WAITING: usize = 64;
/// Gleichzeitige Anmeldungen von außen, und wie viele davon von einem Anschluss. Nach einem Neustart kommen alle
/// Kunden zugleich zurück, und nur solange sie sich anmelden, braucht jeder einen eigenen Thread.
const MAX_GREETINGS: usize = if cfg!(test) { 64 } else { 512 };
const MAX_FROM_ONE: usize = 4;

/// Wie `thread::spawn`, nur ohne Absturz, wenn der Rechner keine Threads mehr hergibt. Ein Vermittler mit
/// tausenden Kunden kommt an diese Grenze und soll dann nur den nächsten abweisen.
pub(super) fn start(work: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new().spawn(work)
}

/// Womit sich der Anrufer meldet: zeigt, welche Einladung er meint, nicht das Geheimnis.
pub fn door(secret: &Bytes32) -> Bytes32 {
    tagged_hash("marbles/link-door", &[secret]).0
}

/// So meldet sich, wer den Vermittler mit diesem Fingerabdruck noch nicht kennt.
pub(super) fn front_door(print: &Bytes32) -> Bytes32 {
    tagged_hash("marbles/host-door", &[print]).0
}

/// Schlüssel eines öffentlichen Vermittlers. Fremde kennen seinen Fingerabdruck.
pub struct HostKey {
    public: [u8; EK_LEN],
    secret: DecapsKey,
}

impl HostKey {
    pub fn new(wallet: &Wallet) -> Self {
        let [d, z] = wallet.host_seeds();
        let (public, secret) = KG::keygen_from_seed(*d, *z);
        HostKey { public: public.into_bytes(), secret }
    }

    pub fn print(&self) -> Bytes32 {
        fingerprint(&self.public)
    }
}

fn fingerprint(public: &[u8; EK_LEN]) -> Bytes32 {
    tagged_hash("marbles/host-key", &[public]).0
}

/// Geheimnis der Leitung aus dem Schlüsseltausch. Alles, was dabei hin- und herging, geht ein.
fn agree(shared: &Bytes32, print: &Bytes32, nonces: [&Bytes32; 2], sealed: &[u8; CT_LEN]) -> Bytes32 {
    tagged_hash("marbles/host-secret", &[shared, print, nonces[0], nonces[1], sealed]).0
}

/// Womit sich ein Anrufer ausweist.
#[derive(Clone, Copy)]
pub enum Pass {
    /// Geheimnis aus einer Einladung oder von früher.
    Known(Bytes32),
    /// Zum ersten Mal hier, mit dem Fingerabdruck des Vermittlers.
    Newcomer(Bytes32),
}

impl Pass {
    pub fn door(&self) -> Bytes32 {
        match self {
            Pass::Known(secret) => door(secret),
            Pass::Newcomer(print) => front_door(print),
        }
    }
}

/// Einladungen, für die wir Anrufe annehmen, und als Vermittler die Tür für Fremde.
#[derive(Clone, Default)]
pub struct Doors {
    known: Arc<Mutex<HashMap<Bytes32, Bytes32>>>,
    host: Option<Arc<HostKey>>,
}

impl Doors {
    pub fn new(host: Option<HostKey>) -> Self {
        Doors { host: host.map(Arc::new), ..Self::default() }
    }
    pub fn open(&self, secret: Bytes32) {
        self.known.lock().expect("kein Absturz").insert(door(&secret), secret);
    }
    pub fn close(&self, secret: &Bytes32) {
        self.known.lock().expect("kein Absturz").remove(&door(secret));
    }
    fn find(&self, door: &Bytes32) -> Option<Bytes32> {
        self.known.lock().expect("kein Absturz").get(door).copied()
    }
}

/// Eine Richtung der Leitung, verschlüsselt und durchgezählt.
pub(super) struct Half {
    cipher: ChaCha20Poly1305,
    count: u64,
}

impl Half {
    pub(super) fn new(secret: &Bytes32, nonces: [&Bytes32; 2], from_caller: bool) -> Self {
        let key = tagged_hash("marbles/link-key", &[secret, nonces[0], nonces[1], &[from_caller.into()]]);
        Half { cipher: ChaCha20Poly1305::new_from_slice(&key.0).expect("32 Bytes"), count: 0 }
    }

    fn nonce(&mut self) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[..8].copy_from_slice(&self.count.to_le_bytes());
        self.count += 1;
        nonce
    }

    /// Die Nachricht, wie sie hinausgeht: Länge und Inhalt.
    pub(super) fn seal(&mut self, packet: &Packet) -> io::Result<Vec<u8>> {
        let nonce = self.nonce();
        let sealed = self.cipher.encrypt(&nonce.into(), &packet.encode()[..]).map_err(|_| io::Error::other("Verschlüsselung fehlgeschlagen"))?;
        Ok([&(sealed.len() as u32).to_le_bytes(), &sealed[..]].concat())
    }

    /// Öffnet den Inhalt einer Nachricht, ohne die Länge.
    pub(super) fn open(&mut self, sealed: &[u8]) -> io::Result<Packet> {
        let nonce = self.nonce();
        let raw = self.cipher.decrypt(&nonce.into(), sealed).map_err(broken)?;
        Packet::decode(&raw).map_err(broken)
    }
}

/// Die Leitung während der Anmeldung. Danach übernimmt `wire`.
struct Pipe {
    stream: TcpStream,
    out: Half,
    inward: Half,
}

/// Liest bis zu einem Zeitpunkt, auch wenn die Bytes einzeln eintröpfeln.
fn fill(stream: &mut TcpStream, mut buffer: &mut [u8], until: Instant) -> io::Result<()> {
    while !buffer.is_empty() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => buffer = &mut buffer[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Wer sich gerade anmeldet, die Ältesten zuerst. Ist es voll, muss gehen, wer am längsten braucht: Sonst sperrte
/// jemand mit vielen schweigenden Verbindungen alle anderen aus, über Tor sogar ohne eigene Adressen.
#[derive(Default)]
struct Greetings {
    next: u64,
    guests: BTreeMap<u64, Guest>,
}

struct Guest {
    from: IpAddr,
    /// Hat eine Tür gezeigt, die nur ein Kunde kennt. Den schicken wir nicht weg.
    door: Option<Bytes32>,
    stream: TcpStream,
}

impl Greetings {
    fn enter(&mut self, from: IpAddr, stream: TcpStream) -> Option<u64> {
        // Über Tor kommen alle scheinbar vom eigenen Rechner.
        let is_tor = from.is_loopback();
        let same = self.guests.values().filter(|g| g.from == from).count();
        if !is_tor && same >= MAX_FROM_ONE {
            return None;
        }
        let crowded = is_tor && same >= MAX_GREETINGS / 2;
        if crowded || self.guests.len() >= MAX_GREETINGS {
            let slowest = self.guests.iter().find(|(_, g)| g.door.is_none() && (!crowded || g.from == from)).map(|(n, _)| *n)?;
            // Sein Thread merkt es beim Lesen und hört auf.
            let _ = self.guests.remove(&slowest)?.stream.shutdown(Shutdown::Both);
        }
        self.next += 1;
        self.guests.insert(self.next, Guest { from, door: None, stream });
        Some(self.next)
    }

    /// Mit einer Tür darf man nur wenige Plätze behalten, auch ein Kunde könnte trödeln.
    fn shows(&mut self, number: u64, door: Bytes32) {
        let same = self.guests.values().filter(|g| g.door == Some(door)).count();
        if let Some(guest) = self.guests.get_mut(&number).filter(|_| same < MAX_FROM_ONE) {
            guest.door = Some(door);
        }
    }

    fn leave(&mut self, number: u64) {
        self.guests.remove(&number);
    }
}

impl Pipe {
    fn new(stream: TcpStream, secret: &Bytes32, nonces: [&Bytes32; 2], calling: bool) -> Self {
        Pipe { stream, out: Half::new(secret, nonces, calling), inward: Half::new(secret, nonces, !calling) }
    }

    fn write(&mut self, packet: &Packet, time: Duration) -> io::Result<()> {
        let until = Instant::now() + time;
        let data = self.out.seal(packet)?;
        let mut rest = &data[..];
        while !rest.is_empty() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.stream.set_write_timeout(Some(left))?;
            match self.stream.write(rest) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn read(&mut self, until: Instant) -> io::Result<Packet> {
        let mut len = [0; 4];
        fill(&mut self.stream, &mut len, until)?;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_FRAME {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut sealed = vec![0; len];
        fill(&mut self.stream, &mut sealed, until)?;
        self.inward.open(&sealed)
    }
}

/// Fertig angemeldete Verbindung, zum Senden. Hinaus geht es im Hintergrund, siehe `wire`: Wer nichts abholt, hielte
/// sonst alle anderen auf.
pub struct Link {
    pub number: u64,
    pub door: Bytes32,
    pub(super) outbox: Arc<Outbox>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.outbox.hang_up();
    }
}

impl Link {
    /// Ist die Schlange voll, gilt die Leitung als abgerissen. Beim nächsten Verbinden gleichen
    /// sich beide wieder ab.
    pub fn send(&mut self, packet: &Packet) -> io::Result<()> {
        if let Some(bent) = bend(packet) {
            return if bent.into_iter().all(|p| self.outbox.push(p)) { Ok(()) } else { Err(io::ErrorKind::BrokenPipe.into()) };
        }
        if self.outbox.push(packet.clone()) { Ok(()) } else { Err(io::ErrorKind::BrokenPipe.into()) }
    }

    /// Legt überall auf und wartet kurz, bis alles hinausgegangen ist.
    pub fn finish(links: Vec<Link>) {
        let all: Vec<_> = links.iter().map(|l| l.outbox.clone()).collect();
        drop(links);
        let until = Instant::now() + LAST_WORDS + Duration::from_secs(1);
        all.iter().for_each(|o| o.wait(until));
    }
}

fn random() -> io::Result<Bytes32> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(bytes)
}

/// Eine fertig angemeldete Leitung. `new` ist das eben vereinbarte Geheimnis, wenn sich
/// beide noch nicht kannten.
struct Greeted {
    link: Link,
    wire: Wire,
    new: Option<Bytes32>,
}

fn broken<E>(_: E) -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// Ruft an. Kehrt erst zurück, wenn der andere das Geheimnis bewiesen hat.
fn call(stream: TcpStream, pass: Pass, time: Duration) -> io::Result<Greeted> {
    let until = Instant::now() + time;
    let (stream, secret, new, [ours, theirs]) = knock(stream, pass, time)?;
    prove(stream, secret, [&ours, &theirs], true, until).map(|(link, wire)| Greeted { link, wire, new })
}

/// Leitung, gemeinsames Geheimnis, dasselbe noch einmal, falls es neu ist, und die beiden Zufallszahlen.
type Knock = (TcpStream, Bytes32, Option<Bytes32>, [Bytes32; 2]);

/// Der Teil davor: Danach kennen beide ein Geheimnis, bewiesen ist es noch nicht.
fn knock(mut stream: TcpStream, pass: Pass, time: Duration) -> io::Result<Knock> {
    let until = prepare(&stream, time)?;
    let (ours, mut theirs) = (random()?, [0; 32]);
    stream.write_all(&[pass.door(), ours].concat())?;
    fill(&mut stream, &mut theirs, until)?;
    let nonces = [&ours, &theirs];
    let (secret, new) = match pass {
        Pass::Known(secret) => (secret, None),
        Pass::Newcomer(print) => {
            let mut public = [0; EK_LEN];
            fill(&mut stream, &mut public, until)?;
            // Ein Fremder in der Mitte hätte einen anderen Schlüssel.
            if fingerprint(&public) != print {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let (shared, sealed) = EncapsKey::try_from_bytes(public).and_then(|k| k.try_encaps()).map_err(broken)?;
            let sealed = sealed.into_bytes();
            stream.write_all(&sealed)?;
            let secret = agree(&shared.into_bytes(), &print, nonces, &sealed);
            (secret, Some(secret))
        }
    };
    Ok((stream, secret, new, [ours, theirs]))
}

/// Nimmt einen Anruf an.
/// `known` erfährt, wenn jemand die Tür eines Kunden zeigt.
fn answer(mut stream: TcpStream, doors: &Doors, time: Duration, known: impl FnOnce(Bytes32)) -> io::Result<Greeted> {
    let until = prepare(&stream, time)?;
    let (ours, mut theirs, mut door) = (random()?, [0; 32], [0; 32]);
    fill(&mut stream, &mut door, until)?;
    fill(&mut stream, &mut theirs, until)?;
    let nonces = [&theirs, &ours];
    if let Some(secret) = doors.find(&door) {
        known(door);
        stream.write_all(&ours)?;
        return prove(stream, secret, nonces, false, until).map(|(link, wire)| Greeted { link, wire, new: None });
    }
    let host = doors.host.as_ref().filter(|h| front_door(&h.print()) == door).ok_or(io::ErrorKind::PermissionDenied)?;
    stream.write_all(&[&ours[..], &host.public].concat())?;
    let mut sealed = [0; CT_LEN];
    fill(&mut stream, &mut sealed, until)?;
    let shared = CipherText::try_from_bytes(sealed).and_then(|c| host.secret.try_decaps(&c)).map_err(broken)?;
    let secret = agree(&shared.into_bytes(), &host.print(), nonces, &sealed);
    prove(stream, secret, nonces, false, until).map(|(link, wire)| Greeted { link, wire, new: Some(secret) })
}

fn prepare(stream: &TcpStream, time: Duration) -> io::Result<Instant> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(STUCK))?;
    Ok(Instant::now() + time)
}

/// Beide zeigen mit der ersten Nachricht, dass sie das Geheimnis kennen.
fn prove(stream: TcpStream, secret: Bytes32, nonces: [&Bytes32; 2], calling: bool, until: Instant) -> io::Result<(Link, Wire)> {
    let mut pipe = Pipe::new(stream, &secret, nonces, calling);
    pipe.write(&Packet::Ping, STUCK)?;
    pipe.read(until)?;
    wire::link(door(&secret), pipe.stream, pipe.out, pipe.inward)
}

/// Meldet die neue Leitung der Wallet und übergibt sie an `wire`.
fn connect(Greeted { link, wire, new }: Greeted, called: Option<Bytes32>, from: Option<IpAddr>, events: &Sender) {
    if let Some(secret) = new
        && !events.send(Event::Met { secret, called, from })
    {
        return;
    }
    // Erst wenn die Wallet sie kennt, darf etwas von ihr ankommen.
    if events.send(Event::Linked(link)) {
        wire.start(events.clone());
    }
}

/// Nimmt Anrufe an, bis der Wert verschwindet.
pub struct Listener {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Der wartende Thread merkt es erst beim nächsten Anruf, also rufen wir an.
        let mut own = self.addr;
        if own.ip().is_unspecified() {
            own.set_ip(if own.is_ipv4() { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::LOCALHOST.into() });
        }
        if TcpStream::connect_timeout(&own, Duration::from_secs(1)).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

pub fn listen(addr: SocketAddr, doors: Doors, events: Sender) -> io::Result<Listener> {
    let listener = TcpListener::bind(addr)?;
    let addr = listener.local_addr()?;
    let greetings = Arc::new(Mutex::new(Greetings::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let thread = std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            let Ok(from) = stream.peer_addr().map(|a| host(a.ip())) else { continue };
            // Zum Wegschicken braucht es die Leitung noch einmal.
            let Ok(copy) = stream.try_clone() else { continue };
            let Some(number) = greetings.lock().expect("kein Absturz").enter(from, copy) else { continue };
            let (doors, events, inside) = (doors.clone(), events.clone(), greetings.clone());
            let started = start(move || {
                let greeted = answer(stream, &doors, GREETING, |door| inside.lock().expect("kein Absturz").shows(number, door));
                inside.lock().expect("kein Absturz").leave(number);
                if let Ok(greeted) = greeted {
                    connect(greeted, None, Some(from), &events);
                }
            });
            if started.is_err() {
                greetings.lock().expect("kein Absturz").leave(number);
            }
        }
    });
    Ok(Listener { addr, stop, thread: Some(thread) })
}

/// Ruft im Hintergrund einmal an. Klappt es nicht, meldet `Unreached` die Tür.
pub fn dial(links: Links, target: Target, pass: Pass, events: Sender) {
    let failed = events.clone();
    let started = start(move || match links.dial(&target).and_then(|stream| call(stream, pass, GREETING)) {
        Ok(greeted) => connect(greeted, if let Pass::Newcomer(print) = pass { Some(print) } else { None }, None, &events),
        Err(_) => drop(events.send(Event::Unreached(pass.door()))),
    });
    if started.is_err() {
        // Nicht warten: Wer uns ruft, leert diese Schlange selbst.
        failed.drop_in(Event::Unreached(pass.door()));
    }
}

/// Nur in Zufallstests schickt jemand etwas anderes als gemeint, siehe `noise`.
#[cfg(not(test))]
fn bend(_: &Packet) -> Option<Vec<Packet>> {
    None
}

#[cfg(test)]
use super::noise::bend;

/// Nur in Tests: ein Fremder, der verschlüsselt redet und sonst an nichts gebunden ist.
#[cfg(test)]
pub(super) struct Raw {
    pipe: Pipe,
}

#[cfg(test)]
impl Raw {
    pub(super) fn call(addr: SocketAddr, pass: Pass) -> io::Result<Self> {
        let until = Instant::now() + GREETING;
        let (stream, secret, _, [ours, theirs]) = knock(TcpStream::connect(addr)?, pass, GREETING)?;
        let mut pipe = Pipe::new(stream, &secret, [&ours, &theirs], true);
        pipe.write(&Packet::Ping, STUCK)?;
        pipe.read(until)?;
        Ok(Raw { pipe })
    }

    pub(super) fn send(&mut self, packet: &Packet) -> io::Result<()> {
        self.pipe.write(packet, STUCK)
    }

    pub(super) fn read(&mut self, time: Duration) -> io::Result<Packet> {
        self.pipe.read(Instant::now() + time)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::post::post;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (a, listener.accept().unwrap().0)
    }

    #[test]
    fn only_the_invited_get_in() {
        let (events, inbox) = post(8);
        let next = || inbox.recv_timeout(Duration::from_secs(20)).unwrap();
        let doors = Doors::default();
        doors.open([1; 32]);
        let listener = listen("127.0.0.1:0".parse().unwrap(), doors.clone(), events).unwrap();
        let addr = listener.addr;
        let call = |secret| call(TcpStream::connect(addr).unwrap(), Pass::Known(secret), GREETING);
        assert!(call([2; 32]).is_err());
        // Kennt die Tür, aber nicht das Geheimnis.
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(&[door(&[1; 32]), [9; 32]].concat()).unwrap();
        let mut rest = vec![];
        stream.read_exact(&mut [0; 32]).unwrap();
        stream.write_all(&[20, 0, 0, 0]).unwrap();
        stream.write_all(&[0; 20]).unwrap();
        let _ = stream.read_to_end(&mut rest);
        assert!(inbox.try_iter().next().is_none(), "ohne Beweis erfährt die Wallet nichts davon");

        let greeted = call([1; 32]).unwrap();
        assert!(greeted.new.is_none());
        let (ours, own) = post(8);
        connect(greeted, None, None, &ours);
        let Event::Linked(mut link) = own.recv_timeout(GREETING).unwrap() else { panic!() };
        link.send(&Packet::AskCard).unwrap();
        let Event::Linked(theirs) = next() else { panic!() };
        assert!(matches!(next(), Event::Packet(n, Packet::AskCard) if n == theirs.number));
        drop(link);
        assert!(matches!(next(), Event::Lost(n) if n == theirs.number));
        doors.close(&[1; 32]);
        assert!(call([1; 32]).is_err());
        drop(listener);
        assert!(TcpStream::connect(addr).is_err());
    }

    /// Wer viele Verbindungen aufmacht und nur tröpfelt, sperrt andere nicht aus.
    #[test]
    fn dawdlers_do_not_block_the_door() {
        let (mut greetings, bad, good, tor) = (Greetings::default(), IpAddr::from([9, 9, 9, 9]), IpAddr::from([8, 8, 8, 8]), IpAddr::from(Ipv4Addr::LOCALHOST));
        let (stream, _other) = pair();
        let enter = |g: &mut Greetings, from| g.enter(from, stream.try_clone().unwrap());
        let first: Vec<_> = (0..100).filter_map(|_| enter(&mut greetings, bad)).collect();
        assert_eq!(first.len(), MAX_FROM_ONE);
        // Ein Kunde, dann viele, die über Tor kommen und trödeln.
        let customer = enter(&mut greetings, tor).unwrap();
        greetings.shows(customer, [1; 32]);
        assert!((0..500).all(|_| enter(&mut greetings, tor).is_some()));
        assert_eq!(greetings.guests.values().filter(|g| g.from == tor).count(), MAX_GREETINGS / 2, "mehr als die Hälfte bekommt Tor nie");
        assert!(greetings.guests.contains_key(&customer) && first.iter().all(|n| greetings.guests.contains_key(n)));
        assert!(enter(&mut greetings, good).is_some());
        greetings.leave(first[0]);
        assert!(enter(&mut greetings, bad).is_some() && enter(&mut greetings, bad).is_none());
        // Auch von überall her passen nie mehr hinein, und der Neueste hat immer einen Platz.
        for n in 0..2 * MAX_GREETINGS {
            let last = enter(&mut greetings, IpAddr::from([7, 7, (n / 200) as u8, (n % 200) as u8])).unwrap();
            assert!(greetings.guests.contains_key(&last) && greetings.guests.len() <= MAX_GREETINGS);
        }
        assert!(greetings.guests.contains_key(&customer));
        // Mit derselben Tür behält niemand alle Plätze.
        for _ in 0..MAX_GREETINGS {
            let n = enter(&mut greetings, tor).unwrap();
            greetings.shows(n, [1; 32]);
        }
        assert_eq!(greetings.guests.values().filter(|g| g.door == Some([1; 32])).count(), MAX_FROM_ONE);

        // Einzelne Bytes verlängern die Frist nicht.
        let (mut slow, theirs) = pair();
        let begin = Instant::now();
        let drip = std::thread::spawn(move || (0..60).for_each(|_| {
            let _ = slow.write_all(&[0]);
            std::thread::sleep(Duration::from_millis(100));
        }));
        assert!(answer(theirs, &Doors::default(), Duration::from_secs(1), drop).is_err());
        assert!(begin.elapsed() < Duration::from_secs(3));
        drip.join().unwrap();
    }

    /// Wer eine Nachricht nur tröpfchenweise abholt, hält den Versand nicht ewig fest.
    #[test]
    fn a_dripping_reader_is_dropped() {
        let (from, mut to) = pair();
        let drip = std::thread::spawn(move || {
            while to.read(&mut [0; 1000]).is_ok_and(|n| n > 0) {
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let mut pipe = Pipe::new(from, &[5; 32], [&[1; 32], &[2; 32]], true);
        let packet = Packet::Safe(vec![7; 14_000]);
        let start = Instant::now();
        // Erst füllen sich die Puffer des Systems, dann läuft die Zeit.
        while pipe.write(&packet, Duration::from_millis(100)).is_ok() {
            assert!(start.elapsed() < Duration::from_secs(20), "wird nie abgebrochen");
        }
        // Was noch in den Puffern liegt, darf der andere in Ruhe zu Ende lesen.
        drop((pipe, drip));
    }

    /// Fremde und Vermittler einigen sich auf dasselbe Geheimnis, jedes Mal ein neues. Wer
    /// einen anderen Schlüssel vorzeigt oder den Austausch verfälscht, kommt nicht weiter.
    #[test]
    fn strangers_agree_on_a_secret_only_with_the_real_host() {
        let key = |n| {
            let (public, secret) = KG::keygen_from_seed([n; 32], [n + 1; 32]);
            HostKey { public: public.into_bytes(), secret }
        };
        let print = key(1).print();
        let meet = |host: HostKey, print| {
            let (a, b) = pair();
            let doors = Doors::new(Some(host));
            let theirs = std::thread::spawn(move || answer(b, &doors, Duration::from_secs(2), drop).ok().and_then(|g| g.new));
            let ours = call(a, Pass::Newcomer(print), Duration::from_secs(2)).ok().and_then(|g| g.new);
            (ours, theirs.join().unwrap())
        };
        let (a, b) = (meet(key(1), print), meet(key(1), print));
        assert!(a.0.is_some() && a.0 == a.1 && b.0 == b.1 && a.0 != b.0);
        assert_eq!(meet(key(3), print), (None, None));
        let mut wrong = key(3);
        wrong.public = key(1).public;
        assert_eq!(meet(wrong, print), (None, None), "zeigt den richtigen Schlüssel, besitzt ihn aber nicht");

        // Fremde Rechner in der Mitte tauschen den Schlüssel aus.
        let (a, mut middle) = pair();
        let caller = std::thread::spawn(move || call(a, Pass::Newcomer(print), Duration::from_secs(2)).is_ok());
        middle.read_exact(&mut [0; 64]).unwrap();
        middle.write_all(&[&[0; 32][..], &key(3).public].concat()).unwrap();
        assert!(!caller.join().unwrap());

        // Ohne `--host` gibt es diese Tür nicht.
        let (mut a, b) = pair();
        a.write_all(&[front_door(&print), [0; 32]].concat()).unwrap();
        assert!(answer(b, &Doors::default(), Duration::from_secs(2), drop).is_err());
    }

    /// Jemand in der Mitte wiederholt, verfälscht oder spiegelt eine Nachricht.
    #[test]
    fn nothing_can_be_replayed_or_changed() {
        let nonces = [&[1; 32], &[2; 32]];
        for attack in 0..4 {
            let (from, mut middle) = pair();
            let (mut inject, to) = pair();
            let mut out = Pipe::new(from, &[5; 32], nonces, true);
            // Gespiegelt: Der Empfänger bekommt seine eigene Richtung zurück.
            let mut inward = Pipe::new(to, &[5; 32], nonces, attack == 3);
            let soon = Instant::now() + Duration::from_secs(5);
            out.write(&Packet::AskCard, STUCK).unwrap();
            let mut raw = vec![0; 4 + 1 + 16];
            middle.read_exact(&mut raw).unwrap();
            if attack == 1 {
                raw[6] ^= 1;
            }
            inject.write_all(&raw).unwrap();
            assert_eq!(inward.read(soon).is_ok(), attack == 0 || attack == 2);
            if attack == 2 {
                inject.write_all(&raw).unwrap();
                assert!(inward.read(soon).is_err(), "Wiederholung");
            }
        }
        let (from, _keep) = pair();
        let (mut inject, to) = pair();
        drop(from);
        inject.write_all(&u32::MAX.to_le_bytes()).unwrap();
        assert!(Pipe::new(to, &[5; 32], nonces, true).read(Instant::now() + STUCK).is_err(), "keine Riesenallokation");
    }
}
