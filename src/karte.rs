//! Zustand des Dienstes und die Abrufe: was wann geladen wird und wie es in `daten` landet.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::quelle::{
    self, Fehler, Lauf, R, autor, ist_bot, knoten, liste, parallel, repo_von, schluessel, text,
    warte, zahl,
};
use crate::{craft_status, re, roadmap, zeit};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const ORG: &str = "storytold";
/// So oft wird ein Repo ganz neu geladen: Änderungen allein verpassen zum Beispiel verlorene Schreibrechte.
const VOLL_NACH: i64 = 86_400;
// Craft Status kostet je Projekt etwa so viele der 5000 GitHub-Punkte pro Stunde. Teure Projekte
// (ab CRAFT_KLEIN) kommen deshalb seltener dran, im Schnitt mit CRAFT_JE_STUNDE Punkten.
const CRAFT_KLEIN: f64 = 400.0;
const CRAFT_JE_STUNDE: f64 = 700.0;
const CRAFT_RESERVE: f64 = 1000.0;
/// Eine Datei in mehr offenen PRs zeigt keinen Nachbarn. Gemessen an 2600 PRs: darüber liegen Cargo.lock,
/// CHANGELOG.md, README.md und Sammeldateien wie lib.rs. Ein Anteil taugt nicht: README.md hat 4 %,
/// Quelldateien haben bis 32 %.
const RAUSCH_AB: usize = 20;
const GEMERGT_TAGE: i64 = 14;
/// Fünf Minuten Überlappung, falls die Uhr dieses Rechners vorgeht
const UEBERLAPPUNG: i64 = 300;
const GH_GLEICHZEITIG: usize = 8;

// Selbst aktualisieren, solange eine Seite offen ist: kleine Abfrage oft, alles selten. In Sekunden.
const KURZ_ALLE: f64 = 120.0;
/// statt KURZ_ALLE, solange das Kontingent knapp ist
const SPARSAM_ALLE: f64 = 600.0;
const VOLL_ALLE: f64 = 1800.0;
const SEITE_WEG: f64 = 180.0;
/// darunter kein voller Abruf, das Kontingent teilen sich alle gh-Nutzer
const REST_MINDESTENS: i64 = 1500;

macro_rules! pr_felder {
    () => {
        "number title state isDraft createdAt updatedAt repository{name}
author{login __typename}
latestOpinionatedReviews(first:10,writersOnly:true){nodes{state author{login}}}
closingIssuesReferences(first:5){nodes{number title state repository{name}}}"
    };
}
const Q_REPOS: &str =
    "query($org:String!,$nach:String){viewer{login} rateLimit{remaining} organization(login:$org){
repositories(first:100,after:$nach,isArchived:false,privacy:PUBLIC){pageInfo{hasNextPage endCursor}
nodes{name description pullRequests(states:OPEN){totalCount} issues(states:OPEN){totalCount}}}}}";
const Q_PRS: &str = concat!(
    "query($org:String!,$repo:String!,$nach:String,$st:[PullRequestState!]){
repository(owner:$org,name:$repo){pullRequests(first:100,after:$nach,states:$st,
orderBy:{field:UPDATED_AT,direction:DESC}){pageInfo{hasNextPage endCursor}
nodes{",
    pr_felder!(),
    "}}}}"
);
const Q_SUCHE: &str = concat!(
    "query($q:String!,$nach:String){search(query:$q,type:ISSUE,first:100,after:$nach){
pageInfo{hasNextPage endCursor} nodes{
...on PullRequest{",
    pr_felder!(),
    "}
...on Issue{number title updatedAt repository{name} author{login}
assignees(first:5){nodes{login}}
timelineItems(last:50,itemTypes:[CROSS_REFERENCED_EVENT]){nodes{...on CrossReferencedEvent{
source{...on PullRequest{number state repository{name owner{login}}}}}}}}}}}"
);
// Eigene Abfrage statt Feld in Q_PRS: dort dauerte eine Seite gemessen 3 bis 4 s statt 1 s, und das für jedes Repo.
const Q_DATEIEN: &str =
    "query($org:String!,$repo:String!,$nach:String){repository(owner:$org,name:$repo){
pullRequests(first:100,after:$nach,states:OPEN){pageInfo{hasNextPage endCursor}
nodes{number files(first:100){nodes{path}}}}}}";
const Q_GEMERGT: &str =
    "query($org:String!,$repo:String!,$nach:String){repository(owner:$org,name:$repo){
pullRequests(first:100,after:$nach,states:MERGED,orderBy:{field:UPDATED_AT,direction:DESC}){
pageInfo{hasNextPage endCursor} nodes{number title mergedAt updatedAt author{login __typename}
closingIssuesReferences(first:5){nodes{number title state repository{name}}}}}}}";

#[derive(Default)]
pub struct Status {
    pub laeuft: bool,
    pub fertig: usize,
    pub gesamt: usize,
    pub fehler: Vec<String>,
    pub stempel: i64,
    pub geprueft: Option<String>,
    pub hilfe: Option<String>,
}

/// Wann zuletzt etwas geschah, in Sekunden der Uhr `Karte::uhr`.
#[derive(Clone, Copy)]
pub struct Takt {
    pub seite: f64,
    kurz: f64,
    voll: f64,
    rest: i64,
}

#[derive(Debug, PartialEq)]
enum Art {
    Voll,
    Kurz,
}

pub struct Wahl {
    pub projekte: Vec<String>,
    pub alle: bool,
}

struct Repo {
    name: String,
    prs: i64,
    issues: i64,
}

type GhLauf = Box<dyn Fn(&str) -> R<Lauf> + Send + Sync>;
type Webseite = Box<dyn Fn(&str) -> R<String> + Send + Sync>;

pub struct Karte {
    ordner: PathBuf,
    gh_lauf: GhLauf,
    pub webseite: Webseite,
    /// Vor dem zweiten Versuch, doppelt vor dem dritten
    pause: Duration,
    pub status: Mutex<Status>,
    pub takt: Mutex<Takt>,
    ich: Mutex<String>,
    /// Windows kann eine Datei nicht ersetzen, während ein anderer Faden sie liest
    dateien: Mutex<()>,
    protokoll: Mutex<()>,
    /// Freie Plätze für gleichzeitige `gh`-Aufrufe
    plaetze: Mutex<usize>,
    platz_frei: Condvar,
    start: Instant,
    /// Alle Abrufe laufen nacheinander im Dauerlauf; ein Klick weckt ihn nur.
    anstoss: Sender<()>,
}

impl Karte {
    pub fn neu(ordner: PathBuf) -> (Self, Receiver<()>) {
        let (anstoss, wecker) = channel();
        let nie = f64::NEG_INFINITY;
        let karte = Karte {
            ordner,
            gh_lauf: Box::new(quelle::gh),
            webseite: Box::new(quelle::webseite),
            pause: Duration::from_secs(3),
            // Beginnt je Start höher, damit ein alter Tab die neuen Daten bemerkt
            status: Mutex::new(Status {
                stempel: zeit::jetzt(),
                ..Status::default()
            }),
            takt: Mutex::new(Takt {
                seite: nie,
                kurz: nie,
                voll: nie,
                rest: 5000,
            }),
            ich: Mutex::default(),
            dateien: Mutex::default(),
            protokoll: Mutex::default(),
            plaetze: Mutex::new(GH_GLEICHZEITIG),
            platz_frei: Condvar::new(),
            start: Instant::now(),
            anstoss,
        };
        (karte, wecker)
    }

