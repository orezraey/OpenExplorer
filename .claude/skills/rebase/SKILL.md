---
name: rebase
description: Rebase a branch of Open Explorer and resolve each conflict by reading what both sides meant, not by making the markers go away. Use it when asked to rebase a branch onto main or another ref, to move the last commits of a branch onto a new base, or to continue or abort a rebase in progress. The conflict steps also apply when merging main into a branch.
---

# Rebase by intent

A conflict is two changes that disagree, not a syntax error. The resolution is the code both
authors would have written together, in the shape the new base has now.

## Hard rules

- Work only in the current worktree. If `git worktree list` shows the branch checked out
  elsewhere, stop and say where: another session may be using it.
- **Never `git checkout --ours/--theirs <file>`, `git rebase --skip` or deleting a hunk to get
  past a conflict.** Never leave a marker behind. (`Cargo.lock` has its own recipe below.)
- No backup branches or tags. The reflog keeps the old tip: record it and report it as the
  undo path.
- Never `git stash`: the stash is shared by every worktree and session. A dirty tree stops the
  rebase until the user says to commit or drop the changes.
- Nothing that opens an editor. Use `git -c core.editor=true rebase --continue`. `-i` only
  when commits must be dropped or reordered, and then only with `GIT_SEQUENCE_EDITOR` set to
  a script that edits the todo list and `GIT_EDITOR` set to a non-interactive command (show
  the todo list it produces). Folding fixes into earlier commits:
  `git commit --fixup=<sha>`, then
  `GIT_SEQUENCE_EDITOR=true git -c core.editor=true rebase -i --autosquash REPLAY_BASE`, onto
  the base you recorded, not a fresh `origin/main` (another session's fetch may have moved
  it). A fixup of lines a later commit also touches will conflict: resolve it as in §3, or
  keep it as its own commit.
- Never push or force-push. If the branch was already pushed, say it now needs a force-push
  and ask.
- Ask the user only about real contradictions (step 4 of *Each conflict*), never about
  something reading would settle.

## 1. Plan

Read the request: `onto <ref>` → `git rebase <ref>`; `<branch> onto <ref>` →
`git rebase <ref> <branch>`; `last N commits of <branch> onto <ref>` →
`git rebase --onto <ref> <branch>~N <branch>`; `continue` → step 4; `abort` →
`git rebase --abort` and report the tip it restored. When the user gives a literal command,
resolve its refs and show the commits it would replay; if that disagrees with what they
described, say so and propose the corrected command.

Record and print:

- `ONTO`: the new base's sha, subject and date (a remote ref is a local snapshot: ask before
  fetching if it looks old).
- `REPLAY_BASE`: `git merge-base ONTO <branch>`, or the `--onto` base.
- `OLD_TIP`: `git rev-parse <branch>`, the undo path.
- The commits to replay: `git log --oneline REPLAY_BASE..OLD_TIP`.
- Files both sides touched, where conflicts will be:
  `comm -12 <(git diff --name-only REPLAY_BASE OLD_TIP | sort) <(git diff --name-only REPLAY_BASE ONTO | sort)`.

If the replayed range has merge commits, say so and ask whether to flatten them (the default)
or keep them with `--rebase-merges`.

## 2. Start

`git -c core.editor=true rebase [--onto ONTO] [REPLAY_BASE] <branch>`

Keep git's automatic merge of hunks that don't overlap; don't redo them by hand.

## 3. Each conflict

During a rebase the sides look reversed. Stage 2 (`HEAD`, "ours") is the **new base** plus the
commits already replayed. Stage 3 (`REBASE_HEAD`, "theirs") is **the commit being moved**.
(In a merge of main into a branch, stage 2 is the branch and stage 3 is main; read
`MERGE_HEAD` for `REBASE_HEAD`, `git merge-base HEAD MERGE_HEAD` for `REPLAY_BASE`, `HEAD`
for `OLD_TIP` and `MERGE_HEAD` for `ONTO`, and finish with `git -c core.editor=true commit`
instead of `rebase --continue`.) Confirm it once
with `git show :2:<file>` against content you know is upstream.

1. **Read the three sides**: `git show :1:<file>` (base), `:2:` and `:3:`. For a big file,
   save them to the scratchpad and diff them in pairs, or rebuild the conflict with the base
   shown: `git checkout --merge --conflict=zdiff3 -- <file>` (before any edit).
2. **Learn the moved commit's intent**: `git log -1 --format='%h %s%n%n%b' REBASE_HEAD`,
   `git show REBASE_HEAD -- <file>`, and the series around it
   (`git log -p REPLAY_BASE..OLD_TIP -- <file>`). If a later commit in the series rewrites the
   same lines, don't resolve into something it will contradict.
