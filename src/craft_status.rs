//! Regeln aus „Craft Status“ für die PR-Karte / rules from "Craft Status" for the PR map.
//!
//! Nach github.com/storytold/craft-repo-status-app (MIT laut Cargo.toml), geändert:
//! `assess.rs` (Stand eines PR), `coderabbit.rs` (Schwere) und `urgency.rs` (Dringlichkeit).
//! Nicht übernommen: Qualitätsnote, Downloads und die kostenpflichtigen Claude-Zusammenfassungen.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::karte::{Karte, ORG};
use crate::quelle::{R, autor, ist_bot, knoten, parallel, text, zahl};
use crate::{re, zeit};

// shortcut: nur die 40 neuesten Gespräche und 60 Prüfungen je PR; fehlen welche, steht „partial“ im Stand
const PR_FELDER: &str = "number title isDraft mergeable reviewDecision headRefOid repository{name}
latestOpinionatedReviews(first:10,writersOnly:true){nodes{state commit{oid}}}
reviewThreads(last:40){totalCount nodes{isResolved isOutdated comments(first:1){nodes{author{login __typename} body}}}}
commits(last:1){nodes{commit{statusCheckRollup{contexts(first:60){totalCount nodes{
...on CheckRun{name status conclusion} ...on StatusContext{context state}}}}}}}";
const KOMMENTAR: &str = "author{login __typename} createdAt url bodyText";
const Q_ISSUES: &str =
    "query($org:String!,$repo:String!,$nach:String){repository(owner:$org,name:$repo){
releases(first:1,orderBy:{field:CREATED_AT,direction:DESC}){nodes{tagName}}
issues(first:100,after:$nach,states:OPEN){pageInfo{hasNextPage endCursor} nodes{
number title createdAt updatedAt authorAssociation author{login}
labels(first:20){nodes{name}} comments{totalCount} reactions{totalCount}}}}}";

static Q_PRS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "query($org:String!,$repo:String!,$nach:String){{repository(owner:$org,name:$repo){{
pullRequests(first:50,after:$nach,states:OPEN){{pageInfo{{hasNextPage endCursor}} nodes{{{PR_FELDER}}}}}}}}}"
    )
});
static VERLAUF: LazyLock<String> = LazyLock::new(|| {
    format!(
        "
fragment Verlauf on PullRequest{{number title createdAt repository{{name}} author{{login}}
comments(last:30){{nodes{{{KOMMENTAR}}}}} reviews(last:20){{nodes{{{KOMMENTAR} state}}}}
reviewThreads(last:40){{nodes{{isResolved isOutdated mit:comments(first:10){{nodes{{author{{login}}}}}}
letzter:comments(last:1){{nodes{{{KOMMENTAR}}}}}}}}}}}"
    )
});

/// Vier Abfragen statt einer: GitHub bricht nach etwa 10 s ab, und das trifft Leute mit vielen PRs.
fn suchfrage(felder: &str, anhang: &str) -> String {
    format!(
        "query($q:String!,$n:Int!){{rateLimit{{remaining}}
treffer:search(query:$q,type:ISSUE,first:$n){{issueCount nodes{{{felder}}}}}}}{anhang}"
    )
}

const FEHLER: [&str; 5] = [
    "FAILURE",
    "ERROR",
    "TIMED_OUT",
    "STARTUP_FAILURE",
    "ACTION_REQUIRED",
];
const LAEUFT: [&str; 6] = [
    "PENDING",
    "IN_PROGRESS",
    "QUEUED",
    "WAITING",
    "REQUESTED",
    "EXPECTED",
];

const KRITISCH: [(&str, &[&str]); 10] = [
    (
        "crash",
        &["crash", "crashes", "crashed", "crashing", "segfault"],
    ),
    ("panic", &["panic", "panics"]),
    ("data loss", &["data loss", "lost my", "lost work"]),
    ("corruption", &["corrupt", "corrupted", "corrupts"]),
    ("freeze", &["freeze", "freezes", "frozen"]),
    ("hang", &["hang", "hangs", "unresponsive", "not responding"]),
    (
        "won't open",
        &["won't open", "wont open", "can't open", "cannot open"],
    ),
    (
        "won't launch",
        &[
            "won't launch",
            "wont launch",
            "won't start",
            "doesn't start",
            "does not start",
            "fails to launch",
            "fails to start",
            "not launching",
        ],
    ),
    (
        "blank screen",
        &["black screen", "blank screen", "white screen"],
    ),
    (
        "security",
        &["security", "vulnerability", "malware", "virus", "trojan"],
    ),
];
const KAPUTT: [&str; 23] = [
    "bug",
    "broken",
    "regression",
    "doesn't work",
    "does not work",
    "not working",
    "doesn't",
    "does not",
    "don't",
    "fails",
    "failed",
    "failure",
    "error",
    "can't",
    "cannot",
    "unable",
    "wrong",
    "lost",
    "install",
    "installer",
    "slow",
    "lag",
    "glitch",
];
const WUNSCH_LABELS: [&str; 6] = [
    "enhancement",
    "feature",
    "feature request",
    "question",
    "documentation",
    "docs",
];
const WUNSCH_ANFANG: [&str; 17] = [
    "[feature",
    "feature request",
    "feature:",
    "request:",
    "[request",
    "suggestion",
    "[suggestion",
    "idea:",
    "add ",
    "support ",
    "please add",
    "fix(docs)",
    "docs:",
    "docs(",
    "[docs",
    "question",
    "[question",
];
const RAUS_LABELS: [&str; 4] = ["wontfix", "duplicate", "invalid", "not planned"];
const INFO_LABELS: [&str; 4] = ["needs info", "needs-info", "need info", "needs more info"];

