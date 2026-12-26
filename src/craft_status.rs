use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::app::{App, ORG};
use crate::source::{R, author, int, is_bot, list_nodes, parallel, text};
use crate::{clock, re};

const PR_FIELDS: &str = "number title isDraft mergeable reviewDecision headRefOid repository{name}
latestOpinionatedReviews(first:10,writersOnly:true){nodes{state commit{oid}}}
reviewThreads(last:40){totalCount nodes{isResolved isOutdated comments(first:1){nodes{author{login __typename} body}}}}
commits(last:1){nodes{commit{statusCheckRollup{contexts(first:60){totalCount nodes{
...on CheckRun{name status conclusion} ...on StatusContext{context state}}}}}}}";
const COMMENT_FIELDS: &str = "author{login __typename} createdAt url bodyText";
const Q_ISSUES: &str =
    "query($org:String!,$repo:String!,$after:String){repository(owner:$org,name:$repo){
releases(first:1,orderBy:{field:CREATED_AT,direction:DESC}){nodes{tagName}}
issues(first:100,after:$after,states:OPEN){pageInfo{hasNextPage endCursor} nodes{
number title createdAt updatedAt authorAssociation author{login}
labels(first:20){nodes{name}} comments{totalCount} reactions{totalCount}}}}}";

static Q_PRS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "query($org:String!,$repo:String!,$after:String){{repository(owner:$org,name:$repo){{
pullRequests(first:50,after:$after,states:OPEN){{pageInfo{{hasNextPage endCursor}} nodes{{{PR_FIELDS}}}}}}}}}"
    )
});
static HISTORY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "
fragment History on PullRequest{{number title createdAt repository{{name}} author{{login}}
comments(last:30){{nodes{{{COMMENT_FIELDS}}}}} reviews(last:20){{nodes{{{COMMENT_FIELDS} state}}}}
reviewThreads(last:40){{nodes{{isResolved isOutdated participants:comments(first:10){{nodes{{author{{login}}}}}}
last_comment:comments(last:1){{nodes{{{COMMENT_FIELDS}}}}}}}}}}}"
    )
});

fn search_query(fields: &str, suffix: &str) -> String {
    format!(
        "query($q:String!,$n:Int!){{rateLimit{{remaining}}
hits:search(query:$q,type:ISSUE,first:$n){{issueCount nodes{{{fields}}}}}}}{suffix}"
    )
}

const FAILED: [&str; 5] = [
    "FAILURE",
    "ERROR",
    "TIMED_OUT",
    "STARTUP_FAILURE",
    "ACTION_REQUIRED",
];
const RUNNING: [&str; 6] = [
    "PENDING",
    "IN_PROGRESS",
    "QUEUED",
    "WAITING",
    "REQUESTED",
    "EXPECTED",
];