3. **Learn the new base's intent**: `git log --oneline REPLAY_BASE..ONTO -- <file>`, then
   `git show <sha> -- <file>` for the relevant ones, or `git log -L <a>,<b>:<file>
   REPLAY_BASE..ONTO` for one region. If the code moved or vanished, find where:
   `git log -S<symbol> REPLAY_BASE..ONTO`.
4. **Write both intents, one sentence each, in the running report before editing.** If you
   can't, read more. Then:
   - The base refactored, renamed or moved the code → apply the commit's change in the new
     shape and place.
   - The base already does the same thing another way → keep the base's version, add only what
     is still missing.
   - Both sides add to the same list, match, enum or table → keep both, in a sensible order.
   - The base deleted what the commit changed → apply the behavior where it lives now; never
     bring deleted code back to host a patch.
   - **Real contradiction** (the base removed the feature the commit extends, changed the
     meaning the commit depends on, or both changed the same visible behavior in opposite
     directions) → ask the user: the file and region, one sentence per side naming the commits,
     and 2–4 concrete options (keep the base's behavior and drop this part / port the change
     to the new meaning / keep both under a condition / …). Put the option you recommend
     first, marked (Recommended), each with one plain sentence on what the user would notice:
     the maintainer doesn't read code. Wait for the answer; never continue past an open
     question.
5. **Verify, then continue**:
   - `grep -nE $'^(<{7}|\\|{7}|>{7})( |\r?$)|^={7}\r?$' <file>` (Git Bash) prints nothing. It
     matches only whole marker lines, CRLF included, not the `=====` rules of
     `THIRD-PARTY-NOTICES.txt`.
   - `git diff REBASE_HEAD^ REBASE_HEAD -- <file>`: every part of the original change is
     accounted for in the result.
   - `git add <file>`, then `git -c core.editor=true rebase --continue`.
   - For a commit that had a conflict in Rust code, `cargo check -p <crate>` (through mbx in a
     worktree, see `AGENTS.md`) before going on: it catches renames and signature changes
     that merged cleanly but no longer fit.

### This repository's usual conflicts

- **`Cargo.lock`**: don't merge it by hand. Write the new base's version
  (`git show :2:Cargo.lock > Cargo.lock`), let Cargo add what the moved commit's manifests
  need (`cargo metadata --format-version 1 > /dev/null`), and check Rune is still one commit:
  `grep -o 'rune?branch=dev#[0-9a-f]*' Cargo.lock | sort | uniq -c`. This is a regeneration,
  not taking a side.
- **The catalogs in `crates/i18n/locales/app/`**: keep both sides' keys, sorted, the same
  keys in every language. The same key with two different texts is an intent conflict.
  A moved commit from before the catalogs that still calls `t("pt", "en")` must become keys.
- **`CHANGELOG*.md`**: keep both entries; every language keeps the same `## ` headings.
- **CRLF**: the working copy is CRLF. Resolve with an editor tool or Python with
  `newline=''`, never Git Bash `sed -i`.

## 4. Continue an interrupted rebase

Rebuild the picture before touching anything: `git status`, `git log -1 REBASE_HEAD`,
`git log --oneline ONTO..HEAD`, the todo list in `$(git rev-parse --git-path rebase-merge)`.
If the state isn't clear, stop and report it as it is: don't abort to tidy up.

## 5. Check the whole result

- `git range-diff REPLAY_BASE..OLD_TIP ONTO..HEAD`: read it commit by commit. Each commit should
  map one to one; explain every changed diff and every commit that disappeared. Don't report
  success before reading it.
- An empty commit (its change already in the base) may be dropped only after comparing its
  intended result with `ONTO`; record it with that evidence.
- `git diff --stat ONTO..HEAD`: a file shown as fully rewritten (all lines removed and added)
  that the branch only touched in places means a resolution replaced it whole. Find out why.
- Files with repeated, near-identical blocks (`.github/workflows/*.yml`, the catalogs): read
  `git diff ONTO..HEAD -- <file>` whole even when it merged cleanly. Git can land an
  automatically merged hunk in the wrong block: a rebase once moved `OPENEXPLORER_RELEASE`
  off the Windows build step with no conflict.
- `git ls-files --eol <every resolved file>` shows `w/crlf`. With `autocrlf`, git's diffs
  don't show line endings that broke, so check them here and convert any `w/lf` or `w/mixed`.
  `Cargo.lock` is the exception: Cargo always writes it LF, and git normalizes it.
- Build and test what the conflicts touched (see `AGENTS.md`) and report the real result.

## 6. Report

- The command, and `OLD_TIP` as the undo path (`git reset --hard <OLD_TIP>`, also in
  `git reflog <branch>`).
- Commits replayed and dropped, with the reason for each drop.
- One line per conflict: the file, both intents, the resolution.
- Each question asked and the answer.
- Anything resolved with low confidence, named so the user can look at it.
- Whether the branch needs a force-push (not done).