/// CodeRabbit-Fund mit Schwere major oder critical; ohne erkennbaren Kopf zählt er als klein.
fn ist_flag(text: &str) -> bool {
    for zeile in text.lines() {
        for teil in re!(r"<[^>]*>|\*").replace_all(zeile, "").split(['·', '|']) {
            let rand = |c: char| !(c.is_alphanumeric() || c == '_' || c == '&');
            match teil.trim_matches(rand).to_lowercase().as_str() {
                "critical" | "blocker" | "major" | "high" | "potential issue" => return true,
                "minor"
                | "medium"
                | "refactor suggestion"
                | "trivial"
                | "nitpick"
                | "nit"
                | "info"
                | "low" => return false,
                _ => {}
            }
        }
    }
    false
}

/// Wie viele Einträge GitHub zusätzlich hat, die die Abfrage nicht mitgeliefert hat.
fn fehlt(liste: &Value, geladen: usize) -> usize {
    (liste["totalCount"].as_u64().unwrap_or(0) as usize).saturating_sub(geladen)
}

/// Wahrheitstabelle aus Craft Status: Stand `k` und Gründe `w` als [Kürzel, Anzahl].
pub fn pr_stand(n: &Value) -> R<Value> {
    let commits = knoten(n, "commits")?;
    let rollup = commits
        .first()
        .map_or(&Value::Null, |c| &c["commit"]["statusCheckRollup"]);
    let mut checks: BTreeMap<&str, &str> = BTreeMap::new();
    let kontexte = if rollup.is_null() {
        vec![]
    } else {
        knoten(rollup, "contexts")?
    };
    // Fehlende Prüfungen könnten rot sein; dann ist der Stand nicht „fertig“
    let ungeladen_checks = fehlt(&rollup["contexts"], kontexte.len());
    for c in kontexte {
        let erstes = |felder: &[&str]| {
            felder
                .iter()
                .find_map(|f| c[*f].as_str().filter(|s| !s.is_empty()))
        };
        let stand = erstes(&["conclusion", "status", "state"]).unwrap_or("PENDING");
        checks.insert(erstes(&["name", "context"]).unwrap_or_default(), stand);
    }
    let laufend = |s: &str| LAEUFT.contains(&s);
    let hase = |name: &str| name.to_lowercase() == "coderabbit";
    let hase_laeuft = checks.iter().any(|(name, s)| hase(name) && laufend(s));
    let zaehlt: Vec<&str> = checks
        .iter()
        .filter(|(name, s)| !hase(name) && !["CANCELLED", "SKIPPED"].contains(s))
        .map(|(_, s)| *s)
        .collect();
    let fehler = zaehlt.iter().filter(|s| FEHLER.contains(s)).count();
    let laeuft = zaehlt.iter().filter(|s| laufend(s)).count();

    let faeden = knoten(n, "reviewThreads")?;
    let ungeladen = ungeladen_checks + fehlt(&n["reviewThreads"], faeden.len());
    let (mut flags, mut gespraeche) = (0, 0);
    for &t in &faeden {
        let beitraege = knoten(t, "comments")?;
        let Some(erster) = beitraege.first() else {
            continue;
        };
        if t["isResolved"] == true || t["isOutdated"] == true || erster["author"].is_null() {
            continue;
        }
        if autor(erster).to_lowercase().starts_with("coderabbit") {
            flags += usize::from(ist_flag(text(erster, "body")?));
        } else if !ist_bot(erster) {
            gespraeche += 1;
        }
    }

    let abgelehnt = n["reviewDecision"] == "CHANGES_REQUESTED";
    // Freigaben ohne Schreibrecht filtert die Abfrage schon mit writersOnly
    let frei = n["reviewDecision"] == "APPROVED"
        && knoten(n, "latestOpinionatedReviews")?
            .iter()
            .any(|r| r["state"] == "APPROVED" && r["commit"]["oid"] == n["headRefOid"]);
    let konflikt = n["mergeable"] == "CONFLICTING";
    let gruende = |paare: &[(&str, usize)]| -> Vec<Value> {
        paare
            .iter()
            .filter(|p| p.1 > 0)
            .map(|(k, z)| json!([k, z]))
            .collect()
    };
    let mut w = gruende(&[
        ("ci", fehler),
        ("changes", abgelehnt.into()),
        ("flags", flags),
        ("talks", gespraeche),
    ]);
    let warten = gruende(&[
        ("cirun", laeuft),
        ("rabbit", hase_laeuft.into()),
        ("merge", (n["mergeable"] == "UNKNOWN").into()),
        ("partial", ungeladen),
    ]);
    let stand = if n["isDraft"] == true {
        "draft"
    } else if !w.is_empty() {
        "work"
    } else if konflikt {
        "conflict"
    } else if !warten.is_empty() {
        "checking"
    } else if zaehlt.is_empty() {
        "noci"
    } else if frei {
        "landable"
    } else {
        "reviewable"
    };
    w.extend(gruende(&[("conflict", konflikt.into())]));
    w.extend(warten);
    Ok(json!({"k": stand, "w": w}))
}

