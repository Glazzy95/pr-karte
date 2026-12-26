use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::thread;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::app::{App, ORG};
use crate::craft_status::latest_by;
use crate::re;
use crate::source::{Error, R, int, items, key, list_nodes, parallel, text, wait_for};

const HUB: &str = "https://soundcraft-hub.vercel.app";
pub const HUB_STEPS: [&str; 8] = [
    "stability",
    "recording",
    "plugins",
    "session-exchange",
    "workflow",
    "big-sessions",
    "midi-hardware",
    "ara",
];

pub const FINISH_LINES_COMMENT: i64 = 7_931_032_584;

const BUG_LIST_ISSUE: i64 = 2866;

const Q_SC: &str = r#"query($org:String!,$bugs:Int!){repository(owner:$org,name:"soundcraft"){
short:object(expression:"HEAD:ROADMAP.md"){...on Blob{text}}
long:object(expression:"HEAD:docs/roadmap.md"){...on Blob{text}}
issue(number:2497){comments(first:100){nodes{databaseId body}}}
bugs:issue(number:$bugs){body}}}"#;
const Q_ROADMAP: &str = r#"query($org:String!,$repo:String!){repository(owner:$org,name:$repo){
short:object(expression:"HEAD:ROADMAP.md"){...on Blob{text}}}}"#;