const CRITICAL: [(&str, &[&str]); 10] = [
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
const BROKEN: [&str; 23] = [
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
const WISH_LABELS: [&str; 6] = [
    "enhancement",
    "feature",
    "feature request",
    "question",
    "documentation",
    "docs",
];
const WISH_PREFIXES: [&str; 17] = [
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
const DROP_LABELS: [&str; 4] = ["wontfix", "duplicate", "invalid", "not planned"];
const INFO_LABELS: [&str; 4] = ["needs info", "needs-info", "need info", "needs more info"];

fn is_flag(text: &str) -> bool {
    for line in text.lines() {
        for part in re!(r"<[^>]*>|\*").replace_all(line, "").split(['·', '|']) {
            let is_edge = |c: char| !(c.is_alphanumeric() || c == '_' || c == '&');
            match part.trim_matches(is_edge).to_lowercase().as_str() {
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

fn missing(items: &Value, loaded: usize) -> usize {
    (items["totalCount"].as_u64().unwrap_or(0) as usize).saturating_sub(loaded)
}

pub fn pr_state(n: &Value) -> R<Value> {
    let commits = list_nodes(n, "commits")?;
    let rollup = commits
        .first()
        .map_or(&Value::Null, |c| &c["commit"]["statusCheckRollup"]);
    let mut checks: BTreeMap<&str, &str> = BTreeMap::new();
    let contexts = if rollup.is_null() {
        vec![]
    } else {
        list_nodes(rollup, "contexts")?
    };

    let unloaded_checks = missing(&rollup["contexts"], contexts.len());
    for c in contexts {
        let first_of = |fields: &[&str]| {
            fields
                .iter()
                .find_map(|f| c[*f].as_str().filter(|s| !s.is_empty()))
        };
        let state = first_of(&["conclusion", "status", "state"]).unwrap_or("PENDING");
        checks.insert(first_of(&["name", "context"]).unwrap_or_default(), state);
    }
    let is_running = |s: &str| RUNNING.contains(&s);
    let is_rabbit = |name: &str| name.to_lowercase() == "coderabbit";
    let rabbit_running = checks
        .iter()
        .any(|(name, s)| is_rabbit(name) && is_running(s));
    let counted: Vec<&str> = checks
        .iter()
        .filter(|(name, s)| !is_rabbit(name) && !["CANCELLED", "SKIPPED"].contains(s))
        .map(|(_, s)| *s)
        .collect();
    let errors = counted.iter().filter(|s| FAILED.contains(s)).count();
    let running = counted.iter().filter(|s| is_running(s)).count();

    let threads = list_nodes(n, "reviewThreads")?;
    let unloaded = unloaded_checks + missing(&n["reviewThreads"], threads.len());
    let (mut flags, mut talks) = (0, 0);
    for &t in &threads {
        let posts = list_nodes(t, "comments")?;
        let Some(first_post) = posts.first() else {
            continue;
        };
        if t["isResolved"] == true || t["isOutdated"] == true || first_post["author"].is_null() {
            continue;
        }
        if author(first_post).to_lowercase().starts_with("coderabbit") {
            flags += usize::from(is_flag(text(first_post, "body")?));
        } else if !is_bot(first_post) {
            talks += 1;
        }
    }

    let rejected = n["reviewDecision"] == "CHANGES_REQUESTED";

    let free = n["reviewDecision"] == "APPROVED"
        && list_nodes(n, "latestOpinionatedReviews")?
            .iter()
            .any(|r| r["state"] == "APPROVED" && r["commit"]["oid"] == n["headRefOid"]);
    let conflict = n["mergeable"] == "CONFLICTING";
    let reasons = |pairs: &[(&str, usize)]| -> Vec<Value> {
        pairs
            .iter()
            .filter(|p| p.1 > 0)
            .map(|(k, z)| json!([k, z]))
            .collect()
    };
    let mut w = reasons(&[
        ("ci", errors),
        ("changes", rejected.into()),
        ("flags", flags),
        ("talks", talks),
    ]);
    let waiting = reasons(&[
        ("cirun", running),
        ("rabbit", rabbit_running.into()),
        ("merge", (n["mergeable"] == "UNKNOWN").into()),
        ("partial", unloaded),
    ]);
    let state = if n["isDraft"] == true {
        "draft"
    } else if !w.is_empty() {
        "work"
    } else if conflict {
        "conflict"
    } else if !waiting.is_empty() {
        "checking"
    } else if counted.is_empty() {
        "noci"
    } else if free {
        "landable"
    } else {
        "reviewable"
    };
    w.extend(reasons(&[("conflict", conflict.into())]));
    w.extend(waiting);
    Ok(json!({"k": state, "w": w}))
}

fn urgency(i: &Value, now: i64, tag: Option<&str>) -> R<Option<Value>> {
    let labels: Vec<String> = list_nodes(i, "labels")?
        .iter()
        .map(|x| text(x, "name").map(str::to_lowercase))
        .collect::<R<_>>()?;
    let has = |names: &[&str]| labels.iter().any(|l| names.contains(&l.as_str()));
    if has(&DROP_LABELS) {
        return Ok(None);
    }
    let title = text(i, "title")?.to_lowercase();
    let raw = format!("{title} {}", labels.join(" ")).replace(['\u{2019}', '`'], "'");
    let words = format!(" {} ", re!(r"[^\w']+|_").replace_all(&raw, " ").trim());
    let mentions = |items: &[&str]| items.iter().any(|w| words.contains(&format!(" {w} ")));

    let wish = has(&WISH_LABELS)
        || WISH_PREFIXES
            .iter()
            .any(|prefix| title.trim_start().starts_with(prefix));
    let reasons: Vec<&str> = CRITICAL
        .iter()
        .filter(|(_, items)| mentions(items))
        .map(|(k, _)| *k)
        .collect();
    let mut points = if !reasons.is_empty() {
        40.0
    } else if mentions(&BROKEN) {
        15.0
    } else {
        0.0
    };
    let level = labels
        .iter()
        .filter_map(|l| l.strip_prefix("priority:"))
        .find_map(|s| match s.trim() {
            "critical" | "p0" => Some(25.0),
            "high" | "p1" => Some(10.0),
            "low" | "p3" | "p4" => Some(-15.0),
            _ => None,
        });

    let critical = level == Some(25.0) || (level != Some(-15.0) && !reasons.is_empty() && !wish);
    let info = has(&INFO_LABELS);
    let bonus = |yes: bool, value: f64| if yes { value } else { 0.0 };
    points += level.unwrap_or(0.0);
    points += bonus(has(&["bug", "regression"]), 15.0);
    points += bonus(has(&["reliability", "file-compat", "performance"]), 6.0);
    points -= bonus(info, 15.0) + bonus(wish, 25.0);
    let newcomer = ["NONE", "FIRST_TIMER", "FIRST_TIME_CONTRIBUTOR"];
    points += bonus(newcomer.contains(&text(i, "authorAssociation")?), 10.0);
    let echo = 3 * int(&i["reactions"], "totalCount")? + 2 * int(&i["comments"], "totalCount")?;
    points += (10.0 * (echo as f64).ln_1p()).min(40.0);
    if let Some(m) = re!(r"^[vV]*(\d+)[.-](\d+)(?:[.-]|$)").captures(tag.unwrap_or_default()) {
        let version = format!(r"(?:^|\D){}\.{}(?:\.0+)?(?:\D|$)", &m[1], &m[2]);
        points += bonus(Regex::new(&version).is_ok_and(|r| r.is_match(&title)), 10.0);
    }
    let hours = (now - clock::seconds(text(i, "createdAt")?)?) as f64 / 3600.0;
    points += bonus(hours < 24.0, 4.0) + bonus(hours < 72.0, 4.0);
    let quiet = now - clock::seconds(text(i, "updatedAt")?)?;
    points -= bonus(quiet >= 30 * 86_400, 5.0);
    let points = points.max(0.0).round_ties_even() as i64;
    Ok(Some(
        json!({"p": points, "krit": critical, "g": reasons, "info": info}),
    ))
}

pub fn load_prs(app: &App, repo: &str) -> R<Map<String, Value>> {
    let mut out = Map::new();
    app.pages(
        &Q_PRS,
        json!({"org": ORG, "repo": repo}),
        "/repository/pullRequests",
        |d| {
            for n in list_nodes(&d["repository"], "pullRequests")? {
                out.insert(format!("{repo}#{}", int(n, "number")?), pr_state(n)?);
            }
            Ok(true)
        },
    )?;
    Ok(out)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Own,

    Others,
    Issue,
}

pub fn latest_by<'a>(entries: impl Iterator<Item = &'a Value>, field: &str) -> Option<&'a Value> {
    entries.reduce(|a, b| {
        if b[field].as_str() > a[field].as_str() {
            b
        } else {
            a
        }
    })
}

fn action_item(
    n: &Value,
    me: &str,
    kind: Kind,
    state: Option<&Value>,
    requested: bool,
) -> R<Option<Value>> {
    let by_me = |k: &&Value| author(k) == me;
    let when = |k: &Value| k["createdAt"].as_str().unwrap_or_default().to_string();
    let mut threads = vec![];

    let mut posts = list_nodes(n, "comments")?;
    if kind != Kind::Issue {
        posts.extend(
            list_nodes(n, "reviews")?
                .iter()
                .filter(|r| r["bodyText"] != ""),
        );
        for f in list_nodes(n, "reviewThreads")? {
            if f["isResolved"] != true
                && f["isOutdated"] != true
                && (kind == Kind::Own || list_nodes(f, "participants")?.iter().any(by_me))
            {
                threads.extend(list_nodes(f, "last_comment")?.first());
            }
        }
    }
    let mut last_seen = text(n, "createdAt")?.to_string();
    for k in posts.iter().chain(&threads).copied().filter(by_me) {
        last_seen = last_seen.max(when(k));
    }
    if kind == Kind::Own
        && let Some(c) = list_nodes(n, "commits")?.first()
        && c["commit"]["author"]["user"]["login"]
            .as_str()
            .unwrap_or(me)
            == me
    {
        last_seen = last_seen.max(text(&c["commit"], "committedDate")?.to_string());
    }
    let is_human = |k: &&Value| author(k) != me && !is_bot(k);
    let incoming: Vec<&Value> = posts
        .into_iter()
        .filter(is_human)
        .filter(|k| when(k) > last_seen)
        .collect();
    let answer: Vec<&Value> = threads.iter().copied().filter(is_human).collect();

    let is_note = |k: &&&Value| is_bot(k) && !author(k).to_lowercase().starts_with("coderabbit");
    let notes = if kind == Kind::Own {
        threads.iter().filter(is_note).count()
    } else {
        0
    };

    let mut reasons: Vec<Value> = if requested {
        vec![json!(["review", 1])]
    } else {
        vec![]
    };
    let in_state = state.map_or(&[][..], |s| crate::source::items(&s["w"]));
    let important = ["ci", "changes", "flags", "conflict"];
    reasons.extend(
        in_state
            .iter()
            .filter(|w| important.iter().any(|x| w[0] == *x))
            .cloned(),
    );
    let numbers = [
        ("reply", answer.len()),
        ("botnotes", notes),
        ("comments", incoming.len()),
    ];
    reasons.extend(
        numbers
            .iter()
            .filter(|z| z.1 > 0)
            .map(|(k, z)| json!([k, z])),
    );
    if reasons.is_empty() {
        return Ok(None);
    }
    let name = format!("@{me}").to_lowercase();
    let addressed: Vec<&Value> = incoming
        .iter()
        .copied()
        .filter(|k| {
            k["bodyText"]
                .as_str()
                .is_some_and(|t| t.to_lowercase().contains(&name))
        })
        .collect();
    let open = || incoming.iter().chain(&answer).copied();

    let latest = latest_by(addressed.iter().copied(), "createdAt")
        .or_else(|| latest_by(open(), "createdAt"))
        .map(|k| {
            let text = k["bodyText"].as_str().unwrap_or_default();
            let short = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = short.chars().take(240).collect();
            json!({"a": author(k), "u": k["createdAt"], "url": k["url"], "x": short})
        });
    let head: String = match kind {
        Kind::Own => text(n, "headRefOid")?.chars().take(12).collect(),
        _ => String::new(),
    };
    Ok(Some(json!({
        "r": text(&n["repository"], "name")?,
        "n": int(n, "number")?,
        "t": text(n, "title")?,
        "pr": kind != Kind::Issue,
        "a": author(n),
        "w": reasons,
        "todo": !addressed.is_empty()
            || reasons.iter().any(|w| w[0] != "comments" && w[0] != "botnotes"),
        "kopf": head,
        "u": latest_by(open(), "createdAt").map(when).unwrap_or_default(),
        "l": latest,
    })))
}

fn sort_items(points: &mut [Value]) {
    points.sort_by(|a, b| (b["u"] == "", b["u"].as_str()).cmp(&(a["u"] == "", a["u"].as_str())));
    points.sort_by_key(|p| p["todo"] != true);
}

pub struct MyItems {
    pub prs: Map<String, Value>,
    pub points: Value,

    pub counts: Value,
    pub remaining: i64,
}

pub fn load_mine(app: &App, me: &str) -> R<MyItems> {
    let own = search_query(
        &format!(
            "...on PullRequest{{{PR_FIELDS} ...History
commits(last:1){{nodes{{commit{{committedDate author{{user{{login}}}}}}}}}}}}"
        ),
        &HISTORY,
    );
    let foreign_query = search_query("...History", &HISTORY);
    let involved = search_query(
        &format!(
            "...on Issue{{number title createdAt repository{{name}} author{{login}}
comments(last:30){{nodes{{{COMMENT_FIELDS}}}}}}}"
        ),
        "",
    );

    let searches = [
        ("prs", &own, format!("is:pr author:{me}"), 20),
        (
            "fremd",
            &foreign_query,
            format!("is:pr involves:{me} -author:{me}"),
            20,
        ),
        (
            "bitte",
            &foreign_query,
            format!("is:pr review-requested:{me}"),
            10,
        ),
        ("issues", &involved, format!("is:issue involves:{me}"), 100),
    ];
    let answers = parallel(&searches, |(_, query, q, n)| {
        let q = format!("org:{ORG} is:open sort:updated-desc {q}");
        app.gh(query, json!({"q": q, "n": n}), false)
    })
    .into_iter()
    .collect::<R<Vec<_>>>()?;
    let [prs, foreign, requested, issues] = &answers[..] else {
        return Err("expected four answers".into());
    };
    let name = |n: &Value| -> R<String> {
        Ok(format!(
            "{}#{}",
            text(&n["repository"], "name")?,
            int(n, "number")?
        ))
    };

    let mut points = vec![];
    let mut states = Map::new();
    for n in list_nodes(prs, "hits")? {
        let state = pr_state(n)?;
        points.extend(action_item(n, me, Kind::Own, Some(&state), false)?);
        states.insert(name(n)?, state);
    }
    let mut asked = vec![];
    for n in list_nodes(requested, "hits")? {
        asked.push(name(n)?);
        points.extend(action_item(n, me, Kind::Others, None, true)?);
    }
    for n in list_nodes(foreign, "hits")? {
        if !asked.contains(&name(n)?) {
            points.extend(action_item(n, me, Kind::Others, None, false)?);
        }
    }
    for n in list_nodes(issues, "hits")? {
        points.extend(action_item(n, me, Kind::Issue, None, false)?);
    }
    sort_items(&mut points);

    let mut counts = Map::new();
    let mut remaining = i64::MAX;
    for ((k, ..), a) in searches.iter().zip(&answers) {
        let loaded = crate::source::items(&a["hits"]["nodes"]).len();
        counts.insert((*k).into(), json!([loaded, int(&a["hits"], "issueCount")?]));
        remaining = remaining.min(int(&a["rateLimit"], "remaining")?);
    }
    Ok(MyItems {
        prs: states,
        points: points.into(),
        counts: counts.into(),
        remaining,
    })
}

pub fn load_issues(app: &App, repo: &str) -> R<Value> {
    let (mut all, now) = (vec![], clock::now());
    app.pages(
        Q_ISSUES,
        json!({"org": ORG, "repo": repo}),
        "/repository/issues",
        |d| {
            let r = &d["repository"];
            let tag = list_nodes(r, "releases")?
                .first()
                .and_then(|x| x["tagName"].as_str());
            for i in list_nodes(r, "issues")? {
                if let Some(value) = urgency(i, now, tag)? {
                    let mut e = json!({
                        "r": repo, "n": int(i, "number")?, "t": i["title"], "u": i["updatedAt"],
                        "a": author(i),
                    });
                    for k in ["p", "krit", "g", "info"] {
                        e[k] = value[k].clone();
                    }
                    all.push(e);
                }
            }
            Ok(true)
        },
    )?;
    all.sort_by_key(|x| (-x["p"].as_i64().unwrap_or(0), -x["n"].as_i64().unwrap_or(0)));
    let critical_count = all.iter().filter(|x| x["krit"] == true).count();
    all.truncate(20);
    all.retain(|x| x["p"] != 0);
    Ok(json!({"liste": all, "krit": critical_count}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(target: &mut Value, fields: Value) {
        for (k, v) in fields.as_object().unwrap() {
            target[k] = v.clone();
        }
    }

    fn state(
        checks: &[(&str, &str)],
        review_thread: Option<(&str, &str, bool)>,
        fields: Value,
    ) -> Value {
        let checks: Vec<Value> = checks
            .iter()
            .map(|(a, b)| json!({"name": a, "conclusion": b}))
            .collect();
        let threads: Vec<Value> = review_thread
            .iter()
            .map(|(who, text, closed)| {
                let kind = if who.contains("bot") { "Bot" } else { "User" };
                let k = json!({"author": {"login": who, "__typename": kind}, "body": text});
                json!({"isResolved": closed, "isOutdated": false, "comments": {"nodes": [k]}})
            })
            .collect();
        let rollup = json!({"contexts": {"nodes": checks}});
        let mut n = json!({
            "isDraft": false, "mergeable": "MERGEABLE", "reviewDecision": null, "headRefOid": "new",
            "latestOpinionatedReviews": {"nodes": []},
            "reviewThreads": {"nodes": threads},
            "commits": {"nodes": [{"commit": {"statusCheckRollup": rollup}}]},
        });
        set(&mut n, fields);
        pr_state(&n).unwrap()
    }

    #[test]
    fn state_of_pr() {
        let good = [("CI", "SUCCESS")];
        let with = |fields: Value| state(&good, None, fields);
        let review_thread = |who, text, closed| state(&good, Some((who, text, closed)), json!({}));
        let free = |oid: &str| {
            let nodes = json!([{"state": "APPROVED", "commit": {"oid": oid}}]);
            json!({"reviewDecision": "APPROVED", "latestOpinionatedReviews": {"nodes": nodes}})
        };
        assert_eq!(with(json!({}))["k"], "reviewable");
        assert_eq!(with(free("new"))["k"], "landable");
        assert_eq!(with(free("old"))["k"], "reviewable");
        let checks = [("CodeRabbit", "SUCCESS"), ("CI", "CANCELLED")];
        assert_eq!(state(&checks, None, json!({}))["k"], "noci");
        let checks = [("CI", "SUCCESS"), ("CodeRabbit", "PENDING")];
        assert_eq!(state(&checks, None, json!({}))["w"], json!([["rabbit", 1]]));
        let rot = [("CI", "FAILURE")];
        assert_eq!(state(&rot, None, json!({"isDraft": true}))["k"], "draft");
        let conflict = json!({"mergeable": "CONFLICTING"});
        let w = &state(&rot, None, conflict.clone())["w"];
        assert_eq!(*w, json!([["ci", 1], ["conflict", 1]]));
        assert_eq!(with(conflict)["k"], "conflict");
        assert_eq!(with(json!({"mergeable": "UNKNOWN"}))["k"], "checking");
        let head = r#"**<picture><img src="x"></picture> Major** · **Functional**"#;
        assert_eq!(
            review_thread("coderabbitai", head, false)["w"],
            json!([["flags", 1]])
        );
        assert_eq!(review_thread("coderabbitai", head, true)["k"], "reviewable");
        assert_eq!(
            review_thread("coderabbitai", "🎯 X | 🟡 Minor", false)["k"],
            "reviewable"
        );
        assert_eq!(
            review_thread("s0lidr0ck", "Why?", false)["w"],
            json!([["talks", 1]])
        );
        assert_eq!(
            review_thread("autocraft-bot", "Nit", false)["k"],
            "reviewable"
        );
        assert_eq!(with(json!({"commits": {"nodes": []}}))["k"], "noci");

        assert!(pr_state(&json!({"commits": {"nodes": []}})).is_err());
    }

    #[test]
    fn truncated_is_not_done() {
        assert!(PR_FIELDS.contains("latestOpinionatedReviews(first:10,writersOnly:true)"));
        assert!(PR_FIELDS.contains("contexts(first:60){totalCount"));
        assert!(PR_FIELDS.contains("reviewThreads(last:40){totalCount"));
        let pr = |rollup: Value, threads: Value| {
            let approval = json!({"nodes": [{"state": "APPROVED", "commit": {"oid": "new"}}]});
            json!({
                "isDraft": false, "mergeable": "MERGEABLE", "reviewDecision": "APPROVED",
                "headRefOid": "new", "latestOpinionatedReviews": approval,
                "reviewThreads": threads,
                "commits": {"nodes": [{"commit": {"statusCheckRollup": rollup}}]},
            })
        };

        let all: Vec<Value> = (0..60)
            .map(|_| json!({"name": "CI", "conclusion": "SUCCESS"}))
            .collect();
        let more = json!({"contexts": {"totalCount": 61, "nodes": all}});
        let p = pr_state(&pr(more, json!({"nodes": []}))).unwrap();
        assert_eq!(
            (&p["k"], &p["w"]),
            (&json!("checking"), &json!([["partial", 1]]))
        );

        let old: Vec<Value> = (0..40)
            .map(|_| json!({"isResolved": true, "isOutdated": false, "comments": {"nodes": []}}))
            .collect();
        let threads = json!({"totalCount": 41, "nodes": old});
        let ci = json!({"contexts": {"nodes": [{"name": "CI", "conclusion": "SUCCESS"}]}});
        let p = pr_state(&pr(ci, threads)).unwrap();
        assert_eq!(
            (&p["k"], &p["w"]),
            (&json!("checking"), &json!([["partial", 1]]))
        );
    }

    fn k(who: &str, at: &str, text: &str) -> Value {
        let kind = if who.contains("bot") || who == "coderabbitai" {
            "Bot"
        } else {
            "User"
        };
        let by = json!({"login": who, "__typename": kind});
        json!({"author": by, "createdAt": at, "url": "u", "bodyText": text})
    }

    fn review_thread(latest: Value, closed: bool, with: Value) -> Value {
        json!({
            "isResolved": closed, "isOutdated": false,
            "last_comment": {"nodes": [latest]}, "participants": {"nodes": with},
        })
    }

    fn item(kind: Kind, fields: Value) -> Option<Value> {
        let mut n = json!({
            "number": 1, "title": "T", "createdAt": "1", "repository": {"name": "soundcraft"},
            "author": {"login": "x"}, "headRefOid": "0123456789abcdef",
            "comments": [], "reviews": [], "reviewThreads": [],
            "push": "1", "who": "octodev", "state": [], "requested": false,
        });
        set(&mut n, fields);
        for field in ["comments", "reviews", "reviewThreads"] {
            n[field] = json!({"nodes": n[field]});
        }
        let commit = json!({"committedDate": n["push"], "author": {"user": {"login": n["who"]}}});
        n["commits"] = json!({"nodes": [{"commit": commit}]});
        let state = json!({"w": n["state"]});
        action_item(&n, "octodev", kind, Some(&state), n["requested"] == true).unwrap()
    }

    #[test]
    fn whose_turn() {
        use Kind::{Issue, Others, Own};
        let comments = |kind, l: Value| item(kind, json!({"comments": l}));
        let talks = |kind, l: Value| item(kind, json!({"reviewThreads": l}));

        assert!(item(Issue, json!({})).is_none());
        assert!(comments(Issue, json!([k("a", "2", "Hi"), k("octodev", "3", "Hi")])).is_none());
        assert!(comments(Issue, json!([k("bot", "2", "Hi")])).is_none());
        let l = json!([
            k("octodev", "2", "Hi"),
            k("a", "3", "Hi"),
            k("b", "4", "Hi")
        ]);
        let p = comments(Issue, l).unwrap();
        assert_eq!(
            (&p["w"], &p["todo"]),
            (&json!([["comments", 2]]), &json!(false))
        );
        assert_eq!(p["l"]["a"], "b");
        assert_eq!(
            comments(Issue, json!([k("a", "2", "ping @OctoDev")])).unwrap()["todo"],
            true
        );
        assert_eq!(
            comments(Own, json!([k("a", "2", "Hi")])).unwrap()["todo"],
            false
        );

        let p = talks(
            Own,
            json!([review_thread(k("a", "2", "Hi"), false, json!([]))]),
        )
        .unwrap();
        assert_eq!(
            (&p["w"], &p["todo"]),
            (&json!([["reply", 1]]), &json!(true))
        );
        assert_eq!(p["kopf"], "0123456789ab");
        let mine_and_resolved = json!([
            review_thread(k("octodev", "2", "Hi"), false, json!([])),
            review_thread(k("a", "2", "Hi"), true, json!([])),
        ]);
        assert!(talks(Own, mine_and_resolved).is_none());

        let later = json!({"comments": [k("a", "2", "Hi")], "push": "3"});
        assert!(item(Own, later).is_none());

        let foreign_push = json!({"comments": [k("a", "2", "Hi")], "push": "3", "who": "a"});
        assert_eq!(
            item(Own, foreign_push).unwrap()["w"],
            json!([["comments", 1]])
        );

        let bots = json!([
            review_thread(k("autobot", "2", "Hi"), false, json!([])),
            review_thread(k("coderabbitai", "2", "Hi"), false, json!([])),
        ]);
        let p = talks(Own, bots).unwrap();
        assert_eq!(
            (&p["w"], &p["todo"]),
            (&json!([["botnotes", 1]]), &json!(false))
        );
        assert!(p["l"].is_null());

        let p = comments(Issue, json!([k("a", "2", "@octodev?"), k("b", "3", "Hi")])).unwrap();
        assert_eq!(
            (&p["todo"], &p["l"]["a"], &p["u"]),
            (&json!(true), &json!("a"), &json!("3"))
        );

        assert!(
            talks(
                Others,
                json!([review_thread(k("a", "2", "Hi"), false, json!([]))])
            )
            .is_none()
        );
        let with = json!([{"author": {"login": "octodev"}}]);
        let p = talks(
            Others,
            json!([review_thread(k("a", "2", "Hi"), false, with)]),
        )
        .unwrap();
        assert_eq!(p["w"], json!([["reply", 1]]));
        let p = item(Others, json!({"requested": true})).unwrap();
        assert_eq!(
            (&p["w"], &p["todo"]),
            (&json!([["review", 1]]), &json!(true))
        );
        assert!(item(Own, json!({"reviews": [k("a", "2", "")]})).is_none());
        let p = item(Own, json!({"state": [["ci", 1], ["talks", 2]]})).unwrap();
        assert_eq!(p["w"], json!([["ci", 1]]));

        let mut points = vec![
            talks(
                Own,
                json!([review_thread(k("a", "3", "Hi"), false, json!([]))]),
            )
            .unwrap(),
            item(Own, json!({"state": [["ci", 1]]})).unwrap(),
        ];
        sort_items(&mut points);
        assert_eq!(points[0]["w"], json!([["ci", 1]]));
    }

    #[test]
    fn counts_and_remaining() {
        let app = App::fake(|_, v| {
            let q = v["q"].as_str().unwrap();
            let own = q.contains(" author:me");
            let hits = if own {
                json!({"nodes": [null], "issueCount": 151})
            } else {
                json!({"nodes": [], "issueCount": 0})
            };
            Ok(json!({"rateLimit": {"remaining": v["n"]}, "hits": hits}))
        });
        let incoming = load_mine(&app, "me").unwrap();
        assert_eq!(incoming.remaining, 10);
        assert_eq!(incoming.counts["prs"], json!([1, 151]));
        assert_eq!(incoming.counts["issues"], json!([0, 0]));
    }

    #[test]
    fn urgency_of_issues() {
        let now = clock::seconds("2026-12-24T00:00:00Z").unwrap();
        let value = |title: &str, labels: &[&str], tag: Option<&str>, fields: Value| {
            let labels: Vec<Value> = labels.iter().map(|x| json!({"name": x})).collect();
            let old = "2026-12-01T00:00:00Z";
            let mut i = json!({
                "title": title, "labels": {"nodes": labels}, "authorAssociation": "MEMBER",
                "reactions": {"totalCount": 0}, "comments": {"totalCount": 0},
                "createdAt": old, "updatedAt": old,
            });
            set(&mut i, fields);
            urgency(&i, now, tag).unwrap()
        };
        let only = |title: &str, labels: &[&str]| value(title, labels, None, json!({})).unwrap();
        assert!(value("Crash", &["duplicate"], None, json!({})).is_none());
        let crash = only("App crashes", &[]);
        assert_eq!((&crash["p"], &crash["krit"]), (&json!(40), &json!(true)));
        assert_eq!(only("Won\u{2019}t open", &[])["g"], json!(["won't open"]));
        assert_eq!(only("Doesn't work", &["bug"])["p"], 30);
        let wish = only("Add crash log", &[]);
        assert_eq!((&wish["p"], &wish["krit"]), (&json!(15), &json!(false)));
        assert_eq!(only("Crash", &["priority: low"])["krit"], false);
        assert_eq!(only("Typo", &["priority:P0"])["krit"], true);
        let version = |title: &str| value(title, &[], Some("v0.5.0"), json!({})).unwrap();
        assert_eq!(version("Typo in 0.5.0")["p"], 10);
        assert_eq!(version("Typo in 0.51")["p"], 0);
        let minor = |title: &str| value(title, &[], Some("v1.1.0"), json!({})).unwrap();
        assert_eq!(minor("Typo in 1.1.0")["p"], 10);
        assert_eq!(minor("Typo in 1.10.2")["p"], 0);
        let yesterday = "2026-12-23T12:00:00Z";
        let incoming =
            json!({"authorAssociation": "NONE", "createdAt": yesterday, "updatedAt": yesterday});
        assert_eq!(value("Typo", &[], None, incoming).unwrap()["p"], 18);
        let echo = json!({"comments": {"totalCount": 1000}});
        assert_eq!(value("Typo", &[], None, echo).unwrap()["p"], 40);
    }
}