/// Punkte wie in `urgency.rs`; None, wenn ein Label das Issue als erledigt kennzeichnet.
fn dringlichkeit(i: &Value, jetzt: i64, tag: Option<&str>) -> R<Option<Value>> {
    let labels: Vec<String> = knoten(i, "labels")?
        .iter()
        .map(|x| text(x, "name").map(str::to_lowercase))
        .collect::<R<_>>()?;
    let hat = |namen: &[&str]| labels.iter().any(|l| namen.contains(&l.as_str()));
    if hat(&RAUS_LABELS) {
        return Ok(None);
    }
    let titel = text(i, "title")?.to_lowercase();
    let roh = format!("{titel} {}", labels.join(" ")).replace(['\u{2019}', '`'], "'");
    let woerter = format!(" {} ", re!(r"[^\w']+|_").replace_all(&roh, " ").trim());
    let nennt = |liste: &[&str]| liste.iter().any(|w| woerter.contains(&format!(" {w} ")));

    let wunsch = hat(&WUNSCH_LABELS)
        || WUNSCH_ANFANG
            .iter()
            .any(|anfang| titel.trim_start().starts_with(anfang));
    let gruende: Vec<&str> = KRITISCH
        .iter()
        .filter(|(_, liste)| nennt(liste))
        .map(|(k, _)| *k)
        .collect();
    let mut punkte = if !gruende.is_empty() {
        40.0
    } else if nennt(&KAPUTT) {
        15.0
    } else {
        0.0
    };
    let stufe = labels
        .iter()
        .filter_map(|l| l.strip_prefix("priority:"))
        .find_map(|s| match s.trim() {
            "critical" | "p0" => Some(25.0),
            "high" | "p1" => Some(10.0),
            "low" | "p3" | "p4" => Some(-15.0),
            _ => None,
        });
    // Wer das Issue einsortiert hat, weiß mehr als ein Wort im Titel
    let kritisch = stufe == Some(25.0) || (stufe != Some(-15.0) && !gruende.is_empty() && !wunsch);
    let info = hat(&INFO_LABELS);
    let wenn = |ja: bool, wert: f64| if ja { wert } else { 0.0 };
    punkte += stufe.unwrap_or(0.0);
    punkte += wenn(hat(&["bug", "regression"]), 15.0);
    punkte += wenn(hat(&["reliability", "file-compat", "performance"]), 6.0);
    punkte -= wenn(info, 15.0) + wenn(wunsch, 25.0);
    let neuling = ["NONE", "FIRST_TIMER", "FIRST_TIME_CONTRIBUTOR"];
    punkte += wenn(neuling.contains(&text(i, "authorAssociation")?), 10.0);
    let echo = 3 * zahl(&i["reactions"], "totalCount")? + 2 * zahl(&i["comments"], "totalCount")?;
    punkte += (10.0 * (echo as f64).ln_1p()).min(40.0);
    if let Some(m) = re!(r"^[vV]*(\d+)[.-](\d+)(?:[.-]|$)").captures(tag.unwrap_or_default()) {
        // Die Nebenversion muss ganz passen: 1.1 ist nicht 1.10
        let version = format!(r"(?:^|\D){}\.{}(?:\.0+)?(?:\D|$)", &m[1], &m[2]);
        punkte += wenn(Regex::new(&version).is_ok_and(|r| r.is_match(&titel)), 10.0);
    }
    let stunden = (jetzt - zeit::sekunden(text(i, "createdAt")?)?) as f64 / 3600.0;
    punkte += wenn(stunden < 24.0, 4.0) + wenn(stunden < 72.0, 4.0);
    let still = jetzt - zeit::sekunden(text(i, "updatedAt")?)?;
    punkte -= wenn(still >= 30 * 86_400, 5.0);
    let punkte = punkte.max(0.0).round_ties_even() as i64;
    Ok(Some(
        json!({"p": punkte, "krit": kritisch, "g": gruende, "info": info}),
    ))
}

pub fn lade_prs(karte: &Karte, repo: &str) -> R<Map<String, Value>> {
    let mut aus = Map::new();
    karte.seiten(
        &Q_PRS,
        json!({"org": ORG, "repo": repo}),
        "/repository/pullRequests",
        |d| {
            for n in knoten(&d["repository"], "pullRequests")? {
                aus.insert(format!("{repo}#{}", zahl(n, "number")?), pr_stand(n)?);
            }
            Ok(true)
        },
    )?;
    Ok(aus)
}

#[derive(Clone, Copy, PartialEq)]
enum Art {
    /// Mein PR
    Eigen,
    /// PR von anderen
    Fremd,
    Issue,
}