fn plain_text(s: &str) -> String {
    let s = re!(r"<!--.*?-->|</?[A-Za-z][^>]*>").replace_all(s, "");
    let s = re!(r"\[([^\]]+)\]\([^)]*\)").replace_all(&s, "$1");
    let s = decode_entities(&s).replace("**", "").replace('`', "");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_entities(s: &str) -> String {
    let replaced = re!(r"&(?:#(\d{1,7})|#[xX]([0-9a-fA-F]{1,6})|(\w+));").replace_all(
        s,
        |c: &regex::Captures| {
            let number = c.get(1).and_then(|m| m.as_str().parse().ok()).or_else(|| {
                c.get(2)
                    .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
            });
            let character =
                number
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
            character.map_or_else(|| c[0].to_string(), String::from)
        },
    );
    replaced.into_owned()
}

fn percent_in(pattern: &Regex, text: &str) -> Option<i64> {
    pattern.captures(text)?[1].parse().ok()
}

fn valid_number(n: &str) -> Option<i64> {
    n.parse::<i64>()
        .ok()
        .filter(|n| (1..=i64::from(i32::MAX)).contains(n))
}

fn read_hub_page(page: &str) -> Vec<Value> {
    let page = page.replace("<!-- -->", "");
    let package = re!(
        r#"(?s)<li><span class="code">([\d.]+)</span><a class="title" href="(/[^"]+)">(.*?)</a>(.*?)</li>"#
    );
    let group = |pattern: &Regex, s: &str| {
        pattern
            .captures(s)
            .map(|c| plain_text(&c[1]))
            .unwrap_or_default()
    };
    package
        .captures_iter(&page)
        .map(|c| {
            let remaining = &c[4];
            let refs: BTreeSet<String> =
                re!(r"github\.com/([\w-]+)/([\w.-]+)/(?:issues|pull)/(\d+)")
                    .captures_iter(remaining)
                    .filter(|r| &r[1] == ORG)
                    .filter_map(|r| {
                        let n = valid_number(&r[3])?;
                        Some(format!("{}#{n}", &r[2]))
                    })
                    .collect();
            json!({
                "nr": c[1],
                "t": plain_text(&c[3]),
                "text": group(re!("(?s)<div>(.*?)</div>"), remaining),
                "url": format!("{HUB}{}", &c[2]),
                "g": group(re!("Size ([^<]+)<"), remaining),
                "hand": remaining.contains("In hand"),
                "refs": refs,
            })
        })
        .collect()
}

fn load_hub(app: &App, step: &str) -> R<Vec<Value>> {
    let page = (app.fetch_web)(&format!("{HUB}/plan/{step}"))?;
    let packages = read_hub_page(&page);
    if packages.is_empty() {
        return Err(format!("no packages on /plan/{step}").into());
    }

    if packages.len()
        != re!(r#"<li[^>]*><span class="code">"#)
            .find_iter(&page)
            .count()
    {
        return Err(format!("not all packages on /plan/{step} are readable").into());
    }
    Ok(packages)
}

fn load_refs(app: &App, refs: &BTreeSet<&str>) -> R<Map<String, Value>> {
    let all: Vec<(&str, &str)> = refs.iter().filter_map(|r| r.split_once('#')).collect();
    let mut out = Map::new();
    for part in all.chunks(80) {
        let mut fields = String::new();
        for (i, (repo, n)) in part.iter().enumerate() {
            fields += &format!(
                "x{i}:repository(owner:\"{ORG}\",name:\"{repo}\"){{e:issueOrPullRequest(number:{n})\
                 {{__typename ...on Issue{{title state stateReason assignees(first:3){{totalCount}}}} \
                 ...on PullRequest{{title state author{{login}}}}}}}}"
            );
        }
        let answer = app.gh(&format!("{{{fields}}}"), json!({}), true)?;
        for (i, (repo, n)) in part.iter().enumerate() {
            let e = &answer[format!("x{i}")]["e"];
            if e.is_null() {
                continue;
            }
            let value = json!({
                "pr": e["__typename"] == "PullRequest",
                "s": text(e, "state")?,
                "t": text(e, "title")?,
                "gut": e["stateReason"] == "COMPLETED" || e["state"] == "MERGED",
                "a": e["author"]["login"],
                "vergeben": e["assignees"]["totalCount"].as_i64().unwrap_or(0) > 0,
            });
            out.insert(format!("{repo}#{n}"), value);
        }
    }
    Ok(out)
}

fn rate_package(p: &Value, refs: &Map<String, Value>, prs: &[Value], me: &str) -> Value {
    let known: Vec<(&str, &Value)> = items(&p["refs"])
        .iter()
        .filter_map(|r| r.as_str())
        .filter_map(|r| refs.get(r).map(|e| (r, e)))
        .collect();
    let issues: Vec<(&str, &Value)> = known
        .iter()
        .copied()
        .filter(|(_, e)| e["pr"] != true)
        .collect();
    let mut open_prs: BTreeMap<String, &Value> = BTreeMap::new();
    let mut merged: BTreeMap<String, &Value> = BTreeMap::new();
    for (r, e) in known.iter().filter(|(_, e)| e["pr"] == true) {
        match e["s"].as_str() {
            Some("OPEN") => open_prs.insert((*r).into(), &e["a"]),
            Some("MERGED") => merged.insert((*r).into(), &e["a"]),
            _ => None,
        };
    }
    for x in prs {
        let closes = |i: &Value| issues.iter().any(|(r, _)| *r == key(i));
        if items(&x["i"]).iter().any(closes) {
            match x["s"].as_str() {
                Some("merged") => merged.insert(key(x), &x["a"]),
                Some("closed") => None,
                _ => open_prs.insert(key(x), &x["a"]),
            };
        }
    }
    let issue_open = issues.iter().any(|(_, e)| e["s"] == "OPEN");

    let unknown = items(&p["refs"])
        .iter()
        .filter_map(|r| r.as_str())
        .any(|r| !refs.contains_key(r));
    let in_hand = p["hand"] == true;
    let state = if open_prs.is_empty()
        && !issue_open
        && !unknown
        && known.iter().any(|(_, e)| e["gut"] == true)
    {
        "done"
    } else if !open_prs.is_empty() || !merged.is_empty() || (in_hand && known.is_empty()) {
        "doing"
    } else {
        "open"
    };
    let mut links = known;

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
        "s": state,
        "links": links,
        "prs": open_prs.iter().map(|(r, a)| json!({"id": r, "a": a})).collect::<Vec<_>>(),
        "mein": open_prs.values().chain(merged.values()).any(|a| **a == me),

        "frei": !in_hand
            && open_prs.is_empty()
            && issue_open
            && !issues.iter().any(|(_, e)| e["vergeben"] == true),
    })
}

fn read_finish_lines(text: &str) -> BTreeMap<usize, (String, Vec<Value>)> {
    let mut steps: BTreeMap<usize, (String, Vec<Value>)> = BTreeMap::new();
    let mut now = None;
    for line in text.lines() {
        if let Some(m) = re!(r"^### (\d+)\. (.+)").captures(line) {
            now = m[1].parse().ok();
            if let Some(number) = now {
                steps
                    .entry(number)
                    .or_insert_with(|| (plain_text(&m[2]), vec![]));
            }
        } else if let Some(m) = re!(r"^\s*- \[([ xX])\] (.+)").captures(line)
            && let Some((_, checks)) = now.and_then(|number| steps.get_mut(&number))
        {
            checks.push(json!({"t": plain_text(&m[2]), "ok": &m[1] != " "}));
        }
    }
    steps
}

