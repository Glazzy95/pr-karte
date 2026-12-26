//! Woher die Daten kommen: `gh` und `curl` als Programme, dazu Helfer zum Lesen der Antworten.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Fehler {
    /// `gh` fehlt oder ist nicht angemeldet; die Seite erklärt den nächsten Schritt.
    Hilfe(&'static str),
    Andere(String),
}

pub type R<T> = Result<T, Fehler>;

impl fmt::Display for Fehler {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Fehler::Hilfe(s) => f.write_str(s),
            Fehler::Andere(s) => f.write_str(s),
        }
    }
}

impl From<String> for Fehler {
    fn from(s: String) -> Self {
        Fehler::Andere(s)
    }
}

impl From<&str> for Fehler {
    fn from(s: &str) -> Self {
        Fehler::Andere(s.into())
    }
}

pub struct Lauf {
    pub ok: bool,
    pub aus: String,
    pub fehler: String,
}

/// Programm starten, `eingabe` hineingeben, Ausgabe lesen; nach `frist` wird es beendet.
fn starte(befehl: &mut Command, eingabe: &str, frist: Duration) -> std::io::Result<Lauf> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        befehl.creation_flags(CREATE_NO_WINDOW);
    }
    let mut kind = befehl
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (stdin, stdout, stderr) = (kind.stdin.take(), kind.stdout.take(), kind.stderr.take());
    // Eigene Fäden: Ist eine Leitung voll, hinge das Programm sonst fest
    thread::scope(|s| {
        s.spawn(move || {
            // Endet das Programm vorher, zählt seine Fehlermeldung, nicht die zu volle Leitung
            stdin.map(|mut r| r.write_all(eingabe.as_bytes()))
        });
        let aus = s.spawn(|| lies(stdout));
        let fehler = s.spawn(|| lies(stderr));
        let start = Instant::now();
        let ende = loop {
            let stand = kind.try_wait();
            if let Ok(Some(ende)) = stand {
                break Ok(ende);
            }
            if stand.is_err() || start.elapsed() > frist {
                // Auch bei Fehlern beenden: sonst warten die Lesefäden auf ein laufendes Programm
                let _ = kind.kill();
                let _ = kind.wait();
                break match stand {
                    Err(e) => Err(e),
                    Ok(_) => Err(std::io::Error::from(ErrorKind::TimedOut)),
                };
            }
            thread::sleep(Duration::from_millis(20));
        };
        let aus = aus.join().unwrap_or_default();
        let fehler = fehler.join().unwrap_or_default();
        let ende = ende?;
        Ok(Lauf {
            ok: ende.success(),
            aus,
            fehler,
        })
    })
}

fn lies(leitung: Option<impl Read>) -> String {
    let mut roh = Vec::new();
    if let Some(mut l) = leitung {
        // Abgebrochenes fällt beim Lesen des JSON auf
        let _ = l.read_to_end(&mut roh);
    }
    String::from_utf8_lossy(&roh).into_owned()
}

pub fn gh(koerper: &str) -> R<Lauf> {
    let mut befehl = Command::new("gh");
    befehl.args(["api", "graphql", "--input", "-"]);
    starte(&mut befehl, koerper, Duration::from_secs(90)).map_err(|e| match e.kind() {
        ErrorKind::NotFound => Fehler::Hilfe("gh-fehlt"),
        ErrorKind::TimedOut => "timeout".into(),
        _ => format!("gh: {e}").into(),
    })
}

/// Öffentliche Seite über `curl` holen: spart eine eigene TLS-Bibliothek, jedes der drei Systeme bringt es mit.
pub fn webseite(url: &str) -> R<String> {
    let mut befehl = Command::new("curl");
    befehl.args([
        "-fsSL",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "20",
        "--max-filesize",
        "3000000",
    ]);
    befehl.args(["-A", "pr-karte", "--", url]);
    let lauf =
        starte(&mut befehl, "", Duration::from_secs(25)).map_err(|e| format!("curl: {e}"))?;
    if lauf.ok {
        Ok(lauf.aus)
    } else {
        Err(format!("curl: {}", lauf.fehler.trim()).into())
    }
}

/// Alle Einträge gleichzeitig bearbeiten; die Ergebnisse stehen in der Reihenfolge der Einträge.
pub fn parallel<T: Sync, E: Send>(eintraege: &[T], f: impl Fn(&T) -> E + Sync) -> Vec<E> {
    let f = &f;
    thread::scope(|s| {
        let faeden: Vec<_> = eintraege.iter().map(|x| s.spawn(move || f(x))).collect();
        faeden.into_iter().map(warte).collect()
    })
}

pub fn warte<E>(faden: thread::ScopedJoinHandle<E>) -> E {
    faden
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
}

// Fehlt ein Pflichtfeld, soll der Teil ausfallen und sein alter Stand bleiben, nicht still leer werden.

pub fn text<'a>(v: &'a Value, feld: &str) -> R<&'a str> {
    v[feld]
        .as_str()
        .ok_or_else(|| format!("Feld fehlt: {feld}").into())
}

pub fn zahl(v: &Value, feld: &str) -> R<i64> {
    v[feld]
        .as_i64()
        .ok_or_else(|| format!("Feld fehlt: {feld}").into())
}

/// Die Einträge einer GraphQL-Liste ohne die leeren.
pub fn knoten<'a>(v: &'a Value, feld: &str) -> R<Vec<&'a Value>> {
    let liste = v[feld]["nodes"]
        .as_array()
        .ok_or_else(|| format!("Liste fehlt: {feld}"))?;
    Ok(liste.iter().filter(|n| !n.is_null()).collect())
}

/// Wer etwas geschrieben hat; gelöschte Konten heißen bei GitHub „ghost“.
pub fn autor(v: &Value) -> &str {
    v["author"]["login"].as_str().unwrap_or("ghost")
}

pub fn ist_bot(v: &Value) -> bool {
    v["author"]["__typename"] == "Bot"
}

/// `repo#nummer` eines schon gekürzten Eintrags.
pub fn schluessel(p: &Value) -> String {
    format!("{}#{}", p["r"].as_str().unwrap_or_default(), p["n"])
}

pub fn repo_von(schluessel: &str) -> &str {
    schluessel.split('#').next().unwrap_or_default()
}

pub fn liste(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// Fester regulärer Ausdruck, einmal übersetzt.
#[macro_export]
macro_rules! re {
    ($muster:expr) => {{
        static R: std::sync::LazyLock<regex::Regex> =
            // Kann nicht scheitern: das Muster steht im Code, und die Tests benutzen es
            std::sync::LazyLock::new(|| regex::Regex::new($muster).expect("fester Ausdruck"));
        &*R
    }};
}
