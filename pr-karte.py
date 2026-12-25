# pr-karte.py, Version 2.2.1
# /// script
# requires-python = ">=3.12"
# dependencies = []
# ///
"""pr-karte 2.2.1: lokale Karte der offenen PRs der Craft-Apps / local map of the Craft apps' open PRs.

Aufruf / usage: python pr-karte.py [--neu] [--nur-laden] [--kein-browser]
Liest nur: GitHub über das angemeldete `gh`, den SoundCraft-Plan direkt von HUB.
Read-only: GitHub through the signed-in `gh`, the SoundCraft plan straight from HUB.
"""

import argparse
import html
import json
import logging
import os
import re
import subprocess
import sys
import threading
import time
import urllib.request
import webbrowser
from collections import Counter
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from logging.handlers import RotatingFileHandler
from pathlib import Path

import craft_status

VERSION = "2.2.1"
ORG = "storytold"
PORT = 47835
HIER = Path(__file__).resolve().parent
DATEN = HIER / "daten" / "karte.json"
EINSTELLUNGEN = HIER / "daten" / "einstellungen.json"
LOG = HIER / "pr-karte.log"
# So oft wird ein Repo ganz neu geladen: Änderungen allein verpassen zum Beispiel verlorene Schreibrechte.
VOLL_NACH = timedelta(days=1)
# Craft Status kostet je Projekt etwa so viele der 5000 GitHub-Punkte pro Stunde. Teure Projekte
# (ab CRAFT_KLEIN) kommen deshalb seltener dran, im Schnitt mit CRAFT_JE_STUNDE Punkten.
CRAFT_KLEIN = 400
CRAFT_JE_STUNDE = 700
CRAFT_RESERVE = 1000

PR_FELDER = """number title state isDraft createdAt updatedAt repository{name}
author{login __typename}
latestOpinionatedReviews(first:10,writersOnly:true){nodes{state author{login}}}
closingIssuesReferences(first:5){nodes{number title state repository{name}}}"""

Q_REPOS = """query($org:String!,$nach:String){viewer{login} rateLimit{remaining} organization(login:$org){
repositories(first:100,after:$nach,isArchived:false,privacy:PUBLIC){pageInfo{hasNextPage endCursor}
nodes{name description pullRequests(states:OPEN){totalCount} issues(states:OPEN){totalCount}}}}}"""

Q_PRS = (
    """query($org:String!,$repo:String!,$nach:String,$st:[PullRequestState!]){
repository(owner:$org,name:$repo){pullRequests(first:100,after:$nach,states:$st,
orderBy:{field:UPDATED_AT,direction:DESC}){pageInfo{hasNextPage endCursor}
nodes{"""
    + PR_FELDER
    + "}}}}"
)

Q_SUCHE = (
    """query($q:String!,$nach:String){search(query:$q,type:ISSUE,first:100,after:$nach){
pageInfo{hasNextPage endCursor} nodes{
...on PullRequest{"""
    + PR_FELDER
    + """}
...on Issue{number title updatedAt repository{name} author{login}
assignees(first:5){nodes{login}}
timelineItems(last:50,itemTypes:[CROSS_REFERENCED_EVENT]){nodes{...on CrossReferencedEvent{
source{...on PullRequest{number state repository{name owner{login}}}}}}}}}}}"""
)

# Eigene Abfrage statt Feld in Q_PRS: dort dauerte eine Seite gemessen 3 bis 4 s statt 1 s, und das für jedes Repo.
Q_DATEIEN = """query($org:String!,$repo:String!,$nach:String){repository(owner:$org,name:$repo){
pullRequests(first:100,after:$nach,states:OPEN){pageInfo{hasNextPage endCursor}
nodes{number files(first:100){nodes{path}}}}}}"""
# Eine Datei in mehr offenen PRs zeigt keinen Nachbarn. Gemessen an 2600 PRs: darüber liegen Cargo.lock, CHANGELOG.md,
# README.md und Sammeldateien wie lib.rs. Ein Anteil taugt nicht: README.md hat 4 %, Quelldateien haben bis 32 %.
RAUSCH_AB = 20

Q_GEMERGT = """query($org:String!,$repo:String!,$nach:String){repository(owner:$org,name:$repo){
pullRequests(first:100,after:$nach,states:MERGED,orderBy:{field:UPDATED_AT,direction:DESC}){
pageInfo{hasNextPage endCursor} nodes{number title mergedAt updatedAt author{login __typename}
closingIssuesReferences(first:5){nodes{number title state repository{name}}}}}}}"""
GEMERGT_TAGE = 14

# Öffentlicher Phase-1-Plan von s0lidr0ck: liefert die Pakete, der Stand kommt von GitHub.
HUB = "https://soundcraft-hub.vercel.app"
HUB_SCHRITTE = (
    "stability",
    "recording",
    "plugins",
    "session-exchange",
    "workflow",
    "big-sessions",
    "midi-hardware",
    "ara",
)
ZIELLINIEN = 7931032584  # Kommentar in soundcraft#2497
FEHLERLISTE = 2866  # Issue mit den offenen Fehlern in fertigen Funktionen

Q_SC = """query($org:String!,$fehler:Int!){repository(owner:$org,name:"soundcraft"){
kurz:object(expression:"HEAD:ROADMAP.md"){...on Blob{text}}
lang:object(expression:"HEAD:docs/roadmap.md"){...on Blob{text}}
issue(number:2497){comments(first:100){nodes{databaseId body}}}
fehler:issue(number:$fehler){body}}}"""
Q_ROADMAP = """query($org:String!,$repo:String!){repository(owner:$org,name:$repo){
kurz:object(expression:"HEAD:ROADMAP.md"){...on Blob{text}}}}"""

log = logging.getLogger("pr-karte")
status = {
    "laeuft": False,
    "fertig": 0,
    "gesamt": 0,
    "fehler": [],
    "version": VERSION,
    # Beginnt je Start höher, damit ein alter Tab die neuen Daten bemerkt
    "stempel": int(time.time()),
    "geprueft": None,
    "hilfe": None,
}
# Selbst aktualisieren, solange eine Seite offen ist: kleine Abfrage oft, alles selten.
KURZ_ALLE = 120
SPARSAM_ALLE = 600  # statt KURZ_ALLE, solange das Kontingent knapp ist
VOLL_ALLE = 1800
SEITE_WEG = 180
REST_MINDESTENS = 1500  # darunter kein voller Abruf, das Kontingent teilen sich alle gh-Nutzer
takt = {"seite": 0.0, "kurz": 0.0, "voll": 0.0, "rest": 5000}
# Alle Abrufe laufen nacheinander im Dauerlauf; ein Klick weckt ihn nur.
anstoss = threading.Event()
ich = {"login": ""}
# Windows kann eine Datei nicht ersetzen, während ein anderer Faden sie liest
dateien = threading.Lock()