fn read_outlook(short: &str, long: &str) -> Value {
    let hours: Map<String, Value> =
        re!(r"\| Remaining to (alpha|beta|full parity) \| \*\*~?([\d,–-]+)")
            .captures_iter(short)
            .map(|c| (c[1].to_string(), c[2].into()))
            .collect();
    let gate = long.split_once("## Alpha gate").map_or("", |t| t.1);
    let gate = gate.split("**Result").next().unwrap_or_default();
    let gate: Vec<Value> = re!(r"(?m)^\| (.+?) \| \**(yes|no|partial|unverified)\b")
        .captures_iter(gate)
        .map(|c| json!({"t": plain_text(&c[1]), "s": c[2]}))
        .collect();
    let date = re!(r"Last updated:\*\* (\d{4}-\d\d-\d\d)")
        .captures(short)
        .map(|c| c[1].to_string());
    json!({
        "stunden": hours,
        "tor": gate,
        "bereit": percent_in(re!(r"Ready for real work\*{0,2} \| \*\*~?(\d+) ?%"), short),
        "beta": percent_in(re!(r"Beta needs ~?(\d+) ?% ready"), long),
        "datum": date,
    })
}

fn read_milestones(text: &str) -> Value {
    let steps: Vec<Value> = re!(r"(?m)^\| (M\d+) \| (.+?) \| (.+?) \|\s*$")
        .captures_iter(text)
        .map(|c| {
            let state = plain_text(&c[3]);
            let mut short: String = state.chars().take(600).collect();
            if short.len() < state.len() {
                short.push('…');
            }
            let s = if state.starts_with("Done") {
                "done"
            } else {
                "doing"
            };
            json!({"nr": c[1], "t": plain_text(&c[2]), "text": short, "s": s})
        })
        .collect();
    let ready = percent_in(re!(r"Overall: roughly (\d+)%"), text);
    json!({"art": "meilensteine", "schritte": steps, "bereit": ready})
}

fn table(text: &str, head: &str) -> Vec<Vec<String>> {
    text.lines()
        .skip_while(|z| !z.strip_prefix("## ").is_some_and(|t| t.starts_with(head)))
        .skip(1)
        .take_while(|z| !re!("^#{2,} ").is_match(z))
        .filter_map(|z| z.trim_end().strip_prefix('|')?.strip_suffix('|'))
        .filter(|z| !z.is_empty())
        .map(|z| {
            z.replace(r"\|", "\0")
                .split('|')
                .map(|t| plain_text(&t.replace('\0', r"\|")))
                .collect()
        })
        .filter(|z: &Vec<String>| z.len() > 1)
        .collect()
}

fn read_headline_numbers(text: &str) -> Option<Value> {
    let percent = |s: &str| -> Option<f64> {
        let c = re!(r"(\d+(?:\.\d+)?)( ?[–-] ?\d+(?:\.\d+)?)? ?%").captures(s)?;

        if c.get(2).is_some() {
            return None;
        }
        let value: f64 = c[1].parse().ok()?;
        Some(value.min(100.0))
    };
    let short = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let is_ready = |z: &Value| {
        z["t"]
            .as_str()
            .is_some_and(|t| t.to_lowercase().contains("ready for real work"))
    };
    let mut numbers: Vec<Value> = vec![];
    let mut hours = Map::new();
    let mut repeated = false;
    for z in table(text, "Headline numbers") {
        let (name, value) = (&z[0], &z[1]);
        let lower = name.to_lowercase();
        if lower == "audience" {
            repeated = numbers.iter().any(is_ready);
        } else if let Some(m) =
            re!(r"^(?:remaining )?to (alpha|beta|full parity)$").captures(&lower)
        {
            if let Some(h) = re!(r"\d[\d,]*(?: ?[–-] ?\d[\d,]*)?").find(value) {
                hours.insert(m[1].into(), h.as_str().into());
            }
        } else if !repeated
            && let Some(p) = percent(value)
            && lower.starts_with(|c: char| c.is_ascii_lowercase())
            && !lower.starts_with("remaining ")
        {
            numbers.push(json!({"t": short(name, 140), "p": p, "x": short(value, 200)}));
        }
    }
    let mut areas: Vec<Value> = vec![];
    for z in table(text, "By dimension") {
        if let Some(p) = percent(&z[1]) {
            let h = z[2..].iter().filter(|z| !z.contains('%')).find_map(|z| {
                re!(r"^~?(\d[\d,]*(?: ?[–-] ?\d[\d,]*)?)")
                    .captures(z)
                    .map(|c| c[1].to_string())
            });
            areas.push(json!({"t": short(&z[0], 140), "p": p, "h": h}));
        }
    }
    if numbers.is_empty() && areas.is_empty() {
        return None;
    }
    let ready = numbers.iter().find(|z| is_ready(z)).map(|z| z["p"].clone());
    Some(json!({
        "art": "zahlen", "zahlen": numbers, "bereiche": areas, "stunden": hours, "bereit": ready,
    }))
}

struct BugRow {
    n: i64,
    title: String,
    severity: String,
    text: String,
    fixed: bool,

    mentions: Vec<i64>,
}

