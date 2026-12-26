# Why it is built this way

The code has no comments. This file keeps the reasons and measured limits that the code cannot show. If you change one of these places, update the entry.

## Talking to GitHub

- **`load_mine` sends four queries, not one.** GitHub aborts a query after about 10 seconds with a 502. One big query works for most people and fails for those with many PRs. Test changes with a very active account, not only your own.
- **`Q_FILES` is separate from `Q_PRS`.** With the files included, one page took 3 to 4 seconds instead of 1, for every repo.
- **`App::gh` tries three times** because GitHub often answers large pages with a 502. It stops at once on a rate limit, since more tries only cost quota.
- **`collect_merged` pages through PRs instead of searching.** GitHub search ends after 1000 hits.
- **`OVERLAP` (5 minutes)** covers a local clock that runs ahead.
- **`FULL_AFTER` (1 day)** reloads a repo completely, because changes alone miss things such as lost write access.
- **`CRAFT_SMALL`, `CRAFT_PER_HOUR`, `CRAFT_RESERVE`:** Craft Status of a large project costs many of the 5000 GitHub points per hour, so large projects are refreshed less often.
- **`MIN_REMAINING`:** no full fetch below this, because all `gh` users on the account share the quota.

## Limits we accept

- `PR_FIELDS` reads the 40 newest review threads and 60 checks per PR. If there are more, the state says so (`partial`) and never becomes "ready".
- `load_files` reads the first 100 files per PR. About 1 % of the PRs have more.
- `load_mine` reads the most recently changed 20 own PRs, 20 PRs by others, 10 review requests and 100 issues. The page says so when there are more.
- `search` returns at most 1000 hits.

## Rules for the data

- **`NOISE_LIMIT` (20):** a file changed in more open PRs than this does not link two PRs. Measured on 2600 PRs: above it are `Cargo.lock`, `CHANGELOG.md`, `README.md` and collecting files such as `lib.rs`. A percentage does not work: `README.md` has 4 %, real source files up to 32 %.
- **A missing required field is an error** (`text`, `int`, `list_nodes`). The part then fails and keeps its old data instead of silently becoming empty.
- **`urgency`:** a priority label outweighs words in the title, because the person who sorted the issue knows more.
- **`action_item`:** an "Update branch" by someone else does not count as your answer. CodeRabbit threads are already counted in `flags`.
- **`taken_issues`** reads issue numbers from PR titles only after a closing word (`Fixes #1`) or in brackets at the end (`(#1)`). "part of #1" does not claim the issue.
- **`load_hub`** fails when it cannot read every package on a page. Otherwise a changed markup would drop packages without a word.
- **`plan`** keeps the last packages of the SoundCraft hub, so an outage of that site does not empty the roadmap.

## The local server

- **The `Host` check** stops other websites from reading the server through DNS rebinding. **The `X-PR-Karte` header** stops them from sending requests, because they cannot set it without CORS permission.
- **`FAR_TOO_BIG` and `SAFE_TO_DROP`:** when a request is dropped, `tiny_http` 0.12 allocates as much memory as is still missing from `Content-Length`, which can end the program. So large bodies are read in small pieces and answered with 413. Only if more than `SAFE_TO_DROP` is missing at the end, the request is leaked on purpose. Remove this once `tiny_http` limits it.
- **The panic hook ends the program.** Without the loading thread the page would stand still and not say so.
- **`run_process` reads stdout and stderr in their own threads.** A full pipe would block the program otherwise.
- **`replace_file` retries** because on Windows another program, such as a virus scanner, may have the file open.
- **`curl` instead of a TLS library** saves dependencies; Windows, macOS and most Linux systems already have it.

## The page

- **`el` adds text from GitHub only as text nodes,** never as HTML, so titles and comments cannot run code.
- **`stamp`:** a ticked item is ticked only for this state. A new comment, push or reason brings it back.
- **`freeView`:** taken packages and bugs also block their issue. The data only shows "no PR, nobody assigned", and the page says so.
- **`render` rebuilds the page and then restores the keyboard focus,** which would be lost otherwise. If the focused control is gone or hidden, the row that took its place gets the focus (outside of lists: the next control). The row and not its button, so that a held Enter key does not tick the whole list.
- **Clips on the roadmap are not tab stops.** The keyboard uses the lane heads; otherwise there would be more than 100 stops.
- **Tabs share ticks, not the project.** A `storage` event takes over `weg`, `gesehen` and `lang`; with `projekt`, switching in one tab would switch all others.

## Names

Saved data and the local addresses keep their German field names (`stand`, `gemergt`, `/daten`), so existing choices and ticked items stay valid.
