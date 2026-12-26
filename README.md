# PR-Karte

A local page for contributors to the open-source Craft apps by ArtCraft (GitHub organisation `storytold`). It shows the open pull requests, who works on what, how far each roadmap is, and what is waiting for you. You choose the projects. It only reads from GitHub and never writes to it. This is an unofficial community tool.

[Deutsche Anleitung](#deutsch)

## Screenshots

| For me: what needs you | Roadmap: SoundCraft Phase 1 |
| --- | --- |
| [![List of PRs and issues that need you, next to a list of new comments to read](screenshots/for-me.png)](screenshots/for-me.png) | [![SoundCraft roadmap with a progress bar and coloured work items in eight areas](screenshots/roadmap.png)](screenshots/roadmap.png) |
| **Craft Status: what PRs still need, what to fix first** | **Map: one square per open PR** |
| [![Bar of all open PRs by status, with the PRs ready for review and the most urgent issues](screenshots/craft-status.png)](screenshots/craft-status.png) | [![Open PRs as coloured squares: approved, changes requested, waiting for review, draft](screenshots/map.png)](screenshots/map.png) |
| **Free to take: what you can start now** | **Merged: the last 14 days** |
| [![Free work items on the left, PRs that need a review on the right](screenshots/free-to-take.png)](screenshots/free-to-take.png) | [![Merged PRs grouped by day, with author and time](screenshots/merged.png)](screenshots/merged.png) |
| **Links: issues, PRs and people** | |
| [![Issues on the left, the open PRs that close them in the middle, their authors on the right, joined by lines](screenshots/links.png)](screenshots/links.png) | |

Click a picture to enlarge it. The page also has a light theme and a German version.

## Start

1. Install [Rust](https://rustup.rs) 1.88 or newer and the [GitHub CLI](https://cli.github.com).
2. Sign in once: `gh auth login`
3. Install PR-Karte: `cargo install --locked --git https://github.com/Glazzy95/pr-karte`
4. Start it: `pr-karte`. Your browser opens the page.
5. Tick your Craft projects on the page. You can change them any time with **Projects** at the top.

To update, stop PR-Karte and run the command from step 3 again. If you cloned this repository on Windows, you can double-click `pr-karte.cmd` instead of steps 3 and 4.

The page runs at http://127.0.0.1:47835/ and only on your computer. To stop it, close its terminal window or press Ctrl+C. It also uses `curl`, which Windows, macOS and most Linux systems already have. Tested on Windows and Linux, not yet on macOS.

## What you see

- **For me:** your PRs, issues and threads that need you, plus PRs of others you take part in. Tick an item off with **Done**; it returns when something new happens.
- **Roadmap:** SoundCraft shows Phase 1 with its work items, including the ones that are free to pick up. It also shows the bug list from soundcraft#2866 with the live state of each bug: free, maybe taken, PR open, looks fixed or closed. LoopCraft shows its milestones. Most other Craft apps show the readiness tables from their `ROADMAP.md`. Projects without such tables have no Roadmap tab.
- **Craft Status:** what each PR still needs before it can be merged, and the most urgent issues.
- **Free to take:** work you can pick up: free work items, free bugs, PRs that need a review, and urgent issues without a PR.
- **Merged:** the PRs merged in your projects in the last 14 days, newest first.
- **Same files (in "For me"):** for each of your open PRs, the open PRs of others that change the same files. You see conflicts and double work early. Files that more than 20 open PRs change do not count, for example `Cargo.lock` or a changelog. The page reads the first 100 files of each PR and shows at most 10 PRs.
- **Map, People, Board, Links:** all open PRs as squares, by person, by status, and connected to their issues. **Links** shows everyone's PRs that close an issue; **Only mine** shows just the issues and PRs that concern you.

## Good to know

- While the page is open, it checks your items every 2 minutes (every 10 minutes while fewer than 1500 points are left) and loads changes every 30. The first load takes a few minutes for large projects.
- GitHub allows 5000 points per hour, shared by everything that uses your login. Craft Status costs about one point for every two open PRs, so projects with many PRs refresh less often. The tool pauses the large refresh on its timer when fewer than 1500 points are left. Reloading with the button or starting the tool does not wait for that; only Craft Status stops early, at 1000 points.
- "Approved" counts only reviews by people with write access.
- Your choice, the data and the log stay on your computer: in `%LOCALAPPDATA%\pr-karte` on Windows, `~/Library/Application Support/pr-karte` on macOS and on Linux `$XDG_DATA_HOME/pr-karte` if `XDG_DATA_HOME` is set to an absolute path, otherwise `~/.local/share/pr-karte`. `--dir PATH` picks another folder; `pr-karte.cmd` uses its own folder, as version 2 did.
- Load everything again: stop PR-Karte, then run `pr-karte --reload` (or `pr-karte.cmd --reload`). All options: `pr-karte --help`. Tests: `cargo test`. Reasons behind the code: [DESIGN.md](DESIGN.md).

## License and credits

- PR-Karte: MIT, see [LICENSE](LICENSE).
- Craft Status: rules in `src/craft_status.rs` adapted from [craft-repo-status-app](https://github.com/storytold/craft-repo-status-app) (MIT according to its Cargo.toml, see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)). Left out: quality score, downloads, Claude summaries.
- SoundCraft Phase 1: [soundcraft-hub.vercel.app/plan](https://soundcraft-hub.vercel.app/plan) and soundcraft#2497.
- Interface pass: "unslop" by Damir Sokolovsky (CC BY 4.0).

## Versions

- 3.0.2 (2026-12-26): the keyboard focus stays in place after "Done", "Show more" and "Mark all as seen" (#17).
- 3.0.1 (2026-12-26): all code is in English. New option names `--reload`, `--dir`, `--fetch-only`, `--no-browser`; the old ones still work. Many fixes by FredApps (#2 to #18), among them: Craft Status shows when checks or threads were not loaded, two tabs keep each other's ticks, a port used by another program is reported. Oversized requests no longer pile up open connections. Your data stays as it is.
- 3.0.0 (2026-12-26): rewritten in Rust, Python is no longer needed. Same page and same data as 2.2.1. Existing choices keep working with `pr-karte.cmd`.
- 2.2.1 (2026-12-26): reads the newest 40 review threads of a PR instead of the oldest, "For me" loads again for people with very many PRs and says when it cannot check everything, keeps the SoundCraft roadmap fresh when the plan site is down.
- 2.2.0 (2026-12-25): open PRs of others that change the same files as yours, tab "Free to take", tab "Merged" with the last 14 days, "Links" with everyone's PRs that close an issue.
- 2.1.0 (2026-12-25): SoundCraft bug list with live state, copy as text for the issue.
- 2.0.0 (2026-12-24): choose your projects, works with any GitHub login, roadmaps of more Craft apps, tick items off, PRs of others you take part in, free work items, whose turn it is.
- 1.0.0 to 1.5.0 (2026-12-24): map, roadmap, Craft Status, "For me".

---

## Deutsch

Eine lokale Seite für alle, die an den quelloffenen Craft-Apps von ArtCraft mitarbeiten (GitHub-Organisation `storytold`). Sie zeigt die offenen Pull Requests, wer woran arbeitet, wie weit jede Roadmap ist und was auf dich wartet. Die Projekte wählst du selbst. Sie liest nur von GitHub und schreibt dort nie. Das ist ein inoffizielles Werkzeug aus der Community.

### Starten

1. Installiere [Rust](https://rustup.rs) ab 1.88 und die [GitHub CLI](https://cli.github.com).
2. Melde dich einmal an: `gh auth login`
3. Installiere die PR-Karte: `cargo install --locked --git https://github.com/Glazzy95/pr-karte`
4. Starte sie: `pr-karte`. Dein Browser öffnet die Seite.
5. Hake auf der Seite deine Craft-Projekte an. Ändern kannst du sie jederzeit oben über **Projekte**.

Zum Aktualisieren die PR-Karte beenden und den Befehl aus Schritt 3 noch einmal ausführen. Wer das Repository unter Windows geklont hat, kann statt Schritt 3 und 4 `pr-karte.cmd` doppelklicken.

Die Seite läuft unter http://127.0.0.1:47835/ und nur auf deinem Rechner. Zum Beenden das Terminalfenster schließen oder Strg+C drücken. Sie nutzt außerdem `curl`; Windows, macOS und die meisten Linux-Systeme bringen es mit. Getestet unter Windows und Linux, noch nicht unter macOS.

### Was du siehst

- **Für mich:** deine PRs, Issues und Gespräche, bei denen du dran bist, dazu PRs anderer, an denen du beteiligt bist. Mit **Erledigt** hakst du einen Punkt ab; er kommt zurück, sobald etwas Neues passiert.
- **Roadmap:** SoundCraft zeigt Phase 1 mit ihren Arbeitspaketen, auch die noch freien. Dazu kommt die Fehlerliste aus soundcraft#2866 mit dem heutigen Stand je Fehler: frei, vielleicht vergeben, PR offen, wohl behoben oder geschlossen. LoopCraft zeigt seine Meilensteine. Die meisten anderen Craft-Apps zeigen die Reife-Tabellen aus ihrer `ROADMAP.md`. Projekte ohne solche Tabellen haben keinen Reiter Roadmap.
- **Craft Status:** was jedem PR noch zum Mergen fehlt, und die dringendsten Issues.
- **Frei:** Arbeit, die du übernehmen kannst: freie Arbeitspakete, freie Fehler, PRs, die ein Review brauchen, und dringende Issues ohne PR.
- **Gemergt:** die PRs, die in deinen Projekten in den letzten 14 Tagen gemergt wurden, die neuesten zuerst.
- **Gleiche Dateien (in „Für mich“):** zu jedem deiner offenen PRs die offenen PRs anderer, die dieselben Dateien ändern. So siehst du Konflikte und Doppelarbeit früh. Dateien, die mehr als 20 offene PRs ändern, zählen nicht, zum Beispiel `Cargo.lock` oder ein Changelog. Die Seite liest je PR die ersten 100 Dateien und zeigt höchstens 10 PRs.
- **Karte, Personen, Brett, Verbindungen:** alle offenen PRs als Kästchen, nach Person, nach Stand und verbunden mit ihren Issues. **Verbindungen** zeigt die PRs aller, die ein Issue schließen; **Nur meine** zeigt nur, was dich betrifft.

### Gut zu wissen

- Solange die Seite offen ist, prüft sie deine Punkte alle 2 Minuten (unter 1500 Punkten Rest alle 10 Minuten) und lädt Änderungen alle 30. Das erste Laden dauert bei großen Projekten einige Minuten.
- GitHub erlaubt 5000 Punkte je Stunde, gemeinsam für alles, was deine Anmeldung nutzt. Craft Status kostet etwa einen Punkt je zwei offene PRs, darum kommen Projekte mit vielen PRs seltener dran. Unter 1500 Punkten Rest pausiert das große Aktualisieren nach Zeitplan. Neu laden per Knopf und der Start laufen trotzdem durch; nur Craft Status hört schon bei 1000 Punkten auf.
- „Freigegeben“ zählt nur Reviews von Leuten mit Schreibrecht.
- Deine Auswahl, die Daten und das Log bleiben auf deinem Rechner: unter Windows in `%LOCALAPPDATA%\pr-karte`, unter macOS in `~/Library/Application Support/pr-karte`, unter Linux in `$XDG_DATA_HOME/pr-karte`, wenn `XDG_DATA_HOME` ein absoluter Pfad ist, sonst in `~/.local/share/pr-karte`. `--dir PFAD` wählt einen anderen Ordner; `pr-karte.cmd` nimmt seinen eigenen, wie Version 2.
- Alles neu laden: die PR-Karte beenden, dann `pr-karte --reload` (oder `pr-karte.cmd --reload`) starten. Alle Optionen: `pr-karte --help`. Tests: `cargo test`. Gründe hinter dem Code (Englisch): [DESIGN.md](DESIGN.md).
- Lizenz: MIT. Quellen und Versionen stehen oben auf Englisch.
- Version 3.0.2 (2026-12-26): Der Tastaturfokus bleibt nach „Erledigt“, „Weitere zeigen“ und „Alles als gesehen markieren“ an seiner Stelle (#17).
- Version 3.0.1 (2026-12-26): Der Code ist jetzt ganz auf Englisch. Neue Namen der Optionen: `--reload`, `--dir`, `--fetch-only`, `--no-browser`; die alten gelten weiter. Viele Korrekturen von FredApps (#2 bis #18), darunter: Craft Status zeigt, wenn Prüfungen oder Gespräche nicht geladen wurden, zwei Tabs behalten gegenseitig ihre Haken, ein fremdes Programm auf dem Port wird gemeldet. Übergroße Anfragen sammeln keine offenen Verbindungen mehr an. Deine Daten bleiben gleich.
- Version 3.0.0 (2026-12-26): neu in Rust geschrieben, Python ist nicht mehr nötig. Seite und Daten sind wie in 2.2.1. Mit `pr-karte.cmd` gilt deine bisherige Auswahl weiter.
- Version 2.2.1 (2026-12-26): liest die neuesten 40 Gespräche je PR statt der ältesten, lädt „Für mich“ auch bei sehr vielen PRs, sagt, wenn nicht alles geprüft ist, und hält die SoundCraft-Roadmap aktuell, wenn die Plan-Seite ausfällt.
- Version 2.2.0 (2026-12-25): PRs anderer mit gleichen Dateien, Reiter „Frei“ und „Gemergt“, „Verbindungen“ mit den PRs aller, die ein Issue schließen.
