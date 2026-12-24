"""test_pr_karte 2.0.0: Tests ohne Netz / offline tests: python -m unittest test_pr_karte"""

import importlib.util
import unittest
from datetime import UTC, datetime
from pathlib import Path
from unittest import mock

import craft_status

spec = importlib.util.spec_from_file_location("karte", Path(__file__).with_name("pr-karte.py"))
karte = importlib.util.module_from_spec(spec)
spec.loader.exec_module(karte)


def pr(n, urteile=(), state="OPEN", draft=False, u="2026-12-24T10:00:00Z", issues=()):
    return {
        "number": n,
        "title": f"PR {n}",
        "state": state,
        "isDraft": draft,
        "createdAt": u,
        "updatedAt": u,
        "repository": {"name": "soundcraft"},
        "author": None,
        "latestOpinionatedReviews": {"nodes": [{"state": s, "author": None} for s in urteile]},
        "closingIssuesReferences": {"nodes": list(issues)},
    }


class Karte(unittest.TestCase):
    def test_bewertung(self):
        self.assertEqual(karte.bewertung(pr(1)), "waiting")
        self.assertEqual(karte.bewertung(pr(1, ["APPROVED"])), "approved")
        self.assertEqual(karte.bewertung(pr(1, ["APPROVED", "CHANGES_REQUESTED"])), "changes")
        self.assertEqual(karte.bewertung(pr(1, ["APPROVED"], draft=True)), "draft")
        self.assertEqual(karte.bewertung(pr(1, state="MERGED")), "merged")

    def test_mische(self):
        alt = {f"soundcraft#{n}": karte.pr_kurz(pr(n)) for n in (1, 2)}
        alt["loopcraft#1"] = {"r": "loopcraft", "n": 1}
        neu = [karte.pr_kurz(pr(1, state="MERGED")), karte.pr_kurz(pr(3))]
        teil = karte.mische(alt, "soundcraft", neu, voll=False)
        self.assertEqual(set(teil), {"soundcraft#2", "soundcraft#3", "loopcraft#1"})
        voll = karte.mische(alt, "soundcraft", neu, voll=True)
        self.assertEqual(set(voll), {"soundcraft#3", "loopcraft#1"})
        self.assertEqual(len(alt), 3)

    def test_abruf_haelt_bei_altem_stand(self):
        def seite(prs, mehr):
            info = {"hasNextPage": mehr, "endCursor": "x"}
            return {"repository": {"pullRequests": {"nodes": prs, "pageInfo": info}}}

        seiten = [seite([pr(1), pr(2, u="2026-12-01T00:00:00Z")], True)]
        with mock.patch.object(karte, "gh", side_effect=seiten) as gh:
            prs = karte.lade_repo("soundcraft", "2026-12-20T00:00:00Z")
        self.assertEqual([p["n"] for p in prs], [1])
        self.assertEqual(gh.call_count, 1)

    def test_issues(self):
        def quelle(n, state="OPEN", org="storytold"):
            repo = {"name": "soundcraft", "owner": {"login": org}}
            return {"number": n, "state": state, "repository": repo}

        ref = {"number": 9, "title": "I", "state": "OPEN", "repository": {"name": "soundcraft"}}
        zu = {**ref, "number": 8, "state": "CLOSED"}
        treffer = {
            **ref,
            "updatedAt": "x",
            "author": None,
            "assignees": {"nodes": [{"login": "s0lidr0ck"}]},
            "timelineItems": {
                "nodes": [
                    {"source": quelle(4)},
                    {"source": quelle(4)},
                    {"source": quelle(5, state="MERGED")},
                    {"source": quelle(6, org="fremd")},
                    {"source": {}},
                ]
            },
        }
        meine = [karte.pr_kurz(pr(1, issues=[ref, zu])), karte.pr_kurz(pr(2, issues=[ref]))]
        [i] = karte.sammle_issues({"author": [treffer], "": [treffer]}, meine)
        self.assertEqual((i["n"], i["why"], i["as"]), (9, ["author", "pr"], ["s0lidr0ck"]))
        self.assertEqual(i["x"], ["soundcraft#4"])

    def test_hub_seite(self):
        gh = "https://github.com/storytold/soundcraft/issues/"
        seite = (
            '<li><span class="code">1.4</span><a class="title" href="/plan/stability/s1-4">'
            'Keep &amp; ask</a><span class="pill">Size <!-- -->S</span><div>Why</div>'
            f'<div class="dim">In hand: x <a href="{gh}2027">#2027</a></div></li>'
        )
        [p] = karte.lies_hub_seite(seite)
        self.assertEqual((p["nr"], p["t"], p["g"], p["text"]), ("1.4", "Keep & ask", "S", "Why"))
        self.assertEqual((p["refs"], p["hand"]), (["soundcraft#2027"], True))

    def test_paket_stand(self):
        def ref(pr, s, gut=False, a=None):
            return {"pr": pr, "s": s, "gut": gut, "a": a, "t": "T"}

        def stand(refs, prs=(), hand=False):
            p = dict.fromkeys(("nr", "t", "text", "url", "g"), "")
            return karte.bewerte_paket({**p, "refs": list(refs), "hand": hand}, refs, list(prs))

        i, p = "soundcraft#9", "soundcraft#10"
        zu, auf = ref(False, "CLOSED", True), ref(False, "OPEN")
        self.assertEqual(stand({})["s"], "open")
        self.assertEqual(stand({}, hand=True)["s"], "doing")
        self.assertEqual(stand({i: auf})["s"], "open")
        self.assertEqual(stand({i: zu})["s"], "done")
        self.assertEqual(stand({i: ref(False, "CLOSED")})["s"], "open")
        self.assertEqual(stand({i: zu, p: ref(True, "CLOSED")})["s"], "done")
        self.assertEqual(stand({i: zu, p: ref(True, "OPEN", a="x")})["s"], "doing")
        self.assertEqual(stand({i: auf, p: ref(True, "MERGED", True)})["s"], "doing")
        ziele = stand({p: ref(True, "OPEN"), "soundcraft#1": zu, i: auf})["links"]
        self.assertEqual([x["id"] for x in ziele], [i, "soundcraft#1", p])
        quelle = {"number": 9, "title": "I", "state": "OPEN", "repository": {"name": "soundcraft"}}
        neu = {**karte.pr_kurz(pr(11, issues=[quelle])), "a": karte.ich["login"]}
        e = stand({i: auf}, [neu])
        self.assertEqual(
            (e["s"], e["mein"], e["prs"]),
            ("doing", True, [{"id": "soundcraft#11", "a": karte.ich["login"]}]),
        )

    def test_roadmap_texte(self):
        z = karte.lies_ziellinien("### 1. Trust\n- [ ] A\n- [x] B\n### 2. ASIO\n- [ ] C")
        self.assertEqual([p["ok"] for p in z[1]["pruef"]], [False, True])
        self.assertEqual(z[2]["t"], "ASIO")
        kurz = (
            "**Last updated:** 2026-12-12\n| **Ready for real work** | **~40 %** |\n"
            "| Remaining to alpha | **~110–180 Opus"
        )
        lang = "## Alpha gate\n| Record | **no** | x |\n| Edit | yes (rough) | x |\n**Result\nBeta needs ~75 % ready"
        d = karte.lies_danach(kurz, lang)
        self.assertEqual((d["bereit"], d["beta"], d["datum"]), (40, 75, "2026-12-12"))
        self.assertEqual(d["stunden"], {"alpha": "110–180"})
        self.assertEqual([x["s"] for x in d["tor"]], ["no", "yes"])
        m = karte.lies_meilensteine("| M0 | A | Done |\n| M1 | B | Mostly done: [x](y) |")
        self.assertEqual([x["s"] for x in m["schritte"]], ["done", "doing"])

    def test_kennzahlen(self):
        text = (
            "## Headline numbers (2026)\n| | Value | Kind |\n|---|---|---|\n"
            "| **Feature breadth** | **≈ 67%** tier-weighted | measured |\n"
            "| **Ready for real work** | **~45%** (40–50%) | x |\n"
            "| Remaining to **beta** | **~1,100–1,800 h** | x |\n| 2026-10-14 | 5% faster | note |\n"
            "## By dimension\n| Dimension | Ready | Breadth | Remaining | Doc |\n|---|---:|---|---|---|\n"
            "| [UI](x) | ~70% | ~85% | 32–54 h | y |\n| Hardware | — | — | 5 | y |\n## Features\n| A | 1% |\n"
        )
        z = karte.lies_kennzahlen(text)
        self.assertEqual(
            [(x["t"], x["p"]) for x in z["zahlen"]], [("Feature breadth", 67), ("Ready for real work", 45)]
        )
        self.assertEqual((z["bereit"], z["stunden"]), (45, {"beta": "1,100–1,800"}))
        self.assertEqual(z["bereiche"], [{"t": "UI", "p": 70, "h": "32–54"}])
        leer = karte.lies_kennzahlen("# Nothing here")
        self.assertEqual((leer["zahlen"], leer["bereiche"]), ([], []))

    def test_wahl(self):
        gut = {"projekte": ["pdfcraft", "craft-libs", "pdfcraft"], "alle": 1}
        self.assertEqual(karte.pruefe_wahl(gut), {"projekte": ["pdfcraft", "craft-libs"], "alle": False})
        for schlecht in (
            [],
            {},
            {"projekte": "x"},
            {"projekte": ["a b"]},
            {"projekte": ["a/../b"]},
            {"projekte": [1]},
            {"projekte": []},
        ):
            with self.assertRaises(ValueError):
                karte.pruefe_wahl(schlecht)
        self.assertEqual(karte.anzeigename("pdfcraft", "PdfCraft: open source"), "PdfCraft")
        self.assertEqual(karte.anzeigename("boxcraft", None), "BoxCraft")
        self.assertEqual(karte.anzeigename("craft-libs", "Shared code"), "craft-libs")

    def test_craft_dran(self):
        repos = {"klein": {"prs": 80, "issues": 30}, "riese": {"prs": 2400, "issues": 7900}}
        jetzt = datetime(2026, 12, 24, 12, tzinfo=UTC)
        eben, frueher = "2026-12-24T11:30:00Z", "2026-12-24T09:00:00Z"

        def dran(zeiten, rest=5000):
            return karte.craft_dran(repos, ["klein", "riese"], zeiten, jetzt, rest)

        self.assertEqual(dran({}), ["klein", "riese"])
        self.assertEqual(dran({"klein": eben, "riese": eben}), ["klein"])
        self.assertEqual(dran({"klein": eben, "riese": frueher}), ["klein", "riese"])
        self.assertEqual(dran({}, 1500), ["klein"])

    def test_craft_stand(self):
        def stand(checks=(("CI", "SUCCESS"),), faden=(), **felder):
            n = {
                "isDraft": False,
                "mergeable": "MERGEABLE",
                "reviewDecision": None,
                "headRefOid": "neu",
                "latestOpinionatedReviews": {"nodes": []},
                "reviewThreads": {
                    "nodes": [
                        {
                            "isResolved": zu,
                            "isOutdated": False,
                            "comments": {
                                "nodes": [
                                    {
                                        "author": {"login": wer, "__typename": "Bot" if "bot" in wer else "User"},
                                        "body": text,
                                    }
                                ]
                            },
                        }
                        for wer, text, zu in faden
                    ]
                },
                "commits": {
                    "nodes": [
                        {
                            "commit": {
                                "statusCheckRollup": {
                                    "contexts": {"nodes": [{"name": a, "conclusion": b} for a, b in checks]}
                                }
                            }
                        }
                    ]
                },
            }
            return craft_status.pr_stand({**n, **felder})

        def frei(oid):
            nodes = [{"state": "APPROVED", "commit": {"oid": oid}}]
            return {"reviewDecision": "APPROVED", "latestOpinionatedReviews": {"nodes": nodes}}

        self.assertEqual(stand()["k"], "reviewable")
        self.assertEqual(stand(**frei("neu"))["k"], "landable")
        self.assertEqual(stand(**frei("alt"))["k"], "reviewable")
        self.assertEqual(stand([("CodeRabbit", "SUCCESS"), ("CI", "CANCELLED")])["k"], "noci")
        self.assertEqual(stand([("CI", "SUCCESS"), ("CodeRabbit", "PENDING")])["w"], [["rabbit", 1]])
        self.assertEqual(stand([("CI", "FAILURE")], isDraft=True)["k"], "draft")
        self.assertEqual(stand([("CI", "FAILURE")], mergeable="CONFLICTING")["w"], [["ci", 1], ["conflict", 1]])
        self.assertEqual(stand(mergeable="CONFLICTING")["k"], "conflict")
        self.assertEqual(stand(mergeable="UNKNOWN")["k"], "checking")
        kopf = '**<picture><img src="x"></picture> Major** · **Functional**'
        self.assertEqual(stand(faden=[("coderabbitai", kopf, False)])["w"], [["flags", 1]])
        self.assertEqual(stand(faden=[("coderabbitai", kopf, True)])["k"], "reviewable")
        self.assertEqual(stand(faden=[("coderabbitai", "🎯 X | 🟡 Minor", False)])["k"], "reviewable")
        self.assertEqual(stand(faden=[("s0lidr0ck", "Why?", False)])["w"], [["talks", 1]])
        self.assertEqual(stand(faden=[("autocraft-bot", "Nit", False)])["k"], "reviewable")
        self.assertEqual(stand(**{"commits": {"nodes": []}})["k"], "noci")

    def test_handlung(self):
        def k(wer, zeit, text="Hi", art="User"):
            return {"author": {"login": wer, "__typename": art}, "createdAt": zeit, "url": "u", "bodyText": text}

        def punkt(
            kommentare=(),
            von="x",
            faeden=(),
            stand=None,
            push="1",
            reviews=(),
            art="",
            mit=(),
            bitte=False,
            wer="octodev",
        ):
            n = {
                "number": 1,
                "title": "T",
                "createdAt": "1",
                "repository": {"name": "soundcraft"},
                "author": {"login": von},
                "assignees": {"nodes": []},
                "comments": {"nodes": list(kommentare)},
                "reviews": {"nodes": list(reviews)},
                "commits": {"nodes": [{"commit": {"committedDate": push, "author": {"user": {"login": wer}}}}]},
                "reviewThreads": {
                    "nodes": [
                        {"isResolved": zu, "isOutdated": False, "letzter": {"nodes": [f]}, "mit": {"nodes": mit}}
                        for f, zu in faeden
                    ]
                },
                "headRefOid": "0123456789abcdef",
            }
            return craft_status.handlung(n, "octodev", art or ("eigen" if stand else "issue"), stand, bitte)

        ok = {"k": "reviewable", "w": []}
        self.assertIsNone(punkt())
        self.assertIsNone(punkt([k("a", "2"), k("octodev", "3")]))
        self.assertIsNone(punkt([k("bot", "2", art="Bot")]))
        p = punkt([k("octodev", "2"), k("a", "3"), k("b", "4")])
        self.assertEqual((p["w"], p["todo"], p["l"]["a"]), ([["comments", 2]], False, "b"))
        self.assertTrue(punkt([k("a", "2", "ping @octodev")])["todo"])
        self.assertFalse(punkt([k("a", "2")], stand=ok)["todo"])
        self.assertEqual(punkt(stand=ok, faeden=[(k("a", "2"), False)])["w"], [["reply", 1]])
        self.assertTrue(punkt(stand=ok, faeden=[(k("a", "2"), False)])["todo"])
        self.assertIsNone(punkt(stand=ok, faeden=[(k("octodev", "2"), False), (k("a", "2"), True)]))
        self.assertIsNone(punkt([k("a", "2")], stand=ok, push="3"))
        # „Update branch“ durch andere ist keine Antwort
        self.assertEqual(punkt([k("a", "2")], stand=ok, push="3", wer="a")["w"], [["comments", 1]])
        # Bot-Gespräche sind Hinweise, CodeRabbit steckt schon in den Funden
        p = punkt(stand=ok, faeden=[(k("autobot", "2", art="Bot"), False), (k("coderabbitai", "2", art="Bot"), False)])
        self.assertEqual((p["w"], p["todo"], p["l"]), ([["botnotes", 1]], False, None))
        # Gezeigt wird die Erwähnung, auch wenn danach noch jemand schreibt
        p = punkt([k("a", "2", "@octodev?"), k("b", "3")])
        self.assertEqual((p["todo"], p["l"]["a"], p["u"]), (True, "a", "3"))
        # PRs anderer: nur Gespräche, in denen ich mitrede, und erbetene Reviews
        faden = [(k("a", "2"), False)]
        self.assertIsNone(punkt(art="fremd", faeden=faden))
        ich = [{"author": {"login": "octodev"}}]
        self.assertEqual(punkt(art="fremd", faeden=faden, mit=ich)["w"], [["reply", 1]])
        self.assertEqual(
            (punkt(art="fremd", bitte=True)["w"], punkt(art="fremd", bitte=True)["todo"]), ([["review", 1]], True)
        )
        self.assertIsNone(punkt(stand=ok, reviews=[k("a", "2", "")]))
        self.assertEqual(punkt(stand={"k": "work", "w": [["ci", 1], ["talks", 2]]})["w"], [["ci", 1]])

    def test_faellig(self):
        t0 = {"seite": 9000.0, "kurz": 9000.0, "voll": 9000.0, "rest": 5000}
        with mock.patch.dict(karte.takt, t0):
            self.assertIsNone(karte.faellig(9100))
            self.assertIsNone(karte.faellig(9000 + karte.SEITE_WEG + 1))
            self.assertEqual(karte.faellig(9130), "kurz")
            karte.takt["voll"] = 9130 - karte.VOLL_ALLE - 1
            self.assertEqual(karte.faellig(9130), "voll")
            karte.takt["rest"] = 100
            self.assertIsNone(karte.faellig(9130))
            karte.takt["seite"] = 9601
            self.assertEqual(karte.faellig(9601), "kurz")

    def test_limit(self):
        antwort = mock.Mock(returncode=1, stdout="", stderr="gh: API rate limit exceeded for user ID 1.")
        with (
            mock.patch.dict(karte.takt, rest=5000),
            mock.patch.dict(karte.status, hilfe=None),
            mock.patch.object(karte.subprocess, "run", return_value=antwort) as lauf,
        ):
            with self.assertRaises(RuntimeError):
                karte.gh("query{x}")
            self.assertEqual((lauf.call_count, karte.takt["rest"], karte.status["hilfe"]), (1, 0, "limit"))

    def test_fehler_haelt_nichts_an(self):
        with (
            mock.patch.dict(karte.status, laeuft=True, hilfe=None, fehler=[]),
            mock.patch.dict(karte.takt),
            mock.patch.dict(karte.ich, login="octodev"),
            mock.patch.object(karte, "lies_einstellungen", return_value={"projekte": ["x"], "alle": False}),
            mock.patch.object(
                karte.craft_status, "lade_meine", side_effect=[AttributeError, karte.GhFehlt("gh-login")]
            ),
            mock.patch.object(karte, "lade_repos", side_effect=AttributeError),
            self.assertLogs(karte.log),
        ):
            karte.aktualisiere_kurz()
            self.assertEqual(karte.status["fehler"], ["kommentare"])
            karte.aktualisiere_kurz()
            self.assertEqual(karte.status["hilfe"], "gh-login")
            self.assertFalse(karte.aktualisiere())
            self.assertFalse(karte.status["laeuft"])

    def test_dringlichkeit(self):
        jetzt = datetime(2026, 12, 24, tzinfo=UTC)

        def wert(titel, labels=(), tag=None, alt="2026-12-01T00:00:00Z", von="MEMBER", echo=0):
            i = {
                "title": titel,
                "labels": {"nodes": [{"name": x} for x in labels]},
                "authorAssociation": von,
                "reactions": {"totalCount": 0},
                "comments": {"totalCount": echo},
                "createdAt": alt,
                "updatedAt": alt,
            }
            return craft_status.dringlichkeit(i, jetzt, tag)

        self.assertIsNone(wert("Crash", ["duplicate"]))
        self.assertEqual((wert("App crashes")["p"], wert("App crashes")["krit"]), (40, True))
        self.assertEqual(wert("Won\u2019t open")["g"], ["won't open"])
        self.assertEqual(wert("Doesn't work", ["bug"])["p"], 30)
        self.assertEqual((wert("Add crash log")["p"], wert("Add crash log")["krit"]), (15, False))
        self.assertFalse(wert("Crash", ["priority: low"])["krit"])
        self.assertTrue(wert("Typo", ["priority:P0"])["krit"])
        self.assertEqual(wert("Typo in 0.5.0", tag="v0.5.0")["p"], 10)
        self.assertEqual(wert("Typo in 0.51", tag="v0.5.0")["p"], 0)
        self.assertEqual(wert("Typo", von="NONE", alt="2026-12-23T12:00:00Z")["p"], 18)
        self.assertEqual(wert("Typo", echo=1000)["p"], 40)


if __name__ == "__main__":
    unittest.main()
