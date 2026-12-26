#![forbid(unsafe_code)]
//! pr-karte: lokale Seite mit den offenen PRs, Roadmaps und eigenen Punkten der Craft-Apps.
//! Liest nur: GitHub über das angemeldete `gh`, den SoundCraft-Plan über `curl`.

mod craft_status;
mod dienst;
mod karte;
mod quelle;
mod roadmap;
mod zeit;

use std::env;
use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::thread;

use clap::Parser;
use tiny_http::Server;

use karte::{Karte, VERSION};

/// Lokale Karte der offenen PRs der Craft-Apps / local map of the Craft apps' open PRs
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Alles neu laden / full reload
    #[arg(long)]
    neu: bool,
    /// Laden und enden / fetch and exit
    #[arg(long)]
    nur_laden: bool,
    /// Kein Browser / no browser
    #[arg(long)]
    kein_browser: bool,
    /// Ordner für Daten und Log / folder for data and log
    #[arg(long, value_name = "PFAD")]
    ordner: Option<PathBuf>,
    #[arg(long, default_value_t = 47835)]
    port: u16,
}

/// Wo das System Programmdaten erwartet; `cargo install` hat keinen eigenen Ordner dafür.
fn datenordner() -> Option<PathBuf> {
    let aus = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let basis = if cfg!(windows) {
        aus("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        aus("HOME").map(|p| p.join("Library/Application Support"))
    } else {
        aus("XDG_DATA_HOME").or_else(|| aus("HOME").map(|p| p.join(".local/share")))
    };
    basis.map(|b| b.join("pr-karte"))
}

fn oeffne(adresse: &str) {
    let (programm, vorne): (_, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    let mut befehl = Command::new(programm);
    befehl
        .args(vorne)
        .arg(adresse)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if befehl.spawn().is_err() {
        println!("Bitte selbst öffnen / please open: {adresse}");
    }
}

fn main() -> ExitCode {
    let a = Args::parse();
    let Some(ordner) = a.ordner.or_else(datenordner) else {
        eprintln!("Kein Datenordner, bitte --ordner angeben / no data folder, please use --ordner");
        return ExitCode::from(2);
    };
    if let Err(e) = std::fs::create_dir_all(&ordner) {
        eprintln!("{}: {e}", ordner.display());
        return ExitCode::FAILURE;
    }
    let (karte, wecker) = Karte::neu(ordner);
    let karte = Arc::new(karte);
    let (log, vorher) = (Arc::clone(&karte), std::panic::take_hook());
    // Ohne den Ladefaden stünde die Seite still, ohne es zu sagen; darum endet dann alles
    std::panic::set_hook(Box::new(move |p| {
        vorher(p);
        log.log("CRITICAL", &format!("Absturz: {p}"));
        std::process::exit(101);
    }));

    if a.nur_laden {
        let ok = karte.aktualisiere(a.neu);
        println!("{}", karte.status_json());
        let ganz = ok && karte.sperre(&karte.status).fehler.is_empty();
        return if ganz {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let adresse = format!("http://127.0.0.1:{}/", a.port);
    let leitung = match TcpListener::bind(("127.0.0.1", a.port)) {
        Ok(leitung) => leitung,
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            println!("Läuft schon / already running: {adresse}");
            if a.neu {
                println!(
                    "--neu: erst das Fenster PR-Karte schließen / close the PR-Karte window first"
                );
                return ExitCode::FAILURE;
            }
            if !a.kein_browser {
                oeffne(&adresse);
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("Port {}: {e}", a.port);
            return ExitCode::FAILURE;
        }
    };
    let server = match Server::from_listener(leitung, None) {
        Ok(server) => server,
        Err(e) => {
            eprintln!("Port {}: {e}", a.port);
            return ExitCode::FAILURE;
        }
    };
    karte.log("INFO", "Start");
    karte.erinnere();
    karte.lade_jetzt();
    let laden = Arc::clone(&karte);
    thread::spawn(move || laden.dauerlauf(&wecker, a.neu));
    println!("PR-Karte {VERSION}: {adresse}  (Fenster schließen beendet / close window to stop)");
    if !a.kein_browser {
        oeffne(&adresse);
    }
    dienst::bediene(&server, a.port, &karte);
    ExitCode::SUCCESS
}
