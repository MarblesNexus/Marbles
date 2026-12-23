use marbles::book::Book;
use marbles::dial::{Cover, Links, TOR, Target, Way};
use marbles::instant::payout;
use marbles::ledger::{Ledger, now};
use marbles::passwords;
use marbles::signer::{NEEDS_PASSWORD, Signer};
use marbles::light::{self, Light};
use marbles::miner::{Miner, Mode};
use marbles::node::{self, Config};
use marbles::params::{COIN, Params};
use marbles::pow::{Pow, RandomX};
use marbles::shared::Draft;
use marbles::tor;
use marbles::tui;
use marbles::update::{self, Package};
use marbles::wallet::WalletFile;
use marbles::words::{self, Lang, say, tr};
use std::error::Error;
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zeroize::Zeroizing;

const HELP: &str = "\
Marbles (Testversion, Coins ohne Wert)

Aufruf: marbles [Optionen]          öffnet die Wallet
        marbles [Optionen] BEFEHL   für Skripte und Fortgeschrittene

Wallet:
  wallet-new              neue Wallet mit Passwort und Backup-Wörtern
  wallet-check            Backup-Wörter prüfen
  wallet-restore          Wallet aus Backup-Wörtern wiederherstellen
  wallet-refill           Adressvorrat neu erzeugen und die ganze Kette absuchen
  address [new]           Adresse zum Empfangen (new: sofort eine neue)
  balance                 Guthaben
  coins                   eigene Coins und wie sicher sie bestätigt sind
  send ADRESSE BETRAG     bezahlen, z. B. 1,5
  contacts                Adressbuch zeigen
  contact-add ADRESSE NAME   Adresse unter einem Namen speichern
  contact-remove NAME     aus dem Adressbuch löschen, auch mit ADRESSE statt NAME
  waiting                 Zahlungen, die noch in keinem Block stehen
  speedup KENNUNG         wartende Zahlung mit höherer Gebühr beschleunigen
  rescue ADRESSE BETRAG   NUR IM NOTFALL: mit dem Ersatzschlüssel bezahlen

Leichte Wallet (fragt mehrere fremde Nodes, statt die ganze Kette zu laden):
  light balance           Guthaben, geprüft gegen die Kette mit der meisten Arbeit
  light coins             eigene Coins und wie sicher sie bestätigt sind
  light address [new]     Adresse zum Empfangen
  light send ADRESSE BETRAG   bezahlen
  light waiting           eigene Zahlungen, die noch in keinem Block stehen
  light refill            Adressvorrat auffüllen und ganz durchsuchen

Gemeinsame Konten:
  shared-key              eigener Code für die anderen Teilnehmer
  shared-new N CODE ...   Konto anlegen, N der Teilnehmer müssen unterschreiben
  shared                  gemeinsame Konten und Guthaben
  shared-send KONTO ADRESSE BETRAG   Zahlung entwerfen und selbst unterschreiben
  shared-sign DATEI       Entwurf prüfen und unterschreiben
  shared-rescue KONTO ADRESSE BETRAG   NUR IM NOTFALL: dasselbe mit den Ersatzschlüsseln

Sofort bezahlen (nur in den Testnetzen und mit laufender Node):
  instant                 Kanäle öffnen, sofort bezahlen und schließen. Mit
                          --listen IP:PORT kannst du jemanden einladen, mit --host
                          reichst du Zahlungen anderer gegen Gebühr weiter und
                          bewachst ihre Kanäle. Der Befehl host nennt dann deine
                          öffentliche Adresse, andere geben sie als --peer an.
                          find VERMITTLER holt nach dem Wiederherstellen aus den
                          24 Wörtern alte Kanäle zurück

Für den eigenen Vermittler (auf seinem Server, dort über marbles-host):
  payout                  wohin die Einnahmen gehen
  payout-set BETRAG [ADRESSE ...]   so viel bleibt hier, der Rest geht einmal am Tag
                          an die nächste Adresse. Ohne Adresse bleibt alles hier
  payout-check BETRAG     dieser Betrag kam als Probe bei dir an
  payout-mine fast|light|off [ANZAHL]   selbst minen, bis der Betrag da ist
  reach HOST PORT ...     sind diese Ports aus dem Internet erreichbar? Fragt über Tor