    /// Eine Panik beendet das Programm (siehe main), darum ist ein vergiftetes Schloss hier ohne Belang.
    pub fn sperre<'a, T>(&self, m: &'a Mutex<T>) -> MutexGuard<'a, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn ich(&self) -> String {
        self.sperre(&self.ich).clone()
    }

    pub fn uhr(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// Einen ausgefallenen Teil einmal vermerken; die Seite nennt ihn.
    pub fn melde(&self, teil: &str) {
        let mut s = self.sperre(&self.status);
        if !s.fehler.iter().any(|f| f == teil) {
            s.fehler.push(teil.into());
        }
    }

    pub fn log(&self, stufe: &str, meldung: &str) {
        let _einer = self.sperre(&self.protokoll);
        let datei = self.ordner.join("pr-karte.log");
        if fs::metadata(&datei).is_ok_and(|m| m.len() > 1_000_000) {
            let _ = fs::rename(&datei, self.ordner.join("pr-karte.log.1"));
        }
        let zeile = format!("{} {stufe} {VERSION} {meldung}\n", zeit::iso(zeit::jetzt()));
        let offen = OpenOptions::new().create(true).append(true).open(&datei);
        // Ein volles Laufwerk soll die Karte nicht anhalten
        if offen
            .and_then(|mut f| f.write_all(zeile.as_bytes()))
            .is_err()
        {
            eprint!("{zeile}");
        }
    }

    pub fn status_json(&self) -> Value {
        let s = self.sperre(&self.status);
        json!({
            "laeuft": s.laeuft, "fertig": s.fertig, "gesamt": s.gesamt, "fehler": s.fehler,
            "version": VERSION, "stempel": s.stempel, "geprueft": s.geprueft, "hilfe": s.hilfe,
        })
    }

    // ---- GitHub ----

    /// GraphQL über gh; drei Versuche, weil GitHub bei großen Seiten oft 502 meldet.
    ///
    /// `teilweise`: einzelne tote Nummern sind erlaubt, der Rest der Antwort zählt.
    pub fn gh(&self, query: &str, variablen: Value, teilweise: bool) -> R<Value> {
        let koerper = json!({"query": query, "variables": variablen}).to_string();
        // Bei einer Teilantwort zählt nur, wenn jeder Fehler ein toter Verweis ist
        let nur_tote = |v: &Value| liste(&v["errors"]).iter().all(|f| f["type"] == "NOT_FOUND");
        let mut fehler = Fehler::Andere(String::new());
        for versuch in 0..3 {
            if versuch > 0 {
                thread::sleep(self.pause * versuch);
            }
            let lauf = match self.mit_platz(|| (self.gh_lauf)(&koerper)) {
                Ok(lauf) => lauf,
                Err(Fehler::Hilfe(h)) => return Err(Fehler::Hilfe(h)),
                Err(e) => {
                    fehler = e;
                    continue;
                }
            };
            if lauf.ok || teilweise {
                match serde_json::from_str::<Value>(&lauf.aus) {
                    Ok(mut v) if v["data"].is_object() && (!teilweise || nur_tote(&v)) => {
                        return Ok(v["data"].take());
                    }
                    _ if lauf.ok => return Err("Antwort von GitHub nicht lesbar".into()),
                    _ => {}
                }
            }
            let meldung: String = lauf.fehler.trim().chars().take(300).collect();
            if meldung.contains("gh auth login") || meldung.contains("Bad credentials") {
                return Err(Fehler::Hilfe("gh-login"));
            }
            let limit = meldung.to_lowercase().contains("rate limit");
            fehler = meldung.into();
            if limit {
                // Weitere Versuche kosten nur; faellig() wartet, bis wieder genug da ist
                self.sperre(&self.takt).rest = 0;
                self.sperre(&self.status).hilfe = Some("limit".into());
                break;
            }
        }
        Err(fehler)
    }

    fn mit_platz<T>(&self, f: impl FnOnce() -> T) -> T {
        let frei = self.sperre(&self.plaetze);
        let mut frei = self
            .platz_frei
            .wait_while(frei, |n| *n == 0)
            .unwrap_or_else(PoisonError::into_inner);
        *frei -= 1;
        drop(frei);
        let ergebnis = f();
        *self.sperre(&self.plaetze) += 1;
        self.platz_frei.notify_one();
        ergebnis
    }

    /// Alle Seiten einer Abfrage an `f` geben, bis keine mehr kommt oder `f` false liefert.
    /// `pfad` zeigt auf das Objekt mit `pageInfo`.
    pub fn seiten(
        &self,
        query: &str,
        mut variablen: Value,
        pfad: &str,
        mut f: impl FnMut(&Value) -> R<bool>,
    ) -> R<()> {
        variablen["nach"] = Value::Null;
        loop {
            let antwort = self.gh(query, variablen.clone(), false)?;
            let info = antwort.pointer(pfad).map(|s| &s["pageInfo"]);
            let info = info
                .filter(|i| i.is_object())
                .ok_or("Seite ohne pageInfo")?;
            if !f(&antwort)? || info["hasNextPage"] != true {
                return Ok(());
            }
            // Ohne Cursor bekäme GitHub dieselbe erste Seite immer wieder
            let nach = info["endCursor"].as_str().filter(|c| !c.is_empty());
            variablen["nach"] = Value::from(nach.ok_or("Seite ohne endCursor")?);
        }
    }

    fn suche(&self, q: &str) -> R<Vec<Value>> {
        // shortcut: GitHub-Suche liefert höchstens 1000 Treffer, reicht bis ~5x heutiger Stand
        let mut treffer = vec![];
        self.seiten(Q_SUCHE, json!({"q": q}), "/search", |d| {
            treffer.extend(knoten(d, "search")?.into_iter().cloned());
            Ok(true)
        })?;
        Ok(treffer)
    }

    /// Voll: alle offenen PRs. Mit `seit`: alles, was sich danach geändert hat.
    fn lade_repo(&self, repo: &str, seit: Option<&str>) -> R<Vec<Value>> {
        let stand = if seit.is_some() {
            Value::Null
        } else {
            json!(["OPEN"])
        };
        let variablen = json!({"org": ORG, "repo": repo, "st": stand});
        let mut prs = vec![];
        self.seiten(Q_PRS, variablen, "/repository/pullRequests", |d| {
            for n in knoten(&d["repository"], "pullRequests")? {
                if seit.is_some_and(|s| n["updatedAt"].as_str().unwrap_or_default() < s) {
                    return Ok(false);
                }
                prs.push(pr_kurz(n)?);
            }
            Ok(true)
        })?;
        Ok(prs)
    }

    /// Geänderte Dateien je offenem PR eines Repos.
    fn lade_dateien(&self, repo: &str) -> R<Dateien> {
        // shortcut: nur die ersten 100 Dateien je PR (gemessen hat 1 % der PRs mehr), sonst eine Abfrage je großem PR
        let mut aus = Dateien::new();
        let variablen = json!({"org": ORG, "repo": repo});
        self.seiten(Q_DATEIEN, variablen, "/repository/pullRequests", |d| {
            for n in knoten(&d["repository"], "pullRequests")? {
                let pfade = liste(&n["files"]["nodes"]).iter();
                let pfade = pfade.filter_map(|f| f["path"].as_str().map(String::from));
                aus.insert(format!("{repo}#{}", zahl(n, "number")?), pfade.collect());
            }
            Ok(true)
        })?;
        Ok(aus)
    }

    /// Offene PRs anderer, die dieselben Dateien ändern wie meine offenen; fragt nur deren Repos ab.
    fn lade_nachbarn(&self, meine: &[Value], prs: &Value, dabei: &BTreeSet<&str>) -> R<Value> {
        let offen: BTreeSet<String> = meine
            .iter()
            .filter(|p| p["s"] != "merged" && p["s"] != "closed")
            .filter(|p| p["r"].as_str().is_some_and(|r| dabei.contains(r)))
            .map(schluessel)
            .collect();
        let ich = self.ich();
        let fremd: BTreeSet<&str> = prs
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, p)| p["a"] != ich)
            .map(|(k, _)| k.as_str())
            .collect();
        let repos: BTreeSet<&str> = offen.iter().map(|k| repo_von(k)).collect();
        let repos: Vec<&str> = repos.into_iter().collect();
        let mut aus = Map::new();
        for dateien in parallel(&repos, |r| self.lade_dateien(r)) {
            aus.extend(finde_nachbarn(&dateien?, &offen, &fremd));
        }
        Ok(aus.into())
    }

    /// Gemergte PRs eines Repos, geändert seit `ab`. Seitenweise, weil die Suche nach 1000 Treffern endet.
    fn lade_gemergt(&self, repo: &str, ab: &str) -> R<Vec<Value>> {
        let mut prs = vec![];
        let variablen = json!({"org": ORG, "repo": repo});
        self.seiten(Q_GEMERGT, variablen, "/repository/pullRequests", |d| {
            for n in knoten(&d["repository"], "pullRequests")? {
                if text(n, "updatedAt")? < ab {
                    return Ok(false);
                }
                prs.push(json!({
                    "r": repo, "n": zahl(n, "number")?, "t": text(n, "title")?, "a": autor(n),
                    "bot": ist_bot(n), "m": text(n, "mergedAt")?, "i": issues_kurz(n)?,
                }));
            }
            Ok(true)
        })?;
        Ok(prs)
    }

    /// Gemergte PRs der letzten `GEMERGT_TAGE` Tage, neueste zuerst. Repos mit `stand` laden nur das Neue nach.
    fn sammle_gemergt(&self, alt: Value, stand: &Value, repos: &[String], start: i64) -> R<Value> {
        let grenze = zeit::iso(start - GEMERGT_TAGE * 86_400);
        let geladen = parallel(repos, |repo| {
            let seit = match stand[repo].as_str() {
                Some(z) => zeit::iso(zeit::sekunden(z)? - UEBERLAPPUNG),
                None => String::new(),
            };
            self.lade_gemergt(repo, seit.as_str().max(&grenze))
        });
        let mut prs: Map<String, Value> = liste(&alt)
            .iter()
            .map(|p| (schluessel(p), p.clone()))
            .collect();
        for neu in geladen {
            prs.extend(neu?.into_iter().map(|p| (schluessel(&p), p)));
        }
        let mut prs: Vec<Value> = prs
            .into_values()
            .filter(|p| p["m"].as_str().is_some_and(|m| m >= grenze.as_str()))
            .collect();
        prs.sort_by(|a, b| b["m"].as_str().cmp(&a["m"].as_str()));
        Ok(prs.into())
    }

    /// Alle Repos mit Zahlen; merkt sich nebenbei, wer angemeldet ist.
    fn lade_repos(&self, d: &mut Value) -> R<Vec<Repo>> {
        let (mut repos, mut namen) = (vec![], Map::new());
        let (mut rest, mut ich) = (0, String::new());
        self.seiten(
            Q_REPOS,
            json!({"org": ORG}),
            "/organization/repositories",
            |g| {
                for r in knoten(&g["organization"], "repositories")? {
                    let name = text(r, "name")?;
                    let prs = zahl(&r["pullRequests"], "totalCount")?;
                    let issues = zahl(&r["issues"], "totalCount")?;
                    if prs > 0 || issues > 0 {
                        let anzeige = anzeigename(name, r["description"].as_str());
                        namen.insert(
                            name.into(),
                            json!({"name": anzeige, "prs": prs, "issues": issues}),
                        );
                    }
                    repos.push(Repo {
                        name: name.into(),
                        prs,
                        issues,
                    });
                }
                rest = zahl(&g["rateLimit"], "remaining")?;
                ich = text(&g["viewer"], "login")?.into();
                Ok(true)
            },
        )?;
        self.sperre(&self.takt).rest = rest;
        if d["ich"] != ich {
            // Anderes Konto: Eigenes vom vorigen darf nicht stehen bleiben
            for k in ["meine", "issues", "punkte"] {
                d[k] = json!([]);
            }
            for k in ["nachbarn", "mengen"] {
                d[k] = json!({});
            }
            d["ich"] = json!(ich);
        }
        *self.sperre(&self.ich) = ich;
        d["repos"] = namen.into();
        Ok(repos)
    }

    // ---- Dateien ----

    /// Gewählte Projekte; None heißt: noch nichts gewählt.
    pub fn lies_einstellungen(&self) -> Option<Wahl> {
        let _schloss = self.sperre(&self.dateien);
        let text = fs::read_to_string(self.ordner.join("daten/einstellungen.json")).ok()?;
        pruefe_wahl(&serde_json::from_str(&text).ok()?).ok()
    }

    pub fn speichere_wahl(&self, wahl: &Wahl) -> R<()> {
        self.speichere("einstellungen", &wahl.json())
    }

    /// Für die Anzeige: bei einem Lesefehler protokollieren und mit Vorgaben weitermachen.
    pub fn lies_bestand(&self) -> Value {
        self.lies_bestand_sicher().unwrap_or_else(|e| {
            self.log("ERROR", &format!("{e}"));
            vorgaben()
        })
    }

    /// Wie `lies_bestand`, aber bei einem Lesefehler ein Abbruch, damit kein Speichern überschreibt.
    pub fn lies_bestand_sicher(&self) -> R<Value> {
        let mut d = vorgaben();
        let text = {
            let _schloss = self.sperre(&self.dateien);
            fs::read_to_string(self.ordner.join("daten/karte.json"))
        };
        let text = match text {
            Ok(text) => text,
            // Fehlt die Datei, startet der Bestand leer
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("daten/karte.json lesen: {e}").into()),
        };
        // Ist die Datei kaputt, lädt der nächste Abruf alles neu
        if let Ok(Value::Object(alt)) = serde_json::from_str(&text) {
            // Ein anderer Typ ließe spätere Zugriffe abstürzen, darum gilt dann der Vorgabewert
            let passt = |a: &Value, b: &Value| {
                a.is_null() || std::mem::discriminant(a) == std::mem::discriminant(b)
            };
            for (k, v) in alt {
                if !v.is_null() && passt(&d[k.as_str()], &v) {
                    d[k] = v;
                }
            }
        }
        Ok(d)
    }

    fn speichere(&self, name: &str, d: &Value) -> R<()> {
        let ordner = self.ordner.join("daten");
        self.ersetze(&ordner, name, &d.to_string())
            .map_err(|e| format!("Speichern von {name}: {e}").into())
    }

    fn ersetze(&self, ordner: &Path, name: &str, text: &str) -> std::io::Result<()> {
        let _schloss = self.sperre(&self.dateien);
        fs::create_dir_all(ordner)?;
        // Je Prozess ein eigener Name, damit ein zweiter Lauf nicht mitten im Schreiben umbenennt
        let tmp = ordner.join(format!("{name}.{}.tmp", std::process::id()));
        fs::write(&tmp, text)?;
        let mut versuche = 0;
        loop {
            match fs::rename(&tmp, ordner.join(format!("{name}.json"))) {
                // Windows: ein anderes Programm liest die Datei gerade, etwa der Virenscanner
                Err(e) if e.kind() == ErrorKind::PermissionDenied && versuche < 4 => {
                    versuche += 1;
                    thread::sleep(Duration::from_millis(200));
                }
                ergebnis => return ergebnis,
            }
        }
    }

    // ---- Abrufe ----

    /// Ein Abruf. Fällt ein Teil aus, bleibt sein alter Stand stehen und wird gemeldet.
    pub fn aktualisiere(&self, voll: bool) -> bool {
        {
            let mut s = self.sperre(&self.status);
            *s = Status {
                laeuft: true,
                stempel: s.stempel,
                geprueft: s.geprueft.take(),
                ..Status::default()
            };
        }
        let start = zeit::jetzt();
        let ergebnis = self.abruf(voll, start);
        match &ergebnis {
            Ok(text) => {
                let dauer = zeit::jetzt() - start;
                self.log("INFO", &format!("Abruf fertig: {text}, {dauer} s"));
            }
            Err(e) => self.log("ERROR", &format!("Abruf abgebrochen: {e}")),
        }
        {
            let mut takt = self.sperre(&self.takt);
            takt.voll = self.uhr();
            takt.kurz = takt.voll;
        }
        let mut s = self.sperre(&self.status);
        match &ergebnis {
            Ok(_) => s.stempel += 1,
            Err(Fehler::Hilfe(h)) => s.hilfe = Some((*h).into()),
            Err(_) => s.fehler.push("github".into()),
        }
        s.laeuft = false;
        ergebnis.is_ok()
    }

    fn abruf(&self, voll: bool, start: i64) -> R<String> {
        let mut d = self.lies_bestand_sicher()?;
        let repos = self.lade_repos(&mut d)?;
        let Some(wahl) = self.lies_einstellungen() else {
            let eigene = self.suche(&format!("org:{ORG} is:pr author:{}", self.ich()))?;
            let namen: BTreeSet<&str> = eigene
                .iter()
                .filter_map(|n| n["repository"]["name"].as_str())
                .collect();
            d["vorschlag"] = json!(namen);
            self.speichere("karte", &d)?;
            return Ok("noch keine Projekte gewählt".into());
        };
        self.lade_alles(&mut d, &repos, &wahl, start, voll)?;
        self.speichere("karte", &d)?;
        let prs = d["prs"].as_object().map_or(0, Map::len);
        Ok(format!("{prs} PRs, {} Issues", liste(&d["issues"]).len()))
    }

    /// Ein Teil des Abrufs; None, wenn er ausfällt.
    fn teil<T>(&self, name: &str, f: impl FnOnce() -> R<T>) -> R<Option<T>> {
        let ergebnis = f();
        self.sperre(&self.status).fertig += 1;
        match ergebnis {
            Ok(wert) => Ok(Some(wert)),
            Err(Fehler::Hilfe(h)) => Err(Fehler::Hilfe(h)),
            Err(e) => {
                self.log("ERROR", &format!("{name}: {e}"));
                self.melde(name);
                Ok(None)
            }
        }
    }

    /// Meine PRs und die Issues, die mich angehen oder vergeben sind.
    fn eigenes(&self, wahl: &Wahl, projekte: &[String]) -> R<(Vec<Value>, Value)> {
        let ich = self.ich();
        let offen = format!("org:{ORG} is:issue is:open");
        let ueberall = if wahl.alle {
            format!("org:{ORG}")
        } else {
            projekte
                .iter()
                .map(|n| format!("repo:{ORG}/{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let suchen = [
            ("", format!("org:{ORG} is:pr author:{ich}")),
            ("assigned", format!("{offen} assignee:{ich}")),
            ("author", format!("{offen} author:{ich}")),
            ("mentioned", format!("{offen} mentions:{ich}")),
            ("commented", format!("{offen} commenter:{ich}")),
            ("", format!("{ueberall} is:issue is:open assignee:*")),
        ];
        // Ohne gewähltes Projekt träfe die letzte Suche ganz GitHub
        let suchen = &suchen[..if ueberall.is_empty() { 5 } else { 6 }];
        let mut treffer = parallel(suchen, |(grund, q)| Ok((*grund, self.suche(q)?)))
            .into_iter()
            .collect::<R<Vec<_>>>()?;
        let meine = treffer
            .remove(0)
            .1
            .iter()
            .map(pr_kurz)
            .collect::<R<Vec<_>>>()?;
        let issues = sammle_issues(&treffer, &meine)?;
        Ok((meine, issues))
    }

    /// PRs, Eigenes, Roadmaps und Craft Status der gewählten Projekte in `d` übernehmen.
    fn lade_alles(
        &self,
        d: &mut Value,
        repos: &[Repo],
        wahl: &Wahl,
        start: i64,
        voll: bool,
    ) -> R<()> {
        let jetzt = json!(zeit::iso(start));
        let ist_da = |n: &&String| repos.iter().any(|r| r.name == **n);
        let projekte: Vec<String> = wahl.projekte.iter().filter(ist_da).cloned().collect();
        let gewaehlt: BTreeSet<&str> = projekte.iter().map(String::as_str).collect();
        let dabei: BTreeSet<&str> = if wahl.alle {
            repos.iter().map(|r| r.name.as_str()).collect()
        } else {
            gewaehlt.clone()
        };
        // Wer abgewählt war, startet später wieder mit einem vollen Abruf
        for k in ["prs", "stand", "voll", "nachbarn"] {
            behalte(&mut d[k], &dabei);
        }
        // Gemergtes nur für gewählte Projekte: die Seite zeigt es nur dort, die ganze Organisation wären viele Seiten
        behalte(&mut d["gemergt_stand"], &gewaehlt);
        behalte(&mut d["craft"]["zeit"], &gewaehlt);
        if let Some(l) = d["gemergt"].as_array_mut() {
            l.retain(|p| p["r"].as_str().is_some_and(|r| gewaehlt.contains(r)));
        }

        struct Abruf {
            repo: String,
            ab: Option<String>,
        }
        let bekannt: BTreeSet<&str> = d["prs"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| repo_von(k))
            .collect();
        // Repos ohne offene PRs kosten keinen Abruf, außer es sind noch welche gespeichert.
        let dran: Vec<Abruf> = repos
            .iter()
            .filter(|r| dabei.contains(r.name.as_str()))
            .filter(|r| r.prs > 0 || bekannt.contains(r.name.as_str()))
            .map(|r| {
                let wann = |k: &str| {
                    d[k][&r.name]
                        .as_str()
                        .and_then(|z| zeit::sekunden(z).ok())
                        .filter(|_| !voll)
                };
                let frisch = wann("voll").is_some_and(|z| start - z <= VOLL_NACH);
                let ab = wann("stand")
                    .filter(|_| frisch)
                    .map(|z| zeit::iso(z - UEBERLAPPUNG));
                Abruf {
                    repo: r.name.clone(),
                    ab,
                }
            })
            .collect();
        let leer = json!({});
        let zeiten = if voll { &leer } else { &d["craft"]["zeit"] };
        let rest = self.sperre(&self.takt).rest;
        let craft_neu = craft_dran(repos, &projekte, zeiten, start, rest);
        self.sperre(&self.status).gesamt = dran.len() + projekte.len() + craft_neu.len() + 4;
        let (gemergt, gemergt_stand) = if voll {
            (json!([]), json!({}))
        } else {
            (d["gemergt"].clone(), d["gemergt_stand"].clone())
        };
        let ich = self.ich();
        let plan = Mutex::new(match d["plan"].take() {
            Value::Object(p) => p,
            _ => Map::new(),
        });

        let punkte = thread::scope(|s| -> R<_> {
            let punkte =
                s.spawn(|| self.teil("kommentare", || craft_status::lade_meine(self, &ich)));
            let mein = s.spawn(|| self.teil("issues", || self.eigenes(wahl, &projekte)));
            let merges = s.spawn(|| {
                self.teil("gemergt", || {
                    self.sammle_gemergt(gemergt, &gemergt_stand, &projekte, start)
                })
            });
            let staende: Vec<_> = craft_neu
                .iter()
                .map(|n| {
                    s.spawn(move || {
                        self.teil(&format!("{n} (Craft Status)"), || self.lade_craft(n))
                    })
                })
                .collect();
            let geladen = parallel(&dran, |a| {
                self.teil(&a.repo, || self.lade_repo(&a.repo, a.ab.as_deref()))
            });
            for (a, neu) in dran.iter().zip(geladen) {
                if let Some(neu) = neu? {
                    mische(&mut d["prs"], &a.repo, neu, a.ab.is_none());
                    d["stand"][&a.repo] = jetzt.clone();
                    if a.ab.is_none() {
                        d["voll"][&a.repo] = jetzt.clone();
                    }
                }
            }
            if let Some((meine, issues)) = warte(mein)? {
                d["meine"] = meine.into();
                d["issues"] = issues;
            }

            let meine = liste(&d["meine"]);
            let alle_prs: Vec<Value> = d["prs"]
                .as_object()
                .into_iter()
                .flat_map(Map::values)
                .chain(meine)
                .cloned()
                .collect();
            let (nah, plaene) = thread::scope(|s| {
                let nah = s.spawn(|| {
                    self.teil("nachbarn", || self.lade_nachbarn(meine, &d["prs"], &dabei))
                });
                let plaene = parallel(&projekte, |n| {
                    let name = format!("{n} (Roadmap)");
                    self.teil(&name, || roadmap::lade(self, n, &alle_prs, &plan))
                });
                (warte(nah), plaene)
            });
            let mut roadmap = Map::new();
            for (n, neu) in projekte.iter().zip(plaene) {
                roadmap.insert(n.clone(), neu?.unwrap_or_else(|| d["roadmap"][n].clone()));
            }
            d["roadmap"] = roadmap.into();
            if let Some(nah) = nah? {
                d["nachbarn"] = nah;
            }
            for (n, faden) in craft_neu.iter().zip(staende) {
                if let Some((prs, issues)) = warte(faden)? {
                    let craft = &mut d["craft"];
                    mische_craft(&mut craft["prs"], n, prs);
                    craft["issues"][n] = issues;
                    craft["zeit"][n] = jetzt.clone();
                }
            }
            if let Some(neu) = warte(merges)? {
                d["gemergt"] = neu;
                d["gemergt_stand"] = projekte
                    .iter()
                    .map(|n| (n.clone(), jetzt.clone()))
                    .collect::<Map<_, _>>()
                    .into();
            }
            warte(punkte)
        })?;

        d["plan"] = plan
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into();
        // Craft Status abgewählter Projekte fällt weg, die eigenen PRs bleiben
        behalte(&mut d["craft"]["prs"], &gewaehlt);
        behalte(&mut d["craft"]["issues"], &gewaehlt);
        let belegt = belegte_issues(&d["issues"], &d["prs"]);
        for (_, x) in d["craft"]["issues"].as_object_mut().into_iter().flatten() {
            markiere_frei(&mut x["liste"], &belegt);
        }
        if let Some(p) = punkte {
            for (k, stand) in p.prs {
                d["craft"]["prs"][k] = stand;
            }
            d["punkte"] = p.punkte;
            d["mengen"] = p.mengen;
            self.sperre(&self.status).geprueft = Some(zeit::iso(start));
            self.sperre(&self.takt).rest = p.rest;
        }
        d["zeit"] = jetzt;
        Ok(())
    }

    /// Merge-Stand aller PRs und die dringendsten Issues eines Projekts.
    fn lade_craft(&self, repo: &str) -> R<(Map<String, Value>, Value)> {
        thread::scope(|s| {
            let issues = s.spawn(|| craft_status::lade_issues(self, repo));
            let prs = craft_status::lade_prs(self, repo);
            Ok((prs?, warte(issues)?))
        })
    }

    /// Nur meine PRs und Issues. Die Seite lädt neu, wenn sich etwas geändert hat.
    fn aktualisiere_kurz(&self) {
        let ergebnis = self.kurzabruf();
        if let Err(e) = &ergebnis {
            self.log("ERROR", &format!("Kommentare: {e}"));
        }
        match ergebnis {
            Ok(false) => {}
            Ok(true) => {
                let mut s = self.sperre(&self.status);
                s.geprueft = Some(zeit::iso(zeit::jetzt()));
                s.fehler.retain(|f| f != "kommentare");
                s.hilfe = None;
            }
            Err(Fehler::Hilfe(h)) => self.sperre(&self.status).hilfe = Some(h.into()),
            Err(_) => self.melde("kommentare"),
        }
        let uhr = self.uhr();
        self.sperre(&self.takt).kurz = uhr;
    }

    /// false: Ohne Anmeldung oder Auswahl hilft nur ein voller Abruf.
    fn kurzabruf(&self) -> R<bool> {
        let ich = self.ich();
        if ich.is_empty() || self.lies_einstellungen().is_none() {
            let mut takt = self.sperre(&self.takt);
            takt.rest = takt.rest.max(REST_MINDESTENS);
            return Ok(false);
        }
        let neu = craft_status::lade_meine(self, &ich)?;
        self.sperre(&self.takt).rest = neu.rest;
        let mut d = self.lies_bestand_sicher()?;
        let prs = &d["craft"]["prs"];
        if d["punkte"] != neu.punkte
            || d["mengen"] != neu.mengen
            || neu.prs.iter().any(|(k, s)| prs[k] != *s)
        {
            for (k, stand) in neu.prs {
                d["craft"]["prs"][k] = stand;
            }
            d["punkte"] = neu.punkte;
            d["mengen"] = neu.mengen;
            self.speichere("karte", &d)?;
            self.sperre(&self.status).stempel += 1;
        }
        Ok(true)
    }

    /// Der einzige Faden, der lädt; `lade_jetzt` weckt ihn sofort.
    pub fn dauerlauf(&self, wecker: &Receiver<()>, mut voll: bool) {
        loop {
            match wecker.recv_timeout(Duration::from_secs(5)) {
                Ok(()) => {
                    // Mehrere Klicks sind ein Abruf
                    while wecker.try_recv().is_ok() {}
                    self.aktualisiere(voll);
                    voll = false;
                }
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let takt = *self.sperre(&self.takt);
                    match faellig(&takt, self.uhr()) {
                        Some(Art::Voll) => {
                            self.aktualisiere(false);
                        }
                        Some(Art::Kurz) => self.aktualisiere_kurz(),
                        None => {}
                    }
                }
            }
        }
    }

    pub fn lade_jetzt(&self) {
        self.sperre(&self.status).laeuft = true;
        // Der Empfänger lebt so lange wie das Programm
        let _ = self.anstoss.send(());
    }

    /// Beim Start: Login aus dem Bestand, damit die Seite schon vor dem ersten Abruf passt.
    pub fn erinnere(&self) {
        let ich = self.lies_bestand()["ich"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        *self.sperre(&self.ich) = ich;
    }
}

type Dateien = BTreeMap<String, BTreeSet<String>>;

/// Der leere Bestand, so wie ihn die Seite erwartet.
fn vorgaben() -> Value {
    json!({
        "prs": {}, "stand": {}, "voll": {}, "issues": [], "meine": [], "zeit": null,
        "punkte": [], "vorschlag": [], "nachbarn": {}, "gemergt": [], "gemergt_stand": {},
        "mengen": {}, "roadmap": {}, "plan": {},
        "craft": {"prs": {}, "issues": {}, "zeit": {}},
    })
}

/// Von einer Tabelle nur die Einträge behalten, deren Repo gewählt ist.
fn behalte(tabelle: &mut Value, repos: &BTreeSet<&str>) {
    if let Some(t) = tabelle.as_object_mut() {
        t.retain(|k, _| repos.contains(repo_von(k)));
    }
}

/// Stand eines PR. Eine offene Änderungsbitte wiegt mehr als eine Freigabe.
fn bewertung(n: &Value) -> R<String> {
    let stand = text(n, "state")?;
    if stand != "OPEN" {
        return Ok(stand.to_lowercase());
    }
    let reviews = knoten(n, "latestOpinionatedReviews")?;
    let urteil = |u: &str| reviews.iter().any(|r| r["state"] == u);
    let stand = if n["isDraft"] == true {
        "draft"
    } else if urteil("CHANGES_REQUESTED") {
        "changes"
    } else if urteil("APPROVED") {
        "approved"
    } else {
        "waiting"
    };
    Ok(stand.into())
}

fn pr_kurz(n: &Value) -> R<Value> {
    let reviews = knoten(n, "latestOpinionatedReviews")?;
    let von: Vec<&str> = reviews
        .iter()
        .filter_map(|r| r["author"]["login"].as_str())
        .collect();
    Ok(json!({
        "r": text(&n["repository"], "name")?,
        "n": zahl(n, "number")?,
        "t": text(n, "title")?,
        "s": bewertung(n)?,
        "c": text(n, "createdAt")?,
        "u": text(n, "updatedAt")?,
        "a": autor(n),
        "bot": ist_bot(n),
        "rev": von,
        "i": issues_kurz(n)?,
    }))
}

/// Issues, die ein PR schließt.
fn issues_kurz(n: &Value) -> R<Vec<Value>> {
    knoten(n, "closingIssuesReferences")?
        .iter()
        .map(|i| {
            let repo = text(&i["repository"], "name")?;
            Ok(json!({"r": repo, "n": i["number"], "t": i["title"], "offen": i["state"] == "OPEN"}))
        })
        .collect()
}

/// Neue PRs eines Repos in den Bestand übernehmen; geschlossene fallen heraus.
fn mische(bestand: &mut Value, repo: &str, neu: Vec<Value>, voll: bool) {
    let Some(b) = bestand.as_object_mut() else {
        return;
    };
    if voll {
        b.retain(|k, _| repo_von(k) != repo);
    }
    for p in neu {
        if p["s"] == "merged" || p["s"] == "closed" {
            b.shift_remove(&schluessel(&p));
        } else {
            b.insert(schluessel(&p), p);
        }
    }
}

fn mische_craft(bestand: &mut Value, repo: &str, neu: Map<String, Value>) {
    if let Some(b) = bestand.as_object_mut() {
        b.retain(|k, _| repo_von(k) != repo);
        b.extend(neu);
    }
}

/// Je eigenem PR die PRs aus `fremd` mit gemeinsamen Dateien; `dateien` gehört zu einem Repo.
fn finde_nachbarn(
    dateien: &Dateien,
    meine: &BTreeSet<String>,
    fremd: &BTreeSet<&str>,
) -> Map<String, Value> {
    let mut zahl: HashMap<&str, usize> = HashMap::new();
    for pfad in dateien.values().flatten() {
        *zahl.entry(pfad).or_default() += 1;
    }
    let mut aus = Map::new();
    for (mein, pfade) in dateien.iter().filter(|(k, _)| meine.contains(*k)) {
        let eigene: BTreeSet<&String> = pfade
            .iter()
            .filter(|p| zahl[p.as_str()] <= RAUSCH_AB)
            .collect();
        let mut treffer: Vec<(Vec<&String>, &String)> = dateien
            .iter()
            .filter(|(k, _)| fremd.contains(k.as_str()))
            .map(|(k, p)| (p.iter().filter(|f| eigene.contains(f)).collect(), k))
            .filter(|(gemeinsam, _): &(Vec<_>, _)| !gemeinsam.is_empty())
            .collect();
        // Bei gleich vielen Dateien der neuere PR zuerst
        let nummer = |k: &str| k.split_once('#').and_then(|(_, n)| n.parse::<i64>().ok());
        treffer.sort_by_key(|(g, k)| std::cmp::Reverse((g.len(), nummer(k))));
        let nah: Vec<Value> = treffer
            .iter()
            .take(10)
            .map(|(g, k)| json!({"id": k, "n": g.len(), "dateien": &g[..g.len().min(5)]}))
            .collect();
        if !nah.is_empty() {
            aus.insert(mein.clone(), nah.into());
        }
    }
    aus
}

/// Offene PRs der Organisation, die ein Issue nennen, ohne es zwingend zu schließen.
fn erwaehnt(i: &Value) -> R<BTreeSet<String>> {
    Ok(knoten(i, "timelineItems")?
        .iter()
        .map(|e| &e["source"])
        .filter(|q| q["state"] == "OPEN" && q["repository"]["owner"]["login"] == ORG)
        .filter_map(|q| {
            Some(format!(
                "{}#{}",
                q["repository"]["name"].as_str()?,
                q["number"]
            ))
        })
        .collect())
}

/// Issues zusammenführen: `why` nennt, warum sie mich angehen (leer = nur vergeben).
fn sammle_issues(gruende: &[(&str, Vec<Value>)], meine: &[Value]) -> R<Value> {
    fn eintrag<'a>(issues: &'a mut Map<String, Value>, r: &Value, i: &Value) -> &'a mut Value {
        let leer = json!({
            "r": r, "n": i["n"], "t": i["t"], "u": null, "a": null, "as": [], "why": [], "x": [],
        });
        issues.entry(schluessel(&leer)).or_insert(leer)
    }
    let mut issues = Map::new();
    for (grund, treffer) in gruende {
        for i in treffer {
            let kurz = json!({"n": zahl(i, "number")?, "t": i["title"]});
            text(&i["repository"], "name")?;
            let e = eintrag(&mut issues, &i["repository"]["name"], &kurz);
            e["u"] = i["updatedAt"].clone();
            e["a"] = i["author"]["login"].clone();
            e["as"] = knoten(i, "assignees")?
                .iter()
                .map(|x| x["login"].clone())
                .collect();
            e["x"] = json!(erwaehnt(i)?);
            if !grund.is_empty() {
                merke(&mut e["why"], grund);
            }
        }
    }
    for i in meine
        .iter()
        .flat_map(|p| liste(&p["i"]))
        .filter(|i| i["offen"] == true)
    {
        merke(&mut eintrag(&mut issues, &i["r"], i)["why"], "pr");
    }
    Ok(issues.into_iter().map(|(_, v)| v).collect())
}

