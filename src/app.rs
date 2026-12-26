use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::source::{
    self, Error, Output, R, author, int, is_bot, items, key, list_nodes, parallel, repo_of, text,
    wait_for,
};
use crate::{clock, craft_status, re, roadmap};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const ORG: &str = "storytold";

const FULL_AFTER: i64 = 86_400;

const CRAFT_SMALL: f64 = 400.0;
const CRAFT_PER_HOUR: f64 = 700.0;
const CRAFT_RESERVE: f64 = 1000.0;

const NOISE_LIMIT: usize = 20;
const MERGED_DAYS: i64 = 14;

const OVERLAP: i64 = 300;
const GH_PARALLEL: usize = 8;

const QUICK_EVERY: f64 = 120.0;

const SAVING_EVERY: f64 = 600.0;
const FULL_EVERY: f64 = 1800.0;
const PAGE_GONE: f64 = 180.0;

const MIN_REMAINING: i64 = 1500;

macro_rules! pr_fields {
    () => {
        "number title state isDraft createdAt updatedAt repository{name}
author{login __typename}
latestOpinionatedReviews(first:10,writersOnly:true){nodes{state author{login}}}
closingIssuesReferences(first:5){nodes{number title state repository{name}}}"
    };
}
const Q_REPOS: &str =
    "query($org:String!,$after:String){viewer{login} rateLimit{remaining} organization(login:$org){
repositories(first:100,after:$after,isArchived:false,privacy:PUBLIC){pageInfo{hasNextPage endCursor}
nodes{name description pullRequests(states:OPEN){totalCount} issues(states:OPEN){totalCount}}}}}";
const Q_PRS: &str = concat!(
    "query($org:String!,$repo:String!,$after:String,$st:[PullRequestState!]){
repository(owner:$org,name:$repo){pullRequests(first:100,after:$after,states:$st,
orderBy:{field:UPDATED_AT,direction:DESC}){pageInfo{hasNextPage endCursor}
nodes{",
    pr_fields!(),
    "}}}}"
);
const Q_SEARCH: &str = concat!(
    "query($q:String!,$after:String){search(query:$q,type:ISSUE,first:100,after:$after){
pageInfo{hasNextPage endCursor} nodes{
...on PullRequest{",
    pr_fields!(),
    "}
...on Issue{number title updatedAt repository{name} author{login}
assignees(first:5){nodes{login}}
timelineItems(last:50,itemTypes:[CROSS_REFERENCED_EVENT]){nodes{...on CrossReferencedEvent{
source{...on PullRequest{number state repository{name owner{login}}}}}}}}}}}"
);

const Q_FILES: &str =
    "query($org:String!,$repo:String!,$after:String){repository(owner:$org,name:$repo){
pullRequests(first:100,after:$after,states:OPEN){pageInfo{hasNextPage endCursor}
nodes{number files(first:100){nodes{path}}}}}}";
const Q_MERGED: &str =
    "query($org:String!,$repo:String!,$after:String){repository(owner:$org,name:$repo){
pullRequests(first:100,after:$after,states:MERGED,orderBy:{field:UPDATED_AT,direction:DESC}){
pageInfo{hasNextPage endCursor} nodes{number title mergedAt updatedAt author{login __typename}
closingIssuesReferences(first:5){nodes{number title state repository{name}}}}}}}";

#[derive(Default)]
pub struct Status {
    pub running: bool,
    pub done: usize,
    pub total: usize,
    pub errors: Vec<String>,
    pub stamp: i64,
    pub checked: Option<String>,
    pub help: Option<String>,
}

#[derive(Clone, Copy)]
pub struct Pace {
    pub page: f64,
    quick: f64,
    full: f64,
    remaining: i64,
}

#[derive(Debug, PartialEq)]
enum Kind {
    Full,
    Quick,
}

pub struct Choice {
    pub projects: Vec<String>,
    pub all: bool,
}

struct Repo {
    name: String,
    prs: i64,
    issues: i64,
}

type GhRunner = Box<dyn Fn(&str) -> R<Output> + Send + Sync>;
type WebFetcher = Box<dyn Fn(&str) -> R<String> + Send + Sync>;

pub struct App {
    dir: PathBuf,
    run_gh: GhRunner,
    pub fetch_web: WebFetcher,

    pause: Duration,
    pub status: Mutex<Status>,
    pub pace: Mutex<Pace>,
    me: Mutex<String>,

    files: Mutex<()>,
    log_file: Mutex<()>,

    slots: Mutex<usize>,
    slot_free: Condvar,
    start: Instant,

    wake: Sender<()>,
}

impl App {
    pub fn new(dir: PathBuf) -> (Self, Receiver<()>) {
        let (wake, waker) = channel();
        let never = f64::NEG_INFINITY;
        let app = App {
            dir,
            run_gh: Box::new(source::gh),
            fetch_web: Box::new(source::fetch_web),
            pause: Duration::from_secs(3),

            status: Mutex::new(Status {
                stamp: clock::now(),
                ..Status::default()
            }),
            pace: Mutex::new(Pace {
                page: never,
                quick: never,
                full: never,
                remaining: 5000,
            }),
            me: Mutex::default(),
            files: Mutex::default(),
            log_file: Mutex::default(),
            slots: Mutex::new(GH_PARALLEL),
            slot_free: Condvar::new(),
            start: Instant::now(),
            wake,
        };
        (app, waker)
    }

