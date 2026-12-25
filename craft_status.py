# craft_status.py, Version 2.0.0
"""Regeln aus „Craft Status“ für die PR-Karte / rules from "Craft Status" for the PR map.

Übertragen aus github.com/storytold/craft-repo-status-app (MIT laut Cargo.toml):
`assess.rs` (Stand eines PR), `coderabbit.rs` (Schwere) und `urgency.rs` (Dringlichkeit).
Nicht übernommen: Qualitätsnote, Downloads und die kostenpflichtigen Claude-Zusammenfassungen.
"""

import math
import re
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime

# shortcut: nur die 40 neuesten Gespräche je PR; seitenweise laden, falls ein älteres offenes den Stand verfälscht
PR_FELDER = """number title isDraft mergeable reviewDecision headRefOid repository{name}
latestOpinionatedReviews(first:10){nodes{state commit{oid}}}
reviewThreads(last:40){nodes{isResolved isOutdated comments(first:1){nodes{author{login __typename} body}}}}
commits(last:1){nodes{commit{statusCheckRollup{contexts(first:60){nodes{
...on CheckRun{name status conclusion} ...on StatusContext{context state}}}}}}}"""

Q_PRS = (
    """query($org:String!,$repo:String!,$nach:String){repository(owner:$org,name:$repo){
pullRequests(first:50,after:$nach,states:OPEN){pageInfo{hasNextPage endCursor} nodes{"""
    + PR_FELDER
    + "}}}}"
)
KOMMENTAR = "author{login __typename} createdAt url bodyText"
VERLAUF = f"""
fragment Verlauf on PullRequest{{number title createdAt repository{{name}} author{{login}}
comments(last:30){{nodes{{{KOMMENTAR}}}}} reviews(last:20){{nodes{{{KOMMENTAR} state}}}}
reviewThreads(last:40){{nodes{{isResolved isOutdated mit:comments(first:10){{nodes{{author{{login}}}}}}
letzter:comments(last:1){{nodes{{{KOMMENTAR}}}}}}}}}}}"""
SUCHE = """query($q:String!,$n:Int!){rateLimit{remaining}
treffer:search(query:$q,type:ISSUE,first:$n){issueCount nodes{"""
# Vier Abfragen statt einer: GitHub bricht nach etwa 10 s ab, und das trifft Leute mit vielen PRs.
# Gleiche Felder mit gleichen Argumenten legt GraphQL zusammen, darum doppelt genannt.
Q_EIGENE = (
    SUCHE
    + "...on PullRequest{"
    + PR_FELDER
    + """ ...Verlauf
commits(last:1){nodes{commit{committedDate author{user{login}}}}}}}}}"""
    + VERLAUF
)
Q_FREMDE = SUCHE + "...Verlauf}}}" + VERLAUF
Q_BETEILIGT = (
    SUCHE
    + f"""...on Issue{{number title createdAt repository{{name}} author{{login}}
comments(last:30){{nodes{{{KOMMENTAR}}}}}}}}}}}}}"""
)
Q_ISSUES = """query($org:String!,$repo:String!,$nach:String){repository(owner:$org,name:$repo){
releases(first:1,orderBy:{field:CREATED_AT,direction:DESC}){nodes{tagName}}
issues(first:100,after:$nach,states:OPEN){pageInfo{hasNextPage endCursor} nodes{
number title createdAt updatedAt authorAssociation author{login}
labels(first:20){nodes{name}} comments{totalCount} reactions{totalCount}}}}}"""

SCHWERE = {
    **dict.fromkeys(("critical", "blocker", "major", "high", "potential issue"), True),
    **dict.fromkeys(("minor", "medium", "refactor suggestion"), False),
    **dict.fromkeys(("trivial", "nitpick", "nit", "info", "low"), False),
}
FEHLER = {"FAILURE", "ERROR", "TIMED_OUT", "STARTUP_FAILURE", "ACTION_REQUIRED"}
LAEUFT = {"PENDING", "IN_PROGRESS", "QUEUED", "WAITING", "REQUESTED", "EXPECTED"}