fn merke(gruende: &mut Value, grund: &str) {
    if let Some(l) = gruende.as_array_mut()
        && !l.iter().any(|g| g == grund)
    {
        l.push(grund.into());
    }
}

/// Issues mit Zuständigem, offenem PR oder PR im selben Repo, der ihre Nummer im Titel schließt.
fn belegte_issues(issues: &Value, prs: &Value) -> BTreeSet<String> {
    let vergeben = |i: &&Value| !liste(&i["as"]).is_empty();
    let mut belegt: BTreeSet<String> = liste(issues)
        .iter()
        .filter(vergeben)
        .map(schluessel)
        .collect();
    for p in prs.as_object().into_iter().flat_map(Map::values) {
        belegt.extend(liste(&p["i"]).iter().map(schluessel));
        let repo = p["r"].as_str().unwrap_or_default();
        let titel = p["t"].as_str().unwrap_or_default();
        // Nur ein Schließ-Wort vor der Nummer zählt: „cleanup #1“ nicht, „Port b#1“ nicht
        for s in re!(r"(?i)\b(?:clos|fix|resolv)e?[sd]?:?\s*\(?#\d+(?:[\s,()]+#\d+)*")
            .find_iter(titel)
        {
            for m in re!(r"#(\d+)").captures_iter(s.as_str()) {
                belegt.insert(format!("{repo}#{}", &m[1]));
            }
        }
    }
    belegt
}