Node:
  run                     Node starten und mit dem Netz verbinden
  background              im Hintergrund minen, auch wenn das Terminal zu ist.
                          marbles zeigt den Stand, marbles stop beendet es
  status                  Zustand der Kette
  update                  neue Version laden, prüfen und einsetzen
  peers                   verbundene Nodes
  tor-on, tor-off         beim Bezahlen die Internetadresse über Tor verbergen (Standard: an)
  stop                    laufende Node beenden
  mine [ANZAHL]           ohne Netz Blöcke minen (Standard: 1)

Optionen:
  --net mainnet|testnet3|regtest  Netz
  --data ORDNER           Datenordner (Standard: ~/.marbles/NETZ)
  --lang de|en            Sprache für diesen Lauf (Standard: wie das Gerät, Taste l merkt sie)
  --threads N             Mining-Threads (Standard: 2 in der Oberfläche, sonst ein Viertel)
  --light                 mit 256 MB statt gut 2 GB minen, deutlich langsamer

Optionen für run und die Oberfläche:
  --mine                  dabei minen
  --peer HOST[:PORT]      mit dieser Node verbinden (mehrfach möglich, auch für light)
  --listen IP:PORT        hier Verbindungen annehmen (Standard: bei run alle Adressen,
                          in der Oberfläche keine)
  --no-listen             keine Verbindungen annehmen
  --tor                   alles ins Internet läuft über Tor auf diesem Rechner, auch für
                          light. Antwortet Tor nicht, gibt es keine Verbindung
  --proxy IP:PORT         wie --tor, wenn Tor woanders lauscht (Standard: 127.0.0.1:9050)
  --onion-port PORT       hier liefert Tor Verbindungen an deine Onion-Adresse ab
  --entry HOST            hier nach Adressen fragen, wenn sonst zu wenige Nodes da sind
  --no-entries            die mitgelieferten Einstiegs-Nodes nicht benutzen
  --max-peers N           höchstens so viele Verbindungen (Standard: 64, mit --public 1000)
  --only-peers            nur mit den Nodes aus --peer verbinden, auch für light. Nimmt
                          selbst nur mit --listen Verbindungen an
  --public                im Internet bekannt machen, dass deine Node erreichbar ist.
                          Damit erfährt jeder deine IP-Adresse
  --prune                 Signaturen nach zwei Wochen löschen, spart rund 96 % Platz.
                          Neuen Nodes kann deine dann nicht beim Einstieg helfen";

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Wie `println!`, in der Sprache des Nutzers.
macro_rules! out {
    ($($part:tt)*) => { println!("{}", say(&format!($($part)*))) };
}

fn main() {
    // Vor allem anderen: Dieser Prozess soll dann nichts von der Wallet wissen.
    if marbles_tor::helper() {
        return;
    }
    words::set(words::device());
    if let Err(e) = run() {
        eprintln!("{}: {}", tr("Fehler"), say(&e.to_string()));
        std::process::exit(1);
    }
}

fn ask(prompt: &str) -> Result<Zeroizing<String>> {
    print!("{}", say(prompt));
    std::io::stdout().flush()?;
    let mut line = Zeroizing::new(String::new());
    std::io::stdin().read_line(&mut line)?;
    Ok(Zeroizing::new(line.trim_end_matches(['\r', '\n']).to_string()))
}

/// Im Terminal unsichtbar. Aus einer Pipe wird eine Zeile gelesen, für Skripte.
fn ask_password(prompt: &str) -> Result<Zeroizing<String>> {
    if std::io::stdin().is_terminal() {
        return Ok(Zeroizing::new(rpassword::prompt_password(say(prompt))?));
    }
    ask("")
}

