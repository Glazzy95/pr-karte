//! Der Webdienst auf 127.0.0.1: die Seite, ihre Daten und zwei Knöpfe.

use std::io::Read;
use std::sync::Arc;
use std::thread;

use serde_json::{Map, Value, json};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::karte::{Karte, ORG, Wahl, pruefe_wahl};
use crate::quelle::R;

const SEITE: &str = include_str!("../seite.html");
const GRENZE: usize = 20_000;
const VIEL_ZU_GROSS: usize = 1_000_000;

struct Antwort(u16, String, &'static str);

pub fn bediene(server: &Server, port: u16, karte: &Arc<Karte>) {
    for mut anfrage in server.incoming_requests() {
        // tiny_http belegt beim Aufräumen so viel Speicher, wie Content-Length behauptet.
        // shortcut: die Verbindung bleibt offen, bis der Absender geht; weg, sobald tiny_http das begrenzt
        if anfrage.body_length().is_some_and(|n| n > VIEL_ZU_GROSS) {
            std::mem::forget(anfrage);
            continue;
        }
        let karte = Arc::clone(karte);
        thread::spawn(move || {
            let Antwort(code, text, art) = beantworte(&karte, &mut anfrage, port);
            let art = format!("Content-Type: {art}; charset=utf-8");
            let mut antwort = Response::from_string(text).with_status_code(code);
            // Fremde Seiten sollen den Dienst weder einbetten noch Typen raten lassen
            for zeile in [
                art.as_str(),
                "Cache-Control: no-store",
                "X-Frame-Options: DENY",
                "Content-Security-Policy: frame-ancestors 'none'",
                "X-Content-Type-Options: nosniff",
            ] {
                if let Ok(kopf) = zeile.parse::<Header>() {
                    antwort.add_header(kopf);
                }
            }
            // Schließt der Browser vorher, fehlt niemandem etwas
            let _ = anfrage.respond(antwort);
        });
    }
}

fn beantworte(karte: &Karte, anfrage: &mut Request, port: u16) -> Antwort {
    let kopf = |name: &'static str| {
        let treffer = anfrage.headers().iter().find(|h| h.field.equiv(name));
        treffer
            .map(|h| h.value.as_str().to_string())
            .unwrap_or_default()
    };
    // Fremde Webseiten dürfen den lokalen Dienst nicht per DNS-Rebinding lesen.
    let host = kopf("Host");
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return verboten();
    }
    // Eigener Header: fremde Seiten können ihn ohne CORS-Freigabe nicht senden.
    let von_der_seite = kopf("X-PR-Karte") == "1";
    let pfad = anfrage.url().to_string();
    match (anfrage.method(), pfad.as_str()) {
        (Method::Get, "/") => Antwort(200, SEITE.into(), "text/html"),
        (Method::Get, "/daten") => Antwort(200, daten(karte).to_string(), "application/json"),
        (Method::Get, "/status") => {
            // Nur die offene Seite hält die Abrufe am Laufen; fremde GETs sollen das nicht können.
            if von_der_seite {
                let uhr = karte.uhr();
                karte.sperre(&karte.takt).seite = uhr;
            }
            Antwort(200, karte.status_json().to_string(), "application/json")
        }
        (Method::Get, _) => Antwort(404, "not found".into(), "text/plain"),
        (Method::Post, "/aktualisieren") if von_der_seite => {
            let laeuft = karte.sperre(&karte.status).laeuft;
            if !laeuft {
                karte.lade_jetzt();
            }
            Antwort(202, "{}".into(), "application/json")
        }
        (Method::Post, "/projekte") if von_der_seite => {
            let Ok(wahl) = lies_wahl(anfrage) else {
                return Antwort(400, "bad request".into(), "text/plain");
            };
            if let Err(e) = karte.speichere_wahl(&wahl) {
                karte.log("ERROR", &e.to_string());
                return Antwort(500, "cannot save".into(), "text/plain");
            }
            karte.lade_jetzt();
            Antwort(202, "{}".into(), "application/json")
        }
        _ => verboten(),
    }
}

fn verboten() -> Antwort {
    Antwort(403, "forbidden".into(), "text/plain")
}

fn lies_wahl(anfrage: &mut Request) -> R<Wahl> {
    if anfrage.body_length().is_none_or(|n| n > GRENZE) {
        return Err("Länge".into());
    }
    let mut roh = Vec::new();
    let koerper = anfrage.as_reader().take(GRENZE as u64);
    { koerper }
        .read_to_end(&mut roh)
        .map_err(|e| e.to_string())?;
    pruefe_wahl(&serde_json::from_slice(&roh).map_err(|e| e.to_string())?)
}

fn daten(karte: &Karte) -> Value {
    let mut d = karte.lies_bestand();
    let mut aus = Map::new();
    for k in [
        "issues",
        "meine",
        "zeit",
        "ich",
        "roadmap",
        "craft",
        "repos",
        "punkte",
        "vorschlag",
        "nachbarn",
        "gemergt",
        "mengen",
    ] {
        aus.insert(k.into(), d[k].take());
    }
    let prs = match d["prs"].take() {
        Value::Object(prs) => prs.into_iter().map(|(_, p)| p).collect(),
        _ => json!([]),
    };
    aus.insert("prs".into(), prs);
    aus.insert("org".into(), ORG.into());
    aus.insert(
        "wahl".into(),
        json!(karte.lies_einstellungen().map(|w| w.json())),
    );
    aus.into()
}