fn read_bug_list(text: &str) -> Vec<BugRow> {
    let (mut out, mut fixed) = (vec![], false);
    for line in text.lines() {
        if line.starts_with("## ") {
            fixed = line.starts_with("## Looks fixed");
        }
        let cells: Vec<&str> = line
            .trim()
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        if !line.starts_with("| #") || cells.len() != if fixed { 2 } else { 4 } {
            continue;
        }
        let last_cell = cells[cells.len() - 1];
        for c in re!(r"#(\d+)").captures_iter(cells[0]) {
            let Some(n) = valid_number(&c[1]) else {
                continue;
            };
            out.push(BugRow {
                n,
                title: if fixed {
                    String::new()
                } else {
                    plain_text(cells[1])
                },
                severity: if fixed {
                    String::new()
                } else {
                    cells[2].into()
                },
                text: last_cell.into(),
                fixed,
                mentions: re!(r"(?:^|[^\w/])#(\d+)")
                    .captures_iter(last_cell)
                    .filter_map(|c| valid_number(&c[1]))
                    .collect(),
            });
        }
    }
    out
}

fn find_claim(comments: &[&Value]) -> Option<Value> {
    let takes = re!(
        r"(?i)\bI(?:'ll| will|'d like to|'m| am) (?:(?:take|taking|work|working|pick|picking) (?:this|it|the|on|up)|do this)\b|(?:^|[.!\n] ?)(?:taking|working on|picking up|claiming) (?:this|it|the)\b"
    );
    let gives_up = re!(
        r"(?i)\bwithdraw(?:ing)? my (?:claim|take)\b|letting (?:this|it)\b.{0,12}\bgo\b|no longer working|\bnot working on (?:this|it)\b"
    );
    let mut open = Map::new();
    for k in comments
        .iter()
        .filter(|k| k["author"]["__typename"] == "User")
    {
        let Some(who) = k["author"]["login"].as_str() else {
            continue;
        };
        let text = k["body"].as_str().unwrap_or_default().replace('’', "'");
        let text = text
            .lines()
            .filter(|z| !z.starts_with('>'))
            .collect::<Vec<_>>()
            .join("\n");
        if gives_up.is_match(&text) {
            open.shift_remove(who);
        } else if takes.is_match(&text) {
            open.insert(who.into(), json!({"a": who, "zeit": k["createdAt"]}));
        }
    }
    latest_by(open.values(), "zeit").cloned()
}

fn rate_bug(f: &BugRow, i: &Value, prs: &BTreeMap<i64, &Value>) -> R<Value> {
    let mut open_prs: BTreeMap<i64, &Value> = BTreeMap::new();
    for p in list_nodes(i, "closedByPullRequestsReferences")? {
        open_prs.insert(int(p, "number")?, p);
    }
    open_prs.extend(
        f.mentions
            .iter()
            .filter_map(|n| prs.get(n).map(|p| (*n, *p))),
    );
    open_prs.retain(|_, p| p["state"] == "OPEN");
    let who = match list_nodes(i, "assignees")?.first() {
        Some(x) => Some(json!({"a": x["login"], "zeit": null})),
        None => find_claim(&list_nodes(i, "comments")?),
    };
    let state = if i["state"] == "CLOSED" {
        "closed"
    } else if f.fixed {
        "fixed"
    } else if !open_prs.is_empty() {
        "doing"
    } else if who.is_some() {
        "claimed"
    } else {
        "open"
    };
    let prs: Vec<Value> = open_prs
        .iter()
        .map(|(n, p)| {
            json!({
                "n": n, "r": p["repository"]["name"],
                "a": p["author"]["login"], "entwurf": p["isDraft"],
            })
        })
        .collect();
    Ok(json!({
        "n": f.n, "grad": f.severity, "text": f.text,
        "t": if f.title.is_empty() { text(i, "title")? } else { &f.title },
        "s": state,
        "wer": who.filter(|_| state == "claimed"),
        "prs": prs,
    }))
}

