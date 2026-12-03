---
description: Write the changelog for a new version from the git log, wait for approval, then bump the version and commit
argument-hint: "[version, e.g. 0.8.0]"
---

# Release: changelog, version, commit

Prepares a release commit. It never tags and never pushes: a pushed `v*` tag makes
`.github/workflows/release.yml` build and publish the release for Windows, Linux and macOS.

Version asked for: `$ARGUMENTS` (empty means: propose one).

## 1. Start clean

- `git status --porcelain` must be empty. Otherwise stop and ask the user to commit or drop the
  changes (never stash).
- Say which branch and commit this runs on. A release normally goes on `main`; if this is
  another branch, say so in one line before going on.

## 2. Find what changed

- `git fetch origin --tags`, then the last release: `git tag --list 'v*' --sort=-v:refname`,
  first line.
- The top `## X.Y.Z - date` heading of `CHANGELOG.md` must be that tag's version. If it is
  newer, an entry for an unreleased version already exists: show it and ask whether to extend
  it or start over.
- Read the work since the tag, pull requests first:
  `git log --first-parent --format='%h %s%n%b' <tag>..HEAD`. Open a pull request's own commits
  (`git log <merge>^1..<merge>^2`) only when its merge message doesn't say what the user gets.
- The version: the one asked for, else the next patch (`0.7.2` → `0.7.3`). Propose a minor
  bump (`0.8.0`) when a big new feature or a change in how something familiar works lands.
  Tell the user the version you picked with the entry in step 4.

## 3. Write the entry, in every language

The app's languages are the `locales` of `crates/i18n/locales/locales.json`. English is
`CHANGELOG.md`; every other language has its own `CHANGELOG.<id>.md` (`CHANGELOG.pt-BR.md`).
The release workflow cuts this version's part of each one, and the app shows it in that
language.

1. Write the new entry at the top of `CHANGELOG.md`, under the line of language links.
2. Translate it into each other language, at the top of its `CHANGELOG.<id>.md`.
3. A language without its file yet (added since the last release): create
   `CHANGELOG.<id>.md` like `CHANGELOG.pt-BR.md` (a title in that language, a link back to
   `CHANGELOG.md`), holding this version's entry only. Add its link to the line of language
   links at the top of `CHANGELOG.md` and of every other changelog.

Use the editor tools: the files are CRLF. Never change older entries.

Follow the style of the newest entries (0.7.x):

```text
## X.Y.Z - YYYY-MM-DD

Open Explorer X.Y.Z <one sentence: the two or three things this version brings>.

### Before you update        (only while a note still applies; copy it from the last entry
                              and update its version number)
### <Area>                   (one section per area the user sees: Drag and drop, Sync,
                              Google Drive between accounts, Languages, …)
### Other improvements       (small things that fit no area)
### Fixes                    (last)
```

- Each bullet is one or two plain sentences on what the user sees or can do now, in the words
  of the app's own screens. No code names, crate names, commit hashes or PR numbers.
- Leave out what users don't see: refactors, tests, CI, the build cache, agent tooling,
  dependency bumps with no visible effect.
- Fold many commits about one feature into one or two bullets.
- **Fixes** lists only what was broken in a released version: check that the commit that broke
  it is in the last tag (`git merge-base --is-ancestor <commit that broke it> <last tag>`). A
  fix of something that came after the tag, or a change that only undoes a workaround, is left
  out.
- **Before you update** stays only while what it warns about can still happen to someone
  updating from a version still in use; say in step 4 whether you kept it and why.
- Every translation has the same `## X.Y.Z - YYYY-MM-DD` heading, byte for byte, and the same
  sections and bullets. No `## ` line inside an entry: the release workflow cuts each entry at
  the next one.
- Name screens, buttons and options as the app names them in that language: find the English
  label in `crates/i18n/locales/app/en.json` and read the same key in `<id>.json`.

## 4. Stop for approval

Tell the user the version and that the changelogs are ready, with a link to each and the
languages written, and a short summary of the entry in their language. **Wait for an explicit yes.** Apply any changes they
ask for and ask again. Nothing below runs before the yes.

## 5. Bump the version

- Set `version` under `[workspace.package]` in the root `Cargo.toml`. Every crate inherits it.
- `cargo update --workspace` to write it into `Cargo.lock`.
- `git diff Cargo.lock` must show only the workspace's own `openexplorer*` packages changing
  version. The Rune commit must not move:
  `grep -o 'rune?branch=dev#[0-9a-f]*' Cargo.lock | sort | uniq -c` shows the same single
  commit as before.
- Run the test that checks every language's changelog starts with the newest version and has
  notes under it:
  `cargo test -p openexplorer every_language_has_the_newest_changelog_entry` (through mbx in a
  worktree, see `AGENTS.md`).
- Regenerate the third-party licences the app shows (Options › General › About):
  `python tools/third_party_notices.py`. If `crates/app/THIRD-PARTY-NOTICES.txt` changed,
  it goes in the release commit too.

## 6. Commit

Stage only the `CHANGELOG*.md` files, `Cargo.toml`, `Cargo.lock` and, when it changed,
`crates/app/THIRD-PARTY-NOTICES.txt`, and commit
with a message written to a file (`git commit -F`), in English, with no attribution lines:

```text
Version X.Y.Z: <the same two or three things, short>

The changelog says what X.Y.Z brings over <previous>, for the people who use the app: <one
paragraph naming each section's points in plain words>. <Whether it keeps the Before you
update note.>
```

## 7. Report and ask

Show `git log -1 --stat`. Then ask before each of these, separately; never do one without its
own yes:

- pushing the commit (to `main`, or opening a pull request if it is on another branch). Just
  before, `git fetch origin` and read `git log --oneline HEAD..origin/main`: when `main` moved
  and nothing there is visible to users, `git rebase origin/main`, rerun the changelog test,
  and push; when something is, add it to the entry and ask for approval again;
- tagging: `git tag vX.Y.Z <commit on main>` and `git push origin vX.Y.Z`. The tag must match
  the version in `Cargo.toml` and point at the commit that is on `main`. Pushing it publishes
  the release.

After the tag: `gh run list --workflow release.yml` shows two runs. The version commit's push to
`main` starts a build-only run (it changed `Cargo.lock`); the release is the run whose branch is
`vX.Y.Z`. When it ends, `gh release view vX.Y.Z` must list the packages of the three platforms
(Windows setup and portable, Linux `.tar.gz`, macOS `.zip`), `checksums.txt`,
`checksums.txt.sig` and one `release-notes.<id>.md` per language other than English.
Report it done only after that.
