`randomx-rs` 1.6.0 von crates.io (BSD-3-Clause, siehe LICENSE), ohne Audits, Doku
und Visual-Studio-Dateien. Einzige inhaltliche Änderung: `RANDOMX_ARGON_SALT` in
`RandomX/src/configuration.h` ist `"Marbles\x01"`. Damit passen Hashes für andere
RandomX-Coins nicht zu Marbles. Alle übrigen, geprüften Parameter sind original.

`randomx-rs/src/lib.rs`: Der Speicher für das Mining wird mit bis zu acht Threads gefüllt
statt mit einem.

Die erwarteten Hashes in den eigenen Tests von `randomx-rs` gelten für unser Salz. Dass sonst
nichts abweicht, zeigt die Gegenprobe: Mit dem Salz `"RandomX\x03"` kommen genau die Werte
heraus, die das Original erwartet. Ausführen: `cargo test --release` in `vendor/randomx-rs`.

`sysinfo` ist ein leerer Platzhalter, nur für `app/core`: Das Original lässt sich für das iPhone nicht
bauen. Arti fragt damit nur nach dem Arbeitsspeicher und kommt ohne Antwort aus.