/// Der erste mit der spätesten Zeit.
pub fn spaetester<'a>(eintraege: impl Iterator<Item = &'a Value>, feld: &str) -> Option<&'a Value> {
    eintraege.reduce(|a, b| {
        if b[feld].as_str() > a[feld].as_str() {
            b
        } else {
            a
        }
    })
}

/// Was bei einem PR oder Issue seit dem letzten eigenen Schritt neu ist; `bitte`: Review erbeten.
///
/// `todo` heißt: ich bin am Zug. Offene Gespräche zählen nur mit fremdem, menschlichem letztem Wort.
fn handlung(
    n: &Value,
    ich: &str,
    art: Art,
    stand: Option<&Value>,
    bitte: bool,
) -> R<Option<Value>> {
    let von_mir = |k: &&Value| autor(k) == ich;
    let wann = |k: &Value| k["createdAt"].as_str().unwrap_or_default().to_string();
    let mut faeden = vec![];
    // Reviews ohne Text sind nur der Umschlag für Gespräche; ihr Urteil steckt schon im Stand
    let mut beitraege = knoten(n, "comments")?;
    if art != Art::Issue {
        beitraege.extend(knoten(n, "reviews")?.iter().filter(|r| r["bodyText"] != ""));
        for f in knoten(n, "reviewThreads")? {
            // Bei PRs anderer gehen mich nur Gespräche an, in denen ich mitrede
            if f["isResolved"] != true
                && f["isOutdated"] != true
                && (art == Art::Eigen || knoten(f, "mit")?.iter().any(von_mir))
            {
                faeden.extend(knoten(f, "letzter")?.first());
            }
        }
    }
    let mut zuletzt = text(n, "createdAt")?.to_string();
    for k in beitraege.iter().chain(&faeden).copied().filter(von_mir) {
        zuletzt = zuletzt.max(wann(k));
    }
    if art == Art::Eigen
        && let Some(c) = knoten(n, "commits")?.first()
        // Ein „Update branch“ durch andere ist keine Antwort von mir
        && c["commit"]["author"]["user"]["login"].as_str().unwrap_or(ich) == ich
    {
        zuletzt = zuletzt.max(text(&c["commit"], "committedDate")?.to_string());
    }
    let mensch = |k: &&Value| autor(k) != ich && !ist_bot(k);
    let neu: Vec<&Value> = beitraege
        .into_iter()
        .filter(mensch)
        .filter(|k| wann(k) > zuletzt)
        .collect();
    let antwort: Vec<&Value> = faeden.iter().copied().filter(mensch).collect();
    // CodeRabbit steckt nach Schwere schon in `flags`
    let hinweis = |k: &&&Value| ist_bot(k) && !autor(k).to_lowercase().starts_with("coderabbit");
    let hinweise = if art == Art::Eigen {
        faeden.iter().filter(hinweis).count()
    } else {
        0
    };

    let mut gruende: Vec<Value> = if bitte {
        vec![json!(["review", 1])]
    } else {
        vec![]
    };
    let im_stand = stand.map_or(&[][..], |s| crate::quelle::liste(&s["w"]));
    let wichtig = ["ci", "changes", "flags", "conflict"];
    gruende.extend(
        im_stand
            .iter()
            .filter(|w| wichtig.iter().any(|x| w[0] == *x))
            .cloned(),
    );
    let zahlen = [
        ("reply", antwort.len()),
        ("botnotes", hinweise),
        ("comments", neu.len()),
    ];
    gruende.extend(
        zahlen
            .iter()
            .filter(|z| z.1 > 0)
            .map(|(k, z)| json!([k, z])),
    );
    if gruende.is_empty() {
        return Ok(None);
    }
    let name = format!("@{ich}").to_lowercase();
    let gemeint: Vec<&Value> = neu
        .iter()
        .copied()
        .filter(|k| {
            k["bodyText"]
                .as_str()
                .is_some_and(|t| t.to_lowercase().contains(&name))
        })
        .collect();
    let offen = || neu.iter().chain(&antwort).copied();
    // Gezeigt wird der Kommentar, wegen dem ich gemeint bin, nicht bloß der neueste
    let letzter = spaetester(gemeint.iter().copied(), "createdAt")
        .or_else(|| spaetester(offen(), "createdAt"))
        .map(|k| {
            let text = k["bodyText"].as_str().unwrap_or_default();
            let kurz = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let kurz: String = kurz.chars().take(240).collect();
            json!({"a": autor(k), "u": k["createdAt"], "url": k["url"], "x": kurz})
        });
    let kopf: String = match art {
        Art::Eigen => text(n, "headRefOid")?.chars().take(12).collect(),
        _ => String::new(),
    };
    Ok(Some(json!({
        "r": text(&n["repository"], "name")?,
        "n": zahl(n, "number")?,
        "t": text(n, "title")?,
        "pr": art != Art::Issue,
        "a": autor(n),
        "w": gruende,
        "todo": !gemeint.is_empty()
            || gruende.iter().any(|w| w[0] != "comments" && w[0] != "botnotes"),
        "kopf": kopf,
        "u": spaetester(offen(), "createdAt").map(wann).unwrap_or_default(),
        "l": letzter,
    })))
}

