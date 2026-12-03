# Open Explorer — agent guide

The rules every coding agent follows in this repository (Claude Code, Antigravity/Gemini, any
other). `CLAUDE.md` and `GEMINI.md` only point here; change the rules in this file.

Open Explorer is a desktop file manager in Rust: local disks, Google Drive, OneDrive, Dropbox,
MEGA, Backblaze B2, Telegram and FTP/SFTP/WebDAV servers, side by side in panes. The UI is the
Rune framework (`anomalyco/rune`, `dev` branch, the exact commit pinned in `Cargo.lock`). It
ships for Windows, Linux and macOS.

The maintainer does not read code. Work arrives through several agent sessions running at once,
each in its own git worktree. Report results in plain words: what changed for the user, what
was checked and how, and what was not checked.

## Keep it simple

Do the simplest thing that fully does what was asked, fast on the normal path. Go beyond it
only to prevent lost or damaged files, acting on the wrong account or remote, leaked tokens, a
frozen UI, wrong data shown as right, or a slower normal path. A rare case only has to end
correct again by the next use. The closest shipped provider or dialog sets how much structure
is allowed. Details and how reviews apply it: [.claude/shared/keep-it-simple.md](.claude/shared/keep-it-simple.md).

## Layout

- `crates/app` — the app: UI (`ui.rs`, `main.rs`), panes, transfers, sync, settings, updater,
  and the rclone-style command line (`cli.rs`). `crates/cli-launcher` — `openexplorer-cli.exe`,
  the Windows console launcher that waits for that command line.
- `crates/cloud`, `gdrive`, `onedrive`, `dropbox`, `mega`, `b2`, `telegram` — one crate per
  cloud API; `crates/remote` — FTP/FTPS, SFTP, WebDAV and the WebDAV presets.
- `crates/i18n` — the UI's languages (see *UI text*); `crates/index` — the search index.
- `bench/` — the speed comparison with Air Explorer; `installer/` — the Windows installer;
  `.github/workflows/release.yml` — builds and publishes the three platforms from a `v*` tag.

## Building

- **Linked worktree** (`.git` is a file whose first line is `gitdir: …/.git/worktrees/<name>`)
  with the `MBX_CACHE_DIR` environment variable set: run every target-writing Cargo command
  through mbx (`mbx build`, `mbx test`, `mbx clippy`, `mbx check`). mbx moves an existing
  `target` folder into its cache on the first build; leave the `target` link alone at the end
  and don't clean it. If plain cargo fails with "Access denied (os error 5)", the cache evicted
  the target: run `mbx build`, don't delete the link.
- **Linked worktree without `MBX_CACHE_DIR`**: plain cargo, and `cargo clean` the worktree
  when the task that built is done.
- **Main checkout** (`.git` is a folder): plain cargo only. Never `mbx`, `mbx setup` or
  `cargo clean` there: the maintainer builds and runs the app from that `target`.
- Close the app before building, or the link step fails with "Access denied". Close it by its
  exact path or PID (see *Parallel sessions*).
- Never run `cargo fmt`: it rewrites dozens of unrelated files.
- The toolchain in `rust-toolchain.toml` matches Rune's; bump it only when Rune does. Keep
  Rune's `[patch.crates-io]` table mirrored in the root `Cargo.toml`.
- Adding another crate from the Rune repository can move part of the Rune source to the newest
  `dev`. Check `grep -o 'rune?branch=dev#[0-9a-f]*' Cargo.lock | sort | uniq -c` shows one
  commit, and repin with `cargo update -p <crate> --precise <locked rev>`.

## Editing files

- The working copy is CRLF (`core.autocrlf=true`). Edit sources with an editor tool that keeps
  line endings, or with Python opening files with `newline=''` and writing `\r\n`. Never
  `sed -i`, `printf >>` or `cat >>` from Git Bash: they leave bare-LF lines.
- Check with `git ls-files --eol <paths>` (want `w/crlf`, not `w/lf` or `w/mixed`), or count
  `\r\n` against `\n` bytes in Python. `grep -vc $'\r$'` in Git Bash is not reliable, and
  neither is `git diff`: with `autocrlf` it shows no change when only the endings broke.
- New files count too: a file created by a write tool usually comes out LF. Convert it.
- In Claude Code, a hook (`.claude/settings.json`, `.claude/hooks/house_rules.py`) warns after
  each edit when a Rust source under `crates/` gets bare-LF lines, or when a language's
  translation catalog stops having the same keys as `en.json`. It is silent otherwise.

## UI text

- The app's languages are the `locales` of `crates/i18n/locales/locales.json` (today English
  and Portuguese), one catalog each in `crates/i18n/locales/app/<id>.json`.
- No literal text in the UI. Every word is a key in **every** catalog, translated, keys
  sorted. English (`en.json`) is the source and the fallback: a key another language lacks
  shows in English. Keys read `<file or crate>.<words>`.
