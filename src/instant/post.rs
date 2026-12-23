//! Die Schlange der Ereignisse für die Wallet.
//!
//! Wie `std::sync::mpsc::sync_channel`, mit einem Unterschied: Ist sie voll, kann man sich wecken lassen, statt zu
//! warten. Die Threads aus `wire` bedienen viele Leitungen und dürfen für keine davon stehen bleiben.

use super::Event;
use std::collections::VecDeque;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Weckt, wer auf Platz wartet.
type Bell = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct State {
    events: VecDeque<Event>,
    /// Wer zuerst kam, wird zuerst geweckt.
    bells: VecDeque<Bell>,
    /// Niemand liest mehr.
    gone: bool,
}

struct Post {
    state: Mutex<State>,
    room: usize,
    filled: Condvar,
    freed: Condvar,
}

impl Post {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("kein Absturz")
    }

    /// Nimmt das nächste Ereignis heraus und sagt so vielen Bescheid, wie jetzt Platz haben.
    fn take(&self, mut state: MutexGuard<'_, State>) -> Option<Event> {
        let event = state.events.pop_front();
        let free = self.room - state.events.len();
        // Ist sie leer, alle: Vielleicht gibt es einen der Wartenden gar nicht mehr.
        let count = if state.events.is_empty() { state.bells.len() } else { free.min(state.bells.len()) };
        let bells: Vec<_> = state.bells.drain(..count).collect();
        drop(state);
        bells.into_iter().for_each(|ring| ring());
        self.freed.notify_one();
        event
    }
}

#[derive(Clone)]
pub struct Sender(Arc<Post>);

pub struct Receiver(Arc<Post>);

/// Was aus einem Ereignis wurde.
pub enum Offered {
    Taken,
    /// Hier ist es zurück.
    Full(Event),
    /// Die Wallet gibt es nicht mehr.
    Gone,
}

pub fn post(room: usize) -> (Sender, Receiver) {
    let post = Arc::new(Post { state: Mutex::default(), room, filled: Condvar::new(), freed: Condvar::new() });
    (Sender(post.clone()), Receiver(post))
}

impl Sender {
    /// Wartet auf Platz. `false`: Die Wallet gibt es nicht mehr.
    pub fn send(&self, event: Event) -> bool {
        let mut state = self.0.lock();
        while !state.gone && state.events.len() >= self.0.room {
            state = self.0.freed.wait(state).expect("kein Absturz");
        }
        self.put(state, event)
    }

    /// Wartet nicht. War kein Platz, klingelt `bell`, sobald es wieder welchen gibt.
    pub fn offer(&self, event: Event, bell: impl FnOnce() + Send + 'static) -> Offered {
        let mut state = self.0.lock();
        if !state.gone && state.events.len() >= self.0.room {
            state.bells.push_back(Box::new(bell));
            return Offered::Full(event);
        }
        if self.put(state, event) { Offered::Taken } else { Offered::Gone }
    }

    /// Wartet nicht und verwirft, was nicht passt.
    pub fn drop_in(&self, event: Event) {
        let state = self.0.lock();
        if state.events.len() < self.0.room {
            self.put(state, event);
        }
    }

    fn put(&self, mut state: MutexGuard<'_, State>, event: Event) -> bool {
        if state.gone {
            return false;
        }
        state.events.push_back(event);
        drop(state);
        self.0.filled.notify_one();
        true
    }
}

impl Receiver {
    pub fn recv_timeout(&self, time: Duration) -> Result<Event, RecvTimeoutError> {
        let until = Instant::now() + time;
        let mut state = self.0.lock();
        while state.events.is_empty() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            state = self.0.filled.wait_timeout(state, left).expect("kein Absturz").0;
        }
        self.0.take(state).ok_or(RecvTimeoutError::Timeout)
    }

    /// Was schon da ist.
    pub fn try_iter(&self) -> impl Iterator<Item = Event> {
        std::iter::from_fn(|| self.0.take(self.0.lock()))
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.gone = true;
        let (events, bells) = (std::mem::take(&mut state.events), std::mem::take(&mut state.bells));
        drop(state);
        // Außerhalb der Sperre: Darin können Leitungen stecken, die beim Schließen selbst etwas melden.
        drop(events);
        bells.into_iter().for_each(|ring| ring());
        self.0.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn whoever_waits_is_woken_in_turn() {
        let (to, from) = post(2);
        let rung = Arc::new(Mutex::new(vec![]));
        let bell = |n: usize| {
            let rung = rung.clone();
            move || rung.lock().unwrap().push(n)
        };
        let fits = |n| matches!(to.offer(Event::Lost(1), bell(n)), Offered::Taken);
        assert!(fits(1) && fits(2));
        for n in 3..6 {
            assert!(matches!(to.offer(Event::Lost(n), bell(n as usize)), Offered::Full(Event::Lost(m)) if m == n));
        }
        to.drop_in(Event::Lost(9));
        assert!(rung.lock().unwrap().is_empty());
        assert!(matches!(from.recv_timeout(Duration::ZERO), Ok(Event::Lost(1))));
        assert_eq!(*rung.lock().unwrap(), [3], "nur wer Platz hat");
        assert!(matches!(from.try_iter().next(), Some(Event::Lost(1))));
        assert_eq!(*rung.lock().unwrap(), [3, 4, 5], "leer: alle");
        assert!(matches!(from.recv_timeout(Duration::from_millis(5)), Err(RecvTimeoutError::Timeout)));
        assert!(fits(6) && fits(7) && !fits(8));
        drop(from);
        assert_eq!(rung.lock().unwrap().last(), Some(&8), "auch am Ende");
        assert!(!to.send(Event::Lost(1)) && matches!(to.offer(Event::Lost(1), || {}), Offered::Gone));
    }

    #[test]
    fn slow_readers_lose_nothing() {
        let (to, from) = post(3);
        let sum = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for part in 0..4 {
                let to = to.clone();
                s.spawn(move || (0..500).for_each(|n| assert!(to.send(Event::Lost(part * 500 + n)))));
            }
            for _ in 0..2_000 {
                let Ok(Event::Lost(n)) = from.recv_timeout(Duration::from_secs(20)) else { panic!() };
                sum.fetch_add(n as usize, Ordering::Relaxed);
            }
        });
        assert_eq!(sum.into_inner(), (0..2_000).sum::<usize>());
    }
}