    pub fn lock<'a, T>(&self, m: &'a Mutex<T>) -> MutexGuard<'a, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn me(&self) -> String {
        self.lock(&self.me).clone()
    }

    pub fn uptime(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    pub fn report(&self, part: &str) {
        let mut s = self.lock(&self.status);
        if !s.errors.iter().any(|f| f == part) {
            s.errors.push(part.into());
        }
    }

    pub fn log(&self, level: &str, message: &str) {
        let _guard = self.lock(&self.log_file);
        let file = self.dir.join("pr-karte.log");
        if fs::metadata(&file).is_ok_and(|m| m.len() > 1_000_000) {
            let _ = fs::rename(&file, self.dir.join("pr-karte.log.1"));
        }
        let line = format!("{} {level} {VERSION} {message}\n", clock::iso(clock::now()));
        let open = OpenOptions::new().create(true).append(true).open(&file);

        if open.and_then(|mut f| f.write_all(line.as_bytes())).is_err() {
            eprint!("{line}");
        }
    }

    pub fn status_json(&self) -> Value {
        let s = self.lock(&self.status);
        json!({
            "laeuft": s.running, "fertig": s.done, "gesamt": s.total, "fehler": s.errors,
            "version": VERSION, "stempel": s.stamp, "geprueft": s.checked, "hilfe": s.help,
        })
    }

    pub fn gh(&self, query: &str, variables: Value, partial: bool) -> R<Value> {
        let body = json!({"query": query, "variables": variables}).to_string();

        let only_dead = |v: &Value| items(&v["errors"]).iter().all(|f| f["type"] == "NOT_FOUND");
        let mut errors = Error::Other(String::new());
        for attempt in 0..3 {
            if attempt > 0 {
                thread::sleep(self.pause * attempt);
            }
            let run = match self.with_slot(|| (self.run_gh)(&body)) {
                Ok(run) => run,
                Err(Error::Help(h)) => return Err(Error::Help(h)),
                Err(e) => {
                    errors = e;
                    continue;
                }
            };
            if run.ok || partial {
                match serde_json::from_str::<Value>(&run.out) {
                    Ok(mut v) if v["data"].is_object() && (!partial || only_dead(&v)) => {
                        return Ok(v["data"].take());
                    }
                    _ if run.ok => return Err("unreadable answer from GitHub".into()),
                    _ => {}
                }
            }
            let message: String = run.errors.trim().chars().take(300).collect();
            if message.contains("gh auth login") || message.contains("Bad credentials") {
                return Err(Error::Help("gh-login"));
            }
            let limit = message.to_lowercase().contains("rate limit");
            errors = message.into();
            if limit {
                self.lock(&self.pace).remaining = 0;
                self.lock(&self.status).help = Some("limit".into());
                break;
            }
        }
        Err(errors)
    }

    fn with_slot<T>(&self, f: impl FnOnce() -> T) -> T {
        let free = self.lock(&self.slots);
        let mut free = self
            .slot_free
            .wait_while(free, |n| *n == 0)
            .unwrap_or_else(PoisonError::into_inner);
        *free -= 1;
        drop(free);
        let result = f();
        *self.lock(&self.slots) += 1;
        self.slot_free.notify_one();
        result
    }

    pub fn pages(
        &self,
        query: &str,
        mut variables: Value,
        path: &str,
        mut f: impl FnMut(&Value) -> R<bool>,
    ) -> R<()> {
        variables["after"] = Value::Null;
        loop {
            let answer = self.gh(query, variables.clone(), false)?;
            let info = answer.pointer(path).map(|s| &s["pageInfo"]);
            let info = info
                .filter(|i| i.is_object())
                .ok_or("page without pageInfo")?;
            if !f(&answer)? || info["hasNextPage"] != true {
                return Ok(());
            }

            let after = info["endCursor"].as_str().filter(|c| !c.is_empty());
            variables["after"] = Value::from(after.ok_or("page without endCursor")?);
        }
    }

    fn search(&self, q: &str) -> R<Vec<Value>> {
        let mut hits = vec![];
        self.pages(Q_SEARCH, json!({"q": q}), "/search", |d| {
            hits.extend(list_nodes(d, "search")?.into_iter().cloned());
            Ok(true)
        })?;
        Ok(hits)
    }

    fn load_repo(&self, repo: &str, since: Option<&str>) -> R<Vec<Value>> {
        let state = if since.is_some() {
            Value::Null
        } else {
            json!(["OPEN"])
        };
        let variables = json!({"org": ORG, "repo": repo, "st": state});
        let mut prs = vec![];
        self.pages(Q_PRS, variables, "/repository/pullRequests", |d| {
            for n in list_nodes(&d["repository"], "pullRequests")? {
                if since.is_some_and(|s| n["updatedAt"].as_str().unwrap_or_default() < s) {
                    return Ok(false);
                }
                prs.push(compact_pr(n)?);
            }
            Ok(true)
        })?;
        Ok(prs)
    }

    fn load_files(&self, repo: &str) -> R<Files> {
        let mut out = Files::new();
        let variables = json!({"org": ORG, "repo": repo});
        self.pages(Q_FILES, variables, "/repository/pullRequests", |d| {
            for n in list_nodes(&d["repository"], "pullRequests")? {
                let paths = items(&n["files"]["nodes"]).iter();
                let paths = paths.filter_map(|f| f["path"].as_str().map(String::from));
                out.insert(format!("{repo}#{}", int(n, "number")?), paths.collect());
            }
            Ok(true)
        })?;
        Ok(out)
    }

    fn load_neighbors(&self, mine: &[Value], prs: &Value, included: &BTreeSet<&str>) -> R<Value> {
        let open: BTreeSet<String> = mine
            .iter()
            .filter(|p| p["s"] != "merged" && p["s"] != "closed")
            .filter(|p| p["r"].as_str().is_some_and(|r| included.contains(r)))
            .map(key)
            .collect();
        let me = self.me();
        let foreign: BTreeSet<&str> = prs
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, p)| p["a"] != me)
            .map(|(k, _)| k.as_str())
            .collect();
        let repos: BTreeSet<&str> = open.iter().map(|k| repo_of(k)).collect();
        let repos: Vec<&str> = repos.into_iter().collect();
        let mut out = Map::new();
        for files in parallel(&repos, |r| self.load_files(r)) {
            out.extend(find_neighbors(&files?, &open, &foreign));
        }
        Ok(out.into())
    }

    fn load_merged(&self, repo: &str, since: &str) -> R<Vec<Value>> {
        let mut prs = vec![];
        let variables = json!({"org": ORG, "repo": repo});
        self.pages(Q_MERGED, variables, "/repository/pullRequests", |d| {
            for n in list_nodes(&d["repository"], "pullRequests")? {
                if text(n, "updatedAt")? < since {
                    return Ok(false);
                }
                prs.push(json!({
                    "r": repo, "n": int(n, "number")?, "t": text(n, "title")?, "a": author(n),
                    "bot": is_bot(n), "m": text(n, "mergedAt")?, "i": closing_issues(n)?,
                }));
            }
            Ok(true)
        })?;
        Ok(prs)
    }

    fn collect_merged(&self, old: Value, state: &Value, repos: &[String], start: i64) -> R<Value> {
        let cutoff = clock::iso(start - MERGED_DAYS * 86_400);
        let loaded = parallel(repos, |repo| {
            let since = match state[repo].as_str() {
                Some(z) => clock::iso(clock::seconds(z)? - OVERLAP),
                None => String::new(),
            };
            self.load_merged(repo, since.as_str().max(&cutoff))
        });
        let mut prs: Map<String, Value> = items(&old).iter().map(|p| (key(p), p.clone())).collect();
        for incoming in loaded {
            prs.extend(incoming?.into_iter().map(|p| (key(&p), p)));
        }
        let mut prs: Vec<Value> = prs
            .into_values()
            .filter(|p| p["m"].as_str().is_some_and(|m| m >= cutoff.as_str()))
            .collect();
        prs.sort_by(|a, b| b["m"].as_str().cmp(&a["m"].as_str()));
        Ok(prs.into())
    }

    fn load_repos(&self, d: &mut Value) -> R<Vec<Repo>> {
        let (mut repos, mut names) = (vec![], Map::new());
        let (mut remaining, mut me) = (0, String::new());
        self.pages(
            Q_REPOS,
            json!({"org": ORG}),
            "/organization/repositories",
            |g| {
                for r in list_nodes(&g["organization"], "repositories")? {
                    let name = text(r, "name")?;
                    let prs = int(&r["pullRequests"], "totalCount")?;
                    let issues = int(&r["issues"], "totalCount")?;
                    if prs > 0 || issues > 0 {
                        let label = display_name(name, r["description"].as_str());
                        names.insert(
                            name.into(),
                            json!({"name": label, "prs": prs, "issues": issues}),
                        );
                    }
                    repos.push(Repo {
                        name: name.into(),
                        prs,
                        issues,
                    });
                }
                remaining = int(&g["rateLimit"], "remaining")?;
                me = text(&g["viewer"], "login")?.into();
                Ok(true)
            },
        )?;
        self.lock(&self.pace).remaining = remaining;
        if d["ich"] != me {
            for k in ["meine", "issues", "punkte"] {
                d[k] = json!([]);
            }
            for k in ["nachbarn", "mengen"] {
                d[k] = json!({});
            }
            d["ich"] = json!(me);
        }
        *self.lock(&self.me) = me;
        d["repos"] = names.into();
        Ok(repos)
    }

    pub fn read_choice(&self) -> Option<Choice> {
        let _guard = self.lock(&self.files);
        let text = fs::read_to_string(self.dir.join("daten/einstellungen.json")).ok()?;
        check_choice(&serde_json::from_str(&text).ok()?).ok()
    }

    pub fn save_choice(&self, choice: &Choice) -> R<()> {
        self.save("einstellungen", &choice.json())
    }

    pub fn read_store(&self) -> Value {
        self.read_store_strict().unwrap_or_else(|e| {
            self.log("ERROR", &format!("{e}"));
            defaults()
        })
    }

    pub fn read_store_strict(&self) -> R<Value> {
        let mut d = defaults();
        let text = {
            let _guard = self.lock(&self.files);
            fs::read_to_string(self.dir.join("daten/karte.json"))
        };
        let text = match text {
            Ok(text) => text,

            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("reading daten/karte.json: {e}").into()),
        };

        if let Ok(Value::Object(old)) = serde_json::from_str(&text) {
            let fits = |a: &Value, b: &Value| {
                a.is_null() || std::mem::discriminant(a) == std::mem::discriminant(b)
            };
            for (k, v) in old {
                if !v.is_null() && fits(&d[k.as_str()], &v) {
                    d[k] = v;
                }
            }
        }
        Ok(d)
    }

    fn save(&self, name: &str, d: &Value) -> R<()> {
        let dir = self.dir.join("daten");
        self.replace_file(&dir, name, &d.to_string())
            .map_err(|e| format!("saving {name}: {e}").into())
    }

    fn replace_file(&self, dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
        let _guard = self.lock(&self.files);
        fs::create_dir_all(dir)?;

        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        fs::write(&tmp, text)?;
        let mut attempts = 0;
        loop {
            match fs::rename(&tmp, dir.join(format!("{name}.json"))) {
                Err(e) if e.kind() == ErrorKind::PermissionDenied && attempts < 4 => {
                    attempts += 1;
                    thread::sleep(Duration::from_millis(200));
                }
                result => return result,
            }
        }
    }

    pub fn refresh(&self, full: bool) -> bool {
        {
            let mut s = self.lock(&self.status);
            *s = Status {
                running: true,
                stamp: s.stamp,
                checked: s.checked.take(),
                ..Status::default()
            };
        }
        let start = clock::now();
        let result = self.fetch(full, start);
        match &result {
            Ok(text) => {
                let duration = clock::now() - start;
                self.log("INFO", &format!("Fetch done: {text}, {duration} s"));
            }
            Err(e) => self.log("ERROR", &format!("Fetch aborted: {e}")),
        }
        {
            let mut pace = self.lock(&self.pace);
            pace.full = self.uptime();
            pace.quick = pace.full;
        }
        let mut s = self.lock(&self.status);
        match &result {
            Ok(_) => s.stamp += 1,
            Err(Error::Help(h)) => s.help = Some((*h).into()),
            Err(_) => s.errors.push("github".into()),
        }
        s.running = false;
        result.is_ok()
    }

    fn fetch(&self, full: bool, start: i64) -> R<String> {
        let mut d = self.read_store_strict()?;
        let repos = self.load_repos(&mut d)?;
        let Some(choice) = self.read_choice() else {
            let own = self.search(&format!("org:{ORG} is:pr author:{}", self.me()))?;
            let names: BTreeSet<&str> = own
                .iter()
                .filter_map(|n| n["repository"]["name"].as_str())
                .collect();
            d["vorschlag"] = json!(names);
            self.save("karte", &d)?;
            return Ok("no projects chosen yet".into());
        };
        self.load_all(&mut d, &repos, &choice, start, full)?;
        self.save("karte", &d)?;
        let prs = d["prs"].as_object().map_or(0, Map::len);
        Ok(format!("{prs} PRs, {} Issues", items(&d["issues"]).len()))
    }

    fn part<T>(&self, name: &str, f: impl FnOnce() -> R<T>) -> R<Option<T>> {
        let result = f();
        self.lock(&self.status).done += 1;
        match result {
            Ok(value) => Ok(Some(value)),
            Err(Error::Help(h)) => Err(Error::Help(h)),
            Err(e) => {
                self.log("ERROR", &format!("{name}: {e}"));
                self.report(name);
                Ok(None)
            }
        }
    }

    fn load_own(&self, choice: &Choice, projects: &[String]) -> R<(Vec<Value>, Value)> {
        let me = self.me();
        let open = format!("org:{ORG} is:issue is:open");
        let everywhere = if choice.all {
            format!("org:{ORG}")
        } else {
            projects
                .iter()
                .map(|n| format!("repo:{ORG}/{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let searches = [
            ("", format!("org:{ORG} is:pr author:{me}")),
            ("assigned", format!("{open} assignee:{me}")),
            ("author", format!("{open} author:{me}")),
            ("mentioned", format!("{open} mentions:{me}")),
            ("commented", format!("{open} commenter:{me}")),
            ("", format!("{everywhere} is:issue is:open assignee:*")),
        ];

        let searches = &searches[..if everywhere.is_empty() { 5 } else { 6 }];
        let mut hits = parallel(searches, |(reason, q)| Ok((*reason, self.search(q)?)))
            .into_iter()
            .collect::<R<Vec<_>>>()?;
        let mine = hits
            .remove(0)
            .1
            .iter()
            .map(compact_pr)
            .collect::<R<Vec<_>>>()?;
        let issues = collect_issues(&hits, &mine)?;
        Ok((mine, issues))
    }

    fn load_all(
        &self,
        d: &mut Value,
        repos: &[Repo],
        choice: &Choice,
        start: i64,
        full: bool,
    ) -> R<()> {
        let now = json!(clock::iso(start));
        let exists = |n: &&String| repos.iter().any(|r| r.name == **n);
        let projects: Vec<String> = choice.projects.iter().filter(exists).cloned().collect();
        let chosen: BTreeSet<&str> = projects.iter().map(String::as_str).collect();
        let included: BTreeSet<&str> = if choice.all {
            repos.iter().map(|r| r.name.as_str()).collect()
        } else {
            chosen.clone()
        };

        for k in ["prs", "stand", "voll", "nachbarn"] {
            keep(&mut d[k], &included);
        }

        keep(&mut d["gemergt_stand"], &chosen);
        keep(&mut d["craft"]["zeit"], &chosen);
        if let Some(l) = d["gemergt"].as_array_mut() {
            l.retain(|p| p["r"].as_str().is_some_and(|r| chosen.contains(r)));
        }

        struct Fetch {
            repo: String,
            since: Option<String>,
        }
        let known: BTreeSet<&str> = d["prs"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| repo_of(k))
            .collect();

        let due: Vec<Fetch> = repos
            .iter()
            .filter(|r| included.contains(r.name.as_str()))
            .filter(|r| r.prs > 0 || known.contains(r.name.as_str()))
            .map(|r| {
                let when = |k: &str| {
                    d[k][&r.name]
                        .as_str()
                        .and_then(|z| clock::seconds(z).ok())
                        .filter(|_| !full)
                };
                let fresh = when("voll").is_some_and(|z| start - z <= FULL_AFTER);
                let since = when("stand")
                    .filter(|_| fresh)
                    .map(|z| clock::iso(z - OVERLAP));
                Fetch {
                    repo: r.name.clone(),
                    since,
                }
            })
            .collect();
        let empty = json!({});
        let times = if full { &empty } else { &d["craft"]["zeit"] };
        let remaining = self.lock(&self.pace).remaining;
        let craft_fresh = craft_due(repos, &projects, times, start, remaining);
        self.lock(&self.status).total = due.len() + projects.len() + craft_fresh.len() + 4;
        let (merged, merged_state) = if full {
            (json!([]), json!({}))
        } else {
            (d["gemergt"].clone(), d["gemergt_stand"].clone())
        };
        let me = self.me();
        let plan = Mutex::new(match d["plan"].take() {
            Value::Object(p) => p,
            _ => Map::new(),
        });

        let points = thread::scope(|s| -> R<_> {
            let points = s.spawn(|| self.part("kommentare", || craft_status::load_mine(self, &me)));
            let mine_handle = s.spawn(|| self.part("issues", || self.load_own(choice, &projects)));
            let merges = s.spawn(|| {
                self.part("gemergt", || {
                    self.collect_merged(merged, &merged_state, &projects, start)
                })
            });
            let states: Vec<_> = craft_fresh
                .iter()
                .map(|n| {
                    s.spawn(move || {
                        self.part(&format!("{n} (Craft Status)"), || self.load_craft(n))
                    })
                })
                .collect();
            let loaded = parallel(&due, |a| {
                self.part(&a.repo, || self.load_repo(&a.repo, a.since.as_deref()))
            });
            for (a, incoming) in due.iter().zip(loaded) {
                if let Some(incoming) = incoming? {
                    merge(&mut d["prs"], &a.repo, incoming, a.since.is_none());
                    d["stand"][&a.repo] = now.clone();
                    if a.since.is_none() {
                        d["voll"][&a.repo] = now.clone();
                    }
                }
            }
            if let Some((mine, issues)) = wait_for(mine_handle)? {
                d["meine"] = mine.into();
                d["issues"] = issues;
            }

            let mine = items(&d["meine"]);
            let all_prs: Vec<Value> = d["prs"]
                .as_object()
                .into_iter()
                .flat_map(Map::values)
                .chain(mine)
                .cloned()
                .collect();
            let (near, roadmaps) = thread::scope(|s| {
                let near = s.spawn(|| {
                    self.part("nachbarn", || {
                        self.load_neighbors(mine, &d["prs"], &included)
                    })
                });
                let roadmaps = parallel(&projects, |n| {
                    let name = format!("{n} (Roadmap)");
                    self.part(&name, || roadmap::load(self, n, &all_prs, &plan))
                });
                (wait_for(near), roadmaps)
            });
            let mut roadmap = Map::new();
            for (n, incoming) in projects.iter().zip(roadmaps) {
                roadmap.insert(
                    n.clone(),
                    incoming?.unwrap_or_else(|| d["roadmap"][n].clone()),
                );
            }
            d["roadmap"] = roadmap.into();
            if let Some(near) = near? {
                d["nachbarn"] = near;
            }
            for (n, handle) in craft_fresh.iter().zip(states) {
                if let Some((prs, issues)) = wait_for(handle)? {
                    let craft = &mut d["craft"];
                    merge_craft(&mut craft["prs"], n, prs);
                    craft["issues"][n] = issues;
                    craft["zeit"][n] = now.clone();
                }
            }
            if let Some(incoming) = wait_for(merges)? {
                d["gemergt"] = incoming;
                d["gemergt_stand"] = projects
                    .iter()
                    .map(|n| (n.clone(), now.clone()))
                    .collect::<Map<_, _>>()
                    .into();
            }
            wait_for(points)
        })?;

        d["plan"] = plan
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into();

        keep(&mut d["craft"]["prs"], &chosen);
        keep(&mut d["craft"]["issues"], &chosen);
        let taken = taken_issues(&d["issues"], &d["prs"]);
        for (_, x) in d["craft"]["issues"].as_object_mut().into_iter().flatten() {
            mark_free(&mut x["liste"], &taken);
        }
        if let Some(p) = points {
            for (k, state) in p.prs {
                d["craft"]["prs"][k] = state;
            }
            d["punkte"] = p.points;
            d["mengen"] = p.counts;
            self.lock(&self.status).checked = Some(clock::iso(start));
            self.lock(&self.pace).remaining = p.remaining;
        }
        d["zeit"] = now;
        Ok(())
    }

    fn load_craft(&self, repo: &str) -> R<(Map<String, Value>, Value)> {
        thread::scope(|s| {
            let issues = s.spawn(|| craft_status::load_issues(self, repo));
            let prs = craft_status::load_prs(self, repo);
            Ok((prs?, wait_for(issues)?))
        })
    }

    fn refresh_quick(&self) {
        let result = self.fetch_quick();
        if let Err(e) = &result {
            self.log("ERROR", &format!("Comments: {e}"));
        }
        match result {
            Ok(false) => {}
            Ok(true) => {
                let mut s = self.lock(&self.status);
                s.checked = Some(clock::iso(clock::now()));
                s.errors.retain(|f| f != "kommentare");
                s.help = None;
            }
            Err(Error::Help(h)) => self.lock(&self.status).help = Some(h.into()),
            Err(_) => self.report("kommentare"),
        }
        let uptime = self.uptime();
        self.lock(&self.pace).quick = uptime;
    }

    fn fetch_quick(&self) -> R<bool> {
        let me = self.me();
        if me.is_empty() || self.read_choice().is_none() {
            let mut pace = self.lock(&self.pace);
            pace.remaining = pace.remaining.max(MIN_REMAINING);
            return Ok(false);
        }
        let incoming = craft_status::load_mine(self, &me)?;
        self.lock(&self.pace).remaining = incoming.remaining;
        let mut d = self.read_store_strict()?;
        let prs = &d["craft"]["prs"];
        if d["punkte"] != incoming.points
            || d["mengen"] != incoming.counts
            || incoming.prs.iter().any(|(k, s)| prs[k] != *s)
        {
            for (k, state) in incoming.prs {
                d["craft"]["prs"][k] = state;
            }
            d["punkte"] = incoming.points;
            d["mengen"] = incoming.counts;
            self.save("karte", &d)?;
            self.lock(&self.status).stamp += 1;
        }
        Ok(true)
    }

    pub fn run_loop(&self, waker: &Receiver<()>, mut full: bool) {
        loop {
            match waker.recv_timeout(Duration::from_secs(5)) {
                Ok(()) => {
                    while waker.try_recv().is_ok() {}
                    self.refresh(full);
                    full = false;
                }
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let pace = *self.lock(&self.pace);
                    match due_fetch(&pace, self.uptime()) {
                        Some(Kind::Full) => {
                            self.refresh(false);
                        }
                        Some(Kind::Quick) => self.refresh_quick(),
                        None => {}
                    }
                }
            }
        }
    }

    pub fn load_now(&self) {
        self.lock(&self.status).running = true;

        let _ = self.wake.send(());
    }

    pub fn restore_login(&self) {
        let me = self.read_store()["ich"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        *self.lock(&self.me) = me;
    }
}

type Files = BTreeMap<String, BTreeSet<String>>;

fn defaults() -> Value {
    json!({
        "prs": {}, "stand": {}, "voll": {}, "issues": [], "meine": [], "zeit": null,
        "punkte": [], "vorschlag": [], "nachbarn": {}, "gemergt": [], "gemergt_stand": {},
        "mengen": {}, "roadmap": {}, "plan": {},
        "craft": {"prs": {}, "issues": {}, "zeit": {}},
    })
}

fn keep(table: &mut Value, repos: &BTreeSet<&str>) {
    if let Some(t) = table.as_object_mut() {
        t.retain(|k, _| repos.contains(repo_of(k)));
    }
}

fn review_state(n: &Value) -> R<String> {
    let state = text(n, "state")?;
    if state != "OPEN" {
        return Ok(state.to_lowercase());
    }
    let reviews = list_nodes(n, "latestOpinionatedReviews")?;
    let has_verdict = |u: &str| reviews.iter().any(|r| r["state"] == u);
    let state = if n["isDraft"] == true {
        "draft"
    } else if has_verdict("CHANGES_REQUESTED") {
        "changes"
    } else if has_verdict("APPROVED") {
        "approved"
    } else {
        "waiting"
    };
    Ok(state.into())
}

fn compact_pr(n: &Value) -> R<Value> {
    let reviews = list_nodes(n, "latestOpinionatedReviews")?;
    let reviewers: Vec<&str> = reviews
        .iter()
        .filter_map(|r| r["author"]["login"].as_str())
        .collect();
    Ok(json!({
        "r": text(&n["repository"], "name")?,
        "n": int(n, "number")?,
        "t": text(n, "title")?,
        "s": review_state(n)?,
        "c": text(n, "createdAt")?,
        "u": text(n, "updatedAt")?,
        "a": author(n),
        "bot": is_bot(n),
        "rev": reviewers,
        "i": closing_issues(n)?,
    }))
}

fn closing_issues(n: &Value) -> R<Vec<Value>> {
    list_nodes(n, "closingIssuesReferences")?
        .iter()
        .map(|i| {
            let repo = text(&i["repository"], "name")?;
            Ok(json!({"r": repo, "n": i["number"], "t": i["title"], "offen": i["state"] == "OPEN"}))
        })
        .collect()
}

fn merge(store: &mut Value, repo: &str, incoming: Vec<Value>, full: bool) {
    let Some(b) = store.as_object_mut() else {
        return;
    };
    if full {
        b.retain(|k, _| repo_of(k) != repo);
    }
    for p in incoming {
        if p["s"] == "merged" || p["s"] == "closed" {
            b.shift_remove(&key(&p));
        } else {
            b.insert(key(&p), p);
        }
    }
}

fn merge_craft(store: &mut Value, repo: &str, incoming: Map<String, Value>) {
    if let Some(b) = store.as_object_mut() {
        b.retain(|k, _| repo_of(k) != repo);
        b.extend(incoming);
    }
}

fn find_neighbors(
    files: &Files,
    mine: &BTreeSet<String>,
    foreign: &BTreeSet<&str>,
) -> Map<String, Value> {
    let mut usage: HashMap<&str, usize> = HashMap::new();
    for path in files.values().flatten() {
        *usage.entry(path).or_default() += 1;
    }
    let mut out = Map::new();
    for (own_key, paths) in files.iter().filter(|(k, _)| mine.contains(*k)) {
        let own: BTreeSet<&String> = paths
            .iter()
            .filter(|p| usage[p.as_str()] <= NOISE_LIMIT)
            .collect();
        let mut hits: Vec<(Vec<&String>, &String)> = files
            .iter()
            .filter(|(k, _)| foreign.contains(k.as_str()))
            .map(|(k, p)| (p.iter().filter(|f| own.contains(f)).collect(), k))
            .filter(|(shared, _): &(Vec<_>, _)| !shared.is_empty())
            .collect();

        let number = |k: &str| k.split_once('#').and_then(|(_, n)| n.parse::<i64>().ok());
        hits.sort_by_key(|(g, k)| std::cmp::Reverse((g.len(), number(k))));
        let near: Vec<Value> = hits
            .iter()
            .take(10)
            .map(|(g, k)| json!({"id": k, "n": g.len(), "dateien": &g[..g.len().min(5)]}))
            .collect();
        if !near.is_empty() {
            out.insert(own_key.clone(), near.into());
        }
    }
    out
}

fn mentioning_prs(i: &Value) -> R<BTreeSet<String>> {
    Ok(list_nodes(i, "timelineItems")?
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

fn collect_issues(reasons: &[(&str, Vec<Value>)], mine: &[Value]) -> R<Value> {
    fn entry<'a>(issues: &'a mut Map<String, Value>, r: &Value, i: &Value) -> &'a mut Value {
        let empty = json!({
            "r": r, "n": i["n"], "t": i["t"], "u": null, "a": null, "as": [], "why": [], "x": [],
        });
        issues.entry(key(&empty)).or_insert(empty)
    }
    let mut issues = Map::new();
    for (reason, hits) in reasons {
        for i in hits {
            let short = json!({"n": int(i, "number")?, "t": i["title"]});
            text(&i["repository"], "name")?;
            let e = entry(&mut issues, &i["repository"]["name"], &short);
            e["u"] = i["updatedAt"].clone();
            e["a"] = i["author"]["login"].clone();
            e["as"] = list_nodes(i, "assignees")?
                .iter()
                .map(|x| x["login"].clone())
                .collect();
            e["x"] = json!(mentioning_prs(i)?);
            if !reason.is_empty() {
                remember(&mut e["why"], reason);
            }
        }
    }
    for i in mine
        .iter()
        .flat_map(|p| items(&p["i"]))
        .filter(|i| i["offen"] == true)
    {
        remember(&mut entry(&mut issues, &i["r"], i)["why"], "pr");
    }
    Ok(issues.into_iter().map(|(_, v)| v).collect())
}

fn remember(reasons: &mut Value, reason: &str) {
    if let Some(l) = reasons.as_array_mut()
        && !l.iter().any(|g| g == reason)
    {
        l.push(reason.into());
    }
}

fn taken_issues(issues: &Value, prs: &Value) -> BTreeSet<String> {
    let assigned = |i: &&Value| !items(&i["as"]).is_empty();
    let mut taken: BTreeSet<String> = items(issues).iter().filter(assigned).map(key).collect();
    for p in prs.as_object().into_iter().flat_map(Map::values) {
        taken.extend(items(&p["i"]).iter().map(key));
        let repo = p["r"].as_str().unwrap_or_default();
        let title = p["t"].as_str().unwrap_or_default();

        for s in re!(
            r"(?i)\b(?:clos|fix|resolv)e?[sd]?:?\s*\(?#\d+(?:[\s,()]+#\d+)*|\(#\d+(?:[\s,]+#\d+)*\)\s*$"
        )
        .find_iter(title)
        {
            for m in re!(r"#(\d+)").captures_iter(s.as_str()) {
                taken.insert(format!("{repo}#{}", &m[1]));
            }
        }
    }
    taken
}

fn mark_free(issues: &mut Value, taken: &BTreeSet<String>) {
    for i in issues.as_array_mut().into_iter().flatten() {
        i["frei"] = json!(i["info"] != true && !taken.contains(&key(i)));
    }
}

fn craft_due(
    repos: &[Repo],
    projects: &[String],
    times: &Value,
    now: i64,
    remaining: i64,
) -> Vec<String> {
    let mut remaining = remaining as f64;
    let mut due = vec![];
    for r in projects
        .iter()
        .filter_map(|n| repos.iter().find(|r| r.name == *n))
    {
        let cost = r.prs as f64 * 0.45 + r.issues as f64 / 100.0 + 2.0;
        let age = times[&r.name].as_str().and_then(|z| clock::seconds(z).ok());
        let due_fetch = age.is_none_or(|z| (now - z) as f64 / 3600.0 >= cost / CRAFT_PER_HOUR);
        if (due_fetch || cost < CRAFT_SMALL) && remaining - cost > CRAFT_RESERVE {
            due.push(r.name.clone());
            remaining -= cost;
        }
    }
    due
}

fn display_name(name: &str, description: Option<&str>) -> String {
    let first_of = re!(r"^[\w-]+")
        .find(description.unwrap_or_default())
        .map(|m| m.as_str());
    if let Some(e) = first_of.filter(|e| e.to_lowercase() == name.to_lowercase()) {
        return e.into();
    }
    match re!("^([a-z])([a-z]*)craft$").captures(name) {
        Some(m) => format!("{}{}Craft", m[1].to_uppercase(), &m[2]),
        None => name.into(),
    }
}

impl Choice {
    pub fn json(&self) -> Value {
        json!({"projekte": self.projects, "alle": self.all})
    }
}

pub fn check_choice(e: &Value) -> R<Choice> {
    let names = e["projekte"].as_array().ok_or("projects missing")?;
    let all = e["alle"] == true;
    if names.len() > 200 || (names.is_empty() && !all) {
        return Err("nothing or too much chosen".into());
    }
    let mut projects: Vec<String> = vec![];
    for n in names {
        let good = |n: &&str| re!(r"^[\w.-]{1,100}$").is_match(n);
        let n = n.as_str().filter(good).ok_or("invalid name")?;
        if !projects.iter().any(|p| p == n) {
            projects.push(n.into());
        }
    }
    Ok(Choice { projects, all })
}

fn due_fetch(pace: &Pace, now: f64) -> Option<Kind> {
    if now - pace.page > PAGE_GONE {
        return None;
    }
    let enough = pace.remaining >= MIN_REMAINING;
    if now - pace.full > FULL_EVERY && enough {
        return Some(Kind::Full);
    }
    let pause = if enough { QUICK_EVERY } else { SAVING_EVERY };
    (now - pace.quick > pause).then_some(Kind::Quick)
}

#[cfg(test)]
impl App {
    pub fn fake(respond_with: impl Fn(&str, &Value) -> R<Value> + Send + Sync + 'static) -> Self {
        Self::with_runner(move |body| {
            let k: Value = serde_json::from_str(body).unwrap();
            let data = respond_with(k["query"].as_str().unwrap(), &k["variables"])?;
            Ok(Output {
                ok: true,
                out: json!({"data": data}).to_string(),
                errors: String::new(),
            })
        })
    }

    fn with_runner(run: impl Fn(&str) -> R<Output> + Send + Sync + 'static) -> Self {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "pr-karte-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Relaxed)
        );
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut app = App::new(dir).0;
        app.run_gh = Box::new(run);
        app.fetch_web = Box::new(|_| Err("no network in tests".into()));
        app.pause = Duration::ZERO;
        app
    }
}

