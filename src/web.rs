use std::io::{Read, copy, sink};
use std::sync::Arc;
use std::thread;

use serde_json::{Map, Value, json};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::app::{App, Choice, ORG, check_choice};
use crate::source::R;

const PAGE: &str = include_str!("../page.html");
const BODY_LIMIT: usize = 20_000;
const FAR_TOO_BIG: usize = 1_000_000;
const SAFE_TO_DROP: u64 = 64_000_000;

struct Reply(u16, String, &'static str);

pub fn serve(server: &Server, port: u16, app: &Arc<App>) {
    for mut request in server.incoming_requests() {
        let app = Arc::clone(app);
        thread::spawn(move || {
            let claimed = request.body_length().unwrap_or(0);
            let too_big = claimed > FAR_TOO_BIG;
            if too_big {
                let read = copy(request.as_reader(), &mut sink()).unwrap_or(0);
                if (claimed as u64).saturating_sub(read) > SAFE_TO_DROP {
                    std::mem::forget(request);
                    return;
                }
            }
            let Reply(code, text, kind) = if too_big {
                Reply(413, "too large".into(), "text/plain")
            } else {
                handle(&app, &mut request, port)
            };
            let kind = format!("Content-Type: {kind}; charset=utf-8");
            let mut answer = Response::from_string(text).with_status_code(code);

            for line in [
                kind.as_str(),
                "Cache-Control: no-store",
                "X-Frame-Options: DENY",
                "Content-Security-Policy: frame-ancestors 'none'",
                "X-Content-Type-Options: nosniff",
            ] {
                if let Ok(head) = line.parse::<Header>() {
                    answer.add_header(head);
                }
            }

            let _ = request.respond(answer);
        });
    }
}

fn handle(app: &App, request: &mut Request, port: u16) -> Reply {
    let head = |name: &'static str| {
        let hits = request.headers().iter().find(|h| h.field.equiv(name));
        hits.map(|h| h.value.as_str().to_string())
            .unwrap_or_default()
    };

    let host = head("Host");
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return forbidden();
    }

    let from_page = head("X-PR-Karte") == "1";
    let path = request.url().to_string();
    match (request.method(), path.as_str()) {
        (Method::Get, "/") => Reply(200, PAGE.into(), "text/html"),
        (Method::Get, "/daten") => Reply(200, data(app).to_string(), "application/json"),
        (Method::Get, "/status") => {
            if from_page {
                let uptime = app.uptime();
                app.lock(&app.pace).page = uptime;
            }
            Reply(200, app.status_json().to_string(), "application/json")
        }
        (Method::Get, _) => Reply(404, "not found".into(), "text/plain"),
        (Method::Post, "/aktualisieren") if from_page => {
            let running = app.lock(&app.status).running;
            if !running {
                app.load_now();
            }
            Reply(202, "{}".into(), "application/json")
        }
        (Method::Post, "/projekte") if from_page => {
            let Ok(choice) = parse_choice(request) else {
                return Reply(400, "bad request".into(), "text/plain");
            };
            if let Err(e) = app.save_choice(&choice) {
                app.log("ERROR", &e.to_string());
                return Reply(500, "cannot save".into(), "text/plain");
            }
            app.load_now();
            Reply(202, "{}".into(), "application/json")
        }
        _ => forbidden(),
    }
}

fn forbidden() -> Reply {
    Reply(403, "forbidden".into(), "text/plain")
}

fn parse_choice(request: &mut Request) -> R<Choice> {
    if request.body_length().is_none_or(|n| n > BODY_LIMIT) {
        return Err("length".into());
    }
    let mut raw = Vec::new();
    let body = request.as_reader().take(BODY_LIMIT as u64);
    { body }.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    check_choice(&serde_json::from_slice(&raw).map_err(|e| e.to_string())?)
}

fn data(app: &App) -> Value {
    let mut d = app.read_store();
    let mut out = Map::new();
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
        out.insert(k.into(), d[k].take());
    }
    let prs = match d["prs"].take() {
        Value::Object(prs) => prs.into_iter().map(|(_, p)| p).collect(),
        _ => json!([]),
    };
    out.insert("prs".into(), prs);
    out.insert("org".into(), ORG.into());
    out.insert("wahl".into(), json!(app.read_choice().map(|w| w.json())));
    out.into()
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::time::Duration;

    use super::*;

    fn start() -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = Server::from_listener(listener, None).unwrap();
        let app = Arc::new(App::fake(|_, _| Ok(json!({}))));
        thread::spawn(move || serve(&server, port, &app));
        port
    }

    fn send(port: u16, head: &str, body: &[u8]) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(format!("{head}\r\nConnection: close\r\n\r\n").as_bytes())
            .unwrap();
        stream.write_all(body).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    fn oversized_requests_are_answered_and_closed() {
        let port = start();
        let head = "POST /projekte HTTP/1.1\r\nHost: other.example\r\nContent-Length: 2000000";
        assert!(send(port, head, &vec![b'x'; 2_000_000]).starts_with("HTTP/1.1 413"));
        assert!(send(port, head, b"only a part").starts_with("HTTP/1.1 413"));
    }

    #[test]
    fn only_the_own_page_may_use_the_service() {
        let port = start();
        let get = |host: &str| send(port, &format!("GET /status HTTP/1.1\r\nHost: {host}"), b"");
        assert!(get("other.example").starts_with("HTTP/1.1 403"));
        let own = get(&format!("127.0.0.1:{port}"));
        assert!(own.starts_with("HTTP/1.1 200"));
        assert!(own.contains("X-Frame-Options: DENY"));
        let head = format!("POST /aktualisieren HTTP/1.1\r\nHost: 127.0.0.1:{port}");
        assert!(send(port, &head, b"").starts_with("HTTP/1.1 403"));
    }
}