class GhFehlt(Exception):
    """gh ist nicht installiert oder nicht angemeldet; die Seite erklärt den nächsten Schritt."""


def gh(query: str, teilweise: bool = False, **variablen) -> dict:
    """GraphQL über gh; drei Versuche, weil GitHub bei großen Seiten oft 502 meldet.

    `teilweise`: einzelne tote Nummern sind erlaubt, der Rest der Antwort zählt.
    """
    koerper = json.dumps({"query": query, "variables": variablen})
    for versuch in range(3):
        try:
            r = subprocess.run(  # noqa: S603
                ["gh", "api", "graphql", "--input", "-"],  # noqa: S607
                input=koerper,
                capture_output=True,
                encoding="utf-8",
                timeout=90,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            if r.returncode == 0:
                return json.loads(r.stdout)["data"]
            if teilweise and r.stdout.startswith("{"):
                daten = json.loads(r.stdout).get("data")
                if daten:
                    return daten
            fehler = r.stderr.strip()[:300]
            if "gh auth login" in fehler or "Bad credentials" in fehler:
                raise GhFehlt("gh-login")
            if "rate limit" in fehler.lower():
                # Weitere Versuche kosten nur; faellig() wartet, bis wieder genug da ist
                takt["rest"] = 0
                status["hilfe"] = "limit"
                break
        except subprocess.TimeoutExpired:
            fehler = "timeout"
        except FileNotFoundError:
            raise GhFehlt("gh-fehlt") from None
        if versuch < 2:
            time.sleep(3 * (versuch + 1))
    raise RuntimeError(fehler)


def suche(q: str) -> list[dict]:
    # shortcut: GitHub-Suche liefert höchstens 1000 Treffer, reicht bis ~5x heutiger Stand
    treffer, nach = [], None
    while True:
        s = gh(Q_SUCHE, q=q, nach=nach)["search"]
        treffer += [n for n in s["nodes"] if n]
        if not s["pageInfo"]["hasNextPage"]:
            return treffer
        nach = s["pageInfo"]["endCursor"]


def bewertung(n: dict) -> str:
    """Stand eines PR. Eine offene Änderungsbitte wiegt mehr als eine Freigabe."""
    if n["state"] != "OPEN":
        return n["state"].lower()
    if n["isDraft"]:
        return "draft"
    urteile = {r["state"] for r in n["latestOpinionatedReviews"]["nodes"]}
    if "CHANGES_REQUESTED" in urteile:
        return "changes"
    return "approved" if "APPROVED" in urteile else "waiting"


def pr_kurz(n: dict) -> dict:
    autor = n["author"] or {"login": "ghost", "__typename": "User"}
    return {
        "r": n["repository"]["name"],
        "n": n["number"],
        "t": n["title"],
        "s": bewertung(n),
        "c": n["createdAt"],
        "u": n["updatedAt"],
        "a": autor["login"],
        "bot": autor["__typename"] == "Bot",
        "rev": [r["author"]["login"] for r in n["latestOpinionatedReviews"]["nodes"] if r["author"]],
        "i": issues_kurz(n),
    }


def issues_kurz(n: dict) -> list[dict]:
    """Issues, die ein PR schließt."""
    return [
        {"r": i["repository"]["name"], "n": i["number"], "t": i["title"], "offen": i["state"] == "OPEN"}
        for i in n["closingIssuesReferences"]["nodes"]
        if i
    ]


def lade_repo(repo: str, seit: str | None) -> list[dict]:
    """Voll: alle offenen PRs. Mit `seit`: alles, was sich danach geändert hat."""
    prs, nach = [], None
    while True:
        antwort = gh(Q_PRS, org=ORG, repo=repo, nach=nach, st=None if seit else ["OPEN"])
        seite = antwort["repository"]["pullRequests"]
        neu = [n for n in seite["nodes"] if n and (not seit or n["updatedAt"] >= seit)]
        prs += [pr_kurz(n) for n in neu]
        if len(neu) < len(seite["nodes"]) or not seite["pageInfo"]["hasNextPage"]:
            return prs
        nach = seite["pageInfo"]["endCursor"]


def mische(bestand: dict, repo: str, neu: list[dict], voll: bool) -> dict:
    """Neue PRs eines Repos in den Bestand übernehmen; geschlossene fallen heraus."""
    if voll:
        bestand = {k: p for k, p in bestand.items() if p["r"] != repo}
    else:
        bestand = dict(bestand)
    for p in neu:
        schluessel = f"{p['r']}#{p['n']}"
        if p["s"] in ("merged", "closed"):
            bestand.pop(schluessel, None)
        else:
            bestand[schluessel] = p
    return bestand


def lade_dateien(repo: str) -> dict[str, set[str]]:
    """Geänderte Dateien je offenem PR eines Repos."""
    # shortcut: nur die ersten 100 Dateien je PR (gemessen hat 1 % der PRs mehr), sonst eine Abfrage je großem PR
    aus, nach = {}, None
    while True:
        seite = gh(Q_DATEIEN, org=ORG, repo=repo, nach=nach)["repository"]["pullRequests"]
        for n in seite["nodes"]:
            if n:
                aus[f"{repo}#{n['number']}"] = {f["path"] for f in (n["files"] or {"nodes": []})["nodes"] if f}
        if not seite["pageInfo"]["hasNextPage"]:
            return aus
        nach = seite["pageInfo"]["endCursor"]


def finde_nachbarn(dateien: dict[str, set[str]], meine: set[str], fremd: set[str]) -> dict[str, list[dict]]:
    """Je eigenem PR die PRs aus `fremd` mit gemeinsamen Dateien; `dateien` gehört zu einem Repo."""
    zahl = Counter(f for pfade in dateien.values() for f in pfade)
    aus = {}
    for mein in meine & dateien.keys():
        eigene = {f for f in dateien[mein] if zahl[f] <= RAUSCH_AB}
        treffer = [(sorted(eigene & dateien[k]), k) for k in fremd & dateien.keys()]
        # Bei gleich vielen Dateien der neuere PR zuerst
        treffer.sort(key=lambda t: (-len(t[0]), -int(t[1].split("#")[1])))
        if nah := [{"id": k, "n": len(g), "dateien": g[:5]} for g, k in treffer[:10] if g]:
            aus[mein] = nah
    return aus


def lade_nachbarn(meine: list[dict], prs: dict[str, dict], dabei: set[str]) -> dict[str, list[dict]]:
    """Offene PRs anderer, die dieselben Dateien ändern wie meine offenen; fragt nur deren Repos ab."""
    offen = {f"{p['r']}#{p['n']}" for p in meine if p["s"] not in ("merged", "closed") and p["r"] in dabei}
    fremd = {k for k, p in prs.items() if p["a"] != ich["login"]}
    aus = {}
    with ThreadPoolExecutor(4) as pool:
        for dateien in pool.map(lade_dateien, sorted({k.split("#")[0] for k in offen})):
            aus |= finde_nachbarn(dateien, offen, fremd)
    return aus


def lade_gemergt(repo: str, ab: str) -> list[dict]:
    """Gemergte PRs eines Repos, geändert seit `ab`. Seitenweise, weil die Suche nach 1000 Treffern endet."""
    prs, nach = [], None
    while True:
        seite = gh(Q_GEMERGT, org=ORG, repo=repo, nach=nach)["repository"]["pullRequests"]
        neu = [n for n in seite["nodes"] if n and n["updatedAt"] >= ab]
        for n in neu:
            autor = n["author"] or {"login": "ghost", "__typename": "User"}
            kopf = {"r": repo, "n": n["number"], "t": n["title"], "a": autor["login"]}
            prs.append({**kopf, "bot": autor["__typename"] == "Bot", "m": n["mergedAt"], "i": issues_kurz(n)})
        if len(neu) < len(seite["nodes"]) or not seite["pageInfo"]["hasNextPage"]:
            return prs
        nach = seite["pageInfo"]["endCursor"]


def sammle_gemergt(alt: list[dict], stand: dict[str, str], repos: list[str], start: datetime) -> list[dict]:
    """Gemergte PRs der letzten GEMERGT_TAGE Tage, neueste zuerst. Repos mit `stand` laden nur das Neue nach."""
    iso = "%Y-%m-%dT%H:%M:%SZ"
    grenze = (start - timedelta(days=GEMERGT_TAGE)).strftime(iso)
    # Fünf Minuten Überlappung, falls die Uhr dieses Rechners vorgeht
    seit = {n: (datetime.fromisoformat(z) - timedelta(minutes=5)).strftime(iso) for n, z in stand.items()}
    prs = {f"{p['r']}#{p['n']}": p for p in alt}
    with ThreadPoolExecutor(4) as pool:
        for neu in pool.map(lade_gemergt, repos, [max(grenze, seit.get(n, grenze)) for n in repos]):
            prs |= {f"{p['r']}#{p['n']}": p for p in neu}
    return sorted((p for p in prs.values() if p["m"] >= grenze), key=lambda p: p["m"], reverse=True)


def erwaehnt(i: dict) -> list[str]:
    """Offene PRs der Organisation, die ein Issue nennen, ohne es zwingend zu schließen."""
    quellen = [e.get("source") or {} for e in i["timelineItems"]["nodes"] if e]
    return sorted(
        {
            f"{q['repository']['name']}#{q['number']}"
            for q in quellen
            if q.get("state") == "OPEN" and q["repository"]["owner"]["login"] == ORG
        }
    )


def sammle_issues(gruende: dict[str, list[dict]], meine: list[dict]) -> list[dict]:
    """Issues zusammenführen: `why` nennt, warum sie mich angehen (leer = nur vergeben)."""
    issues: dict[str, dict] = {}

    def eintrag(r: str, n: int, t: str) -> dict:
        leer = {"r": r, "n": n, "t": t, "u": None, "a": None, "as": [], "why": [], "x": []}
        return issues.setdefault(f"{r}#{n}", leer)

    for grund, treffer in gruende.items():
        for i in treffer:
            e = eintrag(i["repository"]["name"], i["number"], i["title"])
            e["u"] = i["updatedAt"]
            e["a"] = (i["author"] or {}).get("login")
            e["as"] = [x["login"] for x in i["assignees"]["nodes"]]
            e["x"] = erwaehnt(i)
            if grund:
                e["why"].append(grund)
    for p in meine:
        for i in p["i"]:
            if i["offen"]:
                e = eintrag(i["r"], i["n"], i["t"])
                if "pr" not in e["why"]:
                    e["why"].append("pr")
    return list(issues.values())


def klartext(s: str) -> str:
    """HTML- oder Markdown-Schnipsel zu reinem Text."""
    s = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", re.sub(r"<[^>]+>", "", s))
    return re.sub(r"\s+", " ", html.unescape(s).replace("**", "").replace("`", "")).strip()


def lies_hub_seite(seite: str) -> list[dict]:
    """Arbeitspakete einer Schritt-Seite des Hubs."""
    seite = seite.replace("<!-- -->", "")
    muster = r'<li><span class="code">([\d.]+)</span><a class="title" href="(/[^"]+)">(.*?)</a>(.*?)</li>'
    pakete = []
    for nr, pfad, titel, rest in re.findall(muster, seite, re.S):
        groesse = re.search(r"Size ([^<]+)<", rest)
        text = re.search(r"<div>(.*?)</div>", rest, re.S)
        refs = re.findall(rf"github\.com/{ORG}/([\w.-]+)/(?:issues|pull)/(\d+)", rest)
        pakete.append(
            {
                "nr": nr,
                "t": klartext(titel),
                "text": klartext(text[1]) if text else "",
                "url": HUB + pfad,
                "g": klartext(groesse[1]) if groesse else "",
                "hand": "In hand" in rest,
                "refs": sorted({f"{r}#{n}" for r, n in refs}),
            }
        )
    return pakete


def lade_hub(schritt: str) -> list[dict]:
    anfrage = urllib.request.Request(  # noqa: S310
        f"{HUB}/plan/{schritt}", headers={"User-Agent": "pr-karte"}
    )
    with urllib.request.urlopen(anfrage, timeout=20) as r:  # noqa: S310
        pakete = lies_hub_seite(r.read(3_000_000).decode("utf-8", "replace"))
    if not pakete:
        raise ValueError(f"keine Pakete auf /plan/{schritt}")
    return pakete


def lade_refs(refs: set[str]) -> dict[str, dict]:
    """Zustand der verknüpften Issues und PRs, 80 je Abfrage."""
    alle, aus = sorted(refs), {}
    for ab in range(0, len(alle), 80):
        teil = alle[ab : ab + 80]
        felder = "".join(
            f'x{i}:repository(owner:"{ORG}",name:"{r.split("#")[0]}")'
            f"{{e:issueOrPullRequest(number:{r.split('#')[1]}){{__typename "
            "...on Issue{title state stateReason assignees(first:3){totalCount}} ...on PullRequest{title state author{login}}}}"
            for i, r in enumerate(teil)
        )
        antwort = gh("{" + felder + "}", teilweise=True)
        for i, r in enumerate(teil):
            e = (antwort.get(f"x{i}") or {}).get("e")
            if e:
                aus[r] = {
                    "pr": e["__typename"] == "PullRequest",
                    "s": e["state"],
                    "t": e["title"],
                    "gut": e.get("stateReason") == "COMPLETED" or e["state"] == "MERGED",
                    "a": (e.get("author") or {}).get("login"),
                    "vergeben": bool((e.get("assignees") or {}).get("totalCount")),
                }
    return aus


def bewerte_paket(p: dict, refs: dict[str, dict], prs: list[dict]) -> dict:
    """Stand eines Pakets aus GitHub: erledigt, Arbeit oder offen.

    Erledigt heißt: verknüpft ist etwas Abgeschlossenes und nichts Offenes mehr.
    """
    bekannt = {r: refs[r] for r in p["refs"] if r in refs}
    issues = {r for r, e in bekannt.items() if not e["pr"]}
    dazu = {f"{x['r']}#{x['n']}": x for x in prs if any(f"{i['r']}#{i['n']}" in issues for i in x["i"])}
    offene_prs = {r for r, e in bekannt.items() if e["pr"] and e["s"] == "OPEN"}
    offene_prs |= {r for r, x in dazu.items() if x["s"] not in ("merged", "closed")}
    gemergt = {r for r, e in bekannt.items() if e["pr"] and e["s"] == "MERGED"}
    gemergt |= {r for r, x in dazu.items() if x["s"] == "merged"}
    offen = offene_prs or any(bekannt[r]["s"] == "OPEN" for r in issues)
    if not offen and any(e["gut"] for e in bekannt.values()):
        stand = "done"
    elif offene_prs or gemergt or (p["hand"] and not bekannt):
        stand = "doing"
    else:
        stand = "open"
    autoren = {r: e["a"] for r, e in bekannt.items() if e["pr"]}
    autoren |= {r: x["a"] for r, x in dazu.items()}
    return {
        **{k: p[k] for k in ("nr", "t", "text", "url", "g")},
        "s": stand,
        # Offenes zuerst, Issues vor PRs: das erste Issue ist das Ziel des Titels
        "links": sorted(
            ({"id": r, "t": e["t"], "pr": e["pr"], "s": e["s"].lower()} for r, e in bekannt.items()),
            key=lambda x: (x["pr"], x["s"] != "open"),
        ),
        "prs": [{"id": r, "a": autoren[r]} for r in sorted(offene_prs)],
        "mein": any(autoren[r] == ich["login"] for r in offene_prs | gemergt),
        # Frei: Es gibt ein offenes Issue, und niemand arbeitet erkennbar daran
        "frei": not p["hand"]
        and not offene_prs
        and any(bekannt[r]["s"] == "OPEN" for r in issues)
        and not any(bekannt[r].get("vergeben") for r in issues),
    }


def lies_ziellinien(text: str) -> dict[int, dict]:
    """Prüfpunkte je Schritt aus s0lidr0cks Kommentar."""
    schritte: dict[int, dict] = {}
    jetzt = None
    for zeile in text.splitlines():
        if m := re.match(r"### (\d+)\. (.+)", zeile):
            jetzt = schritte.setdefault(int(m[1]), {"t": klartext(m[2]), "pruef": []})
        elif jetzt and (m := re.match(r"\s*- \[([ xX])\] (.+)", zeile)):
            jetzt["pruef"].append({"t": klartext(m[2]), "ok": m[1] != " "})
    return schritte


def lies_danach(kurz: str, lang: str) -> dict:
    """Alpha, Beta und volle Parität mit den Schätzungen aus den Roadmap-Dateien."""
    stunden = dict(re.findall(r"\| Remaining to (alpha|beta|full parity) \| \*\*~?([\d,–-]+)", kurz))
    tor = lang.partition("## Alpha gate")[2].partition("**Result")[0]
    zeilen = re.findall(r"^\| (.+?) \| \**(yes|no|partial|unverified)\b", tor, re.M)
    bereit = re.search(r"Ready for real work\*{0,2} \| \*\*~?(\d+) ?%", kurz)
    beta = re.search(r"Beta needs ~?(\d+) ?% ready", lang)
    datum = re.search(r"Last updated:\*\* (\d{4}-\d\d-\d\d)", kurz)
    return {
        "stunden": stunden,
        "tor": [{"t": klartext(a), "s": b} for a, b in zeilen],
        "bereit": int(bereit[1]) if bereit else None,
        "beta": int(beta[1]) if beta else None,
        "datum": datum[1] if datum else None,
    }


def lies_meilensteine(text: str) -> dict:
    """LoopCraft: Tabelle M0 bis M15. Nur ein „Done“ am Anfang zählt als erledigt."""
    schritte = []
    for nr, titel, stand in re.findall(r"^\| (M\d+) \| (.+?) \| (.+?) \|\s*$", text, re.M):
        stand = klartext(stand)
        schritte.append(
            {
                "nr": nr,
                "t": klartext(titel),
                "text": stand[:600] + ("…" if len(stand) > 600 else ""),
                "s": "done" if stand.startswith("Done") else "doing",
            }
        )
    gesamt = re.search(r"Overall: roughly (\d+)%", text)
    return {"schritte": schritte, "bereit": int(gesamt[1]) if gesamt else None}


def lies_kennzahlen(text: str) -> dict:
    """Die gemeinsamen Tabellen der Craft-Roadmaps: „Headline numbers“ und „By dimension“."""

    def zeilen(kopf: str) -> list[list[str]]:
        teil = re.search(rf"^## {kopf}[^\n]*\n(.*?)(?=^#{{2,}} |\Z)", text, re.M | re.S)
        tabelle = re.findall(r"^\|(.+)\|\s*$", teil[1], re.M) if teil else []
        return [[klartext(z) for z in re.split(r"(?<!\\)\|", t)] for t in tabelle]

    def prozent(s: str) -> float | None:
        m = re.search(r"(\d+(?:\.\d+)?) ?%", s)
        return min(100.0, float(m[1])) if m else None

    spanne = r"\d[\d,]*(?: ?[–-] ?\d[\d,]*)?"
    zahlen, stunden, wiederholt = [], {}, False
    for name, wert, *_ in (z for z in zeilen("Headline numbers") if len(z) > 1):
        if name.lower() == "audience":
            # Zweite Tabelle: dieselben Zielgruppen noch einmal, nur mit Stunden
            wiederholt = any("ready for real work" in z["t"].lower() for z in zahlen)
        elif m := re.fullmatch(r"(?:remaining )?to (alpha|beta|full parity)", name, re.I):
            if h := re.search(spanne, wert):
                stunden[m[1].lower()] = h[0]
        elif not wiederholt and (p := prozent(wert)) is not None and re.match(r"(?!remaining )[a-z]", name, re.I):
            zahlen.append({"t": name[:140], "p": p, "x": wert[:200]})
    bereiche = []
    for name, wert, *rest in (z for z in zeilen("By dimension") if len(z) > 1):
        p = prozent(wert)
        if p is not None:
            h = next((m[0] for z in rest if "%" not in z and (m := re.search(rf"^~?({spanne})", z))), None)
            bereiche.append({"t": name[:140], "p": p, "h": h and h.lstrip("~")})
    bereit = next((z["p"] for z in zahlen if "ready for real work" in z["t"].lower()), None)
    return {"zahlen": zahlen, "bereiche": bereiche, "stunden": stunden, "bereit": bereit}


def lies_fehlerliste(text: str) -> list[dict]:
    """Zeilen der Tabellen in der Fehlerliste. Nur Tabellen unter „Looks fixed“ haben keine Schwere."""
    aus, behoben = [], False
    for zeile in text.splitlines():
        if zeile.startswith("## "):
            behoben = zeile.startswith("## Looks fixed")
        zellen = [z.strip() for z in zeile.strip().strip("|").split("|")]
        nummern = re.findall(r"#(\d+)", zellen[0])
        if not zeile.startswith("| #") or len(zellen) != (2 if behoben else 4):
            continue
        for n in nummern:
            aus.append(
                {
                    "n": int(n),
                    "t": "" if behoben else klartext(zellen[1]),
                    "grad": "" if behoben else zellen[2],
                    "text": zellen[-1],
                    "behoben": behoben,
                    # Ohne Verweise auf andere Repos (storytold/winit#56)
                    "nennt": [int(x) for x in re.findall(r"(?<![\w/])#(\d+)", zellen[-1])],
                }
            )
    return aus


NIMMT = re.compile(
    r"\bI(?:'ll| will|'d like to|'m| am) (?:take|taking|work|working|pick|picking|do this)\b"
    r"|(?:^|[.!\n] ?)(?:taking|working on|picking up|claiming) (?:this|it|the)\b",
    re.I,
)
GIBT_AB = re.compile(r"withdraw|letting (?:this|it)\b.{0,12}\bgo\b|no longer working|not working on", re.I)


def meldet_sich(kommentare: list[dict]) -> dict | None:
    """Wer zuletzt schrieb, dass er den Fehler übernimmt, und es nicht zurücknahm. Ein Hinweis, kein Beweis."""
    offen: dict[str, dict] = {}
    for k in kommentare:
        wer = k["author"] or {}
        if wer.get("__typename") != "User":
            continue
        text = "\n".join(z for z in k["body"].replace("’", "'").splitlines() if not z.startswith(">"))
        if GIBT_AB.search(text):
            offen.pop(wer["login"], None)
        elif NIMMT.search(text):
            offen[wer["login"]] = {"a": wer["login"], "zeit": k["createdAt"]}
    return max(offen.values(), key=lambda x: x["zeit"], default=None)


def bewerte_fehler(f: dict, i: dict, prs: dict[int, dict]) -> dict:
    """Stand eines Fehlers aus GitHub: zu, PR offen, gemeldet oder frei."""
    offene = {p["number"]: p for p in i["closedByPullRequestsReferences"]["nodes"] if p["state"] == "OPEN"}
    offene |= {n: prs[n] for n in f["nennt"] if n in prs and prs[n]["state"] == "OPEN"}
    vergeben = [x["login"] for x in i["assignees"]["nodes"]]
    wer = {"a": vergeben[0], "zeit": None} if vergeben else meldet_sich(i["comments"]["nodes"])
    if i["state"] == "CLOSED":
        stand = "closed"
    elif f["behoben"]:
        stand = "fixed"
    elif offene:
        stand = "doing"
    else:
        stand = "claimed" if wer else "open"
    return {
        **{k: f[k] for k in ("n", "grad", "text")},
        "t": f["t"] or i["title"],
        "s": stand,
        "wer": wer if stand == "claimed" else None,
        "prs": [
            {"n": n, "a": (p["author"] or {}).get("login"), "entwurf": p["isDraft"]} for n, p in sorted(offene.items())
        ],
    }


def lade_fehler(text: str) -> list[dict]:
    """Die Fehlerliste mit dem heutigen Stand; ein Fehler steht nur einmal darin."""
    liste = list({f["n"]: f for f in lies_fehlerliste(text)}.values())
    if not liste:
        return []
    pr = "number state isDraft author{login}"
    issues = "".join(
        f"i{f['n']}:issue(number:{f['n']}){{title state assignees(first:3){{nodes{{login}}}}"
        f"closedByPullRequestsReferences(first:5){{nodes{{{pr}}}}}"
        "comments(last:30){nodes{createdAt body author{login __typename}}}}"
        for f in liste
    )
    nummern = sorted({n for f in liste for n in f["nennt"]})
    felder = issues + "".join(f"p{n}:pullRequest(number:{n}){{{pr}}}" for n in nummern)
    g = gh(f'{{repository(owner:"{ORG}",name:"soundcraft"){{{felder}}}}}', teilweise=True)["repository"]
    prs = {n: g[f"p{n}"] for n in nummern if g.get(f"p{n}")}
    return [bewerte_fehler(f, g[f"i{f['n']}"], prs) for f in liste if g.get(f"i{f['n']}")]


def lade_soundcraft(prs: list[dict], plan: dict[str, list[dict]]) -> dict:
    """`plan` merkt sich die Pakete je Schritt: Fällt der fremde Hub aus, kommt nur ihre Liste von früher."""

    def schritt(name: str) -> list[dict]:
        try:
            plan[name] = lade_hub(name)
        except Exception:
            if name not in plan:
                raise
            log.exception("Plan %s", name)
            if "plan" not in status["fehler"]:
                status["fehler"].append("plan")
        return plan[name]

    with ThreadPoolExecutor(4) as pool:
        gemeldet = pool.submit(gh, Q_SC, org=ORG, fehler=FEHLERLISTE)
        hub = list(pool.map(schritt, HUB_SCHRITTE))
        g = gemeldet.result()["repository"]
    kommentare = g["issue"]["comments"]["nodes"]
    ziel = lies_ziellinien(next(k["body"] for k in kommentare if k["databaseId"] == ZIELLINIEN))
    refs = lade_refs({r for pakete in hub for p in pakete for r in p["refs"]})
    return {
        "art": "phasen",
        "schritte": [
            {**ziel[nr], "nr": nr, "pakete": [bewerte_paket(p, refs, prs) for p in pakete]}
            for nr, pakete in enumerate(hub, 1)
        ],
        "danach": lies_danach(g["kurz"]["text"], g["lang"]["text"]),
        "fehler": lade_fehler((g["fehler"] or {}).get("body") or ""),
        "fehlerliste": FEHLERLISTE,
    }


def lade_roadmap(repo: str, prs: list[dict], plan: dict[str, list[dict]]) -> dict | None:
    """Roadmap eines Projekts; None, wenn es keine lesbare hat."""
    if repo == "soundcraft":
        return lade_soundcraft(prs, plan)
    datei = gh(Q_ROADMAP, org=ORG, repo=repo)["repository"]["kurz"]
    text = ((datei or {}).get("text") or "").replace("\r", "")
    if repo == "loopcraft":
        return {"art": "meilensteine", **lies_meilensteine(text)}
    zahlen = lies_kennzahlen(text)
    return {"art": "zahlen", **zahlen} if zahlen["zahlen"] or zahlen["bereiche"] else None


def lade_craft(repo: str) -> dict:
    """Merge-Stand aller PRs und die dringendsten Issues eines Projekts."""
    with ThreadPoolExecutor(1) as pool:
        issues = pool.submit(craft_status.lade_issues, gh, ORG, repo)
        prs = craft_status.lade_prs(gh, ORG, repo)
        return {"prs": prs, "issues": issues.result()}


def markiere_frei(liste: list[dict], issues: list[dict], prs: list[dict]) -> None:
    """Dringende Issues ohne Zuständigen, ohne offenen PR und ohne Rückfrage bekommen `frei`."""
    belegt = {f"{i['r']}#{i['n']}" for i in issues if i["as"]}
    belegt |= {f"{i['r']}#{i['n']}" for p in prs for i in p["i"]}
    belegt |= {f"{p['r']}#{n}" for p in prs for n in re.findall(r"#(\d+)", p["t"])}
    for i in liste:
        i["frei"] = not i["info"] and f"{i['r']}#{i['n']}" not in belegt


def craft_dran(repos: dict[str, dict], projekte: list[str], zeiten: dict, jetzt: datetime, rest: int) -> list[str]:
    """Welche Projekte jetzt einen neuen Craft Status bekommen, ohne das Kontingent zu leeren."""
    dran = []
    for name in projekte:
        kosten = repos[name]["prs"] * 0.45 + repos[name]["issues"] / 100 + 2
        alter = (jetzt - datetime.fromisoformat(zeiten[name])).total_seconds() / 3600 if name in zeiten else None
        if (
            alter is None or kosten < CRAFT_KLEIN or alter >= kosten / CRAFT_JE_STUNDE
        ) and rest - kosten > CRAFT_RESERVE:
            dran.append(name)
            rest -= kosten
    return dran


def anzeigename(name: str, beschreibung: str | None) -> str:
    """„pdfcraft“ und „PdfCraft: An open-source …“ ergibt „PdfCraft“."""
    erstes = re.match(r"[\w-]+", beschreibung or "")
    if erstes and erstes[0].lower() == name.lower():
        return erstes[0]
    m = re.fullmatch(r"([a-z]+)craft", name)
    return f"{m[1].capitalize()}Craft" if m else name


def lies_einstellungen() -> dict | None:
    """Gewählte Projekte; None heißt: noch nichts gewählt."""
    try:
        with dateien:
            text = EINSTELLUNGEN.read_text(encoding="utf-8")
        return pruefe_wahl(json.loads(text))
    except (FileNotFoundError, ValueError):
        return None


def pruefe_wahl(e: object) -> dict:
    """Nur Repo-Namen und ein Schalter; alles andere ist ein ValueError."""
    if not isinstance(e, dict) or not isinstance(e.get("projekte"), list):
        raise ValueError("projekte fehlt")
    namen = e["projekte"]
    if len(namen) > 200 or not all(isinstance(n, str) and re.fullmatch(r"[\w.-]{1,100}", n) for n in namen):
        raise ValueError("ungültiger Name")
    if not namen and e.get("alle") is not True:
        raise ValueError("nichts gewählt")
    return {"projekte": list(dict.fromkeys(namen)), "alle": e.get("alle") is True}


def lies_bestand() -> dict:
    try:
        with dateien:
            text = DATEN.read_text(encoding="utf-8")
        return json.loads(text)
    except (FileNotFoundError, json.JSONDecodeError):
        return {"prs": {}, "stand": {}, "issues": [], "meine": [], "zeit": None}


def speichere(d: dict, ziel: Path = DATEN) -> None:
    ziel.parent.mkdir(exist_ok=True)
    tmp = ziel.with_suffix(".tmp")
    tmp.write_text(json.dumps(d, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    for versuch in range(5):
        try:
            with dateien:
                tmp.replace(ziel)
            return
        except PermissionError:
            # Windows: ein anderes Programm liest die Datei gerade, etwa der Virenscanner
            if versuch == 4:
                raise
            time.sleep(0.2)


def lade_repos(d: dict) -> dict[str, dict]:
    """Alle Repos mit Zahlen; merkt sich nebenbei, wer angemeldet ist."""
    repos, nach = [], None
    while True:
        g = gh(Q_REPOS, org=ORG, nach=nach)
        seite = g["organization"]["repositories"]
        repos += seite["nodes"]
        if not seite["pageInfo"]["hasNextPage"]:
            break
        nach = seite["pageInfo"]["endCursor"]
    takt["rest"] = g["rateLimit"]["remaining"]
    ich["login"] = g["viewer"]["login"]
    if d.get("ich") != ich["login"]:
        # Anderes Konto: Eigenes vom vorigen darf nicht stehen bleiben
        d.update(ich=ich["login"], meine=[], issues=[], punkte=[], nachbarn={}, mengen={})
    aus = {
        r["name"]: {
            "name": anzeigename(r["name"], r["description"]),
            "prs": r["pullRequests"]["totalCount"],
            "issues": r["issues"]["totalCount"],
        }
        for r in repos
    }
    d["repos"] = {k: v for k, v in aus.items() if v["prs"] or v["issues"]}
    return aus


def aktualisiere(voll: bool = False) -> bool:
    """Ein Abruf. Fällt ein Teil aus, bleibt sein alter Stand stehen und wird gemeldet."""
    status.update(laeuft=True, fertig=0, gesamt=0, fehler=[], hilfe=None)
    start = datetime.now(UTC)
    try:
        d = lies_bestand()
        repos = lade_repos(d)
        wahl = lies_einstellungen()
        if not wahl:
            d["vorschlag"] = sorted({n["repository"]["name"] for n in suche(f"org:{ORG} is:pr author:{ich['login']}")})
            speichere(d)
            status["stempel"] += 1
            return True
        lade_alles(d, repos, wahl, start, voll)
        speichere(d)
        status["stempel"] += 1
        dauer = (datetime.now(UTC) - start).total_seconds()
        log.info("Abruf fertig: %d PRs, %d Issues, %.0f s", len(d["prs"]), len(d["issues"]), dauer)
        return True
    except GhFehlt as e:
        log.error("%s", e)
        status["hilfe"] = str(e)
        return False
    except Exception:
        log.exception("Abruf abgebrochen")
        status["fehler"].append("github")
        return False
    finally:
        takt["kurz"] = takt["voll"] = time.monotonic()
        status["laeuft"] = False


def lade_alles(d: dict, repos: dict[str, dict], wahl: dict, start: datetime, voll: bool) -> None:
    """PRs, Eigenes, Roadmaps und Craft Status der gewählten Projekte in `d` übernehmen."""
    jetzt = start.strftime("%Y-%m-%dT%H:%M:%SZ")
    projekte = [n for n in wahl["projekte"] if n in repos]
    dabei = set(repos) if wahl["alle"] else set(projekte)
    d["prs"] = {k: p for k, p in d["prs"].items() if p["r"] in dabei}
    # Wer abgewählt war, startet später wieder mit einem vollen Abruf
    d["stand"] = {k: v for k, v in d["stand"].items() if k in dabei}
    d["voll"] = {k: v for k, v in d.get("voll", {}).items() if k in dabei}
    d["nachbarn"] = {k: v for k, v in d.get("nachbarn", {}).items() if k.split("#")[0] in dabei}
    # Gemergtes nur für gewählte Projekte: die Seite zeigt es nur dort, die ganze Organisation wären viele Seiten
    d["gemergt"] = [p for p in d.get("gemergt", []) if p["r"] in projekte]
    d["gemergt_stand"] = {k: v for k, v in d.get("gemergt_stand", {}).items() if k in projekte}
    bekannt = {p["r"] for p in d["prs"].values()}
    # Repos ohne offene PRs kosten keinen Abruf, außer es sind noch welche gespeichert.
    dran = [n for n in repos if n in dabei and (repos[n]["prs"] or n in bekannt)]
    craft = d.setdefault("craft", {"prs": {}, "issues": {}})
    zeiten = {k: v for k, v in craft.get("zeit", {}).items() if k in projekte}
    craft_neu = craft_dran(repos, projekte, {} if voll else zeiten, start, takt["rest"])
    status["gesamt"] = len(dran) + len(projekte) + len(craft_neu) + 4

    def teil(name: str, f: Callable, *args) -> object:
        """Ein Teil des Abrufs; None, wenn er ausfällt."""
        try:
            return f(*args)
        except GhFehlt:
            raise
        except Exception:
            log.exception("%s", name)
            status["fehler"].append(name)
            return None
        finally:
            status["fertig"] += 1

    def eines(repo: str) -> tuple[str, list[dict] | None, bool]:
        seit = d["stand"].get(repo)
        zuletzt = d["voll"].get(repo)
        ganz = voll or not seit or not zuletzt or start - datetime.fromisoformat(zuletzt) > VOLL_NACH
        # Fünf Minuten Überlappung, falls die Uhr dieses Rechners vorgeht
        ab = None if ganz else (datetime.fromisoformat(seit) - timedelta(minutes=5)).strftime("%Y-%m-%dT%H:%M:%SZ")
        return repo, teil(repo, lade_repo, repo, ab), ganz

    def eigenes() -> tuple[list[dict], list[dict]]:
        name = ich["login"]
        offen = f"org:{ORG} is:issue is:open "
        ueberall = f"org:{ORG}" if wahl["alle"] else " ".join(f"repo:{ORG}/{n}" for n in projekte)
        meine = [pr_kurz(n) for n in suche(f"org:{ORG} is:pr author:{name}")]
        gruende = {
            "assigned": suche(offen + f"assignee:{name}"),
            "author": suche(offen + f"author:{name}"),
            "mentioned": suche(offen + f"mentions:{name}"),
            "commented": suche(offen + f"commenter:{name}"),
            "": suche(f"{ueberall} is:issue is:open assignee:*") if ueberall else [],
        }
        return meine, sammle_issues(gruende, meine)

    with ThreadPoolExecutor(5) as pool:
        punkte = pool.submit(teil, "kommentare", craft_status.lade_meine, gh, ORG, ich["login"])
        mein = pool.submit(teil, "issues", eigenes)
        alt_gemergt = ([], {}) if voll else (d["gemergt"], d["gemergt_stand"])
        merges = pool.submit(teil, "gemergt", sammle_gemergt, *alt_gemergt, projekte, start)
        staende = {n: pool.submit(teil, f"{n} (Craft Status)", lade_craft, n) for n in craft_neu}
        for repo, neu, ganz in pool.map(eines, dran):
            if neu is not None:
                d["prs"] = mische(d["prs"], repo, neu, ganz)
                d["stand"][repo] = jetzt
                if ganz:
                    d["voll"][repo] = jetzt
        if mein.result():
            d["meine"], d["issues"] = mein.result()
        nah = pool.submit(teil, "nachbarn", lade_nachbarn, d["meine"], d["prs"], dabei)
        alle_prs = [*d["prs"].values(), *d["meine"]]
        alt = d.get("roadmap") or {}
        plaene = {
            n: pool.submit(teil, f"{n} (Roadmap)", lade_roadmap, n, alle_prs, d.setdefault("plan", {}))
            for n in projekte
        }
        d["roadmap"] = {
            n: f.result() or (alt.get(n) if f"{n} (Roadmap)" in status["fehler"] else None) for n, f in plaene.items()
        }
        for n, f in staende.items():
            if f.result():
                craft["prs"] = {k: v for k, v in craft["prs"].items() if k.split("#")[0] != n} | f.result()["prs"]
                craft["issues"][n] = f.result()["issues"]
                zeiten[n] = jetzt
        # Leer ist ein gültiges Ergebnis, nur None heißt ausgefallen
        if nah.result() is not None:
            d["nachbarn"] = nah.result()
        if merges.result() is not None:
            d["gemergt"] = merges.result()
            d["gemergt_stand"] = dict.fromkeys(projekte, jetzt)
    # Craft Status abgewählter Projekte fällt weg, die eigenen PRs bleiben
    craft["prs"] = {k: v for k, v in craft["prs"].items() if k.split("#")[0] in projekte}
    craft["issues"] = {k: v for k, v in craft["issues"].items() if k in projekte}
    craft["zeit"] = zeiten
    for x in craft["issues"].values():
        markiere_frei(x["liste"], d["issues"], list(d["prs"].values()))
    if p := punkte.result():
        craft["prs"].update(p["prs"])
        d.update(punkte=p["punkte"], mengen=p["mengen"])
        status["geprueft"] = jetzt
        takt["rest"] = p["rest"]
    d["zeit"] = jetzt


def aktualisiere_kurz() -> None:
    """Nur meine PRs und Issues. Die Seite lädt neu, wenn sich etwas geändert hat."""
    try:
        if not ich["login"] or not lies_einstellungen():
            # Ohne Anmeldung oder Auswahl hilft nur ein voller Abruf
            takt["rest"] = max(takt["rest"], REST_MINDESTENS)
            return
        neu = craft_status.lade_meine(gh, ORG, ich["login"])
        takt["rest"] = neu["rest"]
        d = lies_bestand()
        prs = d.setdefault("craft", {"prs": {}, "issues": {}})["prs"]
        eigenes = {k: neu[k] for k in ("punkte", "mengen")}
        if any(d.get(k) != w for k, w in eigenes.items()) or any(prs.get(k) != s for k, s in neu["prs"].items()):
            prs.update(neu["prs"])
            d.update(eigenes)
            speichere(d)
            status["stempel"] += 1
        status["geprueft"] = datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
        status["fehler"] = [f for f in status["fehler"] if f != "kommentare"]
        status["hilfe"] = None
    except GhFehlt as e:
        log.error("%s", e)
        status["hilfe"] = str(e)
    except Exception:
        log.exception("Kommentare")
        if "kommentare" not in status["fehler"]:
            status["fehler"].append("kommentare")
    finally:
        takt["kurz"] = time.monotonic()


def faellig(jetzt: float) -> str | None:
    """Welcher Abruf dran ist: `voll`, `kurz` oder keiner."""
    if jetzt - takt["seite"] > SEITE_WEG:
        return None
    if jetzt - takt["voll"] > VOLL_ALLE and takt["rest"] >= REST_MINDESTENS:
        return "voll"
    pause = KURZ_ALLE if takt["rest"] >= REST_MINDESTENS else SPARSAM_ALLE
    return "kurz" if jetzt - takt["kurz"] > pause else None


def dauerlauf(voll: bool = False) -> None:
    """Der einzige Faden, der lädt; `anstoss` weckt ihn sofort."""
    while True:
        if anstoss.wait(5):
            anstoss.clear()
            aktualisiere(voll)
            voll = False
            continue
        art = faellig(time.monotonic())
        if art == "voll":
            aktualisiere()
        elif art == "kurz":
            aktualisiere_kurz()


def lade_jetzt() -> None:
    status["laeuft"] = True
    anstoss.set()


class Dienst(BaseHTTPRequestHandler):
    def antwort(self, code: int, koerper: bytes, art: str) -> None:
        self.send_response(code)
        self.send_header("Content-Type", art + "; charset=utf-8")
        self.send_header("Content-Length", str(len(koerper)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(koerper)

    def erlaubt(self) -> bool:
        # Fremde Webseiten dürfen den lokalen Dienst nicht per DNS-Rebinding lesen.
        if self.headers.get("Host") in (f"127.0.0.1:{PORT}", f"localhost:{PORT}"):
            return True
        self.antwort(403, b"forbidden", "text/plain")
        return False

    def do_GET(self) -> None:
        if not self.erlaubt():
            return
        if self.path == "/":
            self.antwort(200, (HIER / "seite.html").read_bytes(), "text/html")
        elif self.path == "/daten":
            d = lies_bestand()
            aus = {k: d[k] for k in ("issues", "meine", "zeit")}
            aus |= {"prs": list(d["prs"].values()), "org": ORG, "wahl": lies_einstellungen()}
            aus |= {k: d.get(k) for k in ("ich", "roadmap", "craft", "repos")}
            aus |= {"punkte": d.get("punkte", []), "vorschlag": d.get("vorschlag", [])}
            aus |= {"nachbarn": d.get("nachbarn", {}), "gemergt": d.get("gemergt", []), "mengen": d.get("mengen", {})}
            self.antwort(200, json.dumps(aus).encode(), "application/json")
        elif self.path == "/status":
            takt["seite"] = time.monotonic()
            self.antwort(200, json.dumps(status).encode(), "application/json")
        else:
            self.antwort(404, b"not found", "text/plain")

    def do_POST(self) -> None:
        if not self.erlaubt():
            return
        # Eigener Header: fremde Seiten können ihn ohne CORS-Freigabe nicht senden.
        if self.path not in ("/aktualisieren", "/projekte") or self.headers.get("X-PR-Karte") != "1":
            self.antwort(403, b"forbidden", "text/plain")
            return
        if self.path == "/projekte":
            try:
                laenge = int(self.headers.get("Content-Length") or 0)
                if not 0 < laenge <= 20_000:
                    raise ValueError("Länge")
                speichere(pruefe_wahl(json.loads(self.rfile.read(laenge))), EINSTELLUNGEN)
            except ValueError:
                self.antwort(400, b"bad request", "text/plain")
                return
            lade_jetzt()
        elif not status["laeuft"]:
            lade_jetzt()
        self.antwort(202, b"{}", "application/json")

    def log_message(self, *_args) -> None:
        pass


class Server(ThreadingHTTPServer):
    # Windows ließe sonst zwei Dienste auf demselben Port zu; anderswo hinge ein Neustart bis zu einer Minute.
    allow_reuse_address = os.name != "nt"
    daemon_threads = True


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--neu", action="store_true", help="alles neu laden / full reload")
    p.add_argument("--nur-laden", action="store_true", help="laden und enden / fetch and exit")
    p.add_argument("--kein-browser", action="store_true", help="kein Browser / no browser")
    p.add_argument("--version", action="version", version=VERSION)
    a = p.parse_args()

    ziel = RotatingFileHandler(LOG, maxBytes=1_000_000, backupCount=1, encoding="utf-8")
    muster = f"%(asctime)s %(levelname)s {VERSION} %(message)s"
    logging.basicConfig(level=logging.INFO, handlers=[ziel], format=muster)
    sys.excepthook = lambda *e: log.critical("Absturz", exc_info=e) or sys.__excepthook__(*e)

    if a.nur_laden:
        ok = aktualisiere(a.neu)
        print(json.dumps(status))
        return 0 if ok and not status["fehler"] else 1

    adresse = f"http://127.0.0.1:{PORT}/"
    try:
        server = Server(("127.0.0.1", PORT), Dienst)
    except OSError:
        print(f"Läuft schon / already running: {adresse}")
        if a.neu:
            print("--neu: erst das Fenster PR-Karte schließen / close the PR-Karte window first")
            return 1
        if not a.kein_browser:
            webbrowser.open(adresse)
        return 0
    log.info("Start")
    ich["login"] = lies_bestand().get("ich") or ""
    lade_jetzt()
    threading.Thread(target=dauerlauf, args=(a.neu,), daemon=True).start()
    print(f"PR-Karte {VERSION}: {adresse}  (Fenster schließen beendet / close window to stop)")
    if not a.kein_browser:
        webbrowser.open(adresse)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        log.info("Ende")
    return 0


if __name__ == "__main__":
    sys.exit(main())
