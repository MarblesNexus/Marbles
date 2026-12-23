//! CPU-Miner.

use crate::crypto::Hash;
use crate::difficulty::meets;
use crate::pow::{Shared, vm_hash};
use crate::types::Header;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 256 MB RAM, langsam.
    Light,
    /// Gut 2 GB RAM, um ein Vielfaches schneller.
    Fast,
}

/// Mining soll andere Programme nicht ausbremsen.
fn lower_priority() {
    // SAFETY: einfacher Systemaufruf ohne Zeiger. Unter Linux gilt er nur für den
    // aufrufenden Thread. Schlägt er fehl, läuft der Miner eben normal weiter.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }
    // SAFETY: wie oben. macOS gibt solchen Threads weniger Vorrang.
    #[cfg(target_os = "macos")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> *mut std::ffi::c_void;
            fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
        }
        const THREAD_PRIORITY_IDLE: i32 = -15;
        // SAFETY: wie oben. Das Handle steht immer für den eigenen Thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE) };
    }
}

pub struct Miner {
    mode: Mode,
    pub threads: usize,
    ready: Option<(Hash, Shared)>,
}

pub struct Outcome {
    /// Gefundener Nonce, oder `None` nach Ablauf der Zeit.
    pub nonce: Option<u64>,
    pub hashes: u64,
    pub elapsed: Duration,
}

impl Miner {
    pub fn new(mode: Mode, threads: usize) -> Self {
        Miner { mode, threads: threads.max(1), ready: None }
    }

    /// Baut den Speicher für `seed` auf, falls er sich geändert hat.
    pub fn prepare(&mut self, seed: Hash) -> Result<(), String> {
        if self.ready.as_ref().is_some_and(|(s, _)| *s == seed) {
            return Ok(());
        }
        // Gilt auch für die Threads, die den Speicher füllen.
        lower_priority();
        self.ready = None;
        self.ready = Some((seed, Shared::build(&seed, self.mode == Mode::Fast)?));
        Ok(())
    }

    /// Sucht höchstens `limit` lang, damit der Aufrufer Zeitstempel und
    /// Transaktionen auffrischen kann.
    /// `cancelled` bricht sofort ab, etwa wenn ein fremder Block schneller war.
    pub fn search(
        &mut self,
        seed: Hash,
        header: &Header,
        limit: Duration,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Outcome, String> {
        self.prepare(seed)?;
        let (_, shared) = self.ready.as_ref().expect("eben vorbereitet");
        // Zufälliger Start, damit ein aufgefrischter Header keine Arbeit wiederholt.
        let mut first = [0u8; 8];
        getrandom::fill(&mut first).map_err(|e| e.to_string())?;
        let first = u64::from_le_bytes(first);
        let start = Instant::now();
        let (stop, hashes) = (AtomicBool::new(false), AtomicU64::new(0));
        let result: Mutex<Result<Option<u64>, String>> = Mutex::new(Ok(None));
        std::thread::scope(|scope| {
            for t in 0..self.threads {
                let (stop, hashes, result) = (&stop, &hashes, &result);
                let mut header = header.clone();
                let step = self.threads as u64;
                scope.spawn(move || {
                    let mut run = || -> Result<Option<u64>, String> {
                        lower_priority();
                        let vm = shared.vm()?;
                        header.nonce = first.wrapping_add(t as u64);
                        while !stop.load(Ordering::Relaxed) && start.elapsed() < limit && !cancelled() {
                            let hash = vm_hash(&vm, &header.encode())?;
                            hashes.fetch_add(1, Ordering::Relaxed);
                            if meets(&hash, header.difficulty) {
                                return Ok(Some(header.nonce));
                            }
                            header.nonce = header.nonce.wrapping_add(step);
                        }
                        Ok(None)
                    };
                    let found = run();
                    if !matches!(found, Ok(None)) {
                        stop.store(true, Ordering::Relaxed);
                        *result.lock().expect("kein Thread panikt mit Lock") = found;
                    }
                });
            }
        });
        Ok(Outcome {
            nonce: result.into_inner().expect("Threads sind beendet")?,
            hashes: hashes.into_inner(),
            elapsed: start.elapsed(),
        })
    }
}