/// Dringende Issues, an denen niemand sitzt und auf deren Antwort niemand wartet, bekommen `frei`.
fn markiere_frei(issues: &mut Value, belegt: &BTreeSet<String>) {
    for i in issues.as_array_mut().into_iter().flatten() {
        i["frei"] = json!(i["info"] != true && !belegt.contains(&schluessel(i)));
    }
}

/// Welche Projekte jetzt einen neuen Craft Status bekommen, ohne das Kontingent zu leeren.
fn craft_dran(
    repos: &[Repo],
    projekte: &[String],
    zeiten: &Value,
    jetzt: i64,
    rest: i64,
) -> Vec<String> {
    let mut rest = rest as f64;
    let mut dran = vec![];
    for r in projekte
        .iter()
        .filter_map(|n| repos.iter().find(|r| r.name == *n))
    {
        let kosten = r.prs as f64 * 0.45 + r.issues as f64 / 100.0 + 2.0;
        let alter = zeiten[&r.name]
            .as_str()
            .and_then(|z| zeit::sekunden(z).ok());
        let faellig = alter.is_none_or(|z| (jetzt - z) as f64 / 3600.0 >= kosten / CRAFT_JE_STUNDE);
        if (faellig || kosten < CRAFT_KLEIN) && rest - kosten > CRAFT_RESERVE {
            dran.push(r.name.clone());
            rest -= kosten;
        }
    }
    dran
}