fn load_bugs(app: &App, text: &str) -> R<Vec<Value>> {
    let mut rows: Vec<BugRow> = vec![];
    for z in read_bug_list(text) {
        match rows.iter_mut().find(|x| x.n == z.n) {
            Some(old) => *old = z,
            None => rows.push(z),
        }
    }
    if rows.is_empty() {
        return Ok(vec![]);
    }
    let pr = "number state isDraft author{login} repository{name}";
    let mut fields = String::new();
    for f in &rows {
        fields += &format!(
            "i{n}:issue(number:{n}){{title state assignees(first:3){{nodes{{login}}}}\
             closedByPullRequestsReferences(first:5){{nodes{{{pr}}}}}\
             comments(last:100){{nodes{{createdAt body author{{login __typename}}}}}}}}",
            n = f.n
        );
    }
    let numbers: BTreeSet<i64> = rows
        .iter()
        .flat_map(|f| f.mentions.iter().copied())
        .collect();
    for n in &numbers {
        fields += &format!("p{n}:pullRequest(number:{n}){{{pr}}}");
    }
    let query = format!("{{repository(owner:\"{ORG}\",name:\"soundcraft\"){{{fields}}}}}");
    let answer = app.gh(&query, json!({}), true)?;
    let g = &answer["repository"];
    if !g.is_object() {
        return Err("bug list without answer".into());
    }
    let prs: BTreeMap<i64, &Value> = numbers
        .iter()
        .map(|n| (*n, &g[format!("p{n}")]))
        .filter(|(_, p)| !p.is_null())
        .collect();
    rows.iter()
        .map(|f| (f, &g[format!("i{}", f.n)]))
        .filter(|(_, i)| !i.is_null())
        .map(|(f, i)| rate_bug(f, i, &prs))
        .collect()
}

fn load_soundcraft(app: &App, prs: &[Value], plan: &Mutex<Map<String, Value>>) -> R<Value> {
    let step = |name: &&str| -> R<Vec<Value>> {
        let loaded = load_hub(app, name);
        let mut plan = app.lock(plan);
        match loaded {
            Ok(packages) => {
                plan.insert((*name).into(), packages.clone().into());
                Ok(packages)
            }
            Err(e) => {
                let old = plan
                    .get(*name)
                    .and_then(Value::as_array)
                    .cloned()
                    .ok_or_else(|| e.clone())?;
                app.log("ERROR", &format!("Plan {name}: {e}"));
                app.report("plan");
                Ok(old)
            }
        }
    };
    let (g, hub) = thread::scope(|s| {
        let g = s.spawn(|| app.gh(Q_SC, json!({"org": ORG, "bugs": BUG_LIST_ISSUE}), false));
        let hub: R<Vec<_>> = parallel(&HUB_STEPS, step).into_iter().collect();
        Ok::<_, Error>((wait_for(g)?, hub?))
    })?;
    let g = &g["repository"];
    let comments = list_nodes(&g["issue"], "comments")?;
    let target = comments
        .iter()
        .find(|k| k["databaseId"] == FINISH_LINES_COMMENT)
        .ok_or("finish lines comment missing")?;
    let target = read_finish_lines(text(target, "body")?);
    let refs = hub
        .iter()
        .flatten()
        .flat_map(|p| items(&p["refs"]))
        .filter_map(Value::as_str);
    let refs = load_refs(app, &refs.collect())?;
    let me = app.me();
    let mut steps = vec![];
    for (number, packages) in (1..).zip(&hub) {
        let (title, checks) = target
            .get(&number)
            .ok_or_else(|| format!("step {number} missing"))?;
        let packages: Vec<Value> = packages
            .iter()
            .map(|p| rate_package(p, &refs, prs, &me))
            .collect();
        steps.push(json!({"t": title, "pruef": checks, "nr": number, "pakete": packages}));
    }
    Ok(json!({
        "art": "phasen",
        "schritte": steps,
        "danach": read_outlook(text(&g["short"], "text")?, text(&g["long"], "text")?),
        "fehler": load_bugs(app, g["bugs"]["body"].as_str().unwrap_or_default())?,
        "fehlerliste": BUG_LIST_ISSUE,
    }))
}

