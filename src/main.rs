#![forbid(unsafe_code)]

mod app;
mod clock;
mod craft_status;
mod roadmap;
mod source;
mod web;

use std::env;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use clap::Parser;
use tiny_http::Server;

use app::{App, VERSION};

#[derive(Parser)]
#[command(
    version,
    about = "Local map of the Craft apps' open PRs / Lokale Karte der offenen PRs der Craft-Apps"
)]
struct Args {
    #[arg(long, alias = "neu", help = "Full reload / Alles neu laden")]
    reload: bool,
    #[arg(long, alias = "nur-laden", help = "Fetch and exit / Laden und enden")]
    fetch_only: bool,
    #[arg(long, alias = "kein-browser", help = "No browser / Kein Browser")]
    no_browser: bool,
    #[arg(
        long,
        alias = "ordner",
        value_name = "PATH",
        help = "Folder for data and log / Ordner für Daten und Log"
    )]
    dir: Option<PathBuf>,
    #[arg(long, default_value_t = 47835)]
    port: u16,
}

fn data_dir() -> Option<PathBuf> {
    let out = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let base = if cfg!(windows) {
        out("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        out("HOME").map(|p| p.join("Library/Application Support"))
    } else {
        out("XDG_DATA_HOME").or_else(|| out("HOME").map(|p| p.join(".local/share")))
    };
    base.map(|b| b.join("pr-karte"))
}

fn open_browser(address: &str) {
    let (program, leading): (_, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    let mut command = Command::new(program);
    command
        .args(leading)
        .arg(address)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if command.spawn().is_err() {
        println!("Please open / Bitte selbst öffnen: {address}");
    }
}

fn is_pr_karte(port: u16) -> bool {
    let target = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&target, Duration::from_secs(1)) else {
        return false;
    };
    let timeout = Some(Duration::from_secs(2));
    if stream.set_read_timeout(timeout).is_err() || stream.set_write_timeout(timeout).is_err() {
        return false;
    }

    let request =
        format!("GET /status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut raw = Vec::new();

    let _ = stream.read_to_end(&mut raw);
    let answer = String::from_utf8_lossy(&raw);
    answer.starts_with("HTTP/1.")
        && answer.split_whitespace().nth(1) == Some("200")
        && answer.contains("\"version\"")
}

fn main() -> ExitCode {
    let a = Args::parse();
    if a.port == 0 {
        eprintln!("--port 0 is not usable, please pick a port / --port 0 geht nicht");
        return ExitCode::from(2);
    }
    let Some(dir) = a.dir.or_else(data_dir) else {
        eprintln!("No data folder, please use --dir / Kein Datenordner, bitte --dir angeben");
        return ExitCode::from(2);
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("{}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    let (app, waker) = App::new(dir);
    let app = Arc::new(app);
    let (log, before) = (Arc::clone(&app), std::panic::take_hook());

    std::panic::set_hook(Box::new(move |p| {
        before(p);
        log.log("CRITICAL", &format!("Crash: {p}"));
        std::process::exit(101);
    }));

    if a.fetch_only {
        let ok = app.refresh(a.reload);
        println!("{}", app.status_json());
        let complete = ok && app.lock(&app.status).errors.is_empty();
        return if complete {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let address = format!("http://127.0.0.1:{}/", a.port);
    let listener = match TcpListener::bind(("127.0.0.1", a.port)) {
        Ok(listener) => listener,
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            if !is_pr_karte(a.port) {
                eprintln!(
                    "Port {}: in use by another program / belegt von einem anderen Programm",
                    a.port
                );
                return ExitCode::FAILURE;
            }
            println!("Already running / Läuft schon: {address}");
            if a.reload {
                println!(
                    "--reload: close the PR-Karte window first / erst das Fenster PR-Karte schließen"
                );
                return ExitCode::FAILURE;
            }
            if !a.no_browser {
                open_browser(&address);
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("Port {}: {e}", a.port);
            return ExitCode::FAILURE;
        }
    };
    let server = match Server::from_listener(listener, None) {
        Ok(server) => server,
        Err(e) => {
            eprintln!("Port {}: {e}", a.port);
            return ExitCode::FAILURE;
        }
    };
    app.log("INFO", "Start");
    app.restore_login();
    app.load_now();
    let loader = Arc::clone(&app);
    thread::spawn(move || loader.run_loop(&waker, a.reload));
    println!("PR-Karte {VERSION}: {address}  (close window to stop / Fenster schließen beendet)");
    if !a.no_browser {
        open_browser(&address);
    }
    web::serve(&server, a.port, &app);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_answer(answer: &'static [u8]) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (mut connection, _) = listener.accept().unwrap();
            let mut request = [0u8; 512];
            let _ = connection.read(&mut request);
            let _ = connection.write_all(answer);
        });
        port
    }

    #[test]
    fn foreign_service_is_not_pr_karte() {
        let port = fake_answer(b"HTTP/1.1 200 OK\r\n\r\n<html>foreign</html>");
        assert!(!is_pr_karte(port));
    }

    #[test]
    fn status_with_version_is_pr_karte() {
        let port = fake_answer(b"HTTP/1.1 200 OK\r\n\r\n{\"version\":\"3.0.0\"}");
        assert!(is_pr_karte(port));
    }
}
