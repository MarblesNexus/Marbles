//! Die Node als eigener Prozess, mit dem echten Programm.

use marbles::helper::Helper;
use marbles::node::control;
use marbles::wallet::WalletFile;
use std::path::Path;
use std::process::Command;

fn command(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_marbles"));
    command.args(["--net", "regtest", "--light", "--data"]).arg(dir).arg("node-helper");
    command
}

#[test]
fn the_node_lives_exactly_as_long_as_its_window() {
    let dir = std::env::temp_dir().join(format!("marbles-helper-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    WalletFile::create(&dir.join("wallet.txt"), "nur zum Testen").unwrap();

    let helper = Helper::start(command(&dir)).unwrap();
    assert!(control::send(&dir, "view").unwrap().unwrap().starts_with("chain 0 "));
    // Eine zweite bekommt den Ordner nicht und sagt, warum.
    let why = Helper::start(command(&dir)).err().expect("Ordner ist belegt");
    assert!(why.len() > 5 && !why.contains("abgebrochen"), "{why}");
    drop(helper);
    assert!(control::send(&dir, "status").is_none(), "läuft noch");

    // Endet die Node von selbst, hängt auch das Fenster nicht.
    let helper = Helper::start(command(&dir)).unwrap();
    control::send(&dir, "stop").unwrap().unwrap();
    drop(helper);
    assert!(Helper::start(Command::new("gibt-es-nicht")).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