/// Wo ich dran bin, zuerst; darin das Neueste oben, ohne neue Aktivität vor dem Datierten.
fn ordnen(punkte: &mut [Value]) {
    // Ohne `u` heißt nicht „alt“: dort wartet trotzdem etwas auf mich, etwa ein roter Check
    punkte.sort_by(|a, b| {
        (b["u"] == "", b["u"].as_str()).cmp(&(a["u"] == "", a["u"].as_str()))
    });
    punkte.sort_by_key(|p| p["todo"] != true);
}

/// Stand der eigenen PRs, offene Punkte und der Rest des GitHub-Kontingents.
pub struct Meine {
    pub prs: Map<String, Value>,
    pub punkte: Value,
    /// Geladen und vorhanden: die Seite sagt, wenn die Suche nicht alles zeigt
    pub mengen: Value,
    pub rest: i64,
}

pub fn lade_meine(karte: &Karte, ich: &str) -> R<Meine> {
    // Gleiche Felder mit gleichen Argumenten legt GraphQL zusammen, darum doppelt genannt
    let eigene = suchfrage(
        &format!(
            "...on PullRequest{{{PR_FELDER} ...Verlauf
commits(last:1){{nodes{{commit{{committedDate author{{user{{login}}}}}}}}}}}}"
        ),
        &VERLAUF,
    );
    let fremde = suchfrage("...Verlauf", &VERLAUF);
    let beteiligt = suchfrage(
        &format!(
            "...on Issue{{number title createdAt repository{{name}} author{{login}}
comments(last:30){{nodes{{{KOMMENTAR}}}}}}}"
        ),
        "",
    );
    // shortcut: je Suche nur die zuletzt geänderten (20 eigene, 20 fremde PRs, 100 Issues), mehr macht jeden Abruf teurer
    let suchen = [
        ("prs", &eigene, format!("is:pr author:{ich}"), 20),
        (
            "fremd",
            &fremde,
            format!("is:pr involves:{ich} -author:{ich}"),
            20,
        ),
        (
            "bitte",
            &fremde,
            format!("is:pr review-requested:{ich}"),
            10,
        ),
        (
            "issues",
            &beteiligt,
            format!("is:issue involves:{ich}"),
            100,
        ),
    ];
    let antworten = parallel(&suchen, |(_, frage, q, n)| {
        let q = format!("org:{ORG} is:open sort:updated-desc {q}");
        karte.gh(frage, json!({"q": q, "n": n}), false)
    })
    .into_iter()
    .collect::<R<Vec<_>>>()?;
    let [prs, fremd, bitte, issues] = &antworten[..] else {
        return Err("vier Antworten erwartet".into());
    };
    let name = |n: &Value| -> R<String> {
        Ok(format!(
            "{}#{}",
            text(&n["repository"], "name")?,
            zahl(n, "number")?
        ))
    };

    let mut punkte = vec![];
    let mut staende = Map::new();
    for n in knoten(prs, "treffer")? {
        let stand = pr_stand(n)?;
        punkte.extend(handlung(n, ich, Art::Eigen, Some(&stand), false)?);
        staende.insert(name(n)?, stand);
    }
    let mut gebeten = vec![];
    for n in knoten(bitte, "treffer")? {
        gebeten.push(name(n)?);
        punkte.extend(handlung(n, ich, Art::Fremd, None, true)?);
    }
    for n in knoten(fremd, "treffer")? {
        if !gebeten.contains(&name(n)?) {
            punkte.extend(handlung(n, ich, Art::Fremd, None, false)?);
        }
    }
    for n in knoten(issues, "treffer")? {
        punkte.extend(handlung(n, ich, Art::Issue, None, false)?);
    }
    ordnen(&mut punkte);

    let mut mengen = Map::new();
    let mut rest = i64::MAX;
    for ((k, ..), a) in suchen.iter().zip(&antworten) {
        let geladen = crate::quelle::liste(&a["treffer"]["nodes"]).len();
        mengen.insert(
            (*k).into(),
            json!([geladen, zahl(&a["treffer"], "issueCount")?]),
        );
        rest = rest.min(zahl(&a["rateLimit"], "remaining")?);
    }
    Ok(Meine {
        prs: staende,
        punkte: punkte.into(),
        mengen: mengen.into(),
        rest,
    })
}

