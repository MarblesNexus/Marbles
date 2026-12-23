//! Platzhalter für `sysinfo` in den Apps für Mac und iPhone.
//!
//! Das Original baut nicht für das iPhone. Tor fragt es nur, wie viel Speicher der Rechner hat,
//! und kommt ohne Antwort aus: Null heißt dort „unbekannt“, dann gilt eine feste Obergrenze.

#[derive(Default)]
pub struct System;

pub struct MemoryRefreshKind;

pub struct CGroupLimits {
    pub total_memory: u64,
}

impl MemoryRefreshKind {
    pub fn nothing() -> Self {
        MemoryRefreshKind
    }
    pub fn with_ram(self) -> Self {
        self
    }
}

impl System {
    pub fn new() -> Self {
        System
    }
    pub fn refresh_memory_specifics(&mut self, _: MemoryRefreshKind) {}
    pub fn total_memory(&self) -> u64 {
        0
    }
    pub fn cgroup_limits(&self) -> Option<CGroupLimits> {
        None
    }
}