#[cfg(test)]
impl Drop for App {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    use super::*;

    const TODAY: &str = "2026-12-24T10:00:00Z";

    fn pr(n: i64, verdicts: &[&str], fields: Value) -> Value {
        let verdicts: Vec<Value> = verdicts
            .iter()
            .map(|s| json!({"state": s, "author": null}))
            .collect();
        let mut p = json!({
            "number": n, "title": format!("PR {n}"), "state": "OPEN", "isDraft": false,
            "createdAt": TODAY, "updatedAt": TODAY, "repository": {"name": "soundcraft"},
            "author": null, "latestOpinionatedReviews": {"nodes": verdicts},
            "closingIssuesReferences": {"nodes": []},
        });
        for (k, v) in fields.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    }

    fn short(n: i64) -> Value {
        compact_pr(&pr(n, &[], json!({}))).unwrap()
    }

    fn page(field: &str, nodes: Value, more: bool) -> Value {
        json!({field: {"nodes": nodes, "pageInfo": {"hasNextPage": more, "endCursor": "x"}}})
    }

    fn names(v: &Value) -> Vec<&str> {
        v.as_object().unwrap().keys().map(String::as_str).collect()
    }

    fn set_of<'a>(l: &[&'a str]) -> BTreeSet<&'a str> {
        l.iter().copied().collect()
    }

    #[test]
    fn review_states() {
        let value = |u: &[&str], f: Value| review_state(&pr(1, u, f)).unwrap();
        assert_eq!(value(&[], json!({})), "waiting");
        assert_eq!(value(&["APPROVED"], json!({})), "approved");
        assert_eq!(
            value(&["APPROVED", "CHANGES_REQUESTED"], json!({})),
            "changes"
        );
        assert_eq!(value(&["APPROVED"], json!({"isDraft": true})), "draft");
        assert_eq!(value(&[], json!({"state": "MERGED"})), "merged");
    }

    #[test]
    fn new_prs_into_store() {
        let old = json!({
            "soundcraft#1": short(1), "soundcraft#2": short(2), "loopcraft#1": {"r": "loopcraft", "n": 1},
        });
        let closed = compact_pr(&pr(1, &[], json!({"state": "MERGED"}))).unwrap();
        let incoming = || vec![closed.clone(), short(3)];
        let mut part = old.clone();
        merge(&mut part, "soundcraft", incoming(), false);
        assert_eq!(
            names(&part),
            ["soundcraft#2", "loopcraft#1", "soundcraft#3"]
        );
        let mut full = old;
        merge(&mut full, "soundcraft", incoming(), true);
        assert_eq!(names(&full), ["loopcraft#1", "soundcraft#3"]);
    }

    #[test]
    fn fetch_stops_at_old_state() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);
        let app = App::fake(move |_, _| {
            counter.fetch_add(1, Relaxed);
            let old = pr(2, &[], json!({"updatedAt": "2026-12-01T00:00:00Z"}));
            let prs = json!([pr(1, &[], json!({})), old]);
            Ok(json!({"repository": page("pullRequests", prs, true)}))
        });
        let prs = app
            .load_repo("soundcraft", Some("2026-12-20T00:00:00Z"))
            .unwrap();
        assert_eq!((prs.len(), &prs[0]["n"]), (1, &json!(1)));
        assert_eq!(calls.load(Relaxed), 1);
    }

    #[test]
    fn turns_pages_and_reports_broken_ones() {
        let app = App::fake(|_, v| {
            let is_first = v["after"].is_null();
            let prs = json!([pr(if is_first { 1 } else { 2 }, &[], json!({})), null]);
            Ok(json!({"repository": page("pullRequests", prs, is_first)}))
        });
        assert_eq!(app.load_repo("soundcraft", None).unwrap().len(), 2);
        let broken = App::fake(|_, _| Ok(json!({"repository": null})));
        assert!(broken.load_repo("soundcraft", None).is_err());
    }

    #[test]
    fn no_endless_paging_without_cursor() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);
        let app = App::fake(move |_, _| {
            counter.fetch_add(1, Relaxed);
            let info = json!({"hasNextPage": true, "endCursor": null});
            Ok(json!({"repository": {"pullRequests": {"nodes": [], "pageInfo": info}}}))
        });
        let result = app.pages("query{x}", json!({}), "/repository/pullRequests", |_| {
            Ok(true)
        });
        assert!(result.is_err());
        assert_eq!(calls.load(Relaxed), 1);
    }

    #[test]
    fn neighbors() {
        let files = |l: &[(&str, &[&str])]| -> Files {
            l.iter()
                .map(|(k, d)| (k.to_string(), d.iter().map(|f| f.to_string()).collect()))
                .collect()
        };
        let d = files(&[
            ("a#1", &["x.rs", "y.rs", "Cargo.lock"]),
            ("a#2", &["x.rs", "Cargo.lock"]),
            ("a#3", &["x.rs", "y.rs", "Cargo.lock"]),
            ("a#4", &["Cargo.lock"]),
            ("a#5", &["y.rs"]),
            ("a#6", &["z.rs"]),
        ]);
        let mine = ["a#1", "a#6", "b#9"].map(String::from).into();
        let foreign = set_of(&["a#2", "a#3", "a#4", "b#1"]);
        let near = find_neighbors(&d, &mine, &foreign);
        let numbers = |near: &Map<String, Value>| -> Vec<(String, i64)> {
            let l = items(&near["a#1"]).iter();
            l.map(|x| (x["id"].as_str().unwrap().into(), x["n"].as_i64().unwrap()))
                .collect()
        };
        assert_eq!(
            numbers(&near),
            [("a#3".into(), 3), ("a#2".into(), 2), ("a#4".into(), 1)]
        );

        let mut full = d;
        for n in 0..NOISE_LIMIT {
            full.insert(format!("a#{}", 100 + n), ["Cargo.lock".to_string()].into());
        }
        let near = find_neighbors(&full, &mine, &foreign);
        assert_eq!(numbers(&near), [("a#3".into(), 2), ("a#2".into(), 1)]);
        assert_eq!(
            (near.len(), &near["a#1"][0]["dateien"]),
            (1, &json!(["x.rs", "y.rs"]))
        );

        let nine: BTreeSet<String> = (0..9).map(|i| format!("{i}.rs")).collect();
        let many: Files = (1..14).map(|n| (format!("a#{n}"), nine.clone())).collect();
        let foreign = many
            .keys()
            .map(String::as_str)
            .filter(|k| *k != "a#1")
            .collect();
        let near = find_neighbors(&many, &["a#1".to_string()].into(), &foreign);
        let near = items(&near["a#1"]);
        assert_eq!(
            (near.len(), &near[0]["id"], &near[0]["n"]),
            (10, &json!("a#13"), &json!(9))
        );
        assert_eq!(items(&near[0]["dateien"]).len(), 5);
    }

    #[test]
    fn neighbors_only_for_own_open() {
        let app = App::fake(|_, v| {
            assert_eq!(v["repo"], "soundcraft");
            let file = json!({"nodes": [{"path": "x.rs"}]});
            let prs = json!([
                {"number": 7, "files": file}, {"number": 8, "files": file}, {"number": 9, "files": null}, null,
            ]);
            Ok(json!({"repository": page("pullRequests", prs, false)}))
        });
        *app.me.lock().unwrap() = "me".into();
        let mut open = short(7);
        open["a"] = json!("me");
        let (mut closed, mut deselected) = (open.clone(), open.clone());
        (closed["n"], closed["s"]) = (json!(1), json!("merged"));
        deselected["r"] = json!("deselected");
        let prs = json!({"soundcraft#7": open, "soundcraft#8": short(8), "soundcraft#9": short(9)});
        let mine = [open, closed, deselected];
        let near = app
            .load_neighbors(&mine, &prs, &set_of(&["soundcraft"]))
            .unwrap();
        let expected =
            json!({"soundcraft#7": [{"id": "soundcraft#8", "n": 1, "dateien": ["x.rs"]}]});
        assert_eq!(near, expected);
    }

    #[test]
    fn merged() {
        let list_nodes = |n: i64, u: &str, m: &str| {
            json!({
                "number": n, "title": "T", "mergedAt": m, "updatedAt": u, "author": null,
                "closingIssuesReferences": {"nodes": []},
            })
        };
        let app = App::fake(move |_, v| {
            let incoming = "2026-12-25T11:30:00Z";
            let prs = match (v["repo"].as_str().unwrap(), v["after"].is_null()) {
                ("a", true) => json!([list_nodes(3, incoming, "2026-12-24T00:00:00Z")]),

                ("a", false) => json!([
                    list_nodes(2, "2026-12-25T10:55:00Z", "2026-12-15T00:00:00Z"),
                    list_nodes(4, "2026-12-25T10:54:59Z", "2026-12-20T00:00:00Z"),
                ]),

                _ => json!([
                    list_nodes(5, "2026-12-11T12:00:00Z", "2026-12-11T12:00:00Z"),
                    list_nodes(6, "2026-12-11T11:59:59Z", "2026-12-11T11:59:59Z"),
                ]),
            };
            Ok(json!({"repository": page("pullRequests", prs, true)}))
        });
        let old = |n: i64, m: &str| json!({"r": "a", "n": n, "m": m});
        let store = json!([
            old(1, "2026-12-01T00:00:00Z"),
            old(2, "2026-12-15T00:00:00Z")
        ]);
        let start = clock::seconds("2026-12-25T12:00:00Z").unwrap();
        let state = json!({"a": "2026-12-25T11:00:00Z"});
        let repos = ["a".to_string(), "b".to_string()];
        let prs = app.collect_merged(store, &state, &repos, start).unwrap();
        let numbers: Vec<&Value> = items(&prs).iter().map(|p| &p["n"]).collect();
        assert_eq!(numbers, [3, 2, 5]);
        let expected = json!({
            "r": "a", "n": 3, "t": "T", "a": "ghost", "bot": false, "m": "2026-12-24T00:00:00Z", "i": [],
        });
        assert_eq!(prs[0], expected);
    }

    #[test]
    fn other_account_and_old_store() {
        let app = App::fake(|_, _| {
            let mut org = page("repositories", json!([]), false);
            org = json!({"viewer": {"login": "new"}, "rateLimit": {"remaining": 9}, "organization": org});
            Ok(org)
        });
        let mut d =
            json!({"ich": "old", "nachbarn": {"a#1": []}, "punkte": [1], "mengen": {"prs": 1}});
        app.load_repos(&mut d).unwrap();
        assert_eq!((&d["ich"], &d["nachbarn"]), (&json!("new"), &json!({})));
        assert_eq!((&d["punkte"], &d["mengen"]), (&json!([]), &json!({})));
        assert_eq!(
            (app.me().as_str(), app.pace.lock().unwrap().remaining),
            ("new", 9)
        );

        app.save(
            "karte",
            &json!({"prs": {"a#1": 1}, "zeit": "x", "roadmap": null}),
        )
        .unwrap();
        let d = app.read_store();
        assert_eq!((&d["prs"], &d["zeit"]), (&json!({"a#1": 1}), &json!("x")));
        assert_eq!(
            (&d["nachbarn"], &d["gemergt"], &d["roadmap"]),
            (&json!({}), &json!([]), &json!({}))
        );
        fs::write(app.dir.join("daten/karte.json"), "{broken").unwrap();
        assert_eq!(app.read_store()["prs"], json!({}));
    }

    #[test]
    fn mistyped_store_falls_back_to_defaults() {
        let app = App::fake(|_, _| Ok(json!({})));
        fs::create_dir_all(app.dir.join("daten")).unwrap();
        let text = r#"{"craft": 1, "stand": [], "voll": "x", "prs": {"a#1": 1}, "zeit": "y"}"#;
        fs::write(app.dir.join("daten/karte.json"), text).unwrap();
        let mut d = app.read_store();
        assert_eq!(
            (&d["craft"], &d["stand"], &d["voll"]),
            (
                &json!({"prs": {}, "issues": {}, "zeit": {}}),
                &json!({}),
                &json!({})
            )
        );
        assert_eq!((&d["prs"], &d["zeit"]), (&json!({"a#1": 1}), &json!("y")));

        d["craft"]["zeit"]["a#1"] = json!("x");
        assert_eq!(d["craft"]["zeit"], json!({"a#1": "x"}));
    }

    #[test]
    fn unreadable_store_is_not_overwritten() {
        let app = App::fake(|_, _| Ok(json!({})));
        let file = app.dir.join("daten/karte.json");

        fs::create_dir_all(&file).unwrap();
        assert!(app.fetch(false, 0).is_err());
        assert!(file.is_dir());
    }

    #[test]
    fn saving_ignores_foreign_tmp_file() {
        let app = App::fake(|_, _| Ok(json!({})));
        let dir = app.dir.join("daten");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("karte.tmp"), "foreign").unwrap();
        app.save("karte", &json!({"prs": {}})).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("karte.tmp")).unwrap(),
            "foreign"
        );
        let own = format!("karte.{}.tmp", std::process::id());
        assert!(!dir.join(own).exists());
        assert_eq!(app.read_store()["prs"], json!({}));
    }

    #[test]
    fn issues_that_concern_me() {
        let source = |n: i64, state: &str, org: &str| {
            let repo = json!({"name": "soundcraft", "owner": {"login": org}});
            json!({"source": {"number": n, "state": state, "repository": repo}})
        };
        let reference = |n: i64, state: &str| json!({"number": n, "title": "I", "state": state, "repository": {"name": "soundcraft"}});
        let mut hits = reference(9, "OPEN");
        hits["updatedAt"] = json!("x");
        hits["assignees"] = json!({"nodes": [{"login": "s0lidr0ck"}]});
        hits["timelineItems"] = json!({"nodes": [
            source(4, "OPEN", ORG), source(4, "OPEN", ORG), source(5, "MERGED", ORG),
            source(6, "OPEN", "elsewhere"), {"source": {}},
        ]});
        let with = |n: i64, l: Value| {
            compact_pr(&pr(
                n,
                &[],
                json!({"closingIssuesReferences": {"nodes": l}}),
            ))
            .unwrap()
        };
        let mine = [
            with(1, json!([reference(9, "OPEN"), reference(8, "CLOSED")])),
            with(2, json!([reference(9, "OPEN")])),
        ];
        let reasons = [("author", vec![hits.clone()]), ("", vec![hits])];
        let issues = collect_issues(&reasons, &mine).unwrap();
        assert_eq!(items(&issues).len(), 1);
        let i = &issues[0];
        assert_eq!((&i["n"], &i["why"]), (&json!(9), &json!(["author", "pr"])));
        assert_eq!(
            (&i["as"], &i["x"]),
            (&json!(["s0lidr0ck"]), &json!(["soundcraft#4"]))
        );
    }

    #[test]
    fn choice_and_names() {
        let good = json!({"projekte": ["pdfcraft", "craft-libs", "pdfcraft"], "alle": 1});
        let w = check_choice(&good).unwrap();
        assert_eq!(
            (w.projects.join(" ").as_str(), w.all),
            ("pdfcraft craft-libs", false)
        );
        for bad in [
            json!([]),
            json!({}),
            json!({"projekte": "x"}),
            json!({"projekte": ["a b"]}),
            json!({"projekte": ["a/../b"]}),
            json!({"projekte": ["a\n"]}),
            json!({"projekte": [1]}),
            json!({"projekte": []}),
        ] {
            assert!(check_choice(&bad).is_err(), "{bad}");
        }
        assert!(check_choice(&json!({"projekte": [], "alle": true})).is_ok());
        assert_eq!(
            display_name("pdfcraft", Some("PdfCraft: open source")),
            "PdfCraft"
        );
        assert_eq!(display_name("boxcraft", None), "BoxCraft");
        assert_eq!(
            display_name("craft-libs", Some("Shared code")),
            "craft-libs"
        );
    }

    #[test]
    fn craft_status_saves_quota() {
        let repo = |name: &str, prs, issues| Repo {
            name: name.into(),
            prs,
            issues,
        };
        let repos = [repo("small", 80, 30), repo("huge", 2400, 7900)];
        let projects = ["small".to_string(), "huge".to_string()];
        let now = clock::seconds("2026-12-24T12:00:00Z").unwrap();
        let (just_now, earlier) = ("2026-12-24T11:30:00Z", "2026-12-24T09:00:00Z");
        let due = |times: Value, remaining| craft_due(&repos, &projects, &times, now, remaining);
        assert_eq!(due(json!({}), 5000), ["small", "huge"]);
        assert_eq!(
            due(json!({"small": just_now, "huge": just_now}), 5000),
            ["small"]
        );
        assert_eq!(
            due(json!({"small": just_now, "huge": earlier}), 5000),
            ["small", "huge"]
        );
        assert_eq!(due(json!({}), 1500), ["small"]);
    }

    #[test]
    fn when_to_load() {
        let mut pace = Pace {
            page: 9000.0,
            quick: 9000.0,
            full: 9000.0,
            remaining: 5000,
        };
        assert_eq!(due_fetch(&pace, 9100.0), None);
        assert_eq!(due_fetch(&pace, 9000.0 + PAGE_GONE + 1.0), None);
        assert_eq!(due_fetch(&pace, 9130.0), Some(Kind::Quick));
        pace.full = 9130.0 - FULL_EVERY - 1.0;
        assert_eq!(due_fetch(&pace, 9130.0), Some(Kind::Full));
        pace.remaining = 100;
        assert_eq!(due_fetch(&pace, 9130.0), None);
        pace.page = 9601.0;
        assert_eq!(due_fetch(&pace, 9601.0), Some(Kind::Quick));
    }

    fn failing(message: &'static str, out: &'static str) -> (App, Arc<AtomicU32>) {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);
        let app = App::with_runner(move |_| {
            counter.fetch_add(1, Relaxed);
            Ok(Output {
                ok: false,
                out: out.into(),
                errors: message.into(),
            })
        });
        (app, calls)
    }

    #[test]
    fn gh_errors() {
        let (app, calls) = failing("gh: API rate limit exceeded for user ID 1.", "");
        assert!(app.gh("query{x}", json!({}), false).is_err());
        assert_eq!(
            (calls.load(Relaxed), app.pace.lock().unwrap().remaining),
            (1, 0)
        );
        assert_eq!(app.status.lock().unwrap().help.as_deref(), Some("limit"));

        let (app, calls) = failing("gh: HTTP 502", r#"{"data": {"x": 1}}"#);
        assert_eq!(
            app.gh("query{x}", json!({}), false),
            Err("gh: HTTP 502".into())
        );
        assert_eq!(calls.load(Relaxed), 3);
        assert_eq!(app.gh("query{x}", json!({}), true), Ok(json!({"x": 1})));

        let (app, calls) = failing("please run:  gh auth login", "");
        assert_eq!(
            app.gh("query{x}", json!({}), false),
            Err(Error::Help("gh-login"))
        );
        assert_eq!(calls.load(Relaxed), 1);
    }

    #[test]
    fn partial_answer_only_with_dead_numbers() {
        let (app, calls) = failing(
            "",
            r#"{"data": {"x1": {"e": null}}, "errors": [{"type": "SERVICE_UNAVAILABLE"}]}"#,
        );
        assert!(app.gh("query{x}", json!({}), true).is_err());
        assert_eq!(calls.load(Relaxed), 3);

        let (app, calls) = failing(
            "",
            r#"{"data": {"x1": {"e": null}}, "errors": [{"type": "NOT_FOUND"}]}"#,
        );
        assert_eq!(
            app.gh("query{x}", json!({}), true),
            Ok(json!({"x1": {"e": null}}))
        );
        assert_eq!(calls.load(Relaxed), 1);
    }

    fn choose(app: &App) {
        app.save_choice(&Choice {
            projects: vec!["x".into()],
            all: false,
        })
        .unwrap();
        *app.me.lock().unwrap() = "me".into();
    }

    #[test]
    fn errors_stop_nothing() {
        let (app, _) = failing("gh: HTTP 502", "");
        choose(&app);
        app.refresh_quick();
        app.refresh_quick();
        assert_eq!(app.status.lock().unwrap().errors, ["kommentare"]);
        assert!(!app.refresh(false));
        assert_eq!(app.status.lock().unwrap().errors, ["github"]);
        assert!(!app.status.lock().unwrap().running);

        let (app, _) = failing("Bad credentials", "");
        choose(&app);
        app.refresh_quick();
        assert_eq!(app.status.lock().unwrap().help.as_deref(), Some("gh-login"));
        assert!(!app.refresh(false));
        assert_eq!(app.status.lock().unwrap().help.as_deref(), Some("gh-login"));
    }

    #[test]
    fn partial_failure_keeps_old_state() {
        let (app, _) = failing("gh: HTTP 502", "");
        let mut own_pr = short(1);
        own_pr["r"] = json!("x");
        let issue = |n: i64| json!({"r": "x", "n": n, "info": false});
        let mut d = json!({
            "prs": {"x#1": own_pr, "gone#1": {"r": "gone", "n": 1}},
            "stand": {}, "voll": {}, "meine": [own_pr],
            "issues": [{"r": "x", "n": 5, "as": ["who"]}],
            "nachbarn": {"x#1": [{"id": "x#2"}]},
            "gemergt": [{"r": "x", "n": 9}],
            "gemergt_stand": {"x": "2026-12-24T00:00:00Z"},
            "roadmap": {"x": {"art": "old"}},
            "plan": {"stability": [1]},
            "craft": {
                "prs": {"x#1": {"k": "work"}, "gone#1": {}},
                "issues": {"x": {"liste": [issue(5), issue(6)]}},
                "zeit": {"x": "2026-12-24T23:00:00Z"},
            },
        });
        let repos = [Repo {
            name: "x".into(),
            prs: 2000,
            issues: 2,
        }];
        let choice = Choice {
            projects: vec!["x".into()],
            all: false,
        };
        let start = clock::seconds("2026-12-25T00:00:00Z").unwrap();
        app.load_all(&mut d, &repos, &choice, start, true).unwrap();
        let s = app.status.lock().unwrap();
        let errors: BTreeSet<&str> = s.errors.iter().map(String::as_str).collect();

        let parts = [
            "x",
            "issues",
            "kommentare",
            "gemergt",
            "nachbarn",
            "x (Roadmap)",
            "x (Craft Status)",
        ];
        assert_eq!(errors, set_of(&parts));
        assert_eq!(s.done, s.total);
        assert_eq!(names(&d["prs"]), ["x#1"]);
        assert_eq!(d["nachbarn"], json!({"x#1": [{"id": "x#2"}]}));
        assert_eq!(d["gemergt"], json!([{"r": "x", "n": 9}]));
        assert_eq!(d["gemergt_stand"], json!({"x": "2026-12-24T00:00:00Z"}));
        assert_eq!(d["roadmap"], json!({"x": {"art": "old"}}));
        assert_eq!(d["plan"], json!({"stability": [1]}));
        assert_eq!(d["craft"]["prs"], json!({"x#1": {"k": "work"}}));
        assert_eq!(d["craft"]["zeit"], json!({"x": "2026-12-24T23:00:00Z"}));
        let free: Vec<&Value> = items(&d["craft"]["issues"]["x"]["liste"])
            .iter()
            .map(|i| &i["frei"])
            .collect();
        assert_eq!(free, [false, true]);
    }

    #[test]
    fn quick_fetch_saves_only_changes() {
        let app = App::fake(|_, _| {
            let hits = json!({"nodes": [], "issueCount": 151});
            Ok(json!({"rateLimit": {"remaining": 4000}, "hits": hits}))
        });
        choose(&app);
        let before = app.status.lock().unwrap().stamp;
        app.refresh_quick();
        app.refresh_quick();
        assert_eq!(app.status.lock().unwrap().stamp, before + 1);
        assert_eq!(app.read_store()["mengen"]["prs"], json!([0, 151]));
    }

    #[test]
    fn free_issues() {
        let issue = |n: i64, info: bool| json!({"r": "a", "n": n, "info": info});
        let mut l = json!([
            issue(1, false),
            issue(2, false),
            issue(3, false),
            issue(4, false),
            issue(5, true),
            issue(30, false),
        ]);
        let assigned = json!([
            {"r": "a", "n": 2, "as": ["who"]}, {"r": "a", "n": 1, "as": []}, {"r": "b", "n": 1, "as": ["who"]},
        ]);

        let prs = json!({
            "b#7": {"r": "b", "t": "Fix #1", "i": [{"r": "a", "n": 3}]},
            "a#8": {"r": "a", "t": "Fix (#4)", "i": []},
        });
        mark_free(&mut l, &taken_issues(&assigned, &prs));
        let free: Vec<&Value> = items(&l)
            .iter()
            .filter(|i| i["frei"] == true)
            .map(|i| &i["n"])
            .collect();
        assert_eq!(free, [1, 30]);

        let prs = json!({
            "a#9": {"r": "a", "t": "cleanup #1 #2 Port b#4 fix", "i": []},
            "a#10": {"r": "a", "t": "Fixes #5, #6 and b#7", "i": []},
            "a#11": {"r": "a", "t": "Faster start (#149, #151)", "i": []},
            "a#12": {"r": "a", "t": "First half (part of #8)", "i": []},
            "a#13": {"r": "a", "t": "Print options (org/b#9)", "i": []},
        });
        let taken = taken_issues(&json!([]), &prs);
        assert_eq!(
            taken.into_iter().collect::<Vec<_>>(),
            ["a#149", "a#151", "a#5", "a#6"]
        );
    }
}