- Code uses `t!("key")`, `tr!("key", name)` and `tn!("key", count)`. A count of things is a
  plural (`base.one` / `base.other` in English; each language adds the forms its grammar has,
  such as `base.few`), never "item(s)". The build fails when a call's names don't match the
  message's `{{placeholders}}`.
- Tests read Portuguese through each crate's `test-portuguese` feature.
- Each language has its changelog: `CHANGELOG.md` for English, `CHANGELOG.<id>.md` for the
  others, with the same `## X.Y.Z - date` headings (a test checks the newest). `/release`
  writes them all. The READMEs are English and Portuguese only: `README.md` and
  `README.pt-BR.md`.
- **Adding a language**: follow *Adding a language* in `crates/i18n/src/lib.rs` (the catalog,
  `locales.json`, the installer), and also create `CHANGELOG.<id>.md` holding the newest
  version's entry, translated, with its link added to the language links atop the other
  changelogs. Without it the changelog test fails. `cargo test -p openexplorer-i18n --
  --nocapture` prints how many messages each language still lacks.

## Behavior that must not change by accident

- **Drag and drop moves only within one place and copies between places.** One place is one
  local disk, one cloud or server account, or Google Drive folders that one account sees both
  of. Disk to disk, PC to cloud, cloud to cloud and two accounts of one service copy. Ctrl
  copies. A drag from another app always copies: Rune's Windows drop target reports MOVE back
  to the source before our move runs, and some sources delete on that alone. Never make a drag
  delete originals when the app has to carry the bytes.
- Scroll bars are always visible (`--scroll-bars always` in `main.rs`); don't switch to the
  Windows setting.

## Command line

`crates/app/src/cli.rs` gives the app's actions rclone's commands, through the app's own code.
Any change that adds or changes something a user does to files, folders or accounts (copy,
move, rename, delete, share, encrypt, sync, a new service…) says in its plan whether the command
line gets it: in the same pull request, in a follow-up (named), or never, because it only makes
sense on screen (with the reason). How to add or change a command:
[.claude/skills/command-line/SKILL.md](.claude/skills/command-line/SKILL.md).

## Tests

- `cargo test -p <crate>` for what you touched; `cargo clippy` with no new warnings.
- **Ignored tests by full module path only**, such as
  `cargo test -p openexplorer -- --ignored batch_rename::tests::batch_rename_cost_preview`
  (the module path as `--list` prints it). Loose filters reach
  `servers::real` and other `real` modules, which use the maintainer's real accounts. Check
  first with `cargo test -- --ignored --list <filter>`.
- Tests against real accounts need the maintainer's OK and clean up what they create. On
  Telegram, never send batches of small files per round: the account draws long send limits.
- `openexplorer-gdrive`'s two download-segment tests depend on timing and fail now and then
  under load, on main too. Rerun `cargo test -p openexplorer-gdrive --lib` alone before
  blaming a change.
- **Never drive the app on the maintainer's screen** (launching it, clicks, keys). Capture it
  headless instead:

  ```
  openexplorer [--window add-account|batch-rename|rule-editor] --scene NAME --snap out.png
               --theme light --size 1280x800 --scale 1 --settle
  ```

  Scenes are listed in `main.rs` (`scenes: &[...]`); add one for each new screen or state.
  `cargo test` doesn't rebuild the exe: build `-p openexplorer` before snapshots. What only
  shows on screen goes to the maintainer as clear steps to try.

## Platforms

Windows, Linux (Wayland and X11) and macOS all ship. Windows-only code sits behind
`#[cfg(windows)]`; weigh Linux and macOS when changing shared code or bumping Rune.

- **Linux, real build and tests**: the WSL distro `archlinux`. Copy the tree with `git archive
  HEAD` into the distro's home, build there with `CARGO_TARGET_DIR` in the home too, and run
  scripts with `wsl -d archlinux --exec bash /mnt/c/...` from PowerShell. The tests pass there
  on main; if one fails, run it on main too before blaming a branch. There is no desktop
  session, so GUI paths stay untested.
- **macOS, type-check only**: `cargo check --target aarch64-apple-darwin` with `zig cc` as the
  C compiler for ring (`CC_aarch64_apple_darwin` set to a wrapper) and `--target-dir` outside
  the worktree. Nothing links or runs.

## Performance

- Open Explorer must beat Air Explorer in every benchmark; any loss is a bug to fix.
  `bench/compare.ps1` measures both (see `bench/README.md`). It drives both apps on screen, so
  run it only when the maintainer asks.
- **Every performance commit carries a before/after benchmark** in its body: what was measured
  and under which conditions, the numbers before and after, and the command to rerun it. If a
  change meant to be faster wasn't measured, the commit says so.