KRITISCH = {
    "crash": "crash crashes crashed crashing segfault",
    "panic": "panic panics",
    "data loss": "data_loss lost_my lost_work",
    "corruption": "corrupt corrupted corrupts",
    "freeze": "freeze freezes frozen",
    "hang": "hang hangs unresponsive not_responding",
    "won't open": "won't_open wont_open can't_open cannot_open",
    "won't launch": "won't_launch wont_launch won't_start doesn't_start does_not_start "
    "fails_to_launch fails_to_start not_launching",
    "blank screen": "black_screen blank_screen white_screen",
    "security": "security vulnerability malware virus trojan",
}
KAPUTT = (
    "bug broken regression doesn't_work does_not_work not_working doesn't does_not don't fails "
    "failed failure error can't cannot unable wrong lost install installer slow lag glitch"
)
WUNSCH_LABELS = {"enhancement", "feature", "feature request", "question", "documentation", "docs"}
WUNSCH_ANFANG = (
    "[feature|feature request|feature:|request:|[request|suggestion|[suggestion|idea:|add |support "
    "|please add|fix(docs)|docs:|docs(|[docs|question|[question"
).split("|")
RAUS_LABELS = {"wontfix", "duplicate", "invalid", "not planned"}
INFO_LABELS = {"needs info", "needs-info", "need info", "needs more info"}


def ist_flag(text: str) -> bool:
    """CodeRabbit-Fund mit Schwere major oder critical; ohne erkennbaren Kopf zählt er als klein."""
    for zeile in text.splitlines():
        for teil in re.split(r"[·|]", re.sub(r"<[^>]*>|\*", "", zeile)):
            wort = re.sub(r"^[^\w&]+|[^\w&]+$", "", teil).lower()
            if wort in SCHWERE:
                return SCHWERE[wort]
    return False


def pr_stand(n: dict) -> dict:
    """Wahrheitstabelle aus Craft Status: Stand `k` und Gründe `w` als [Kürzel, Anzahl]."""
    rollup = n["commits"]["nodes"][0]["commit"]["statusCheckRollup"] if n["commits"]["nodes"] else None
    checks = {}
    for c in (rollup or {"contexts": {"nodes": []}})["contexts"]["nodes"]:
        name = c.get("name") or c.get("context") or ""
        checks[name] = c.get("conclusion") or c.get("status") or c.get("state") or "PENDING"
    hase = [checks.pop(k) for k in list(checks) if k.lower() == "coderabbit"]
    zaehlt = [s for s in checks.values() if s not in ("CANCELLED", "SKIPPED")]
    fehler = sum(s in FEHLER for s in zaehlt)
    laeuft = sum(s in LAEUFT for s in zaehlt)

    flags = gespraeche = 0
    for t in n["reviewThreads"]["nodes"]:
        erster = next(iter(t["comments"]["nodes"]), None)
        if t["isResolved"] or t["isOutdated"] or not erster or not erster["author"]:
            continue
        if erster["author"]["login"].lower().startswith("coderabbit"):
            flags += ist_flag(erster["body"])
        elif erster["author"].get("__typename") != "Bot":
            gespraeche += 1

    urteile = n["latestOpinionatedReviews"]["nodes"]
    abgelehnt = n["reviewDecision"] == "CHANGES_REQUESTED"
    frei = n["reviewDecision"] == "APPROVED" and any(
        r["state"] == "APPROVED" and (r["commit"] or {}).get("oid") == n["headRefOid"] for r in urteile
    )
    konflikt = n["mergeable"] == "CONFLICTING"
    probleme = [["ci", fehler], ["changes", int(abgelehnt)], ["flags", flags], ["talks", gespraeche]]
    probleme = [p for p in probleme if p[1]]
    warten = [
        ["cirun", laeuft],
        ["rabbit", int(any(s in LAEUFT for s in hase))],
        ["merge", int(n["mergeable"] == "UNKNOWN")],
    ]
    warten = [w for w in warten if w[1]]
    if n["isDraft"]:
        stand = "draft"
    elif probleme:
        stand = "work"
    elif konflikt:
        stand = "conflict"
    elif warten:
        stand = "checking"
    elif not zaehlt:
        stand = "noci"
    else:
        stand = "landable" if frei else "reviewable"
    return {"k": stand, "w": probleme + ([["conflict", 1]] if konflikt else []) + warten}