/// Die 20 dringendsten offenen Issues eines Repos und die Zahl der kritischen.
pub fn lade_issues(karte: &Karte, repo: &str) -> R<Value> {
    let (mut alle, jetzt) = (vec![], zeit::jetzt());
    karte.seiten(
        Q_ISSUES,
        json!({"org": ORG, "repo": repo}),
        "/repository/issues",
        |d| {
            let r = &d["repository"];
            let tag = knoten(r, "releases")?
                .first()
                .and_then(|x| x["tagName"].as_str());
            for i in knoten(r, "issues")? {
                if let Some(wert) = dringlichkeit(i, jetzt, tag)? {
                    let mut e = json!({
                        "r": repo, "n": zahl(i, "number")?, "t": i["title"], "u": i["updatedAt"],
                        "a": autor(i),
                    });
                    for k in ["p", "krit", "g", "info"] {
                        e[k] = wert[k].clone();
                    }
                    alle.push(e);
                }
            }
            Ok(true)
        },
    )?;
    alle.sort_by_key(|x| (-x["p"].as_i64().unwrap_or(0), -x["n"].as_i64().unwrap_or(0)));
    let krit = alle.iter().filter(|x| x["krit"] == true).count();
    alle.truncate(20);
    alle.retain(|x| x["p"] != 0);
    Ok(json!({"liste": alle, "krit": krit}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setze(ziel: &mut Value, felder: Value) {
        for (k, v) in felder.as_object().unwrap() {
            ziel[k] = v.clone();
        }
    }

    fn stand(checks: &[(&str, &str)], faden: Option<(&str, &str, bool)>, felder: Value) -> Value {
        let checks: Vec<Value> = checks
            .iter()
            .map(|(a, b)| json!({"name": a, "conclusion": b}))
            .collect();
        let faeden: Vec<Value> = faden
            .iter()
            .map(|(wer, text, zu)| {
                let art = if wer.contains("bot") { "Bot" } else { "User" };
                let k = json!({"author": {"login": wer, "__typename": art}, "body": text});
                json!({"isResolved": zu, "isOutdated": false, "comments": {"nodes": [k]}})
            })
            .collect();
        let rollup = json!({"contexts": {"nodes": checks}});
        let mut n = json!({
            "isDraft": false, "mergeable": "MERGEABLE", "reviewDecision": null, "headRefOid": "neu",
            "latestOpinionatedReviews": {"nodes": []},
            "reviewThreads": {"nodes": faeden},
            "commits": {"nodes": [{"commit": {"statusCheckRollup": rollup}}]},
        });
        setze(&mut n, felder);
        pr_stand(&n).unwrap()
    }

    #[test]
    fn stand_eines_pr() {
        let gut = [("CI", "SUCCESS")];
        let mit = |felder: Value| stand(&gut, None, felder);
        let faden = |wer, text, zu| stand(&gut, Some((wer, text, zu)), json!({}));
        let frei = |oid: &str| {
            let nodes = json!([{"state": "APPROVED", "commit": {"oid": oid}}]);
            json!({"reviewDecision": "APPROVED", "latestOpinionatedReviews": {"nodes": nodes}})
        };
        assert_eq!(mit(json!({}))["k"], "reviewable");
        assert_eq!(mit(frei("neu"))["k"], "landable");
        assert_eq!(mit(frei("alt"))["k"], "reviewable");
        let checks = [("CodeRabbit", "SUCCESS"), ("CI", "CANCELLED")];
        assert_eq!(stand(&checks, None, json!({}))["k"], "noci");
        let checks = [("CI", "SUCCESS"), ("CodeRabbit", "PENDING")];
        assert_eq!(stand(&checks, None, json!({}))["w"], json!([["rabbit", 1]]));
        let rot = [("CI", "FAILURE")];
        assert_eq!(stand(&rot, None, json!({"isDraft": true}))["k"], "draft");
        let konflikt = json!({"mergeable": "CONFLICTING"});
        let w = &stand(&rot, None, konflikt.clone())["w"];
        assert_eq!(*w, json!([["ci", 1], ["conflict", 1]]));
        assert_eq!(mit(konflikt)["k"], "conflict");
        assert_eq!(mit(json!({"mergeable": "UNKNOWN"}))["k"], "checking");
        let kopf = r#"**<picture><img src="x"></picture> Major** · **Functional**"#;
        assert_eq!(
            faden("coderabbitai", kopf, false)["w"],
            json!([["flags", 1]])
        );
        assert_eq!(faden("coderabbitai", kopf, true)["k"], "reviewable");
        assert_eq!(
            faden("coderabbitai", "🎯 X | 🟡 Minor", false)["k"],
            "reviewable"
        );
        assert_eq!(
            faden("s0lidr0ck", "Why?", false)["w"],
            json!([["talks", 1]])
        );
        assert_eq!(faden("autocraft-bot", "Nit", false)["k"], "reviewable");
        assert_eq!(mit(json!({"commits": {"nodes": []}}))["k"], "noci");
        // Fehlt ein Feld, fällt der Teil aus, statt still leer zu werden
        assert!(pr_stand(&json!({"commits": {"nodes": []}})).is_err());
    }

    #[test]
    fn abgeschnitten_ist_nicht_fertig() {
        // Die Abfrage muss Freigaben filtern und die Zahlen mitnehmen, sonst fehlt beides im Stand
        assert!(PR_FELDER.contains("latestOpinionatedReviews(first:10,writersOnly:true)"));
        assert!(PR_FELDER.contains("contexts(first:60){totalCount"));
        assert!(PR_FELDER.contains("reviewThreads(last:40){totalCount"));
        let pr = |rollup: Value, faeden: Value| {
            let freigabe = json!({"nodes": [{"state": "APPROVED", "commit": {"oid": "neu"}}]});
            json!({
                "isDraft": false, "mergeable": "MERGEABLE", "reviewDecision": "APPROVED",
                "headRefOid": "neu", "latestOpinionatedReviews": freigabe,
                "reviewThreads": faeden,
                "commits": {"nodes": [{"commit": {"statusCheckRollup": rollup}}]},
            })
        };
        // 60 von 61 Prüfungen geladen, alle grün: nicht „Bereit zum Mergen“
        let alle: Vec<Value> = (0..60)
            .map(|_| json!({"name": "CI", "conclusion": "SUCCESS"}))
            .collect();
        let mehr = json!({"contexts": {"totalCount": 61, "nodes": alle}});
        let p = pr_stand(&pr(mehr, json!({"nodes": []}))).unwrap();
        assert_eq!((&p["k"], &p["w"]), (&json!("checking"), &json!([["partial", 1]])));
        // 41 Gespräche, davon 40 geladen und alle erledigt
        let alt: Vec<Value> = (0..40)
            .map(|_| json!({"isResolved": true, "isOutdated": false, "comments": {"nodes": []}}))
            .collect();
        let faeden = json!({"totalCount": 41, "nodes": alt});
        let ci = json!({"contexts": {"nodes": [{"name": "CI", "conclusion": "SUCCESS"}]}});
        let p = pr_stand(&pr(ci, faeden)).unwrap();
        assert_eq!((&p["k"], &p["w"]), (&json!("checking"), &json!([["partial", 1]])));
    }

    fn k(wer: &str, zeit: &str, text: &str) -> Value {
        let art = if wer.contains("bot") || wer == "coderabbitai" {
            "Bot"
        } else {
            "User"
        };
        let von = json!({"login": wer, "__typename": art});
        json!({"author": von, "createdAt": zeit, "url": "u", "bodyText": text})
    }

    fn faden(letzter: Value, zu: bool, mit: Value) -> Value {
        json!({
            "isResolved": zu, "isOutdated": false,
            "letzter": {"nodes": [letzter]}, "mit": {"nodes": mit},
        })
    }

    /// Ein PR oder Issue von „x“; mein Login ist „octodev“, mein Push war zur Zeit 1.
    fn punkt(art: Art, felder: Value) -> Option<Value> {
        let mut n = json!({
            "number": 1, "title": "T", "createdAt": "1", "repository": {"name": "soundcraft"},
            "author": {"login": "x"}, "headRefOid": "0123456789abcdef",
            "comments": [], "reviews": [], "reviewThreads": [],
            "push": "1", "wer": "octodev", "stand": [], "bitte": false,
        });
        setze(&mut n, felder);
        for feld in ["comments", "reviews", "reviewThreads"] {
            n[feld] = json!({"nodes": n[feld]});
        }
        let commit = json!({"committedDate": n["push"], "author": {"user": {"login": n["wer"]}}});
        n["commits"] = json!({"nodes": [{"commit": commit}]});
        let stand = json!({"w": n["stand"]});
        handlung(&n, "octodev", art, Some(&stand), n["bitte"] == true).unwrap()
    }

    #[test]
    fn wer_am_zug_ist() {
        use Art::{Eigen, Fremd, Issue};
        let kommentare = |art, l: Value| punkt(art, json!({"comments": l}));
        let gespraeche = |art, l: Value| punkt(art, json!({"reviewThreads": l}));

        assert!(punkt(Issue, json!({})).is_none());
        assert!(kommentare(Issue, json!([k("a", "2", "Hi"), k("octodev", "3", "Hi")])).is_none());
        assert!(kommentare(Issue, json!([k("bot", "2", "Hi")])).is_none());
        let l = json!([
            k("octodev", "2", "Hi"),
            k("a", "3", "Hi"),
            k("b", "4", "Hi")
        ]);
        let p = kommentare(Issue, l).unwrap();
        assert_eq!(
            (&p["w"], &p["todo"]),
            (&json!([["comments", 2]]), &json!(false))
        );
        assert_eq!(p["l"]["a"], "b");
        assert_eq!(
            kommentare(Issue, json!([k("a", "2", "ping @OctoDev")])).unwrap()["todo"],
            true
        );
        assert_eq!(
            kommentare(Eigen, json!([k("a", "2", "Hi")])).unwrap()["todo"],
            false
        );

        let p = gespraeche(Eigen, json!([faden(k("a", "2", "Hi"), false, json!([]))])).unwrap();
        assert_eq!(
            (&p["w"], &p["todo"]),
            (&json!([["reply", 1]]), &json!(true))
        );
        assert_eq!(p["kopf"], "0123456789ab");
        let ich_und_erledigt = json!([
            faden(k("octodev", "2", "Hi"), false, json!([])),
            faden(k("a", "2", "Hi"), true, json!([])),
        ]);
        assert!(gespraeche(Eigen, ich_und_erledigt).is_none());

        let spaeter = json!({"comments": [k("a", "2", "Hi")], "push": "3"});
        assert!(punkt(Eigen, spaeter).is_none());
        // „Update branch“ durch andere ist keine Antwort
        let fremder_push = json!({"comments": [k("a", "2", "Hi")], "push": "3", "wer": "a"});
        assert_eq!(
            punkt(Eigen, fremder_push).unwrap()["w"],
            json!([["comments", 1]])
        );

        // Bot-Gespräche sind Hinweise, CodeRabbit steckt schon in den Funden
        let bots = json!([
            faden(k("autobot", "2", "Hi"), false, json!([])),
            faden(k("coderabbitai", "2", "Hi"), false, json!([])),
        ]);
        let p = gespraeche(Eigen, bots).unwrap();
        assert_eq!(
            (&p["w"], &p["todo"]),
            (&json!([["botnotes", 1]]), &json!(false))
        );
        assert!(p["l"].is_null());
        // Gezeigt wird die Erwähnung, auch wenn danach noch jemand schreibt
        let p = kommentare(Issue, json!([k("a", "2", "@octodev?"), k("b", "3", "Hi")])).unwrap();
        assert_eq!(
            (&p["todo"], &p["l"]["a"], &p["u"]),
            (&json!(true), &json!("a"), &json!("3"))
        );

        // PRs anderer: nur Gespräche, in denen ich mitrede, und erbetene Reviews
        assert!(gespraeche(Fremd, json!([faden(k("a", "2", "Hi"), false, json!([]))])).is_none());
        let mit = json!([{"author": {"login": "octodev"}}]);
        let p = gespraeche(Fremd, json!([faden(k("a", "2", "Hi"), false, mit)])).unwrap();
        assert_eq!(p["w"], json!([["reply", 1]]));
        let p = punkt(Fremd, json!({"bitte": true})).unwrap();
        assert_eq!(
            (&p["w"], &p["todo"]),
            (&json!([["review", 1]]), &json!(true))
        );
        assert!(punkt(Eigen, json!({"reviews": [k("a", "2", "")]})).is_none());
        let p = punkt(Eigen, json!({"stand": [["ci", 1], ["talks", 2]]})).unwrap();
        assert_eq!(p["w"], json!([["ci", 1]]));

        // Roter Check ohne neue Aktivität bleibt vor dem Gespräch mit Datum
        let mut punkte = vec![
            gespraeche(Eigen, json!([faden(k("a", "3", "Hi"), false, json!([]))])).unwrap(),
            punkt(Eigen, json!({"stand": [["ci", 1]]})).unwrap(),
        ];
        ordnen(&mut punkte);
        assert_eq!(punkte[0]["w"], json!([["ci", 1]]));
    }

    #[test]
    fn mengen_und_rest() {
        let karte = Karte::probe(|_, v| {
            let q = v["q"].as_str().unwrap();
            let eigene = q.contains(" author:ich");
            let treffer = if eigene {
                json!({"nodes": [null], "issueCount": 151})
            } else {
                json!({"nodes": [], "issueCount": 0})
            };
            Ok(json!({"rateLimit": {"remaining": v["n"]}, "treffer": treffer}))
        });
        let neu = lade_meine(&karte, "ich").unwrap();
        assert_eq!(neu.rest, 10);
        assert_eq!(neu.mengen["prs"], json!([1, 151]));
        assert_eq!(neu.mengen["issues"], json!([0, 0]));
    }

    #[test]
    fn dringlichkeit_von_issues() {
        let jetzt = zeit::sekunden("2026-12-24T00:00:00Z").unwrap();
        let wert = |titel: &str, labels: &[&str], tag: Option<&str>, felder: Value| {
            let labels: Vec<Value> = labels.iter().map(|x| json!({"name": x})).collect();
            let alt = "2026-12-01T00:00:00Z";
            let mut i = json!({
                "title": titel, "labels": {"nodes": labels}, "authorAssociation": "MEMBER",
                "reactions": {"totalCount": 0}, "comments": {"totalCount": 0},
                "createdAt": alt, "updatedAt": alt,
            });
            setze(&mut i, felder);
            dringlichkeit(&i, jetzt, tag).unwrap()
        };
        let nur = |titel: &str, labels: &[&str]| wert(titel, labels, None, json!({})).unwrap();
        assert!(wert("Crash", &["duplicate"], None, json!({})).is_none());
        let absturz = nur("App crashes", &[]);
        assert_eq!(
            (&absturz["p"], &absturz["krit"]),
            (&json!(40), &json!(true))
        );
        assert_eq!(nur("Won\u{2019}t open", &[])["g"], json!(["won't open"]));
        assert_eq!(nur("Doesn't work", &["bug"])["p"], 30);
        let wunsch = nur("Add crash log", &[]);
        assert_eq!((&wunsch["p"], &wunsch["krit"]), (&json!(15), &json!(false)));
        assert_eq!(nur("Crash", &["priority: low"])["krit"], false);
        assert_eq!(nur("Typo", &["priority:P0"])["krit"], true);
        let version = |titel: &str| wert(titel, &[], Some("v0.5.0"), json!({})).unwrap();
        assert_eq!(version("Typo in 0.5.0")["p"], 10);
        assert_eq!(version("Typo in 0.51")["p"], 0);
        let minor = |titel: &str| wert(titel, &[], Some("v1.1.0"), json!({})).unwrap();
        assert_eq!(minor("Typo in 1.1.0")["p"], 10);
        assert_eq!(minor("Typo in 1.10.2")["p"], 0);
        let gestern = "2026-12-23T12:00:00Z";
        let neu = json!({"authorAssociation": "NONE", "createdAt": gestern, "updatedAt": gestern});
        assert_eq!(wert("Typo", &[], None, neu).unwrap()["p"], 18);
        let echo = json!({"comments": {"totalCount": 1000}});
        assert_eq!(wert("Typo", &[], None, echo).unwrap()["p"], 40);
    }
}
