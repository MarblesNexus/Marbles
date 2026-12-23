//! Marbles als Fenster für Windows und Linux. Zeigt nur an: Regeln, Schlüssel und Beträge
//! prüft der Kern, siehe `app/core`.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod core;
mod look;
mod marbles;
mod preview;
mod window;

use eframe::egui::ViewportBuilder;
use marbles_app::trf;
use marbles_app::words::{self, tr};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

struct Options {
    net: String,
    dir: Option<PathBuf>,
    peers: Vec<String>,
    preview: Option<PathBuf>,
    /// Nur für diesen Lauf, sonst gilt die gemerkte Wahl.
    lang: Option<words::Lang>,
    /// Kein Fenster, nur die Node für eins.
    helper: bool,
}

fn options() -> Result<Options, String> {
    let mut o = Options { net: marbles_app::usual_net().into(), dir: None, peers: vec![], preview: None, lang: None, helper: false };
    // Neben dem Programm darf eine Liste mit Nodes liegen, je Zeile eine.
    let list = std::env::current_exe().ok().and_then(|p| std::fs::read_to_string(p.with_file_name("marbles-nodes.txt")).ok());
    let lines = list.as_deref().unwrap_or_default().lines().map(str::trim);
    o.peers.extend(lines.filter(|l| !l.is_empty() && !l.starts_with('#')).map(Into::into));
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(trf!("{}: Wert fehlt", arg));
        match arg.as_str() {
            "--net" => o.net = value()?,
            "--data" => o.dir = Some(value()?.into()),
            "--peer" => o.peers.push(value()?),
            "--only-peers" => o.peers.push("nur-diese".into()),
            "--tor" => o.peers.push("tor".into()),
            "--node-helper" => o.helper = true,
            "--lang" => o.lang = Some(words::Lang::of(&value()?)),
            "--preview" => o.preview = Some(value()?.into()),
            _ => return Err(trf!("unbekannte Option {}. Es gibt: --net NAME, --data ORDNER, --peer ADRESSE, --only-peers, --tor, --lang de|en", arg)),
        }
    }
    Ok(o)
}

/// Befehl, mit dem das Fenster seine Node startet, mit denselben Optionen.
fn helper() -> std::io::Result<std::process::Command> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args(std::env::args_os().skip(1)).arg("--node-helper");
    Ok(command)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if marbles_app::tor_helper() {
        return Ok(());
    }
    words::set(words::device());
    let options = options()?;
    let home = || std::env::home_dir().map(|h| h.join(".marbles").join(&options.net));
    let dir = options.dir.clone().or_else(home).ok_or(tr("kein Home-Verzeichnis"))?;
    if options.helper {
        let session = marbles_app::Session::open(&options.net, &dir, &options.peers.join(" ")).ok_or(tr("Der Datenordner lässt sich nicht öffnen"))?;
        return Ok(session.serve()?);
    }
    marbles_app::tidy();
    match options.lang {
        Some(lang) => words::set(lang),
        None => words::start(&dir),
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default();
    let size = window::SIZE;
    let native = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Marbles")
            .with_app_id("marbles")
            .with_inner_size(size)
            .with_min_inner_size([780.0, 560.0])
            .with_icon(icon),
        multisampling: 0,
        ..Default::default()
    };
    eframe::run_native(
        "Marbles",
        native,
        Box::new(move |cc| {
            Ok(match options.preview {
                Some(folder) => Box::new(preview::Preview::new(&cc.egui_ctx, folder)),
                None => {
                    let mut window = window::Window::open(&cc.egui_ctx, &options.net, &dir, &options.peers.join(" "));
                    if let Some(gl) = &cc.gl {
                        window.pause = marbles::pause(gl);
                    }
                    Box::new(window)
                }
            })
        }),
    )?;
    // Hier ist alles gespeichert und die Node beendet.
    if window::RESTART.load(Ordering::Relaxed) {
        marbles_app::restart(false)?;
    }
    Ok(())
}
