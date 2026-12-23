//! Gibt dem Windows-Programm sein Symbol.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v == value);
    if is("CARGO_CFG_TARGET_OS", "windows") && is("CARGO_CFG_TARGET_ENV", "gnu") {
        let out = std::env::var("OUT_DIR").expect("setzt cargo");
        let (script, object) = (format!("{out}/icon.rc"), format!("{out}/icon.o"));
        std::fs::write(&script, "1 ICON \"assets/icon.ico\"\n").expect("OUT_DIR ist beschreibbar");
        let status = Command::new("x86_64-w64-mingw32-windres").args([&script, "-O", "coff", "-o", &object]).status();
        assert!(status.is_ok_and(|s| s.success()), "windres fehlt oder scheitert");
        println!("cargo:rustc-link-arg-bins={object}");
    }
}
