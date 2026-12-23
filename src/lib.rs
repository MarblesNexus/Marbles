//! Marbles: eine von Grund auf gebaute, CPU-minbare Post-Quantum-Währung.
//!
//! `chain` enthält die Konsensregeln. Alles, was dort oder in `types`, `codec`, `coins`,
//! `conditions`, `crypto`, `difficulty`, `history` und `params` geändert wird, kann das Netz spalten.

pub mod activity;
pub mod book;
pub mod chain;
pub mod channel;
pub mod codec;
pub mod coins;
pub mod conditions;
pub mod contacts;
pub mod crypto;
pub mod dial;
pub mod difficulty;
pub mod former;
pub mod group;
pub mod helper;
pub mod history;
pub mod instant;
pub mod ledger;
pub mod mailbox;
pub mod light;
pub mod mempool;
pub mod miner;
pub mod net;
pub mod node;
pub mod params;
pub mod passwords;
pub mod pow;
pub mod release;
pub mod shared;
pub mod signer;
pub mod state;
pub mod store;
pub mod tor;
pub mod tui;
pub mod types;
pub mod update;
pub mod wallet;
pub mod words;

// Die Tests im Kern benutzen dieselben Würfel wie die in `tests/`.
#[cfg(test)]
extern crate self as marbles;
