# Keep it simple

The maintainer's rule for every plan, change, review and fix: **do the simplest thing that
fully does what was asked**, works well and fast on the normal path, and never reaches one of
the outcomes below. Everything beyond that has to earn its place or come out: code, layers,
options, checks, tests, documents, steps. When two designs both work, take the simpler one,
even if it is a little worse in a rare case.

## What too much looks like

- **Scope**: features, options or settings nobody asked for; cleanups on the side.
- **Structure**: a trait with one implementation, a manager or registry around one call, a
  state machine over a straight flow, a new module where an existing function fits.
- **Generality**: solving the general problem when one case was asked; hooks "for later".
- **Defensiveness**: checks for states the code can't reach, fallbacks for fallbacks.
- **Reinvention**: a new mechanism where the app already has one, or a stricter copy of it.
- **Process**: tests, benchmarks or documents beyond what proves the result.

## The only reasons to go further

These must never happen in a file manager. Prevent each one the change can reach, and say how:

- **Lost or damaged files**: a delete, move, overwrite or sync that removes or corrupts data
  the user didn't mean to lose; a move that deletes the source before the copy is whole.
- **The wrong place**: acting on another account, remote, drive or folder than the one shown.
- **Leaked secrets**: tokens, passwords or keys in logs, URLs, files in the repository, or
  sent to the wrong host.
- **A frozen UI**: blocking work on the UI thread, a deadlock, a crash.
- **Wrong shown as right**: a listing, size, date, progress or result that doesn't match what
  is really there, such as a cached folder shown as current or a failed copy shown as done.
- **A slower or worse normal path**, the thing users do nearly every time.
- **A state that never heals**: stuck until the user does something by hand, or failing on
  every start.

## Rare cases only have to heal

An interrupted transfer, a cancel, a dropped connection, a server error, two requests at once,
odd input, a timing nobody makes on purpose: these only have to end correct again by the next
use, retry or restart. They don't need the best possible outcome.

- Fail and start over rather than resume, unless resuming is the feature (big downloads).
- Throw away what was unfinished (a part file) rather than journal it.
- Reset a rare in-between state rather than preserve it exactly.
- Join or serialize two requests for the same thing rather than coordinate them.
- Retry once, or let the user's next action retry, rather than build a retry state machine.
  Provider rules that exist for a reason stay: backoff on 429, `Retry-After`, token renewal.
- Keep state on the UI side; send only blocking or heavy work to a thread and take its result
  back. Drop late results by checking a counter or id.
- Reject unusual input clearly rather than interpret every variant of it.

## The closest shipped feature sets the level

The nearest thing already in the app (another provider's crate, another dialog, another
transfer path) sets how much structure and how many guarantees are allowed. When it handles a
case simply, so does the new code. Going past it needs one of the reasons above, written in the
plan or the commit. A change several times the size of its closest analogue is too much until
shown otherwise.

## Simple is not sloppy

Simplicity never excuses a broken or slow normal path, a reason-above outcome, copying code a
shared helper already covers, ignoring the conventions in `AGENTS.md`, or a hack the next
change has to work around. The goal is the smallest correct change in the code's existing
shape.

## In reviews

- A finding blocks when it shows a broken or slower normal path, a reachable outcome from the
  list above, or a requested case that fails.
- A rare-case finding that reaches none of them and heals by itself does not block, even if
  the change introduced it. Say how it heals.
- Machinery the change added without a reason is a valid finding; its fix is deletion.
- When one mechanism keeps producing rare-case bugs, replace it with a simpler shape instead
  of adding another layer.