fn new_password() -> Result<Zeroizing<String>> {
    let password = ask_password("Neues Passwort (am besten mehrere zufällige Wörter): ")?;
    passwords::check(&password)?;
    if *ask_password("Passwort wiederholen: ")? != *password {
        return Err("Passwörter sind verschieden".into());
    }
    Ok(password)
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Startet dieses Programm noch einmal, losgelöst vom Terminal, mit denselben Optionen.
fn background(dir: &Path, mode: Mode, threads: usize) -> Result<()> {
    if !dir.join("wallet.txt").exists() {
        return Err("Lege zuerst mit marbles eine Wallet an".into());
    }
    if node::control::send(dir, "status").is_some() {
        return Err("Die Wallet ist noch offen oder es läuft schon eine Node. Beende sie zuerst mit q oder marbles stop".into());
    }
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args(std::env::args().skip(1).map(|a| if a == "background" { "run".into() } else { a }));
    command.args(["--mine", "--threads", &threads.to_string()]);
    if !std::env::args().any(|a| a == "--listen" || a == "--public") {
        command.arg("--no-listen");
    }
    let null = std::process::Stdio::null;
    command.stdin(null()).stdout(null()).stderr(null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    // SAFETY: setsid ist ein einfacher Systemaufruf und zwischen fork und exec erlaubt.
    #[cfg(unix)]
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = command.spawn()?;
    // Bei einer langen Kette dauert das Laden etwas.
    for _ in 0..600 {
        if node::control::send(dir, "status").is_some() {
            out!("Marbles mint jetzt im Hintergrund, Threads: {threads}. Du kannst das Terminal schließen.");
            if mode == Mode::Light {
                out!("Sparsam mit 256 MB Speicher, dafür deutlich langsamer.");
            }
            out!("Stand ansehen: marbles     Beenden: marbles stop");
            return Ok(());
        }
        if child.try_wait()?.is_some() {
            return Err("Der Start hat nicht geklappt. Die Ursache zeigt: marbles run".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Der Start dauert ungewöhnlich lange. Schau später mit marbles nach".into())
}

/// Befehl, mit dem die Oberfläche ihre Node startet, mit denselben Optionen.
fn helper() -> std::io::Result<std::process::Command> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args(std::env::args_os().skip(1)).arg("node-helper");
    Ok(command)
}

/// Jede Leitung braucht eine Dateinummer. Üblich sind 1.024, auf dem Mac 256, das wäre für einen Vermittler
/// schon bei wenigen Kunden zu wenig. Klappt es nicht, bleibt alles, wie es war.
#[cfg(unix)]
fn allow_many_files() {
    // Mehr als 10.240 erlaubt der Mac nicht jedem.
    for wanted in [65_536, 10_240] {
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: Beide Aufrufe lesen oder schreiben nur `limit`, und das lebt hier.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 || limit.rlim_cur >= wanted {
                return;
            }
            limit.rlim_cur = wanted.min(limit.rlim_max);
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) == 0 {
                return;
            }
        }
    }
}

fn run() -> Result<()> {
    #[cfg(unix)]
    allow_many_files();
    let mut params = Params::usual();
    let mut data: Option<PathBuf> = None;
    let mut threads = None;
    let (mut mode, mut mine, mut no_listen, mut prune) = (Mode::Fast, false, false, false);
    let (mut public, mut listen, mut onion) = (false, None, None);
    let (mut links, mut peers, mut entries) = (Links::default(), Vec::new(), Vec::new());
    let mut lang = None;
    let (mut built_in, mut max_peers) = (true, None);
    let mut hosting = false;
    let mut words = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} braucht einen Wert"));
        match arg.as_str() {
            "--net" => params = Params::by_name(&value()?).ok_or("Dieses Netz ist unbekannt oder noch nicht gestartet")?,
            "--data" => data = Some(value()?.into()),
            "--threads" => threads = Some(value()?.parse()?),
            "--light" => mode = Mode::Light,
            "--mine" => mine = true,
            "--prune" => prune = true,
            "--peer" => peers.push(value()?),
            "--listen" => listen = Some(value()?.parse()?),
            "--no-listen" => no_listen = true,
            "--entry" => entries.push(value()?),
            "--no-entries" => built_in = false,
            "--max-peers" => max_peers = Some(value()?.parse()?),
            "--only-peers" => links.only_peers = true,
            "--tor" => links.proxy = links.proxy.or(Some(TOR)),
            "--proxy" => links.proxy = Some(value()?.parse()?),
            "--onion-port" => onion = Some(SocketAddr::from(([127, 0, 0, 1], value()?.parse()?))),
            "--public" => public = true,
            "--host" => hosting = true,
            "--lang" => lang = Some(Lang::of(&value()?)),
            "-h" | "--help" => words = vec!["help".into()],
            a if a.starts_with('-') => return Err(format!("unbekannte Option {a}").into()),
            _ => words.push(arg),
        }
    }
    let (hosts, peers) = marbles::instant::split_hosts(&peers.join(" "));
    links.peers = peers.split_whitespace().map(|p| Target::parse(p, params.default_port)).collect::<std::result::Result<_, _>>()?;
    links.entries = entries.iter().map(|p| Target::parse(p, params.default_port)).collect::<std::result::Result<_, _>>()?;
    if built_in {
        links = links.with_entries(&params);
    }
    links.check()?;
    let max_peers = max_peers.unwrap_or(if public { node::PUBLIC_PEERS } else { node::PEERS });
    if !(16..=5_000).contains(&max_peers) {
        return Err("--max-peers muss zwischen 16 und 5000 liegen".into());
    }
    if public && (links.only_peers || links.proxy.is_some() || no_listen) {
        return Err("--public passt nicht zu --only-peers, --tor oder --no-listen".into());
    }
    no_listen |= (links.only_peers || links.proxy.is_some()) && listen.is_none();
    if let Some(lang) = lang {
        words::set(lang);
    }
    // Beträge mit Komma oder Punkt, geprüft bevor jemand das Passwort tippt.
    let amount_at = match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["send" | "rescue", _, _] => Some(2),
        ["light", "send" | "rescue", _, _] | ["shared-send" | "shared-rescue", _, _, _] => Some(3),
        _ => None,
    };
    if let Some(at) = amount_at {
        let units = words::typed_amount(&words[at])?;
        words[at] = format!("{}.{:08}", units / COIN, units % COIN);
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let open_wallet = words.is_empty() && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if words == ["help"] || (words.is_empty() && !open_wallet) {
        println!("{}", say(HELP));
        return Ok(());
    }

    let dir = match data {
        Some(d) => d,
        None => std::env::home_dir().ok_or("kein Home-Verzeichnis")?.join(".marbles").join(params.name),
    };
    create_private_dir(&dir)?;
    if let Some(old) = marbles::store::prepare(&dir, &params)? {
        eprintln!("{}", say(&format!("Hier lag die Kette eines anderen Netzes. Sie liegt jetzt in {}", old.display())));
    }
    if lang.is_none() {
        words::start(&dir);
    }
    let wallet_path = dir.join("wallet.txt");
    let with_path = |e| format!("{}: {e}", wallet_path.display());
    if let Some(note) = amount_at.and_then(|at| marbles::contacts::first_time(&dir, params.address_prefix, words[at - 1])) {
        eprintln!("{}", say(&note));
    }

    update::tidy();
    // Im Spielnetz gibt es niemanden, vor dem man sich verbergen müsste.
    let tor = (!params.fixed_difficulty).then(tor::program);
    if open_wallet {
        let make_pow: fn() -> Box<dyn Pow> = || Box::new(RandomX::default());
        // Ohne ausdrücklichen Wunsch nimmt eine Wallet keine Verbindungen von außen an.
        let restart = tui::run(tui::Options { params, dir, listen, onion, links, hosts, built_in, max_peers, public, mode, threads, mine, prune, make_pow, helper: Some(helper), tor })?;
        if restart {
            update::restart(true)?;
        }
        return Ok(());
    }
    let chosen = threads.unwrap_or(2);
    let threads = threads.unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(4)));

    if words == ["background"] {
        return background(&dir, mode, chosen);
    }

    match words[..] {
        ["update"] => {
            let package = Package::here(true).ok_or("Für dieses Gerät gibt es kein fertiges Paket")?;
            out!("Lade die neue Version von marbles.nexus …");
            let version = update::install(&params, links.proxy, package, &update::installed()?)?;
            out!("Version {version} ist eingesetzt. Läuft noch eine Node, starte sie neu.");
            return Ok(());
        }
        ["wallet-new"] => {
            if wallet_path.exists() {
                return Err(format!("{} gibt es schon", wallet_path.display()).into());
            }
            let (_, words) = WalletFile::create(&wallet_path, &new_password()?).map_err(with_path)?;
            out!("Deine 24 Backup-Wörter:\n");
            let words: Vec<_> = words.split(' ').collect();
            for (row, chunk) in words.chunks(6).enumerate() {
                let line: String =
                    chunk.iter().enumerate().map(|(i, w)| format!("{:>3}. {w:<9}", row * 6 + i + 1)).collect();
                println!("{line}");
            }
            out!(
                "\nSchreib sie jetzt auf Papier. Sie werden nie wieder angezeigt.\n\
                 Wer sie hat, hat deine Coins. Verlierst du Wörter und Passwort, sind die Coins weg.\n\
                 Danach prüfen mit: marbles wallet-check"
            );
            return Ok(());
        }
        ["wallet-check"] => {
            let wallet = WalletFile::open(&wallet_path).map_err(with_path)?;
            if !wallet.matches(&ask("Backup-Wörter: ")?)? {
                return Err("Die Wörter sind gültig, gehören aber zu einer anderen Wallet".into());
            }
            out!("Stimmt, die Wörter gehören zu dieser Wallet.");
            return Ok(());
        }
        ["wallet-restore"] => {
            if wallet_path.exists() {
                return Err(format!("{} gibt es schon", wallet_path.display()).into());
            }
            let words = ask("Backup-Wörter: ")?;
            WalletFile::restore(&wallet_path, &words, &new_password()?).map_err(with_path)?;
            out!(
                "Wiederhergestellt. Dein Guthaben erscheint, sobald die Node auf dem neuesten Stand ist.\n\
                 Gemeinsame Konten musst du mit shared-new und allen Codes neu anlegen."
            );
            return Ok(());
        }
        // Ohne laufende Node gilt es ab dem nächsten Start.
        ["tor-on" | "tor-off"] => {
            let on = words == ["tor-on"];
            node::control::send(&dir, words[0]).unwrap_or_else(|| tor::choose(&dir, on).map(|()| String::new()).map_err(|e| e.to_string()))?;
            out!("{}", if on { "Deine Internetadresse bleibt beim Bezahlen verborgen" } else { "Deine Internetadresse ist beim Bezahlen jetzt sichtbar" });
            return Ok(());
        }
        ["node-helper"] => {
            let mine = mine.then_some((mode, chosen));
            let make_pow = || Box::new(RandomX::default()) as Box<dyn Pow>;
            let config =
                Config { params, dir: dir.clone(), listen, onion, links, max_peers, public, mine, prune, make_pow, tor, verbose: false };
            return Ok(marbles::helper::serve(&dir, node::spawn(config))?);
        }
        ["run"] => {
            let port = params.default_port;
            let listen = (!no_listen).then(|| listen.unwrap_or(SocketAddr::from(([0u16; 8], port))));
            let handle = node::spawn(Config {
                params,
                dir,
                listen,
                onion,
                links,
                max_peers,
                public,
                mine: mine.then_some((mode, threads)),
                prune,
                make_pow: || Box::new(RandomX::default()),
                tor,
                verbose: true,
            })?;
            match handle.listen {
                Some(addr) if public => out!("Node läuft, erreichbar auf {addr}, öffentlich bekannt"),
                Some(addr) => out!("Node läuft, erreichbar auf {addr}. Fremde erfahren das nicht (siehe --public)"),
                None => out!("Node läuft, nur ausgehende Verbindungen"),
            }
            handle.join()?;
            return Ok(());
        }
        ["instant"] => {
            let password = ask_password("Passwort: ")?;
            let mut node = |line: &str| node::control::send(&dir, line).unwrap_or(Err("Starte zuerst eine Node mit: marbles run".into()));
            let mut tell = |text: String| out!("{text}");
            if links.proxy.is_none() {
                let dir = dir.clone();
                links.cover = Some(Cover::new(move || Way::read(&node::control::send(&dir, "tor").unwrap_or(Err(String::new())))));
            }
            let wallets = marbles::instant::Wallets { dir: &dir, params: &params, node: &mut node, tell: &mut tell, links, hosting, holding: false };
            let lines = || {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).ok().filter(|n| *n > 0).map(|_| line)
            };
            marbles::instant::run(wallets, &password, listen, lines)?;
            return Ok(());
        }
        ["payout"] => {
            println!("{}", words::reply("payout", Ok(payout::show(&dir, &params)))?);
            return Ok(());
        }
        ["payout-set", keep, ref to @ ..] => {
            let book = Book::open(&wallet_path).ok();
            let own = |a: &_| book.as_ref().is_some_and(|b| b.find(a).is_some());
            println!("{}", words::reply("payout-set", payout::set(&dir, &params, words::typed_amount(keep)?, &to.join(" "), own))?);
            return Ok(());
        }
        // Ohne Betrag: Wartet eine Probe auf Antwort? Für Skripte.
        ["payout-check"] => std::process::exit(i32::from(!payout::asks(&dir, &params))),
        ["payout-check", amount] => {
            println!("{}", words::reply("payout-check", payout::check(&dir, &params, words::typed_amount(amount)?))?);
            return Ok(());
        }
        ["payout-mine", how @ ("fast" | "light" | "off"), ref count @ ..] if count.len() < 2 => {
            let threads = count.first().map_or(Ok(1), |n| n.parse()).map_err(|_| "ungültige Anzahl")?;
            let mode = if how == "fast" { Mode::Fast } else { Mode::Light };
            println!("{}", words::reply("payout-mine", payout::mine(&dir, &params, (how != "off").then_some((mode, threads))))?);
            return Ok(());
        }
        ["reach", host, ref ports @ ..] if !ports.is_empty() => {
            let ports: Vec<u16> = ports.iter().map(|p| p.parse()).collect::<std::result::Result<_, _>>().map_err(|_| "ungültiger Port")?;
            let targets = ports.iter().map(|p| Target::parse(host, *p)).collect::<std::result::Result<Vec<_>, _>>()?;
            // Hat die Node hier ein Tor, benutzen wir es, denn zwei im selben Ordner stören sich. Eine öffentliche hat keins.
            let cover = match node::control::send(&dir, "tor") {
                Some(way) if Way::read(&way) != Way::Direct => Cover::new({
                    let dir = dir.clone();
                    move || Way::read(&node::control::send(&dir, "tor").unwrap_or(Err(String::new())))
                }),
                _ => tor::Tor::new(&dir, tor::program()).cover(),
            };
            let open = marbles::dial::reach(&Links { cover: Some(cover), ..Links::default() }, &targets)?;
            for (port, open) in ports.iter().zip(&open) {
                println!("{port} {}", if *open { "open" } else { "closed" });
            }
            // Für Skripte: Null heißt, alles ist offen.
            std::process::exit(i32::from(open.contains(&false)));
        }
        ["light", ref command @ ..] if !command.is_empty() => {
            let command = if *command == ["refill"] { &["wallet-refill"] } else { command };
            let password = if NEEDS_PASSWORD.contains(&command[0]) { ask_password("Passwort: ")? } else { Zeroizing::default() };
            let config = light::Config { params: params.clone(), dir: dir.clone(), links, tor: tor.map(|engine| tor::Tor::new(&dir, engine)), make_pow: || Box::new(RandomX::default()) };
            let mut wallet = Light::open(config)?;
            const UNKNOWN: &str = "unbekannter Befehl, siehe marbles help";
            let mut ask = |words: &[&str]| wallet.command(words).unwrap_or(Err(UNKNOWN.into()));
            let reply = if NEEDS_PASSWORD.contains(&command[0]) {
                let mut node = |line: &str| ask(&line.split(' ').collect::<Vec<_>>());
                Signer { dir: &dir, params: &params, node: &mut node }.run(command, &password)
            } else {
                ask(command)
            };
            println!("{}", words::reply(command[0], reply)?);
            return Ok(());
        }
        _ => {}
    }

    // Entwürfe stehen in Dateien, die Node bekommt ihren Inhalt.
    let mut words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    let draft_file = (words[0] == "shared-sign" && words.len() == 2).then(|| PathBuf::from(&words[1]));
    if let Some(file) = &draft_file {
        let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
        words[1] = text.trim().to_string();
    }
    // Eine laufende Node beantwortet den Befehl, sonst öffnen wir die Daten selbst.
    let mut offline = None;
    let mut execute = |words: &[&str]| -> Result<Option<String>> {
        if offline.is_none()
            && let Some(reply) = node::control::send(&dir, &Zeroizing::new(words.join(" ")))
        {
            return Ok(Some(reply?));
        }
        if offline.is_none() {
            offline = Some(Ledger::open(params.clone(), &dir, Box::new(RandomX::default()))?);
        }
        let ledger = offline.as_mut().expect("eben geöffnet");
        let Some(reply) = ledger.command(words).transpose()? else { return Ok(None) };
        let note = "\nKeine Node läuft, verschickt wird beim nächsten Start mit: marbles run";
        Ok(Some(if ledger.pool.secret().next().is_none() { reply } else { reply + note }))
    };
    // Das Passwort bleibt in diesem Prozess, die Node bekommt nur fertige Zahlungen.
    macro_rules! sign {
        ($words:expr, $password:expr) => {{
            let mut node = |line: &str| match execute(&line.split(' ').collect::<Vec<_>>()) {
                Ok(reply) => reply.ok_or("unbekannter Befehl".to_string()),
                Err(e) => Err(e.to_string()),
            };
            Signer { dir: &dir, params: &params, node: &mut node }.run($words, $password)
        }};
    }
    if let Some(file) = &draft_file {
        out!("{}\n", sign!(&["shared-show", &words[1]], "")?);
        if !["ja", "yes"].contains(&ask("Unterschreiben? (ja/nein) ")?.trim()) {
            return Err(format!("nicht unterschrieben: {}", file.display()).into());
        }
    }
    let signed = if words[0] == "shared-show" {
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        Some(sign!(&words, "")?)
    } else if NEEDS_PASSWORD.contains(&words[0].as_str()) {
        let password = ask_password("Passwort: ")?;
        if password.is_empty() {
            return Err("kein Passwort eingegeben".into());
        }
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        Some(sign!(&words, &password)?)
    } else {
        None
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let reply = if signed.is_some() { signed } else { execute(&words)? };
    if let Some(reply) = reply {
        if !Draft::is(&reply) {
            println!("{}", words::reply(words[0], Ok(reply))?);
            return Ok(());
        }
        let file = draft_file.unwrap_or_else(|| format!("entwurf-{}.txt", now()).into());
        std::fs::write(&file, reply + "\n").map_err(|e| format!("{}: {e}", file.display()))?;
        out!(
            "Es fehlen noch Unterschriften. Gib diese Datei weiter: {}\n\
             Der Nächste unterschreibt mit: marbles shared-sign DATEI",
            file.display()
        );
        return Ok(());
    }

    let Some(mut ledger) = offline else { return Err("keine Antwort".into()) };
    match words[..] {
        ["mine"] | ["mine", _] => {
            let count: u64 = words.get(1).map_or(Ok(1), |n| n.parse())?;
            let to = ledger.wallet()?.address;
            // Ohne Netz gibt es niemanden, vor dem etwas verborgen sein müsste.
            ledger.pool.show_all(&ledger.chain);
            let mut miner = Miner::new(mode, threads);
            for _ in 0..count {
                loop {
                    let (seed, mut block) = ledger.template(to);
                    let out = miner.search(seed, &block.header, Duration::from_secs(30), &|| false)?;
                    let rate = out.hashes as f64 / out.elapsed.as_secs_f64();
                    if let Some(nonce) = out.nonce {
                        block.header.nonce = nonce;
                        out!(
                            "Block {} gefunden: {} ({} Txs, {rate:.0} H/s)",
                            block.header.height,
                            block.header.id(),
                            block.txs.len()
                        );
                        ledger.accept(block)?;
                        break;
                    }
                    out!("suche weiter … {rate:.0} H/s, Schwierigkeit {}", block.header.difficulty);
                }
            }
        }
        ["peers"] | ["stop"] => return Err("keine laufende Node gefunden".into()),
        _ => return Err(format!("unbekannter Befehl\n\n{HELP}").into()),
    }
    Ok(())
}
