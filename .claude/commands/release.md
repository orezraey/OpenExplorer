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

## 3. Write the entry, in both languages

Write the new entry at the top of `CHANGELOG.md` (under the language link) and the same entry
in Portuguese at the top of `CHANGELOG.pt-BR.md`. Use the editor tools: the files are CRLF.
Never change older entries.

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
- The Portuguese entry has the same `## X.Y.Z - YYYY-MM-DD` heading, byte for byte, and the
  same sections, translated with the Portuguese names of the app's screens and buttons. No
  `## ` line inside an entry: the release workflow cuts each entry at the next one.

## 4. Stop for approval

Tell the user the version and that both files are ready, with a link to each, and a short
summary of the entry in their language. **Wait for an explicit yes.** Apply any changes they
ask for and ask again. Nothing below runs before the yes.

## 5. Bump the version

- Set `version` under `[workspace.package]` in the root `Cargo.toml`. Every crate inherits it.
- `cargo update --workspace` to write it into `Cargo.lock`.
- `git diff Cargo.lock` must show only the workspace's own `openexplorer*` packages changing
  version. The Rune commit must not move:
  `grep -o 'rune?branch=dev#[0-9a-f]*' Cargo.lock | sort | uniq -c` shows the same single
  commit as before.
- Run the test that checks both changelogs share the newest heading:
  `cargo test -p openexplorer every_language_has_the_newest_changelog_entry` (through mbx in a
  worktree, see `AGENTS.md`).

## 6. Commit

Stage only `CHANGELOG.md`, `CHANGELOG.pt-BR.md`, `Cargo.toml` and `Cargo.lock`, and commit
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

- pushing the commit (to `main`, or opening a pull request if it is on another branch);
- tagging: `git tag vX.Y.Z <commit on main>` and `git push origin vX.Y.Z`. The tag must match
  the version in `Cargo.toml` and point at the commit that is on `main`. Pushing it publishes
  the release.
