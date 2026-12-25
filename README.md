# PR-Karte

**English.** A local page for contributors to the open-source Craft apps by ArtCraft (GitHub organisation `storytold`). It shows the open pull requests, who works on what, how far each roadmap is, and what is waiting for you. You choose the projects. It only reads from GitHub and never writes to it. This is an unofficial community tool.

## Screenshots / Bilder

| For me: what needs you<br>Für mich: was auf dich wartet | Roadmap: SoundCraft Phase 1<br>Roadmap: SoundCraft Phase 1 |
| --- | --- |
| [![List of PRs and issues that need you, next to a list of new comments to read](bilder/for-me.png)](bilder/for-me.png) | [![SoundCraft roadmap with a progress bar and coloured work items in eight areas](bilder/roadmap.png)](bilder/roadmap.png) |
| **Craft Status: what PRs still need, what to fix first**<br>**Craft Status: was PRs noch fehlt, was zuerst dran ist** | **Map: one square per open PR**<br>**Karte: ein Kästchen je offenem PR** |
| [![Bar of all open PRs by status, with the PRs ready for review and the most urgent issues](bilder/craft-status.png)](bilder/craft-status.png) | [![Open PRs as coloured squares: approved, changes requested, waiting for review, draft](bilder/map.png)](bilder/map.png) |

Click a picture to enlarge it. The page also has a light theme and a German version. / Klick auf ein Bild vergrößert es. Die Seite gibt es auch hell und auf Deutsch.

## Start

1. Install [Python](https://www.python.org/downloads/) 3.12 or newer and the [GitHub CLI](https://cli.github.com).
2. Sign in once: `gh auth login`
3. Windows: double-click `pr-karte.cmd`. macOS and Linux: `python3 pr-karte.py` (not tested yet).
4. Tick your Craft projects on the page. You can change them any time with **Projects** at the top.

The page runs at http://127.0.0.1:47835/ and only on your computer. To stop it, close the "PR-Karte" window. No other packages are needed.

## What you see

- **For me:** your PRs, issues and threads that need you, plus PRs of others you take part in. Tick an item off with **Done**; it returns when something new happens.
- **Roadmap:** SoundCraft shows Phase 1 with its work items, including the ones that are free to pick up. LoopCraft shows its milestones. Most other Craft apps show the readiness tables from their `ROADMAP.md`. Projects without such tables have no Roadmap tab.
- **Craft Status:** what each PR still needs before it can be merged, and the most urgent issues.
- **Map, People, Board, Links:** all open PRs as squares, by person, by status, and connected to their issues.

## Good to know

- While the page is open, it checks your items every 2 minutes and loads changes every 30. The first load takes a few minutes for large projects.
- GitHub allows 5000 points per hour, shared by everything that uses your login. Craft Status costs about one point for every two open PRs, so projects with many PRs refresh less often. The tool pauses the large refresh when fewer than 1500 points are left.
- "Approved" counts only reviews by people with write access.
- Your choice and the data stay in the folder `daten`, the log in `pr-karte.log`. Neither goes into Git.
- Load everything again: `python pr-karte.py --neu`. Tests: `python -m unittest test_pr_karte`.

**Deutsch.** Eine lokale Seite für alle, die an den quelloffenen Craft-Apps von ArtCraft mitarbeiten (GitHub-Organisation `storytold`). Sie zeigt die offenen Pull Requests, wer woran arbeitet, wie weit jede Roadmap ist und was auf dich wartet. Die Projekte wählst du selbst. Sie liest nur von GitHub und schreibt dort nie. Das ist ein inoffizielles Werkzeug aus der Community.

## Starten

1. Installiere [Python](https://www.python.org/downloads/) ab 3.12 und die [GitHub CLI](https://cli.github.com).
2. Melde dich einmal an: `gh auth login`
3. Windows: Doppelklick auf `pr-karte.cmd`. macOS und Linux: `python3 pr-karte.py` (noch nicht getestet).
4. Hake auf der Seite deine Craft-Projekte an. Ändern kannst du sie jederzeit oben über **Projekte**.

Die Seite läuft unter http://127.0.0.1:47835/ und nur auf deinem Rechner. Zum Beenden das Fenster „PR-Karte“ schließen. Weitere Pakete sind nicht nötig.

## Was du siehst

- **Für mich:** deine PRs, Issues und Gespräche, bei denen du dran bist, dazu PRs anderer, an denen du beteiligt bist. Mit **Erledigt** hakst du einen Punkt ab; er kommt zurück, sobald etwas Neues passiert.
- **Roadmap:** SoundCraft zeigt Phase 1 mit ihren Arbeitspaketen, auch die noch freien. LoopCraft zeigt seine Meilensteine. Die meisten anderen Craft-Apps zeigen die Reife-Tabellen aus ihrer `ROADMAP.md`. Projekte ohne solche Tabellen haben keinen Reiter Roadmap.
- **Craft Status:** was jedem PR noch zum Mergen fehlt, und die dringendsten Issues.
- **Karte, Personen, Brett, Verbindungen:** alle offenen PRs als Kästchen, nach Person, nach Stand und verbunden mit ihren Issues.

## Gut zu wissen

- Solange die Seite offen ist, prüft sie deine Punkte alle 2 Minuten und lädt Änderungen alle 30. Das erste Laden dauert bei großen Projekten einige Minuten.
- GitHub erlaubt 5000 Punkte je Stunde, gemeinsam für alles, was deine Anmeldung nutzt. Craft Status kostet etwa einen Punkt je zwei offene PRs, darum kommen Projekte mit vielen PRs seltener dran. Unter 1500 Punkten Rest pausiert das große Aktualisieren.
- „Freigegeben“ zählt nur Reviews von Leuten mit Schreibrecht.
- Deine Auswahl und die Daten bleiben im Ordner `daten`, das Log in `pr-karte.log`. Beides kommt nicht in Git.
- Alles neu laden: `python pr-karte.py --neu`. Tests: `python -m unittest test_pr_karte`.

## Lizenz und Quellen / License and credits

- PR-Karte: MIT, see [LICENSE](LICENSE).
- Craft Status: rules in `craft_status.py` ported from [craft-repo-status-app](https://github.com/storytold/craft-repo-status-app) (MIT according to its Cargo.toml, see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)). Left out: quality score, downloads, Claude summaries.
- SoundCraft Phase 1: [soundcraft-hub.vercel.app/plan](https://soundcraft-hub.vercel.app/plan) and soundcraft#2497.
- Interface pass: "unslop" by Damir Sokolovsky (CC BY 4.0).

## Versionen / Versions

- 2.0.0 (2026-12-24): Projekte frei wählbar, für jede GitHub-Anmeldung, Roadmaps weiterer Craft-Apps, Punkte abhaken, PRs anderer mit deiner Beteiligung, freie Pakete, wer dran ist / choose your projects, works with any GitHub login, roadmaps of more Craft apps, tick items off, PRs of others you take part in, free work items, whose turn it is.
- 1.0.0 bis / to 1.5.0 (2026-12-24): Karte, Roadmap, Craft Status, „Für mich“ / map, roadmap, Craft Status, "For me".