pub fn load(app: &App, repo: &str, prs: &[Value], plan: &Mutex<Map<String, Value>>) -> R<Value> {
    if repo == "soundcraft" {
        return load_soundcraft(app, prs, plan);
    }
    let answer = app.gh(Q_ROADMAP, json!({"org": ORG, "repo": repo}), false)?;
    if !answer["repository"].is_object() {
        return Err("repo without answer".into());
    }
    let file = answer["repository"]["short"]["text"]
        .as_str()
        .unwrap_or_default()
        .replace('\r', "");
    if repo == "loopcraft" {
        let milestones = read_milestones(&file);

        if items(&milestones["schritte"]).is_empty() {
            return Err("ROADMAP.md without milestones".into());
        }
        return Ok(milestones);
    }
    Ok(read_headline_numbers(&file).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_page() {
        let gh = "https://github.com/storytold/soundcraft/issues/";
        let page = format!(
            r##"<li><span class="code">1.4</span><a class="title" href="/plan/stability/s1-4">Keep &amp; ask</a><span class="pill">Size <!-- -->S</span><div>Why&#x27;s</div><div class="dim">In hand: x <a href="{gh}2027">#2027</a></div></li>"##
        );
        let p = &read_hub_page(&page)[0];
        let fields = (&p["nr"], &p["t"], &p["g"], &p["text"]);
        assert_eq!(
            fields,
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
    fn out_of_range_numbers_are_dropped() {
        let gh = "https://github.com/storytold/soundcraft/issues/";
        let page = format!(
            r##"<li><span class="code">1.4</span><a class="title" href="/plan/stability/s1-4">T</a><div class="dim"><a href="{gh}99999999999">a</a> <a href="{gh}0">b</a> <a href="{gh}2027">c</a></div></li>"##
        );
        let p = &read_hub_page(&page)[0];
        assert_eq!(p["refs"], json!(["soundcraft#2027"]));

        let text = "| #817 | Control | wrong | open since #2915, #99999999999 |\n\
            | #99999999999 | Old | high | x |";
        let rows = read_bug_list(text);
        assert_eq!(
            (rows.len(), rows[0].n, &rows[0].mentions[..]),
            (1, 817, &[2915][..])
        );
    }

    #[test]
    fn package_state() {
        let e = |pr: bool, s: &str, good: bool, a: Value| json!({"pr": pr, "s": s, "gut": good, "a": a, "t": "T"});
        let state = |refs: &[(&str, &Value)], prs: &[Value], in_hand: bool| {
            let names: Vec<&str> = refs.iter().map(|r| r.0).collect();
            let refs = refs
                .iter()
                .map(|(k, v)| (k.to_string(), (*v).clone()))
                .collect();
            rate_package(&json!({"refs": names, "hand": in_hand}), &refs, prs, "me")
        };
        let (i, p) = ("soundcraft#9", "soundcraft#10");
        let closed = &e(false, "CLOSED", true, Value::Null);
        let opened = &e(false, "OPEN", false, Value::Null);
        let pr = |s, good| e(true, s, good, json!("x"));
        assert_eq!(state(&[], &[], false)["s"], "open");
        assert_eq!(state(&[], &[], true)["s"], "doing");
        assert_eq!(state(&[(i, opened)], &[], false)["s"], "open");
        assert_eq!(state(&[(i, closed)], &[], false)["s"], "done");
        assert_eq!(
            state(&[(i, &e(false, "CLOSED", false, Value::Null))], &[], false)["s"],
            "open"
        );
        assert_eq!(
            state(&[(i, closed), (p, &pr("CLOSED", false))], &[], false)["s"],
            "done"
        );
        assert_eq!(
            state(&[(i, closed), (p, &pr("OPEN", false))], &[], false)["s"],
            "doing"
        );
        assert_eq!(
            state(&[(i, opened), (p, &pr("MERGED", true))], &[], false)["s"],
            "doing"
        );
        let targets = state(
            &[
                (p, &pr("OPEN", false)),
                ("soundcraft#1", closed),
                (i, opened),
            ],
            &[],
            false,
        );
        let ids: Vec<&Value> = items(&targets["links"]).iter().map(|x| &x["id"]).collect();
        assert_eq!(ids, [i, "soundcraft#1", p]);

        let closes = json!([{"r": "soundcraft", "n": 9}]);
        let incoming = json!({"r": "soundcraft", "n": 11, "s": "waiting", "a": "me", "i": closes});
        let x = state(&[(i, opened)], &[incoming], false);
        assert_eq!(
            (&x["s"], &x["mein"], &x["frei"]),
            (&json!("doing"), &json!(true), &json!(false))
        );
        assert_eq!(x["prs"], json!([{"id": "soundcraft#11", "a": "me"}]));
        assert_eq!(state(&[(i, opened)], &[], false)["frei"], true);
        let mut assigned = opened.clone();
        assigned["vergeben"] = json!(true);
        assert_eq!(state(&[(i, &assigned)], &[], false)["frei"], false);

        let mut known = Map::new();
        known.insert("soundcraft#9".into(), closed.clone());
        let gap = json!({"refs": ["soundcraft#9", "soundcraft#99"], "hand": false});
        assert_eq!(rate_package(&gap, &known, &[], "ich")["s"], "open");
    }

    #[test]
    fn bug_list() {
        let text = "| #1 | alt | crash | x | y | z |\n## Free\n| Issue | Bug | Severity | What is left |\n|---|---|---|---|\n\
            | #817 | Control: stall | wrong result | open since #2915 (storytold/winit#56) |\n\
            ## Looks fixed on `main`\n| #5 | the handles work |\n| #708, #710 | old |\n## Rest\n- #3";
        let rows = read_bug_list(text);
        let short: Vec<_> = rows.iter().map(|f| (f.n, f.fixed)).collect();
        assert_eq!(short, [(817, false), (5, true), (708, true), (710, true)]);
        assert_eq!(
            (rows[0].severity.as_str(), &rows[0].mentions[..]),
            ("wrong result", &[2915][..])
        );

        let k = |who: &str, text: &str, kind: &str| {
            let by = json!({"login": who, "__typename": kind});
            json!({"author": by, "body": text, "createdAt": "2026-12-22"})
        };
        let closed = |n: i64, state: &str| {
            json!({"number": n, "state": state, "isDraft": false, "author": {"login": "x"},
                "repository": {"name": "soundcraft"}})
        };
        let state = |f: &BugRow, comments: Value, fields: Value, pr: Option<&Value>| {
            let mut i = json!({
                "title": "T", "state": "OPEN", "assignees": {"nodes": []},
                "closedByPullRequestsReferences": {"nodes": []}, "comments": {"nodes": comments},
            });
            for (k, v) in fields.as_object().unwrap() {
                i[k] = v.clone();
            }
            rate_bug(f, &i, &pr.map(|p| (2915, p)).into_iter().collect()).unwrap()
        };
        let (free, fixed) = (&rows[0], &rows[1]);
        let nothing = || json!({});
        let takes = k("anna", "I’ll take the second half", "User");
        assert_eq!(state(free, json!([]), nothing(), None)["s"], "open");
        let x = state(free, json!([takes]), nothing(), None);
        assert_eq!(
            (&x["s"], &x["wer"]["a"]),
            (&json!("claimed"), &json!("anna"))
        );
        let withdrawn = k("anna", "Withdrawing my claim: I'll run it", "User");
        assert_eq!(
            state(free, json!([takes, withdrawn]), nothing(), None)["s"],
            "open"
        );
        let quote = k("ben", "> I'll take this\nGo for it", "User");
        let bot = k("b", "I'll take it", "Bot");
        assert_eq!(
            state(free, json!([quote, bot]), nothing(), None)["s"],
            "open"
        );

        let tricky = k(
            "anna",
            "I'll take this one, the withdrawal path crash is the tricky part",
            "User",
        );
        assert_eq!(
            state(free, json!([tricky]), nothing(), None)["s"],
            "claimed"
        );
        let look = k("ben", "I'll take a look at the logs first", "User");
        assert_eq!(state(free, json!([look]), nothing(), None)["s"], "open");
        let windows = k("anna", "This is not working on Windows", "User");
        assert_eq!(
            state(free, json!([takes, windows]), nothing(), None)["s"],
            "claimed"
        );
        let assigned = json!({"assignees": {"nodes": [{"login": "cleo"}]}});
        assert_eq!(state(free, json!([]), assigned, None)["wer"]["a"], "cleo");
        let linked = json!({"closedByPullRequestsReferences": {"nodes": [closed(9, "OPEN")]}});
        assert_eq!(state(free, json!([takes]), linked, None)["s"], "doing");
        assert_eq!(
            state(free, json!([]), nothing(), Some(&closed(2915, "MERGED")))["s"],
            "open"
        );
        let x = state(free, json!([]), nothing(), Some(&closed(2915, "OPEN")));
        assert_eq!(
            x["prs"],
            json!([{"n": 2915, "r": "soundcraft", "a": "x", "entwurf": false}])
        );

        let foreign = json!({"closedByPullRequestsReferences": {"nodes": [
            {"number": 7, "state": "OPEN", "isDraft": false, "author": {"login": "x"},
                "repository": {"name": "loopcraft"}}
        ]}});
        assert_eq!(
            state(free, json!([]), foreign, None)["prs"],
            json!([{"n": 7, "r": "loopcraft", "a": "x", "entwurf": false}])
        );
        let x = state(fixed, json!([]), nothing(), None);
        assert_eq!((&x["s"], &x["t"]), (&json!("fixed"), &json!("T")));
        assert_eq!(
            state(fixed, json!([]), json!({"state": "CLOSED"}), None)["s"],
            "closed"
        );
    }

    #[test]
    fn roadmap_texts() {
        let z = read_finish_lines("### 1. Trust\n- [ ] A\n- [x] B\n### 2. ASIO\n- [ ] C");
        let ok: Vec<&Value> = z[&1].1.iter().map(|p| &p["ok"]).collect();
        assert_eq!(
            (ok, z[&2].0.as_str()),
            (vec![&json!(false), &json!(true)], "ASIO")
        );
        let short = "**Last updated:** 2026-12-12\n| **Ready for real work** | **~40 %** |\n\
            | Remaining to alpha | **~110–180 Opus";
        let long = "## Alpha gate\n| Record | **no** | x |\n| Edit | yes (rough) | x |\n**Result\n\
            Beta needs ~75 % ready";
        let d = read_outlook(short, long);
        assert_eq!((&d["bereit"], &d["beta"]), (&json!(40), &json!(75)));
        assert_eq!(
            (&d["datum"], &d["stunden"]),
            (&json!("2026-12-12"), &json!({"alpha": "110–180"}))
        );
        assert_eq!(
            d["tor"],
            json!([{"t": "Record", "s": "no"}, {"t": "Edit", "s": "yes"}])
        );
        let m = read_milestones("| M0 | A | Done |\n| M1 | B | Mostly done: [x](y) |");
        let s: Vec<&Value> = items(&m["schritte"]).iter().map(|x| &x["s"]).collect();
        assert_eq!(s, ["done", "doing"]);
        let m = read_milestones("| M4 | Latency < 10 ms, throughput > 1 GB/s | Doing |");
        assert_eq!(
            m["schritte"][0]["t"],
            "Latency < 10 ms, throughput > 1 GB/s"
        );
    }

    #[test]
    fn headline_numbers() {
        let text = "## Headline numbers (2026)\n| | Value | Kind |\n|---|---|---|\n\
            | **Feature breadth** | **≈ 67%** tier-weighted | measured |\n\
            | **Ready for real work** | **~45%** (40–50%) | x |\n\
            | Remaining to **beta** | **~1,100–1,800 h** | x |\n| 2026-10-14 | 5% faster | note |\n\
            ## By dimension\n| Dimension | Ready | Breadth | Remaining | Doc |\n|---|---:|---|---|---|\n\
            | [UI](x) | ~70% | ~85% | 32–54 h | y |\n| Hardware | — | — | 5 | y |\n## Features\n| A | 1% |\n";
        let z = read_headline_numbers(text).unwrap();
        let numbers: Vec<_> = items(&z["zahlen"])
            .iter()
            .map(|x| (&x["t"], &x["p"]))
            .collect();
        let expected = [
            (json!("Feature breadth"), json!(67.0)),
            (json!("Ready for real work"), json!(45.0)),
        ];
        assert_eq!(
            numbers,
            expected.iter().map(|(a, b)| (a, b)).collect::<Vec<_>>()
        );
        assert_eq!(
            (&z["bereit"], &z["stunden"]),
            (&json!(45.0), &json!({"beta": "1,100–1,800"}))
        );
        assert_eq!(z["bereiche"], json!([{"t": "UI", "p": 70.0, "h": "32–54"}]));

        let range_text = "## Headline numbers (2026)\n| | Value | Kind |\n|---|---|---|\n\
            | **Feature breadth** | **≈ 67%** | x |\n\
            | **Ready for real work** | **~40–50%** | x |\n";
        assert!(read_headline_numbers(range_text).unwrap()["bereit"].is_null());
        assert!(read_headline_numbers("# Nothing here").is_none());
    }

    #[test]
    fn plan_fails() {
        let target: String = (1..9).map(|n| format!("### {n}. Step\n")).collect();
        let mut app = App::fake(move |_, _| {
            let target = json!([{"databaseId": FINISH_LINES_COMMENT, "body": target}]);
            let empty = json!({"text": ""});
            let issue = json!({"comments": {"nodes": target}});
            Ok(json!({"repository": {"issue": issue, "short": empty, "long": empty, "bugs": null}}))
        });
        let page = r#"<li><span class="code">1.1</span><a class="title" href="/x">T</a></li>"#;
        app.fetch_web = Box::new(move |_| Ok(page.into()));
        let plan = Mutex::new(Map::new());
        let fresh = load_soundcraft(&app, &[], &plan).unwrap();
        assert_eq!(plan.lock().unwrap().len(), 8);
        assert!(app.status.lock().unwrap().errors.is_empty());

        app.fetch_web = Box::new(|_| Err("gone".into()));
        assert_eq!(load_soundcraft(&app, &[], &plan).unwrap(), fresh);
        assert_eq!(app.status.lock().unwrap().errors, ["plan"]);
        assert!(load_soundcraft(&app, &[], &Mutex::default()).is_err());
        assert_eq!(items(&fresh["schritte"]).len(), 8);
        assert_eq!(fresh["schritte"][7]["pakete"][0]["nr"], "1.1");

        let partial = r#"<li class="x"><span class="code">1.2</span><a class="title" href="/y">U</a></li><li><span class="code">1.3</span><a class="title" href="/z">V</a></li>"#;
        app.fetch_web = Box::new(move |_| Ok(partial.into()));
        assert_eq!(load_soundcraft(&app, &[], &plan).unwrap(), fresh);
    }

    #[test]
    fn loopcraft_without_rows() {
        let app = App::fake(|_, _| Ok(json!({"repository": {"short": {"text": ""}}})));
        assert!(load(&app, "loopcraft", &[], &Mutex::default()).is_err());
    }
}