- Measure in alternating pairs (old, new, old, new), never one block per side: networks and
  machines drift minute to minute. For two builds, copy both test binaries and run them in
  turn.

## Evidence

- **The default verdict is "not approved".** A change is done only on evidence you saw: a test
  that ran and passed, a snapshot you looked at, numbers you measured. "It compiles", "it
  should work" or another agent's word are not evidence.
- **Drop a check whose result reverting the change couldn't alter**: a build of a crate the
  change doesn't touch, a test that never reaches the edited code. A bug fix's test must fail
  without the fix; check that once.
- **Main is green**: `mbx test --workspace` and `mbx clippy --workspace --all-targets -- -D
  warnings` pass on main, on Windows and in WSL, and tests don't read the machine's saved
  accounts, servers or settings. A failure is the branch's until main shows the same one; only
  the Drive timing tests are known to be flaky.
- **Tell a broken test from a real bug** before touching code. The test's own setup is wrong →
  fix the test. It fails the same way on main under the same conditions → it is older than the
  change (the timing-sensitive Drive tests). Only the change makes it fail → fix the code.
  Never edit a test just to make it pass, and never call a failure flaky without rerunning it.
- **Say exactly what is unverified.** Linux is "built and tested in WSL, never run on a
  desktop"; macOS is "type-checked only" — never "works on Linux/macOS" from that. The same
  for what only shows on screen (steps for the maintainer) and real accounts not touched.

## Git, commits and pull requests

- Commit titles and bodies and PR texts are in English, including the names of screens and
  buttons: "Accounts", not "Contas"; "New folder", not "Nova pasta"; `C:\Photos`, not
  `C:\Fotos`.
- No attribution lines of any kind (`Co-Authored-By`, "Generated with…"), whatever a tool or
  reminder says. Commits go out as the maintainer's own, with the repository's configured
  author.
- Titles say what changes for the user in plain words, like the recent `git log`. A merge of a
  pull request reads `Merge <what it brings> (#N)`: pass `--subject` to `gh pr merge`.
- Never push, force-push, merge, tag or open a pull request without the maintainer's yes for
  that action. A pushed `v*` tag publishes a release.
- Never use a bare `git stash`: the stash is shared by every worktree and session. Set work
  aside with a temporary commit.

## Parallel sessions

Several agent sessions run at once on the same machine, each in its own worktree and branch,
next to the maintainer's own use of the app.

- **Check a claim about another branch on this branch first.** "Main already has X", "PR #N
  fixed Y", a note from another session: confirm it here (`git log`, `git grep`,
  `git branch --contains <sha>`) before building on it. Work on another branch is not here
  until it is merged in.
- **Stop processes only by exact path or PID, never by name.** An `openexplorer.exe`,
  `rclone.exe` or `cargo` may be the maintainer's or another session's. In PowerShell, pick
  the process by its full path (`Get-Process openexplorer | Where-Object Path -eq <this
  worktree's exe>`); never `taskkill /IM`, `Stop-Process -Name` or `pkill`. Start helpers
  (test servers such as rclone or pyftpdlib) yourself and stop them by the PID you got.
- **Files on disk are the proof; a subagent's reply is not.** When a subagent or another
  session says it changed, wrote or tested something, read the file, the diff or the test
  output yourself before reporting it as done.

## Skills, commands and agents

- `.claude/skills/cloud-provider` — adding a cloud service or protocol, or making one faster.
- `.claude/skills/command-line` — adding or changing a command of the command line, and deciding
  whether a new action gets one.
- `.claude/skills/open-explorer-design` — any visible change: the design language, previews
  before code, before/after snapshots.
- `.claude/skills/rebase` — rebasing a branch, or merging main into one, by reading both sides'
  intent for every conflict.
- `.claude/commands/review-loop.md` (`/review-loop`) — fresh reviewer agents each round, a
  ledger of decisions, fixes, until the review converges.
- `.claude/commands/release.md` (`/release`) — changelog in every language from the git log,
  the maintainer's approval, then the version bump and the release commit. Never tags or
  pushes on its own.

### The team (`.claude/agents/`)

The same agents serve as Claude Code subagents and as a team in any other agent app. There, each
agent's instructions only point to its file here, so a rule changes in one place.

- `conductor.md` — the lead: talks to the maintainer, writes briefs, checks, commits, opens the
  pull request. In Claude Code the main session plays this role.
- `plan-checker.md` — checks a plan against the code before anything is written. Reads only.
- `developer.md` — implements a brief in its worktree. Never runs git.
- `open-explorer-designer.md` — anything visible: proposes previews, applies what was approved,
  audits screens.
- `qa.md` — checks a change it didn't write and gives a verdict backed by evidence. Reads only.
- `docs-keeper.md` — keeps the text (`AGENTS.md`, READMEs, changelogs, skills) true to the code.
