//! Eine Node im Spielnetz, um die Handy-App auszuprobieren: Blöcke kosten hier nichts.
//! Aufruf: playnet ORDNER. Befehle gibt man ihr mit `marbles --net regtest --data ORDNER …`,
//! das Passwort der Wallet ist „nur zum Testen“.

use marbles::dial::Links;
use marbles::node::{Config, PEERS, spawn};
use marbles::params::Params;
use marbles::pow::TestPow;
use marbles::wallet::WalletFile;
use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("Aufruf: playnet ORDNER"));
    std::fs::create_dir_all(&dir).expect("Ordner anlegen");
    let wallet = dir.join("wallet.txt");
    if !wallet.exists() {
        WalletFile::create(&wallet, "nur zum Testen").expect("Wallet anlegen");
    }
    let params = Params::regtest();
    let node = spawn(Config {
        listen: Some(([127, 0, 0, 1], params.default_port).into()),
        params,
        dir,
        onion: None,
        links: Links::default(),
        max_peers: PEERS,
        public: false,
        mine: None,
        prune: false,
        tor: None, make_pow: || Box::new(TestPow),
        verbose: true,
    });
    node.expect("Node starten").join().expect("Node läuft bis zum Ende");
}