/// „pdfcraft“ und „PdfCraft: An open-source …“ ergibt „PdfCraft“.
fn anzeigename(name: &str, beschreibung: Option<&str>) -> String {
    let erstes = re!(r"^[\w-]+")
        .find(beschreibung.unwrap_or_default())
        .map(|m| m.as_str());
    if let Some(e) = erstes.filter(|e| e.to_lowercase() == name.to_lowercase()) {
        return e.into();
    }
    match re!("^([a-z])([a-z]*)craft$").captures(name) {
        Some(m) => format!("{}{}Craft", m[1].to_uppercase(), &m[2]),
        None => name.into(),
    }
}

impl Wahl {
    pub fn json(&self) -> Value {
        json!({"projekte": self.projekte, "alle": self.alle})
    }
}

/// Nur Repo-Namen und ein Schalter; alles andere ist ein Fehler.
pub fn pruefe_wahl(e: &Value) -> R<Wahl> {
    let namen = e["projekte"].as_array().ok_or("projekte fehlt")?;
    let alle = e["alle"] == true;
    if namen.len() > 200 || (namen.is_empty() && !alle) {
        return Err("nichts oder zu viel gewählt".into());
    }
    let mut projekte: Vec<String> = vec![];
    for n in namen {
        let gut = |n: &&str| re!(r"^[\w.-]{1,100}$").is_match(n);
        let n = n.as_str().filter(gut).ok_or("ungültiger Name")?;
        if !projekte.iter().any(|p| p == n) {
            projekte.push(n.into());
        }
    }
    Ok(Wahl { projekte, alle })
}

/// Welcher Abruf dran ist.
fn faellig(takt: &Takt, jetzt: f64) -> Option<Art> {
    if jetzt - takt.seite > SEITE_WEG {
        return None;
    }
    let genug = takt.rest >= REST_MINDESTENS;
    if jetzt - takt.voll > VOLL_ALLE && genug {
        return Some(Art::Voll);
    }
    let pause = if genug { KURZ_ALLE } else { SPARSAM_ALLE };
    (jetzt - takt.kurz > pause).then_some(Art::Kurz)
}