def dringlichkeit(i: dict, jetzt: datetime, tag: str | None) -> dict | None:
    """Punkte wie in `urgency.rs`; None, wenn ein Label das Issue als erledigt kennzeichnet."""
    labels = [x["name"].lower() for x in i["labels"]["nodes"]]
    if RAUS_LABELS.intersection(labels):
        return None
    titel = i["title"].lower()
    roh = f"{titel} {' '.join(labels)}".replace("\u2019", "'").replace("`", "'")
    text = f" {re.sub(r"[^\w']+|_", ' ', roh).strip()} "

    def nennt(woerter: str) -> bool:
        return any(f" {w.replace('_', ' ')} " in text for w in woerter.split())

    wunsch = bool(WUNSCH_LABELS.intersection(labels)) or titel.lstrip().startswith(tuple(WUNSCH_ANFANG))
    gruende = [k for k, woerter in KRITISCH.items() if nennt(woerter)]
    punkte = 40 if gruende else 15 if nennt(KAPUTT) else 0
    stufe = next(
        (
            s
            for x in labels
            if x.startswith("priority:")
            for s, namen in (("hoch+", ("critical", "p0")), ("hoch", ("high", "p1")), ("tief", ("low", "p3", "p4")))
            if x.removeprefix("priority:").strip() in namen
        ),
        None,
    )
    # Wer das Issue einsortiert hat, weiß mehr als ein Wort im Titel
    kritisch = stufe == "hoch+" or (stufe != "tief" and bool(gruende) and not wunsch)
    punkte += 15 * bool({"bug", "regression"}.intersection(labels))
    punkte += 6 * bool({"reliability", "file-compat", "performance"}.intersection(labels))
    punkte += {"hoch+": 25, "hoch": 10, "tief": -15}.get(stufe, 0)
    info = bool(INFO_LABELS.intersection(labels))
    punkte -= 15 * info + 25 * wunsch
    punkte += 10 * (i["authorAssociation"] in ("NONE", "FIRST_TIMER", "FIRST_TIME_CONTRIBUTOR"))
    echo = 3 * i["reactions"]["totalCount"] + 2 * i["comments"]["totalCount"]
    punkte += min(40.0, 10 * math.log1p(echo))
    if m := re.match(r"[vV]*(\d+)[.-](\d+)(?=[.-]|$)", tag or ""):
        punkte += 10 * bool(re.search(rf"(?<!\d){m[1]}\.{m[2]}(?:0(?!\d)|(?!\d))", titel))
    stunden = (jetzt - datetime.fromisoformat(i["createdAt"])).total_seconds() / 3600
    punkte += 8 if stunden < 24 else 4 if stunden < 72 else 0
    punkte -= 5 * ((jetzt - datetime.fromisoformat(i["updatedAt"])).days >= 30)
    return {"p": round(max(0.0, punkte)), "krit": kritisch, "g": gruende, "info": info}


def lade_prs(gh: Callable, org: str, repo: str) -> dict[str, dict]:
    aus, nach = {}, None
    while True:
        s = gh(Q_PRS, org=org, repo=repo, nach=nach)["repository"]["pullRequests"]
        aus |= {f"{repo}#{n['number']}": pr_stand(n) for n in s["nodes"] if n}
        if not s["pageInfo"]["hasNextPage"]:
            return aus
        nach = s["pageInfo"]["endCursor"]


def handlung(n: dict, ich: str, art: str = "issue", stand: dict | None = None, bitte: bool = False) -> dict | None:
    """Was bei einem PR oder Issue seit dem letzten eigenen Schritt neu ist.

    `art`: `eigen` (mein PR, mit `stand`), `fremd` (PR anderer) oder `issue`; `bitte`: Review erbeten.
    `todo` heißt: ich bin am Zug. Offene Gespräche zählen nur mit fremdem, menschlichem letztem Wort.
    """

    def von(k: dict) -> str:
        return (k["author"] or {"login": "ghost"})["login"]

    def bot(k: dict) -> bool:
        return (k["author"] or {}).get("__typename") == "Bot"

    faeden = [
        f["letzter"]["nodes"][0]
        for f in (n["reviewThreads"]["nodes"] if art != "issue" else [])
        if not f["isResolved"]
        and not f["isOutdated"]
        and f["letzter"]["nodes"]
        # Bei PRs anderer gehen mich nur Gespräche an, in denen ich mitrede
        and (art == "eigen" or any(von(k) == ich for k in f["mit"]["nodes"]))
    ]
    # Reviews ohne Text sind nur der Umschlag für Gespräche; ihr Urteil steckt schon im Stand
    beitraege = n["comments"]["nodes"] + ([r for r in n["reviews"]["nodes"] if r["bodyText"]] if art != "issue" else [])
    zeiten = [n["createdAt"], *(k["createdAt"] for k in [*beitraege, *faeden] if von(k) == ich)]
    if art == "eigen" and n["commits"]["nodes"]:
        commit = n["commits"]["nodes"][0]["commit"]
        # Ein „Update branch“ durch andere ist keine Antwort von mir
        if ((commit["author"] or {}).get("user") or {"login": ich})["login"] == ich:
            zeiten.append(commit["committedDate"])
    zuletzt = max(zeiten)
    neu = [k for k in beitraege if von(k) != ich and not bot(k) and k["createdAt"] > zuletzt]
    antwort = [k for k in faeden if von(k) != ich and not bot(k)]
    # CodeRabbit steckt nach Schwere schon in `flags`
    hinweise = [k for k in faeden if art == "eigen" and bot(k) and not von(k).lower().startswith("coderabbit")]

    gruende = [["review", 1]] if bitte else []
    gruende += [w for w in (stand["w"] if stand else []) if w[0] in ("ci", "changes", "flags", "conflict")]
    gruende += [
        [k, len(liste)] for k, liste in (("reply", antwort), ("botnotes", hinweise), ("comments", neu)) if liste
    ]
    if not gruende:
        return None
    gemeint = [k for k in neu if f"@{ich}".lower() in k["bodyText"].lower()]
    # Gezeigt wird der Kommentar, wegen dem ich gemeint bin, nicht bloß der neueste
    letzter = max(gemeint or [*neu, *antwort], key=lambda k: k["createdAt"], default=None)
    return {
        "r": n["repository"]["name"],
        "n": n["number"],
        "t": n["title"],
        "pr": art != "issue",
        "a": von(n),
        "w": gruende,
        "todo": bool(gemeint) or any(w[0] not in ("comments", "botnotes") for w in gruende),
        "kopf": n["headRefOid"][:12] if art == "eigen" else "",
        "u": max((k["createdAt"] for k in [*neu, *antwort]), default=""),
        "l": letzter
        and {
            "a": von(letzter),
            "u": letzter["createdAt"],
            "url": letzter["url"],
            "x": " ".join(letzter["bodyText"].split())[:240],
        },
    }


def lade_meine(gh: Callable, org: str, ich: str) -> dict:
    """Stand der eigenen PRs, offene Punkte und der Rest des GitHub-Kontingents."""
    # shortcut: je Suche nur die zuletzt geänderten (20 eigene, 20 fremde PRs, 100 Issues), mehr macht jeden Abruf teurer
    offen = f"org:{org} is:open sort:updated-desc"
    suchen = {
        "prs": (Q_EIGENE, f"{offen} is:pr author:{ich}", 20),
        "fremd": (Q_FREMDE, f"{offen} is:pr involves:{ich} -author:{ich}", 20),
        "bitte": (Q_FREMDE, f"{offen} is:pr review-requested:{ich}", 10),
        "issues": (Q_BETEILIGT, f"{offen} is:issue involves:{ich}", 100),
    }
    with ThreadPoolExecutor(4) as pool:
        laufend = {k: pool.submit(gh, frage, q=q, n=n) for k, (frage, q, n) in suchen.items()}
        antworten = {k: f.result() for k, f in laufend.items()}
    d = {k: a["treffer"] for k, a in antworten.items()}
    prs = [(n, pr_stand(n)) for n in d["prs"]["nodes"] if n]
    punkte = [handlung(n, ich, "eigen", s) for n, s in prs]
    bitte = {n["title"] + str(n["number"]): n for n in d["bitte"]["nodes"] if n}
    fremd = bitte | {n["title"] + str(n["number"]): n for n in d["fremd"]["nodes"] if n}
    punkte += [handlung(n, ich, "fremd", bitte=k in bitte) for k, n in fremd.items()]
    punkte += [handlung(n, ich) for n in d["issues"]["nodes"] if n]
    punkte = sorted((p for p in punkte if p), key=lambda p: p["u"], reverse=True)
    return {
        "prs": {f"{n['repository']['name']}#{n['number']}": s for n, s in prs},
        "punkte": sorted(punkte, key=lambda p: not p["todo"]),
        # Geladen und vorhanden: die Seite sagt, wenn die Suche nicht alles zeigt
        "mengen": {k: [len(d[k]["nodes"]), d[k]["issueCount"]] for k in d},
        "rest": min(a["rateLimit"]["remaining"] for a in antworten.values()),
    }


def lade_issues(gh: Callable, org: str, repo: str, behalten: int = 20) -> dict:
    """Die dringendsten offenen Issues eines Repos und die Zahl der kritischen."""
    alle, nach, jetzt = [], None, datetime.now(UTC)
    while True:
        r = gh(Q_ISSUES, org=org, repo=repo, nach=nach)["repository"]
        tag = next((x["tagName"] for x in r["releases"]["nodes"]), None)
        for i in r["issues"]["nodes"]:
            if i and (wert := dringlichkeit(i, jetzt, tag)):
                kopf = {"r": repo, "n": i["number"], "t": i["title"], "u": i["updatedAt"]}
                alle.append({**kopf, "a": (i["author"] or {"login": "ghost"})["login"], **wert})
        if not r["issues"]["pageInfo"]["hasNextPage"]:
            break
        nach = r["issues"]["pageInfo"]["endCursor"]
    alle.sort(key=lambda x: (-x["p"], -x["n"]))
    return {"liste": [x for x in alle[:behalten] if x["p"]], "krit": sum(x["krit"] for x in alle)}
