//! Roadmaps der Craft-Apps: Phase 1 von SoundCraft, Meilensteine von LoopCraft, Tabellen der anderen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::thread;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::craft_status::spaetester;
use crate::karte::{Karte, ORG};
use crate::quelle::{Fehler, R, knoten, liste, parallel, schluessel, text, warte, zahl};
use crate::re;

/// Öffentlicher Phase-1-Plan von s0lidr0ck: liefert die Pakete, der Stand kommt von GitHub.
const HUB: &str = "https://soundcraft-hub.vercel.app";
pub const HUB_SCHRITTE: [&str; 8] = [
    "stability",
    "recording",
    "plugins",
    "session-exchange",
    "workflow",
    "big-sessions",
    "midi-hardware",
    "ara",
];
/// Kommentar in soundcraft#2497
pub const ZIELLINIEN: i64 = 7_931_032_584;
/// Issue mit den offenen Fehlern in fertigen Funktionen
const FEHLERLISTE: i64 = 2866;

const Q_SC: &str = r#"query($org:String!,$fehler:Int!){repository(owner:$org,name:"soundcraft"){
kurz:object(expression:"HEAD:ROADMAP.md"){...on Blob{text}}
lang:object(expression:"HEAD:docs/roadmap.md"){...on Blob{text}}
issue(number:2497){comments(first:100){nodes{databaseId body}}}
fehler:issue(number:$fehler){body}}}"#;
const Q_ROADMAP: &str = r#"query($org:String!,$repo:String!){repository(owner:$org,name:$repo){
kurz:object(expression:"HEAD:ROADMAP.md"){...on Blob{text}}}}"#;