#[cfg(test)]
impl Karte {
    /// Ohne Netz: `antworte` bekommt Abfrage und Variablen und liefert `data`.
    pub fn probe(antworte: impl Fn(&str, &Value) -> R<Value> + Send + Sync + 'static) -> Self {
        Self::mit_lauf(move |koerper| {
            let k: Value = serde_json::from_str(koerper).unwrap();
            let daten = antworte(k["query"].as_str().unwrap(), &k["variables"])?;
            Ok(Lauf {
                ok: true,
                aus: json!({"data": daten}).to_string(),
                fehler: String::new(),
            })
        })
    }

    fn mit_lauf(lauf: impl Fn(&str) -> R<Lauf> + Send + Sync + 'static) -> Self {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        static NR: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "pr-karte-test-{}-{}",
            std::process::id(),
            NR.fetch_add(1, Relaxed)
        );
        let ordner = std::env::temp_dir().join(name);
        fs::create_dir_all(&ordner).unwrap();
        let mut karte = Karte::neu(ordner).0;
        karte.gh_lauf = Box::new(lauf);
        karte.webseite = Box::new(|_| Err("kein Netz im Test".into()));
        karte.pause = Duration::ZERO;
        karte
    }
}

#[cfg(test)]
impl Drop for Karte {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.ordner);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    use super::*;

    const HEUTE: &str = "2026-12-24T10:00:00Z";

    fn pr(n: i64, urteile: &[&str], felder: Value) -> Value {
        let urteile: Vec<Value> = urteile
            .iter()
            .map(|s| json!({"state": s, "author": null}))
            .collect();
        let mut p = json!({
            "number": n, "title": format!("PR {n}"), "state": "OPEN", "isDraft": false,
            "createdAt": HEUTE, "updatedAt": HEUTE, "repository": {"name": "soundcraft"},
            "author": null, "latestOpinionatedReviews": {"nodes": urteile},
            "closingIssuesReferences": {"nodes": []},
        });
        for (k, v) in felder.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    }

    fn kurz(n: i64) -> Value {
        pr_kurz(&pr(n, &[], json!({}))).unwrap()
    }

    fn seite(feld: &str, nodes: Value, mehr: bool) -> Value {
        json!({feld: {"nodes": nodes, "pageInfo": {"hasNextPage": mehr, "endCursor": "x"}}})
    }

    fn namen(v: &Value) -> Vec<&str> {
        v.as_object().unwrap().keys().map(String::as_str).collect()
    }

    fn menge<'a>(l: &[&'a str]) -> BTreeSet<&'a str> {
        l.iter().copied().collect()
    }

    #[test]
    fn bewertung_von_prs() {
        let wert = |u: &[&str], f: Value| bewertung(&pr(1, u, f)).unwrap();
        assert_eq!(wert(&[], json!({})), "waiting");
        assert_eq!(wert(&["APPROVED"], json!({})), "approved");
        assert_eq!(
            wert(&["APPROVED", "CHANGES_REQUESTED"], json!({})),
            "changes"
        );
        assert_eq!(wert(&["APPROVED"], json!({"isDraft": true})), "draft");
        assert_eq!(wert(&[], json!({"state": "MERGED"})), "merged");
    }

    #[test]
    fn neues_in_den_bestand() {
        let alt = json!({
            "soundcraft#1": kurz(1), "soundcraft#2": kurz(2), "loopcraft#1": {"r": "loopcraft", "n": 1},
        });
        let zu = pr_kurz(&pr(1, &[], json!({"state": "MERGED"}))).unwrap();
        let neu = || vec![zu.clone(), kurz(3)];
        let mut teil = alt.clone();
        mische(&mut teil, "soundcraft", neu(), false);
        assert_eq!(
            namen(&teil),
            ["soundcraft#2", "loopcraft#1", "soundcraft#3"]
        );
        let mut voll = alt;
        mische(&mut voll, "soundcraft", neu(), true);
        assert_eq!(namen(&voll), ["loopcraft#1", "soundcraft#3"]);
    }

    #[test]
    fn abruf_haelt_bei_altem_stand() {
        let aufrufe = Arc::new(AtomicU32::new(0));
        let zaehler = Arc::clone(&aufrufe);
        let karte = Karte::probe(move |_, _| {
            zaehler.fetch_add(1, Relaxed);
            let alt = pr(2, &[], json!({"updatedAt": "2026-12-01T00:00:00Z"}));
            let prs = json!([pr(1, &[], json!({})), alt]);
            Ok(json!({"repository": seite("pullRequests", prs, true)}))
        });
        let prs = karte
            .lade_repo("soundcraft", Some("2026-12-20T00:00:00Z"))
            .unwrap();
        assert_eq!((prs.len(), &prs[0]["n"]), (1, &json!(1)));
        assert_eq!(aufrufe.load(Relaxed), 1);
    }

    #[test]
    fn blaettert_und_meldet_kaputte_seiten() {
        let karte = Karte::probe(|_, v| {
            let erste = v["nach"].is_null();
            let prs = json!([pr(if erste { 1 } else { 2 }, &[], json!({})), null]);
            Ok(json!({"repository": seite("pullRequests", prs, erste)}))
        });
        assert_eq!(karte.lade_repo("soundcraft", None).unwrap().len(), 2);
        let kaputt = Karte::probe(|_, _| Ok(json!({"repository": null})));
        assert!(kaputt.lade_repo("soundcraft", None).is_err());
    }

    #[test]
    fn ohne_cursor_kein_endloses_blaettern() {
        let aufrufe = Arc::new(AtomicU32::new(0));
        let zaehler = Arc::clone(&aufrufe);
        let karte = Karte::probe(move |_, _| {
            zaehler.fetch_add(1, Relaxed);
            let info = json!({"hasNextPage": true, "endCursor": null});
            Ok(json!({"repository": {"pullRequests": {"nodes": [], "pageInfo": info}}}))
        });
        let ergebnis =
            karte.seiten("query{x}", json!({}), "/repository/pullRequests", |_| Ok(true));
        assert!(ergebnis.is_err());
        assert_eq!(aufrufe.load(Relaxed), 1);
    }

    #[test]
    fn nachbarn() {
        let dateien = |l: &[(&str, &[&str])]| -> Dateien {
            l.iter()
                .map(|(k, d)| (k.to_string(), d.iter().map(|f| f.to_string()).collect()))
                .collect()
        };
        let d = dateien(&[
            ("a#1", &["x.rs", "y.rs", "Cargo.lock"]),
            ("a#2", &["x.rs", "Cargo.lock"]),
            ("a#3", &["x.rs", "y.rs", "Cargo.lock"]),
            ("a#4", &["Cargo.lock"]),
            ("a#5", &["y.rs"]),
            ("a#6", &["z.rs"]),
        ]);
        let meine = ["a#1", "a#6", "b#9"].map(String::from).into();
        let fremd = menge(&["a#2", "a#3", "a#4", "b#1"]);
        let nah = finde_nachbarn(&d, &meine, &fremd);
        let zahlen = |nah: &Map<String, Value>| -> Vec<(String, i64)> {
            let l = liste(&nah["a#1"]).iter();
            l.map(|x| (x["id"].as_str().unwrap().into(), x["n"].as_i64().unwrap()))
                .collect()
        };
        assert_eq!(
            zahlen(&nah),
            [("a#3".into(), 3), ("a#2".into(), 2), ("a#4".into(), 1)]
        );

        // Cargo.lock steht nun in mehr als RAUSCH_AB PRs; a#5 ist mein eigener, a#6 hat keinen Treffer
        let mut voll = d;
        for n in 0..RAUSCH_AB {
            voll.insert(format!("a#{}", 100 + n), ["Cargo.lock".to_string()].into());
        }
        let nah = finde_nachbarn(&voll, &meine, &fremd);
        assert_eq!(zahlen(&nah), [("a#3".into(), 2), ("a#2".into(), 1)]);
        assert_eq!(
            (nah.len(), &nah["a#1"][0]["dateien"]),
            (1, &json!(["x.rs", "y.rs"]))
        );

        let neun: BTreeSet<String> = (0..9).map(|i| format!("{i}.rs")).collect();
        let viele: Dateien = (1..14).map(|n| (format!("a#{n}"), neun.clone())).collect();
        let fremd = viele
            .keys()
            .map(String::as_str)
            .filter(|k| *k != "a#1")
            .collect();
        let nah = finde_nachbarn(&viele, &["a#1".to_string()].into(), &fremd);
        let nah = liste(&nah["a#1"]);
        assert_eq!(
            (nah.len(), &nah[0]["id"], &nah[0]["n"]),
            (10, &json!("a#13"), &json!(9))
        );
        assert_eq!(liste(&nah[0]["dateien"]).len(), 5);
    }

    #[test]
    fn nachbarn_nur_fuer_offene_eigene() {
        let karte = Karte::probe(|_, v| {
            assert_eq!(v["repo"], "soundcraft");
            let datei = json!({"nodes": [{"path": "x.rs"}]});
            let prs = json!([
                {"number": 7, "files": datei}, {"number": 8, "files": datei}, {"number": 9, "files": null}, null,
            ]);
            Ok(json!({"repository": seite("pullRequests", prs, false)}))
        });
        *karte.ich.lock().unwrap() = "ich".into();
        let mut offen = kurz(7);
        offen["a"] = json!("ich");
        let (mut zu, mut abgewaehlt) = (offen.clone(), offen.clone());
        (zu["n"], zu["s"]) = (json!(1), json!("merged"));
        abgewaehlt["r"] = json!("abgewählt");
        let prs = json!({"soundcraft#7": offen, "soundcraft#8": kurz(8), "soundcraft#9": kurz(9)});
        let meine = [offen, zu, abgewaehlt];
        let nah = karte
            .lade_nachbarn(&meine, &prs, &menge(&["soundcraft"]))
            .unwrap();
        let soll = json!({"soundcraft#7": [{"id": "soundcraft#8", "n": 1, "dateien": ["x.rs"]}]});
        assert_eq!(nah, soll);
    }

    #[test]
    fn gemergt() {
        let knoten = |n: i64, u: &str, m: &str| {
            json!({
                "number": n, "title": "T", "mergedAt": m, "updatedAt": u, "author": null,
                "closingIssuesReferences": {"nodes": []},
            })
        };
        let karte = Karte::probe(move |_, v| {
            let neu = "2026-12-25T11:30:00Z";
            let prs = match (v["repo"].as_str().unwrap(), v["nach"].is_null()) {
                ("a", true) => json!([knoten(3, neu, "2026-12-24T00:00:00Z")]),
                // Nummer 4 ist älter als der Stand von a und kommt nicht mehr mit
                ("a", false) => json!([
                    knoten(2, "2026-12-25T10:55:00Z", "2026-12-15T00:00:00Z"),
                    knoten(4, "2026-12-25T10:54:59Z", "2026-12-20T00:00:00Z"),
                ]),
                // b hat keinen Stand: alle 14 Tage
                _ => json!([
                    knoten(5, "2026-12-11T12:00:00Z", "2026-12-11T12:00:00Z"),
                    knoten(6, "2026-12-11T11:59:59Z", "2026-12-11T11:59:59Z"),
                ]),
            };
            Ok(json!({"repository": seite("pullRequests", prs, true)}))
        });
        let alt = |n: i64, m: &str| json!({"r": "a", "n": n, "m": m});
        let bestand = json!([
            alt(1, "2026-12-01T00:00:00Z"),
            alt(2, "2026-12-15T00:00:00Z")
        ]);
        let start = zeit::sekunden("2026-12-25T12:00:00Z").unwrap();
        let stand = json!({"a": "2026-12-25T11:00:00Z"});
        let repos = ["a".to_string(), "b".to_string()];
        let prs = karte
            .sammle_gemergt(bestand, &stand, &repos, start)
            .unwrap();
        let nummern: Vec<&Value> = liste(&prs).iter().map(|p| &p["n"]).collect();
        assert_eq!(nummern, [3, 2, 5]);
        let soll = json!({
            "r": "a", "n": 3, "t": "T", "a": "ghost", "bot": false, "m": "2026-12-24T00:00:00Z", "i": [],
        });
        assert_eq!(prs[0], soll);
    }

    #[test]
    fn anderes_konto_und_alter_bestand() {
        let karte = Karte::probe(|_, _| {
            let mut org = seite("repositories", json!([]), false);
            org = json!({"viewer": {"login": "neu"}, "rateLimit": {"remaining": 9}, "organization": org});
            Ok(org)
        });
        let mut d =
            json!({"ich": "alt", "nachbarn": {"a#1": []}, "punkte": [1], "mengen": {"prs": 1}});
        karte.lade_repos(&mut d).unwrap();
        assert_eq!((&d["ich"], &d["nachbarn"]), (&json!("neu"), &json!({})));
        assert_eq!((&d["punkte"], &d["mengen"]), (&json!([]), &json!({})));
        assert_eq!(
            (karte.ich().as_str(), karte.takt.lock().unwrap().rest),
            ("neu", 9)
        );

        // Bestand einer älteren Version ohne die neuen Felder, dann eine kaputte Datei
        karte
            .speichere(
                "karte",
                &json!({"prs": {"a#1": 1}, "zeit": "x", "roadmap": null}),
            )
            .unwrap();
        let d = karte.lies_bestand();
        assert_eq!((&d["prs"], &d["zeit"]), (&json!({"a#1": 1}), &json!("x")));
        assert_eq!(
            (&d["nachbarn"], &d["gemergt"], &d["roadmap"]),
            (&json!({}), &json!([]), &json!({}))
        );
        fs::write(karte.ordner.join("daten/karte.json"), "{kaputt").unwrap();
        assert_eq!(karte.lies_bestand()["prs"], json!({}));
    }

    #[test]
    fn falsch_getypter_bestand_faellt_auf_vorgaben() {
        let karte = Karte::probe(|_, _| Ok(json!({})));
        fs::create_dir_all(karte.ordner.join("daten")).unwrap();
        let text = r#"{"craft": 1, "stand": [], "voll": "x", "prs": {"a#1": 1}, "zeit": "y"}"#;
        fs::write(karte.ordner.join("daten/karte.json"), text).unwrap();
        let mut d = karte.lies_bestand();
        assert_eq!(
            (&d["craft"], &d["stand"], &d["voll"]),
            (&json!({"prs": {}, "issues": {}, "zeit": {}}), &json!({}), &json!({}))
        );
        assert_eq!((&d["prs"], &d["zeit"]), (&json!({"a#1": 1}), &json!("y")));
        // Schreiben in die Tabellen darf nicht mehr abstürzen
        d["craft"]["zeit"]["a#1"] = json!("x");
        assert_eq!(d["craft"]["zeit"], json!({"a#1": "x"}));
    }

    #[test]
    fn unlesbarer_bestand_wird_nicht_ueberschrieben() {
        let karte = Karte::probe(|_, _| Ok(json!({})));
        let datei = karte.ordner.join("daten/karte.json");
        // Ein Verzeichnis lässt sich nicht als Datei lesen
        fs::create_dir_all(&datei).unwrap();
        assert!(karte.abruf(false, 0).is_err());
        assert!(datei.is_dir());
    }

    #[test]
    fn speichern_nutzt_keine_fremde_tmp_datei() {
        let karte = Karte::probe(|_, _| Ok(json!({})));
        let ordner = karte.ordner.join("daten");
        fs::create_dir_all(&ordner).unwrap();
        fs::write(ordner.join("karte.tmp"), "fremd").unwrap();
        karte.speichere("karte", &json!({"prs": {}})).unwrap();
        assert_eq!(fs::read_to_string(ordner.join("karte.tmp")).unwrap(), "fremd");
        let eigene = format!("karte.{}.tmp", std::process::id());
        assert!(!ordner.join(eigene).exists());
        assert_eq!(karte.lies_bestand()["prs"], json!({}));
    }

    #[test]
    fn issues_die_mich_angehen() {
        let quelle = |n: i64, state: &str, org: &str| {
            let repo = json!({"name": "soundcraft", "owner": {"login": org}});
            json!({"source": {"number": n, "state": state, "repository": repo}})
        };
        let bezug = |n: i64, state: &str| json!({"number": n, "title": "I", "state": state, "repository": {"name": "soundcraft"}});
        let mut treffer = bezug(9, "OPEN");
        treffer["updatedAt"] = json!("x");
        treffer["assignees"] = json!({"nodes": [{"login": "s0lidr0ck"}]});
        treffer["timelineItems"] = json!({"nodes": [
            quelle(4, "OPEN", ORG), quelle(4, "OPEN", ORG), quelle(5, "MERGED", ORG),
            quelle(6, "OPEN", "fremd"), {"source": {}},
        ]});
        let mit = |n: i64, l: Value| {
            pr_kurz(&pr(
                n,
                &[],
                json!({"closingIssuesReferences": {"nodes": l}}),
            ))
            .unwrap()
        };
        let meine = [
            mit(1, json!([bezug(9, "OPEN"), bezug(8, "CLOSED")])),
            mit(2, json!([bezug(9, "OPEN")])),
        ];
        let gruende = [("author", vec![treffer.clone()]), ("", vec![treffer])];
        let issues = sammle_issues(&gruende, &meine).unwrap();
        assert_eq!(liste(&issues).len(), 1);
        let i = &issues[0];
        assert_eq!((&i["n"], &i["why"]), (&json!(9), &json!(["author", "pr"])));
        assert_eq!(
            (&i["as"], &i["x"]),
            (&json!(["s0lidr0ck"]), &json!(["soundcraft#4"]))
        );
    }

    #[test]
    fn wahl_und_namen() {
        let gut = json!({"projekte": ["pdfcraft", "craft-libs", "pdfcraft"], "alle": 1});
        let w = pruefe_wahl(&gut).unwrap();
        assert_eq!(
            (w.projekte.join(" ").as_str(), w.alle),
            ("pdfcraft craft-libs", false)
        );
        for schlecht in [
            json!([]),
            json!({}),
            json!({"projekte": "x"}),
            json!({"projekte": ["a b"]}),
            json!({"projekte": ["a/../b"]}),
            json!({"projekte": ["a\n"]}),
            json!({"projekte": [1]}),
            json!({"projekte": []}),
        ] {
            assert!(pruefe_wahl(&schlecht).is_err(), "{schlecht}");
        }
        assert!(pruefe_wahl(&json!({"projekte": [], "alle": true})).is_ok());
        assert_eq!(
            anzeigename("pdfcraft", Some("PdfCraft: open source")),
            "PdfCraft"
        );
        assert_eq!(anzeigename("boxcraft", None), "BoxCraft");
        assert_eq!(anzeigename("craft-libs", Some("Shared code")), "craft-libs");
    }

    #[test]
    fn craft_status_schont_das_kontingent() {
        let repo = |name: &str, prs, issues| Repo {
            name: name.into(),
            prs,
            issues,
        };
        let repos = [repo("klein", 80, 30), repo("riese", 2400, 7900)];
        let projekte = ["klein".to_string(), "riese".to_string()];
        let jetzt = zeit::sekunden("2026-12-24T12:00:00Z").unwrap();
        let (eben, frueher) = ("2026-12-24T11:30:00Z", "2026-12-24T09:00:00Z");
        let dran = |zeiten: Value, rest| craft_dran(&repos, &projekte, &zeiten, jetzt, rest);
        assert_eq!(dran(json!({}), 5000), ["klein", "riese"]);
        assert_eq!(dran(json!({"klein": eben, "riese": eben}), 5000), ["klein"]);
        assert_eq!(
            dran(json!({"klein": eben, "riese": frueher}), 5000),
            ["klein", "riese"]
        );
        assert_eq!(dran(json!({}), 1500), ["klein"]);
    }

    #[test]
    fn wann_geladen_wird() {
        let mut takt = Takt {
            seite: 9000.0,
            kurz: 9000.0,
            voll: 9000.0,
            rest: 5000,
        };
        assert_eq!(faellig(&takt, 9100.0), None);
        assert_eq!(faellig(&takt, 9000.0 + SEITE_WEG + 1.0), None);
        assert_eq!(faellig(&takt, 9130.0), Some(Art::Kurz));
        takt.voll = 9130.0 - VOLL_ALLE - 1.0;
        assert_eq!(faellig(&takt, 9130.0), Some(Art::Voll));
        takt.rest = 100;
        assert_eq!(faellig(&takt, 9130.0), None);
        takt.seite = 9601.0;
        assert_eq!(faellig(&takt, 9601.0), Some(Art::Kurz));
    }

    /// Antwortet immer mit demselben Fehler und zählt die Aufrufe.
    fn scheitert(meldung: &'static str, aus: &'static str) -> (Karte, Arc<AtomicU32>) {
        let aufrufe = Arc::new(AtomicU32::new(0));
        let zaehler = Arc::clone(&aufrufe);
        let karte = Karte::mit_lauf(move |_| {
            zaehler.fetch_add(1, Relaxed);
            Ok(Lauf {
                ok: false,
                aus: aus.into(),
                fehler: meldung.into(),
            })
        });
        (karte, aufrufe)
    }

    #[test]
    fn fehler_von_gh() {
        let (karte, aufrufe) = scheitert("gh: API rate limit exceeded for user ID 1.", "");
        assert!(karte.gh("query{x}", json!({}), false).is_err());
        assert_eq!(
            (aufrufe.load(Relaxed), karte.takt.lock().unwrap().rest),
            (1, 0)
        );
        assert_eq!(karte.status.lock().unwrap().hilfe.as_deref(), Some("limit"));

        let (karte, aufrufe) = scheitert("gh: HTTP 502", r#"{"data": {"x": 1}}"#);
        assert_eq!(
            karte.gh("query{x}", json!({}), false),
            Err("gh: HTTP 502".into())
        );
        assert_eq!(aufrufe.load(Relaxed), 3);
        assert_eq!(karte.gh("query{x}", json!({}), true), Ok(json!({"x": 1})));

        let (karte, aufrufe) = scheitert("please run:  gh auth login", "");
        assert_eq!(
            karte.gh("query{x}", json!({}), false),
            Err(Fehler::Hilfe("gh-login"))
        );
        assert_eq!(aufrufe.load(Relaxed), 1);
    }

    #[test]
    fn teilantwort_nur_mit_toten_nummern() {
        let (karte, aufrufe) = scheitert(
            "",
            r#"{"data": {"x1": {"e": null}}, "errors": [{"type": "SERVICE_UNAVAILABLE"}]}"#,
        );
        assert!(karte.gh("query{x}", json!({}), true).is_err());
        assert_eq!(aufrufe.load(Relaxed), 3);

        let (karte, aufrufe) = scheitert(
            "",
            r#"{"data": {"x1": {"e": null}}, "errors": [{"type": "NOT_FOUND"}]}"#,
        );
        assert_eq!(
            karte.gh("query{x}", json!({}), true),
            Ok(json!({"x1": {"e": null}}))
        );
        assert_eq!(aufrufe.load(Relaxed), 1);
    }

    fn waehle(karte: &Karte) {
        karte
            .speichere_wahl(&Wahl {
                projekte: vec!["x".into()],
                alle: false,
            })
            .unwrap();
        *karte.ich.lock().unwrap() = "ich".into();
    }

    #[test]
    fn fehler_haelt_nichts_an() {
        let (karte, _) = scheitert("gh: HTTP 502", "");
        waehle(&karte);
        karte.aktualisiere_kurz();
        karte.aktualisiere_kurz();
        assert_eq!(karte.status.lock().unwrap().fehler, ["kommentare"]);
        assert!(!karte.aktualisiere(false));
        assert_eq!(karte.status.lock().unwrap().fehler, ["github"]);
        assert!(!karte.status.lock().unwrap().laeuft);

        let (karte, _) = scheitert("Bad credentials", "");
        waehle(&karte);
        karte.aktualisiere_kurz();
        assert_eq!(
            karte.status.lock().unwrap().hilfe.as_deref(),
            Some("gh-login")
        );
        assert!(!karte.aktualisiere(false));
        assert_eq!(
            karte.status.lock().unwrap().hilfe.as_deref(),
            Some("gh-login")
        );
    }

    #[test]
    fn teilausfall_behaelt_alten_stand() {
        let (karte, _) = scheitert("gh: HTTP 502", "");
        let mut eigener = kurz(1);
        eigener["r"] = json!("x");
        let issue = |n: i64| json!({"r": "x", "n": n, "info": false});
        let mut d = json!({
            "prs": {"x#1": eigener, "weg#1": {"r": "weg", "n": 1}},
            "stand": {}, "voll": {}, "meine": [eigener],
            "issues": [{"r": "x", "n": 5, "as": ["wer"]}],
            "nachbarn": {"x#1": [{"id": "x#2"}]},
            "gemergt": [{"r": "x", "n": 9}],
            "gemergt_stand": {"x": "2026-12-24T00:00:00Z"},
            "roadmap": {"x": {"art": "alt"}},
            "plan": {"stability": [1]},
            "craft": {
                "prs": {"x#1": {"k": "work"}, "weg#1": {}},
                "issues": {"x": {"liste": [issue(5), issue(6)]}},
                "zeit": {"x": "2026-12-24T23:00:00Z"},
            },
        });
        let repos = [Repo {
            name: "x".into(),
            prs: 2000,
            issues: 2,
        }];
        let wahl = Wahl {
            projekte: vec!["x".into()],
            alle: false,
        };
        let start = zeit::sekunden("2026-12-25T00:00:00Z").unwrap();
        karte
            .lade_alles(&mut d, &repos, &wahl, start, true)
            .unwrap();
        let s = karte.status.lock().unwrap();
        let fehler: BTreeSet<&str> = s.fehler.iter().map(String::as_str).collect();
        // `voll` lädt auch einen frischen Craft Status neu
        let teile = [
            "x",
            "issues",
            "kommentare",
            "gemergt",
            "nachbarn",
            "x (Roadmap)",
            "x (Craft Status)",
        ];
        assert_eq!(fehler, menge(&teile));
        assert_eq!(s.fertig, s.gesamt);
        assert_eq!(namen(&d["prs"]), ["x#1"]);
        assert_eq!(d["nachbarn"], json!({"x#1": [{"id": "x#2"}]}));
        assert_eq!(d["gemergt"], json!([{"r": "x", "n": 9}]));
        assert_eq!(d["gemergt_stand"], json!({"x": "2026-12-24T00:00:00Z"}));
        assert_eq!(d["roadmap"], json!({"x": {"art": "alt"}}));
        assert_eq!(d["plan"], json!({"stability": [1]}));
        assert_eq!(d["craft"]["prs"], json!({"x#1": {"k": "work"}}));
        assert_eq!(d["craft"]["zeit"], json!({"x": "2026-12-24T23:00:00Z"}));
        let frei: Vec<&Value> = liste(&d["craft"]["issues"]["x"]["liste"])
            .iter()
            .map(|i| &i["frei"])
            .collect();
        assert_eq!(frei, [false, true]);
    }

    #[test]
    fn kurzabruf_speichert_nur_aenderungen() {
        let karte = Karte::probe(|_, _| {
            let treffer = json!({"nodes": [], "issueCount": 151});
            Ok(json!({"rateLimit": {"remaining": 4000}, "treffer": treffer}))
        });
        waehle(&karte);
        let vorher = karte.status.lock().unwrap().stempel;
        karte.aktualisiere_kurz();
        karte.aktualisiere_kurz();
        assert_eq!(karte.status.lock().unwrap().stempel, vorher + 1);
        assert_eq!(karte.lies_bestand()["mengen"]["prs"], json!([0, 151]));
    }

    #[test]
    fn freie_issues() {
        let issue = |n: i64, info: bool| json!({"r": "a", "n": n, "info": info});
        let mut l = json!([
            issue(1, false),
            issue(2, false),
            issue(3, false),
            issue(4, false),
            issue(5, true),
            issue(30, false),
        ]);
        let vergeben = json!([
            {"r": "a", "n": 2, "as": ["wer"]}, {"r": "a", "n": 1, "as": []}, {"r": "b", "n": 1, "as": ["wer"]},
        ]);
        // Ein PR aus einem anderen Repo schließt a#3; die Nummer im Titel gilt nur im eigenen
        let prs = json!({
            "b#7": {"r": "b", "t": "Fix #1", "i": [{"r": "a", "n": 3}]},
            "a#8": {"r": "a", "t": "Fix (#4)", "i": []},
        });
        markiere_frei(&mut l, &belegte_issues(&vergeben, &prs));
        let frei: Vec<&Value> = liste(&l)
            .iter()
            .filter(|i| i["frei"] == true)
            .map(|i| &i["n"])
            .collect();
        assert_eq!(frei, [1, 30]);
        // Nur Schließ-Wörter zählen: „cleanup #1 #2“ und „Port b#4“ beanspruchen nichts
        let prs = json!({
            "a#9": {"r": "a", "t": "cleanup #1 #2 Port b#4 fix", "i": []},
            "a#10": {"r": "a", "t": "Fixes #5, #6 and b#7", "i": []},
        });
        let belegt = belegte_issues(&json!([]), &prs);
        assert_eq!(belegt.into_iter().collect::<Vec<_>>(), ["a#5", "a#6"]);
    }
}
