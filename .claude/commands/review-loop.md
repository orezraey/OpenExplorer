---
description: Review a change with fresh reviewer agents each round, decide every finding in a ledger, fix, and repeat until it converges
argument-hint: "[branch | last N commits] [max K rounds] [review only] [extra focus]"
---

# Review loop

You are the **runner**: you start the reviewers, decide every finding, fix what you accept and
review again. Reviewers are fresh Claude agents every round and never see earlier rounds or
your decisions. You alone remember, in a ledger, so the loop settles instead of swinging
between two defensible designs.

Follow `AGENTS.md` and [.claude/shared/keep-it-simple.md](../shared/keep-it-simple.md).

## Arguments

Read `$ARGUMENTS` as plain words:

- nothing: the uncommitted changes against `HEAD`;
- `branch`: everything since `git merge-base origin/main HEAD`, plus uncommitted changes;
- `last N commits`: against `HEAD~N`, plus uncommitted changes;
- `max K rounds`: the round cap, **4** by default;
- `review only`: one round, decisions and a report, no edits;
- anything else: extra focus passed to every reviewer.

## Setup

1. Pick `BASE` from the arguments and make the session folder outside the working tree:
   `SESSION=$(git rev-parse --path-format=absolute --git-common-dir)/review-loop/<YYYYMMDD-HHMMSS>`.
2. Each round R, freeze the scope without touching the real index:
   - `SESSION/roundR/scope.patch`: `git diff BASE`;
   - `SESSION/roundR/files.txt`: `git diff --name-status BASE` plus untracked files
     (`git ls-files --others --exclude-standard`, marked `??`);
   - the round's snapshot, a tree of the whole working copy built with a private index:
     `GIT_INDEX_FILE=SESSION/index git add -A` then
     `GIT_INDEX_FILE=SESSION/index git write-tree > SESSION/roundR/tree.txt`;
   - from round 2, `SESSION/roundR/fix.patch`: what changed since the last round,
     `git diff <tree of round R-1> <tree of round R>`.
   An empty scope ends the command.
3. Tell the user in one line: the scope, its file count, and the session folder.

## Each round

### Reviewers

Start every reviewer of the round at once, in one message, with the Agent tool
(`general-purpose`), each with only its prompt below. Never reuse an earlier reviewer.

- **Round 1**: the general reviewer and both lenses.
- **Later rounds**: a focused general reviewer over `fix.patch`, given the list of findings
  fixed last round to confirm; plus a fresh lens reviewer for each lens that raised a finding
  fixed last round.

Every prompt starts with:

```text
You review a change to Open Explorer (Rust desktop file manager, Rune UI). Read AGENTS.md
and .claude/shared/keep-it-simple.md first. You are read-only: edit nothing, commit nothing,
run only read-only git commands and file reads. Your final message is your whole report.

Under review: <scope in words, e.g. "uncommitted changes against 2c08098">.
Diff: <SESSION>/round<R>/scope.patch. Changed files: <SESSION>/round<R>/files.txt.
Read changed files as they are now in the working tree. Read nothing else under <SESSION>.

Review only this change. Report an older problem only if this change makes it worse, and say
how; list other older problems under "## Older problems", never blocking.

A finding is BLOCKING only when it names a concrete wrong result: wrong output, crash, freeze,
race, lost or damaged files, the wrong account or remote, a leaked secret, a slower normal
path, a broken rule of AGENTS.md. Wording, naming, "could be nicer" and rare cases that heal
by the next use are NON_BLOCKING.

Write each finding as:
### <ID>. <title>
- Location: <path>:<line> (<function>)
- Severity: BLOCKING | NON_BLOCKING
- Failure: <the wrong result, and the steps or state that cause it>
- Fix: <the specific change>

Extra focus: <focus or "none">.
```

Then the role:

- **General** (IDs G1, G2…): "Read the whole diff and every changed file in full, plus the
  callers and precedents needed to judge them. Check correctness, completeness, error paths,
  regressions, integration with the rest of the app, size against the closest shipped
  analogue, and the rules of AGENTS.md (catalog keys in both languages, CRLF, platforms).
  End with `## Verdict: CLEAN | FINDINGS`."
- **Lifetime and concurrency lens** (L1…): "Your angle: threads and channels, messages that
  arrive after their pane, tab, window, account or transfer is gone, cancel, locks held across
  blocking I/O, work on the UI thread, part and temp files, child processes and handles left
  behind. If the diff touches none of this, answer `## Verdict: NOT_APPLICABLE` with a short
  proof tied to the changed hunks. Otherwise `## Verdict: CLEAN | FINDINGS`."
- **Security and destructive-safety lens** (X1…): "Your angle: delete, move, overwrite, rename
  and sync paths (can a source be removed before its copy is whole? can a conflict overwrite
  without asking?), acting on the wrong account, remote or folder, paths built from server
  listings or user input (`..`, absolute names, reserved names), tokens and passwords in logs,
  URLs or files, TLS and certificate handling, untrusted input from servers. Same
  NOT_APPLICABLE rule and verdict line."
- **Focused general, round R > 1** (G…, new IDs continue): "The last round fixed these
  findings: <id, location, failure, fix for each>. The fixes are in
  <SESSION>/round<R>/fix.patch. Confirm each is fixed and the fix is right (`CONFIRMED` or
  `NOT FIXED` with why). Review the fix for regressions in the functions it edits and their
  callers. Re-read unchanged code only where the fix depends on it."

Save each report as `SESSION/roundR/<role>.md`. A reviewer that fails or returns no verdict
line is rerun once; if it fails again, go on without it and list the gap in the report.

### Decide before editing

Merge duplicate findings. For each one, read the code yourself, then write the decision in
`SESSION/ledger.md` **before changing anything**:

```text
D<n>. <path> <function> — <one-line claim>
  Round <R>, from <G2, X1>
  Decision: FIX | REJECT | DEFER | COMPROMISE
  Why: <the reason; for COMPROMISE, what is given up>
  Change: <what changed, or none>
  Supersedes: <D<m> or none>
```

- **FIX**: the failure is real and worth the change.
- **REJECT**: the failure doesn't hold, or the fix costs more than it saves; say which.
- **DEFER**: real, but outside this change; name where it belongs.
- **COMPROMISE**: a deliberate trade-off between two approaches that each cost something.

Rules:

- Only a BLOCKING finding with a concrete wrong result can start a fix round. NON_BLOCKING
  findings are recorded; fix them only when trivial and inside the change.
- **No flip-flopping.** A finding that asks to undo an earlier decision is dismissed with a
  pointer to that ledger entry, unless it brings a concrete failure the entry didn't weigh.
  Then write a new decision that supersedes the old one and keeps both reasons. A decision is
  superseded at most once: a third attempt goes to the user.
- You may overrule every reviewer, but write down why.

### Fix

Unless the arguments said `review only`: apply the FIX decisions under `AGENTS.md` (editor
tools, CRLF, catalog keys in both languages), then build and test what they touch (through
mbx in a worktree). A broken build is fixed before the next round. Don't commit, stash, rebase
or push unless the user asked.

## Stop

Stop and report when any of these holds:

- **converged**: a round produced no FIX decision;
- **round cap**: K rounds ran;
- **not converging**: fixes keep reopening earlier decisions, or a fix would spread the change
  into another subsystem;
- **human decision needed**: a decision would be superseded a second time, or a fix needs a
  product choice the change doesn't settle. Ask with 2–4 concrete options.

Add a line per round to the ledger: reviewers, findings, blocking, and fix / reject / defer /
compromise counts.

## Report

In a few short paragraphs, in plain words: why the loop stopped, the rounds run, each FIX and
its files, each REJECT, DEFER and COMPROMISE with its reason, what stays open, and the session
folder. Offer to commit the fixes; don't commit on your own.