/// HTML- oder Markdown-Schnipsel zu reinem Text.
fn klartext(s: &str) -> String {
    // Nur echte Tags: „< 10 ms, … >“ ist Text und bleibt
    let s = re!(r"<!--.*?-->|</?[A-Za-z][^>]*>").replace_all(s, "");
    let s = re!(r"\[([^\]]+)\]\([^)]*\)").replace_all(&s, "$1");
    let s = entschluessle(&s).replace("**", "").replace('`', "");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// HTML-Zeichen wie `&amp;`. Unbekannte Namen bleiben stehen.
fn entschluessle(s: &str) -> String {
    let ersetzt = re!(r"&(?:#(\d{1,7})|#[xX]([0-9a-fA-F]{1,6})|(\w+));").replace_all(
        s,
        |c: &regex::Captures| {
            let nummer = c.get(1).and_then(|m| m.as_str().parse().ok()).or_else(|| {
                c.get(2)
                    .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
            });
            let zeichen = nummer
                .and_then(char::from_u32)
                .or(match c.get(3).map(|m| m.as_str()) {
                    Some("amp") => Some('&'),
                    Some("lt") => Some('<'),
                    Some("gt") => Some('>'),
                    Some("quot") => Some('"'),
                    Some("apos") => Some('\''),
                    Some("nbsp") => Some(' '),
                    Some("ndash") => Some('–'),
                    Some("mdash") => Some('—'),
                    Some("hellip") => Some('…'),
                    _ => None,
                });
            zeichen.map_or_else(|| c[0].to_string(), String::from)
        },
    );
    ersetzt.into_owned()
}

fn prozentzahl(muster: &Regex, text: &str) -> Option<i64> {
    muster.captures(text)?[1].parse().ok()
}

/// GraphQL-`Int` hat 32 Bit; eine größere Nummer macht die ganze Abfrage ungültig.
fn gueltige_nummer(n: &str) -> Option<i64> {
    n.parse::<i64>()
        .ok()
        .filter(|n| (1..=i64::from(i32::MAX)).contains(n))
}

/// Arbeitspakete einer Schritt-Seite des Hubs.
fn lies_hub_seite(seite: &str) -> Vec<Value> {
    let seite = seite.replace("<!-- -->", "");
    let paket = re!(
        r#"(?s)<li><span class="code">([\d.]+)</span><a class="title" href="(/[^"]+)">(.*?)</a>(.*?)</li>"#
    );
    let gruppe = |muster: &Regex, s: &str| {
        muster
            .captures(s)
            .map(|c| klartext(&c[1]))
            .unwrap_or_default()
    };
    paket
        .captures_iter(&seite)
        .map(|c| {
            let rest = &c[4];
            let refs: BTreeSet<String> =
                re!(r"github\.com/([\w-]+)/([\w.-]+)/(?:issues|pull)/(\d+)")
                    .captures_iter(rest)
                    .filter(|r| &r[1] == ORG)
                    .filter_map(|r| {
                        let n = gueltige_nummer(&r[3])?;
                        Some(format!("{}#{n}", &r[2]))
                    })
                    .collect();
            json!({
                "nr": c[1],
                "t": klartext(&c[3]),
                "text": gruppe(re!("(?s)<div>(.*?)</div>"), rest),
                "url": format!("{HUB}{}", &c[2]),
                "g": gruppe(re!("Size ([^<]+)<"), rest),
                "hand": rest.contains("In hand"),
                "refs": refs,
            })
        })
        .collect()
}

fn lade_hub(karte: &Karte, schritt: &str) -> R<Vec<Value>> {
    let seite = (karte.webseite)(&format!("{HUB}/plan/{schritt}"))?;
    let pakete = lies_hub_seite(&seite);
    if pakete.is_empty() {
        return Err(format!("keine Pakete auf /plan/{schritt}").into());
    }
    // Ein geändertes Markup ließe Pakete still weg und überschriebe den Stand von früher
    if pakete.len() != re!(r#"<li[^>]*><span class="code">"#).find_iter(&seite).count() {
        return Err(format!("Pakete auf /plan/{schritt} nicht alle lesbar").into());
    }
    Ok(pakete)
}

/// Zustand der verknüpften Issues und PRs, 80 je Abfrage.
fn lade_refs(karte: &Karte, refs: &BTreeSet<&str>) -> R<Map<String, Value>> {
    let alle: Vec<(&str, &str)> = refs.iter().filter_map(|r| r.split_once('#')).collect();
    let mut aus = Map::new();
    for teil in alle.chunks(80) {
        let mut felder = String::new();
        for (i, (repo, n)) in teil.iter().enumerate() {
            felder += &format!(
                "x{i}:repository(owner:\"{ORG}\",name:\"{repo}\"){{e:issueOrPullRequest(number:{n})\
                 {{__typename ...on Issue{{title state stateReason assignees(first:3){{totalCount}}}} \
                 ...on PullRequest{{title state author{{login}}}}}}}}"
            );
        }
        let antwort = karte.gh(&format!("{{{felder}}}"), json!({}), true)?;
        for (i, (repo, n)) in teil.iter().enumerate() {
            let e = &antwort[format!("x{i}")]["e"];
            if e.is_null() {
                continue;
            }
            let wert = json!({
                "pr": e["__typename"] == "PullRequest",
                "s": text(e, "state")?,
                "t": text(e, "title")?,
                "gut": e["stateReason"] == "COMPLETED" || e["state"] == "MERGED",
                "a": e["author"]["login"],
                "vergeben": e["assignees"]["totalCount"].as_i64().unwrap_or(0) > 0,
            });
            aus.insert(format!("{repo}#{n}"), wert);
        }
    }
    Ok(aus)
}

/// Stand eines Pakets aus GitHub: erledigt, Arbeit oder offen.
///
/// Erledigt heißt: verknüpft ist etwas Abgeschlossenes und nichts Offenes mehr.
fn bewerte_paket(p: &Value, refs: &Map<String, Value>, prs: &[Value], ich: &str) -> Value {
    let bekannt: Vec<(&str, &Value)> = liste(&p["refs"])
        .iter()
        .filter_map(|r| r.as_str())
        .filter_map(|r| refs.get(r).map(|e| (r, e)))
        .collect();
    let issues: Vec<(&str, &Value)> = bekannt
        .iter()
        .copied()
        .filter(|(_, e)| e["pr"] != true)
        .collect();
    let mut offene_prs: BTreeMap<String, &Value> = BTreeMap::new();
    let mut gemergt: BTreeMap<String, &Value> = BTreeMap::new();
    for (r, e) in bekannt.iter().filter(|(_, e)| e["pr"] == true) {
        match e["s"].as_str() {
            Some("OPEN") => offene_prs.insert((*r).into(), &e["a"]),
            Some("MERGED") => gemergt.insert((*r).into(), &e["a"]),
            _ => None,
        };
    }
    for x in prs {
        let schliesst = |i: &Value| issues.iter().any(|(r, _)| *r == schluessel(i));
        if liste(&x["i"]).iter().any(schliesst) {
            match x["s"].as_str() {
                Some("merged") => gemergt.insert(schluessel(x), &x["a"]),
                Some("closed") => None,
                _ => offene_prs.insert(schluessel(x), &x["a"]),
            };
        }
    }
    let issue_offen = issues.iter().any(|(_, e)| e["s"] == "OPEN");
    // Ein Verweis, den GitHub nicht findet, ist unbekannte Arbeit: dann nie „erledigt“
    let unbekannt = liste(&p["refs"])
        .iter()
        .filter_map(|r| r.as_str())
        .any(|r| !refs.contains_key(r));
    let hand = p["hand"] == true;
    let stand = if offene_prs.is_empty()
        && !issue_offen
        && !unbekannt
        && bekannt.iter().any(|(_, e)| e["gut"] == true)
    {
        "done"
    } else if !offene_prs.is_empty() || !gemergt.is_empty() || (hand && bekannt.is_empty()) {
        "doing"
    } else {
        "open"
    };
    let mut links = bekannt;
    // Offenes zuerst, Issues vor PRs: das erste Issue ist das Ziel des Titels
    links.sort_by_key(|(_, e)| (e["pr"] == true, e["s"] != "OPEN"));
    let links: Vec<Value> = links
        .iter()
        .map(|(r, e)| {
            let s = e["s"].as_str().unwrap_or_default().to_lowercase();
            json!({"id": r, "t": e["t"], "pr": e["pr"], "s": s})
        })
        .collect();
    json!({
        "nr": p["nr"], "t": p["t"], "text": p["text"], "url": p["url"], "g": p["g"],
        "s": stand,
        "links": links,
        "prs": offene_prs.iter().map(|(r, a)| json!({"id": r, "a": a})).collect::<Vec<_>>(),
        "mein": offene_prs.values().chain(gemergt.values()).any(|a| **a == ich),
        // Frei: Es gibt ein offenes Issue, und niemand arbeitet erkennbar daran
        "frei": !hand
            && offene_prs.is_empty()
            && issue_offen
            && !issues.iter().any(|(_, e)| e["vergeben"] == true),
    })
}

/// Prüfpunkte je Schritt aus s0lidr0cks Kommentar.
fn lies_ziellinien(text: &str) -> BTreeMap<usize, (String, Vec<Value>)> {
    let mut schritte: BTreeMap<usize, (String, Vec<Value>)> = BTreeMap::new();
    let mut jetzt = None;
    for zeile in text.lines() {
        if let Some(m) = re!(r"^### (\d+)\. (.+)").captures(zeile) {
            jetzt = m[1].parse().ok();
            if let Some(nr) = jetzt {
                schritte
                    .entry(nr)
                    .or_insert_with(|| (klartext(&m[2]), vec![]));
            }
        } else if let Some(m) = re!(r"^\s*- \[([ xX])\] (.+)").captures(zeile)
            && let Some((_, pruef)) = jetzt.and_then(|nr| schritte.get_mut(&nr))
        {
            pruef.push(json!({"t": klartext(&m[2]), "ok": &m[1] != " "}));
        }
    }
    schritte
}

/// Alpha, Beta und volle Parität mit den Schätzungen aus den Roadmap-Dateien.
fn lies_danach(kurz: &str, lang: &str) -> Value {
    let stunden: Map<String, Value> =
        re!(r"\| Remaining to (alpha|beta|full parity) \| \*\*~?([\d,–-]+)")
            .captures_iter(kurz)
            .map(|c| (c[1].to_string(), c[2].into()))
            .collect();
    let tor = lang.split_once("## Alpha gate").map_or("", |t| t.1);
    let tor = tor.split("**Result").next().unwrap_or_default();
    let tor: Vec<Value> = re!(r"(?m)^\| (.+?) \| \**(yes|no|partial|unverified)\b")
        .captures_iter(tor)
        .map(|c| json!({"t": klartext(&c[1]), "s": c[2]}))
        .collect();
    let datum = re!(r"Last updated:\*\* (\d{4}-\d\d-\d\d)")
        .captures(kurz)
        .map(|c| c[1].to_string());
    json!({
        "stunden": stunden,
        "tor": tor,
        "bereit": prozentzahl(re!(r"Ready for real work\*{0,2} \| \*\*~?(\d+) ?%"), kurz),
        "beta": prozentzahl(re!(r"Beta needs ~?(\d+) ?% ready"), lang),
        "datum": datum,
    })
}

/// `LoopCraft`: Tabelle M0 bis M15. Nur ein „Done“ am Anfang zählt als erledigt.
fn lies_meilensteine(text: &str) -> Value {
    let schritte: Vec<Value> = re!(r"(?m)^\| (M\d+) \| (.+?) \| (.+?) \|\s*$")
        .captures_iter(text)
        .map(|c| {
            let stand = klartext(&c[3]);
            let mut kurz: String = stand.chars().take(600).collect();
            if kurz.len() < stand.len() {
                kurz.push('…');
            }
            let s = if stand.starts_with("Done") {
                "done"
            } else {
                "doing"
            };
            json!({"nr": c[1], "t": klartext(&c[2]), "text": kurz, "s": s})
        })
        .collect();
    let bereit = prozentzahl(re!(r"Overall: roughly (\d+)%"), text);
    json!({"art": "meilensteine", "schritte": schritte, "bereit": bereit})
}

/// Tabellenzeilen im Abschnitt `kopf`, bis zur nächsten Überschrift ab Ebene 2.
fn tabelle(text: &str, kopf: &str) -> Vec<Vec<String>> {
    text.lines()
        .skip_while(|z| !z.strip_prefix("## ").is_some_and(|t| t.starts_with(kopf)))
        .skip(1)
        .take_while(|z| !re!("^#{2,} ").is_match(z))
        .filter_map(|z| z.trim_end().strip_prefix('|')?.strip_suffix('|'))
        .filter(|z| !z.is_empty())
        // Ein \| gehört zum Text der Zelle
        .map(|z| {
            z.replace(r"\|", "\0")
                .split('|')
                .map(|t| klartext(&t.replace('\0', r"\|")))
                .collect()
        })
        .filter(|z: &Vec<String>| z.len() > 1)
        .collect()
}

/// Die gemeinsamen Tabellen der Craft-Roadmaps: „Headline numbers“ und „By dimension“.
fn lies_kennzahlen(text: &str) -> Option<Value> {
    let prozent = |s: &str| -> Option<f64> {
        let c = re!(r"(\d+(?:\.\d+)?)( ?[–-] ?\d+(?:\.\d+)?)? ?%").captures(s)?;
        // Ein Bereich wie „40–50 %“ ist kein Einzelwert
        if c.get(2).is_some() {
            return None;
        }
        let wert: f64 = c[1].parse().ok()?;
        Some(wert.min(100.0))
    };
    let kurz = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let reif = |z: &Value| {
        z["t"]
            .as_str()
            .is_some_and(|t| t.to_lowercase().contains("ready for real work"))
    };
    let mut zahlen: Vec<Value> = vec![];
    let mut stunden = Map::new();
    let mut wiederholt = false;
    for z in tabelle(text, "Headline numbers") {
        let (name, wert) = (&z[0], &z[1]);
        let klein = name.to_lowercase();
        if klein == "audience" {
            // Zweite Tabelle: dieselben Zielgruppen noch einmal, nur mit Stunden
            wiederholt = zahlen.iter().any(reif);
        } else if let Some(m) =
            re!(r"^(?:remaining )?to (alpha|beta|full parity)$").captures(&klein)
        {
            if let Some(h) = re!(r"\d[\d,]*(?: ?[–-] ?\d[\d,]*)?").find(wert) {
                stunden.insert(m[1].into(), h.as_str().into());
            }
        } else if !wiederholt
            && let Some(p) = prozent(wert)
            && klein.starts_with(|c: char| c.is_ascii_lowercase())
            && !klein.starts_with("remaining ")
        {
            zahlen.push(json!({"t": kurz(name, 140), "p": p, "x": kurz(wert, 200)}));
        }
    }
    let mut bereiche: Vec<Value> = vec![];
    for z in tabelle(text, "By dimension") {
        if let Some(p) = prozent(&z[1]) {
            let h = z[2..].iter().filter(|z| !z.contains('%')).find_map(|z| {
                re!(r"^~?(\d[\d,]*(?: ?[–-] ?\d[\d,]*)?)")
                    .captures(z)
                    .map(|c| c[1].to_string())
            });
            bereiche.push(json!({"t": kurz(&z[0], 140), "p": p, "h": h}));
        }
    }
    if zahlen.is_empty() && bereiche.is_empty() {
        return None;
    }
    let bereit = zahlen.iter().find(|z| reif(z)).map(|z| z["p"].clone());
    Some(json!({
        "art": "zahlen", "zahlen": zahlen, "bereiche": bereiche, "stunden": stunden, "bereit": bereit,
    }))
}

struct Zeile {
    n: i64,
    titel: String,
    grad: String,
    text: String,
    behoben: bool,
    /// Nummern im eigenen Repo, ohne Verweise auf andere (storytold/winit#56)
    nennt: Vec<i64>,
}

/// Zeilen der Tabellen in der Fehlerliste. Nur Tabellen unter „Looks fixed“ haben keine Schwere.
fn lies_fehlerliste(text: &str) -> Vec<Zeile> {
    let (mut aus, mut behoben) = (vec![], false);
    for zeile in text.lines() {
        if zeile.starts_with("## ") {
            behoben = zeile.starts_with("## Looks fixed");
        }
        let zellen: Vec<&str> = zeile
            .trim()
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        if !zeile.starts_with("| #") || zellen.len() != if behoben { 2 } else { 4 } {
            continue;
        }
        let letzte = zellen[zellen.len() - 1];
        for c in re!(r"#(\d+)").captures_iter(zellen[0]) {
            let Some(n) = gueltige_nummer(&c[1]) else { continue };
            aus.push(Zeile {
                n,
                titel: if behoben {
                    String::new()
                } else {
                    klartext(zellen[1])
                },
                grad: if behoben {
                    String::new()
                } else {
                    zellen[2].into()
                },
                text: letzte.into(),
                behoben,
                nennt: re!(r"(?:^|[^\w/])#(\d+)")
                    .captures_iter(letzte)
                    .filter_map(|c| gueltige_nummer(&c[1]))
                    .collect(),
            });
        }
    }
    aus
}

/// Wer zuletzt schrieb, dass er den Fehler übernimmt, und es nicht zurücknahm. Ein Hinweis, kein Beweis.
fn meldet_sich(kommentare: &[&Value]) -> Option<Value> {
    let nimmt = re!(
        r"(?i)\bI(?:'ll| will|'d like to|'m| am) (?:(?:take|taking|work|working|pick|picking) (?:this|it|the|on|up)|do this)\b|(?:^|[.!\n] ?)(?:taking|working on|picking up|claiming) (?:this|it|the)\b"
    );
    let gibt_ab = re!(
        r"(?i)\bwithdraw(?:ing)? my (?:claim|take)\b|letting (?:this|it)\b.{0,12}\bgo\b|no longer working|\bnot working on (?:this|it)\b"
    );
    let mut offen = Map::new();
    for k in kommentare
        .iter()
        .filter(|k| k["author"]["__typename"] == "User")
    {
        let Some(wer) = k["author"]["login"].as_str() else {
            continue;
        };
        let text = k["body"].as_str().unwrap_or_default().replace('’', "'");
        let text = text
            .lines()
            .filter(|z| !z.starts_with('>'))
            .collect::<Vec<_>>()
            .join("\n");
        if gibt_ab.is_match(&text) {
            offen.shift_remove(wer);
        } else if nimmt.is_match(&text) {
            offen.insert(wer.into(), json!({"a": wer, "zeit": k["createdAt"]}));
        }
    }
    spaetester(offen.values(), "zeit").cloned()
}

/// Stand eines Fehlers aus GitHub: zu, PR offen, gemeldet oder frei.
fn bewerte_fehler(f: &Zeile, i: &Value, prs: &BTreeMap<i64, &Value>) -> R<Value> {
    let mut offene: BTreeMap<i64, &Value> = BTreeMap::new();
    for p in knoten(i, "closedByPullRequestsReferences")? {
        offene.insert(zahl(p, "number")?, p);
    }
    offene.extend(f.nennt.iter().filter_map(|n| prs.get(n).map(|p| (*n, *p))));
    offene.retain(|_, p| p["state"] == "OPEN");
    let wer = match knoten(i, "assignees")?.first() {
        Some(x) => Some(json!({"a": x["login"], "zeit": null})),
        None => meldet_sich(&knoten(i, "comments")?),
    };
    let stand = if i["state"] == "CLOSED" {
        "closed"
    } else if f.behoben {
        "fixed"
    } else if !offene.is_empty() {
        "doing"
    } else if wer.is_some() {
        "claimed"
    } else {
        "open"
    };
    let prs: Vec<Value> = offene
        .iter()
        .map(|(n, p)| {
            json!({
                "n": n, "r": p["repository"]["name"],
                "a": p["author"]["login"], "entwurf": p["isDraft"],
            })
        })
        .collect();
    Ok(json!({
        "n": f.n, "grad": f.grad, "text": f.text,
        "t": if f.titel.is_empty() { text(i, "title")? } else { &f.titel },
        "s": stand,
        "wer": wer.filter(|_| stand == "claimed"),
        "prs": prs,
    }))
}

/// Die Fehlerliste mit dem heutigen Stand; ein Fehler steht nur einmal darin.
fn lade_fehler(karte: &Karte, text: &str) -> R<Vec<Value>> {
    let mut zeilen: Vec<Zeile> = vec![];
    for z in lies_fehlerliste(text) {
        match zeilen.iter_mut().find(|x| x.n == z.n) {
            Some(alt) => *alt = z,
            None => zeilen.push(z),
        }
    }
    if zeilen.is_empty() {
        return Ok(vec![]);
    }
    let pr = "number state isDraft author{login} repository{name}";
    let mut felder = String::new();
    for f in &zeilen {
        // 100 statt 30: eine Übernahme steht oft weiter oben als die letzten Kommentare
        felder += &format!(
            "i{n}:issue(number:{n}){{title state assignees(first:3){{nodes{{login}}}}\
             closedByPullRequestsReferences(first:5){{nodes{{{pr}}}}}\
             comments(last:100){{nodes{{createdAt body author{{login __typename}}}}}}}}",
            n = f.n
        );
    }
    let nummern: BTreeSet<i64> = zeilen
        .iter()
        .flat_map(|f| f.nennt.iter().copied())
        .collect();
    for n in &nummern {
        felder += &format!("p{n}:pullRequest(number:{n}){{{pr}}}");
    }
    let frage = format!("{{repository(owner:\"{ORG}\",name:\"soundcraft\"){{{felder}}}}}");
    let antwort = karte.gh(&frage, json!({}), true)?;
    let g = &antwort["repository"];
    if !g.is_object() {
        return Err("Fehlerliste ohne Antwort".into());
    }
    let prs: BTreeMap<i64, &Value> = nummern
        .iter()
        .map(|n| (*n, &g[format!("p{n}")]))
        .filter(|(_, p)| !p.is_null())
        .collect();
    zeilen
        .iter()
        .map(|f| (f, &g[format!("i{}", f.n)]))
        .filter(|(_, i)| !i.is_null())
        .map(|(f, i)| bewerte_fehler(f, i, &prs))
        .collect()
}

/// `plan` merkt sich die Pakete je Schritt: Fällt der fremde Hub aus, kommt nur ihre Liste von früher.
fn lade_soundcraft(karte: &Karte, prs: &[Value], plan: &Mutex<Map<String, Value>>) -> R<Value> {
    let schritt = |name: &&str| -> R<Vec<Value>> {
        let geladen = lade_hub(karte, name);
        let mut plan = karte.sperre(plan);
        match geladen {
            Ok(pakete) => {
                plan.insert((*name).into(), pakete.clone().into());
                Ok(pakete)
            }
            Err(e) => {
                let alt = plan
                    .get(*name)
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or_else(|| e.clone())?;
                karte.log("ERROR", &format!("Plan {name}: {e}"));
                karte.melde("plan");
                Ok(alt)
            }
        }
    };
    let (g, hub) = thread::scope(|s| {
        let g = s.spawn(|| karte.gh(Q_SC, json!({"org": ORG, "fehler": FEHLERLISTE}), false));
        let hub: R<Vec<_>> = parallel(&HUB_SCHRITTE, schritt).into_iter().collect();
        Ok::<_, Fehler>((warte(g)?, hub?))
    })?;
    let g = &g["repository"];
    let kommentare = knoten(&g["issue"], "comments")?;
    let ziel = kommentare
        .iter()
        .find(|k| k["databaseId"] == ZIELLINIEN)
        .ok_or("Kommentar mit den Ziellinien fehlt")?;
    let ziel = lies_ziellinien(text(ziel, "body")?);
    let refs = hub
        .iter()
        .flatten()
        .flat_map(|p| liste(&p["refs"]))
        .filter_map(Value::as_str);
    let refs = lade_refs(karte, &refs.collect())?;
    let ich = karte.ich();
    let mut schritte = vec![];
    for (nr, pakete) in (1..).zip(&hub) {
        let (titel, pruef) = ziel.get(&nr).ok_or_else(|| format!("Schritt {nr} fehlt"))?;
        let pakete: Vec<Value> = pakete
            .iter()
            .map(|p| bewerte_paket(p, &refs, prs, &ich))
            .collect();
        schritte.push(json!({"t": titel, "pruef": pruef, "nr": nr, "pakete": pakete}));
    }
    Ok(json!({
        "art": "phasen",
        "schritte": schritte,
        "danach": lies_danach(text(&g["kurz"], "text")?, text(&g["lang"], "text")?),
        "fehler": lade_fehler(karte, g["fehler"]["body"].as_str().unwrap_or_default())?,
        "fehlerliste": FEHLERLISTE,
    }))
}

/// Roadmap eines Projekts; null, wenn es keine lesbare hat.
pub fn lade(
    karte: &Karte,
    repo: &str,
    prs: &[Value],
    plan: &Mutex<Map<String, Value>>,
) -> R<Value> {
    if repo == "soundcraft" {
        return lade_soundcraft(karte, prs, plan);
    }
    let antwort = karte.gh(Q_ROADMAP, json!({"org": ORG, "repo": repo}), false)?;
    if !antwort["repository"].is_object() {
        return Err("Repo ohne Antwort".into());
    }
    let datei = antwort["repository"]["kurz"]["text"]
        .as_str()
        .unwrap_or_default()
        .replace('\r', "");
    if repo == "loopcraft" {
        let meilensteine = lies_meilensteine(&datei);
        // Ohne Zeilen bliebe der Reiter leer; so meldet die Seite den Ausfall
        if liste(&meilensteine["schritte"]).is_empty() {
            return Err("ROADMAP.md ohne Meilensteine".into());
        }
        return Ok(meilensteine);
    }
    Ok(lies_kennzahlen(&datei).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_seite() {
        let gh = "https://github.com/storytold/soundcraft/issues/";
        let seite = format!(
            r##"<li><span class="code">1.4</span><a class="title" href="/plan/stability/s1-4">Keep &amp; ask</a><span class="pill">Size <!-- -->S</span><div>Why&#x27;s</div><div class="dim">In hand: x <a href="{gh}2027">#2027</a></div></li>"##
        );
        let p = &lies_hub_seite(&seite)[0];
        let felder = (&p["nr"], &p["t"], &p["g"], &p["text"]);
        assert_eq!(
            felder,
            (
                &json!("1.4"),
                &json!("Keep & ask"),
                &json!("S"),
                &json!("Why's")
            )
        );
        assert_eq!(
            (&p["refs"], &p["hand"]),
            (&json!(["soundcraft#2027"]), &json!(true))
        );
    }

    #[test]
    fn nummern_ausserhalb_der_grenze_fallen_weg() {
        let gh = "https://github.com/storytold/soundcraft/issues/";
        let seite = format!(
            r##"<li><span class="code">1.4</span><a class="title" href="/plan/stability/s1-4">T</a><div class="dim"><a href="{gh}99999999999">a</a> <a href="{gh}0">b</a> <a href="{gh}2027">c</a></div></li>"##
        );
        let p = &lies_hub_seite(&seite)[0];
        assert_eq!(p["refs"], json!(["soundcraft#2027"]));

        let text = "| #817 | Control | wrong | offen seit #2915, #99999999999 |\n\
            | #99999999999 | Alt | hoch | x |";
        let zeilen = lies_fehlerliste(text);
        assert_eq!(
            (zeilen.len(), zeilen[0].n, &zeilen[0].nennt[..]),
            (1, 817, &[2915][..])
        );
    }

    #[test]
    fn stand_eines_pakets() {
        let e = |pr: bool, s: &str, gut: bool, a: Value| json!({"pr": pr, "s": s, "gut": gut, "a": a, "t": "T"});
        let stand = |refs: &[(&str, &Value)], prs: &[Value], hand: bool| {
            let namen: Vec<&str> = refs.iter().map(|r| r.0).collect();
            let refs = refs
                .iter()
                .map(|(k, v)| (k.to_string(), (*v).clone()))
                .collect();
            bewerte_paket(&json!({"refs": namen, "hand": hand}), &refs, prs, "ich")
        };
        let (i, p) = ("soundcraft#9", "soundcraft#10");
        let zu = &e(false, "CLOSED", true, Value::Null);
        let auf = &e(false, "OPEN", false, Value::Null);
        let pr = |s, gut| e(true, s, gut, json!("x"));
        assert_eq!(stand(&[], &[], false)["s"], "open");
        assert_eq!(stand(&[], &[], true)["s"], "doing");
        assert_eq!(stand(&[(i, auf)], &[], false)["s"], "open");
        assert_eq!(stand(&[(i, zu)], &[], false)["s"], "done");
        assert_eq!(
            stand(&[(i, &e(false, "CLOSED", false, Value::Null))], &[], false)["s"],
            "open"
        );
        assert_eq!(
            stand(&[(i, zu), (p, &pr("CLOSED", false))], &[], false)["s"],
            "done"
        );
        assert_eq!(
            stand(&[(i, zu), (p, &pr("OPEN", false))], &[], false)["s"],
            "doing"
        );
        assert_eq!(
            stand(&[(i, auf), (p, &pr("MERGED", true))], &[], false)["s"],
            "doing"
        );
        let ziele = stand(
            &[(p, &pr("OPEN", false)), ("soundcraft#1", zu), (i, auf)],
            &[],
            false,
        );
        let ids: Vec<&Value> = liste(&ziele["links"]).iter().map(|x| &x["id"]).collect();
        assert_eq!(ids, [i, "soundcraft#1", p]);

        let schliesst = json!([{"r": "soundcraft", "n": 9}]);
        let neu = json!({"r": "soundcraft", "n": 11, "s": "waiting", "a": "ich", "i": schliesst});
        let x = stand(&[(i, auf)], &[neu], false);
        assert_eq!(
            (&x["s"], &x["mein"], &x["frei"]),
            (&json!("doing"), &json!(true), &json!(false))
        );
        assert_eq!(x["prs"], json!([{"id": "soundcraft#11", "a": "ich"}]));
        assert_eq!(stand(&[(i, auf)], &[], false)["frei"], true);
        let mut vergeben = auf.clone();
        vergeben["vergeben"] = json!(true);
        assert_eq!(stand(&[(i, &vergeben)], &[], false)["frei"], false);

        // soundcraft#99 kennt GitHub nicht: die Arbeit ist unbekannt, also nicht erledigt
        let mut bekannt = Map::new();
        bekannt.insert("soundcraft#9".into(), zu.clone());
        let luecke = json!({"refs": ["soundcraft#9", "soundcraft#99"], "hand": false});
        assert_eq!(bewerte_paket(&luecke, &bekannt, &[], "ich")["s"], "open");
    }

    #[test]
    fn fehlerliste() {
        let text = "| #1 | alt | crash | x | y | z |\n## Free\n| Issue | Bug | Severity | What is left |\n|---|---|---|---|\n\
            | #817 | Control: stall | wrong result | open since #2915 (storytold/winit#56) |\n\
            ## Looks fixed on `main`\n| #5 | the handles work |\n| #708, #710 | old |\n## Rest\n- #3";
        let zeilen = lies_fehlerliste(text);
        let kurz: Vec<_> = zeilen.iter().map(|f| (f.n, f.behoben)).collect();
        assert_eq!(kurz, [(817, false), (5, true), (708, true), (710, true)]);
        assert_eq!(
            (zeilen[0].grad.as_str(), &zeilen[0].nennt[..]),
            ("wrong result", &[2915][..])
        );

        let k = |wer: &str, text: &str, art: &str| {
            let von = json!({"login": wer, "__typename": art});
            json!({"author": von, "body": text, "createdAt": "2026-12-22"})
        };
        let zu = |n: i64, state: &str| {
            json!({"number": n, "state": state, "isDraft": false, "author": {"login": "x"},
                "repository": {"name": "soundcraft"}})
        };
        let stand = |f: &Zeile, kommentare: Value, felder: Value, pr: Option<&Value>| {
            let mut i = json!({
                "title": "T", "state": "OPEN", "assignees": {"nodes": []},
                "closedByPullRequestsReferences": {"nodes": []}, "comments": {"nodes": kommentare},
            });
            for (k, v) in felder.as_object().unwrap() {
                i[k] = v.clone();
            }
            bewerte_fehler(f, &i, &pr.map(|p| (2915, p)).into_iter().collect()).unwrap()
        };
        let (frei, behoben) = (&zeilen[0], &zeilen[1]);
        let nichts = || json!({});
        let nimmt = k("anna", "I’ll take the second half", "User");
        assert_eq!(stand(frei, json!([]), nichts(), None)["s"], "open");
        let x = stand(frei, json!([nimmt]), nichts(), None);
        assert_eq!(
            (&x["s"], &x["wer"]["a"]),
            (&json!("claimed"), &json!("anna"))
        );
        let zurueck = k("anna", "Withdrawing my claim: I'll run it", "User");
        assert_eq!(
            stand(frei, json!([nimmt, zurueck]), nichts(), None)["s"],
            "open"
        );
        let zitat = k("ben", "> I'll take this\nGo for it", "User");
        let bot = k("b", "I'll take it", "Bot");
        assert_eq!(
            stand(frei, json!([zitat, bot]), nichts(), None)["s"],
            "open"
        );
        // „withdrawal“ ist kein Rückzug; „take a look“ ist keine Übernahme
        let weg = k(
            "anna",
            "I'll take this one, the withdrawal path crash is the tricky part",
            "User",
        );
        assert_eq!(stand(frei, json!([weg]), nichts(), None)["s"], "claimed");
        let blick = k("ben", "I'll take a look at the logs first", "User");
        assert_eq!(stand(frei, json!([blick]), nichts(), None)["s"], "open");
        let windows = k("anna", "This is not working on Windows", "User");
        assert_eq!(
            stand(frei, json!([nimmt, windows]), nichts(), None)["s"],
            "claimed"
        );
        let vergeben = json!({"assignees": {"nodes": [{"login": "cleo"}]}});
        assert_eq!(stand(frei, json!([]), vergeben, None)["wer"]["a"], "cleo");
        let dazu = json!({"closedByPullRequestsReferences": {"nodes": [zu(9, "OPEN")]}});
        assert_eq!(stand(frei, json!([nimmt]), dazu, None)["s"], "doing");
        assert_eq!(
            stand(frei, json!([]), nichts(), Some(&zu(2915, "MERGED")))["s"],
            "open"
        );
        let x = stand(frei, json!([]), nichts(), Some(&zu(2915, "OPEN")));
        assert_eq!(
            x["prs"],
            json!([{"n": 2915, "r": "soundcraft", "a": "x", "entwurf": false}])
        );
        // Ein Verweis aus einem anderen Repo behält dessen Namen
        let fremd = json!({"closedByPullRequestsReferences": {"nodes": [
            {"number": 7, "state": "OPEN", "isDraft": false, "author": {"login": "x"},
                "repository": {"name": "loopcraft"}}
        ]}});
        assert_eq!(
            stand(frei, json!([]), fremd, None)["prs"],
            json!([{"n": 7, "r": "loopcraft", "a": "x", "entwurf": false}])
        );
        let x = stand(behoben, json!([]), nichts(), None);
        assert_eq!((&x["s"], &x["t"]), (&json!("fixed"), &json!("T")));
        assert_eq!(
            stand(behoben, json!([]), json!({"state": "CLOSED"}), None)["s"],
            "closed"
        );
    }

    #[test]
    fn roadmap_texte() {
        let z = lies_ziellinien("### 1. Trust\n- [ ] A\n- [x] B\n### 2. ASIO\n- [ ] C");
        let ok: Vec<&Value> = z[&1].1.iter().map(|p| &p["ok"]).collect();
        assert_eq!(
            (ok, z[&2].0.as_str()),
            (vec![&json!(false), &json!(true)], "ASIO")
        );
        let kurz = "**Last updated:** 2026-12-12\n| **Ready for real work** | **~40 %** |\n\
            | Remaining to alpha | **~110–180 Opus";
        let lang = "## Alpha gate\n| Record | **no** | x |\n| Edit | yes (rough) | x |\n**Result\n\
            Beta needs ~75 % ready";
        let d = lies_danach(kurz, lang);
        assert_eq!((&d["bereit"], &d["beta"]), (&json!(40), &json!(75)));
        assert_eq!(
            (&d["datum"], &d["stunden"]),
            (&json!("2026-12-12"), &json!({"alpha": "110–180"}))
        );
        assert_eq!(
            d["tor"],
            json!([{"t": "Record", "s": "no"}, {"t": "Edit", "s": "yes"}])
        );
        let m = lies_meilensteine("| M0 | A | Done |\n| M1 | B | Mostly done: [x](y) |");
        let s: Vec<&Value> = liste(&m["schritte"]).iter().map(|x| &x["s"]).collect();
        assert_eq!(s, ["done", "doing"]);
        let m = lies_meilensteine("| M4 | Latency < 10 ms, throughput > 1 GB/s | Doing |");
        assert_eq!(m["schritte"][0]["t"], "Latency < 10 ms, throughput > 1 GB/s");
    }

    #[test]
    fn kennzahlen() {
        let text = "## Headline numbers (2026)\n| | Value | Kind |\n|---|---|---|\n\
            | **Feature breadth** | **≈ 67%** tier-weighted | measured |\n\
            | **Ready for real work** | **~45%** (40–50%) | x |\n\
            | Remaining to **beta** | **~1,100–1,800 h** | x |\n| 2026-10-14 | 5% faster | note |\n\
            ## By dimension\n| Dimension | Ready | Breadth | Remaining | Doc |\n|---|---:|---|---|---|\n\
            | [UI](x) | ~70% | ~85% | 32–54 h | y |\n| Hardware | — | — | 5 | y |\n## Features\n| A | 1% |\n";
        let z = lies_kennzahlen(text).unwrap();
        let zahlen: Vec<_> = liste(&z["zahlen"])
            .iter()
            .map(|x| (&x["t"], &x["p"]))
            .collect();
        let soll = [
            (json!("Feature breadth"), json!(67.0)),
            (json!("Ready for real work"), json!(45.0)),
        ];
        assert_eq!(zahlen, soll.iter().map(|(a, b)| (a, b)).collect::<Vec<_>>());
        assert_eq!(
            (&z["bereit"], &z["stunden"]),
            (&json!(45.0), &json!({"beta": "1,100–1,800"}))
        );
        assert_eq!(z["bereiche"], json!([{"t": "UI", "p": 70.0, "h": "32–54"}]));
        // Ein Bereich ist kein Wert: der Balken bleibt aus, statt die obere Grenze zu zeigen
        let bereich = "## Headline numbers (2026)\n| | Value | Kind |\n|---|---|---|\n\
            | **Feature breadth** | **≈ 67%** | x |\n\
            | **Ready for real work** | **~40–50%** | x |\n";
        assert!(lies_kennzahlen(bereich).unwrap()["bereit"].is_null());
        assert!(lies_kennzahlen("# Nothing here").is_none());
    }

    #[test]
    fn plan_faellt_aus() {
        let ziel: String = (1..9).map(|n| format!("### {n}. Schritt\n")).collect();
        let mut karte = Karte::probe(move |_, _| {
            let ziel = json!([{"databaseId": ZIELLINIEN, "body": ziel}]);
            let leer = json!({"text": ""});
            let issue = json!({"comments": {"nodes": ziel}});
            Ok(json!({"repository": {"issue": issue, "kurz": leer, "lang": leer, "fehler": null}}))
        });
        let seite = r#"<li><span class="code">1.1</span><a class="title" href="/x">T</a></li>"#;
        karte.webseite = Box::new(move |_| Ok(seite.into()));
        let plan = Mutex::new(Map::new());
        let frisch = lade_soundcraft(&karte, &[], &plan).unwrap();
        assert_eq!(plan.lock().unwrap().len(), 8);
        assert!(karte.status.lock().unwrap().fehler.is_empty());

        karte.webseite = Box::new(|_| Err("weg".into()));
        assert_eq!(lade_soundcraft(&karte, &[], &plan).unwrap(), frisch);
        assert_eq!(karte.status.lock().unwrap().fehler, ["plan"]);
        assert!(lade_soundcraft(&karte, &[], &Mutex::default()).is_err());
        assert_eq!(liste(&frisch["schritte"]).len(), 8);
        assert_eq!(frisch["schritte"][7]["pakete"][0]["nr"], "1.1");

        // Ein Eintrag hat anderes Markup: der Plan bleibt beim Stand von vorher
        let teilweise = r#"<li class="x"><span class="code">1.2</span><a class="title" href="/y">U</a></li><li><span class="code">1.3</span><a class="title" href="/z">V</a></li>"#;
        karte.webseite = Box::new(move |_| Ok(teilweise.into()));
        assert_eq!(lade_soundcraft(&karte, &[], &plan).unwrap(), frisch);
    }

    #[test]
    fn loopcraft_ohne_zeilen() {
        let karte = Karte::probe(|_, _| Ok(json!({"repository": {"kurz": {"text": ""}}})));
        assert!(lade(&karte, "loopcraft", &[], &Mutex::default()).is_err());
    }
}
