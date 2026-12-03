---
name: open-explorer-design
description: Open Explorer's design language and the way to design with the user. Use it whenever a screen, dialog, menu, panel, form, pill, list or any other visible part of the app is created, changed or reviewed — even a small one — so it looks like the rest of the app (the redesign of PR #56) and the user sees a preview before any code changes.
---

# Designing a screen of Open Explorer

The app has one design language, built screen by screen with the user in PR #56: the look of
**Options** (Opções). Every new or changed screen follows it. The user decides how things look:
nothing visible changes in the code before they have seen it and said yes.

The parts and their exact values are in [reference/look.md](reference/look.md). Read it before
drawing anything.

## How to work with the user

Always this order; never skip a step because the change looks small.

1. **Look first.** Find the code of the screen and capture it as it is today with a headless
   snapshot (see *Snapshots* below). Name what's off: what doesn't match the look.
2. **Preview before code.** Draw the proposal with the visualize tool (`show_widget`, mockup)
   before editing any file:
   - a new screen, or a big change: the proposal, and up to three options when the right
     answer isn't clear (label them A, B, C, each with one line on what differs);
   - a small dialog or a tweak: the current look and the proposal side by side.
   Ask one question: apply it, or adjust. Wait for the answer.
   If the user says they don't see the preview, write it as an HTML file in the scratchpad,
   render it with `& "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
   --headless=new --screenshot=<out.png> --window-size=W,H file:///...`
   and send the PNG with SendUserFile.
3. **Apply** what was approved, with the shared helpers of the reference (never a look of its
   own). Keep what the user liked from an earlier version when they say so.
4. **Show before and after.** Build (`cargo build -p openexplorer`), snapshot the same scenes
   as in step 1, put each before next to its after in one image (Python + PIL), and send it
   with SendUserFile. Light theme always; dark too when the change touches colours. What the
   system draws (native menus and dialogs) can't be captured headless: use the preview's
   mockup as the before, and say so.
5. **Ask before committing.** Commit only after the user says so. One commit per screen or
   group of screens, title and body in English, no attribution lines.

When the user rejects a proposal, don't defend it: ask what bothers them (colours, size, empty
space, weight) or show options. When they name a real app or screenshot as reference, match
its proportions, not just its parts.

Replies to the user are in Portuguese (pt-BR); code, comments, commits and PR texts in English.

## Snapshots

Never open the app on the user's screen. Capture it headless, always through `tools/snap.ps1`:

```
pwsh tools/snap.ps1 -Theme Light [--window add-account|batch-rename|rule-editor] --scene NAME --snap out.png --size 1280x800 --scale 1 --settle
```

- `-Theme Light|Dark` picks the app's theme. Run bare, the exe reads the user's own settings:
  their saved theme wins over `--theme` (which only sets the system's), and their accounts and
  e-mails show in the picture. The script gives each run an empty settings folder. A local
  pane still lists the user's real Desktop: crop it or use a scene with mock content before a
  picture goes into a pull request.
- Scenes are listed in `main.rs` (`scenes: &[...]`); add one for every new screen or state
  you change, so it can be captured again later.
- `cargo test` doesn't rebuild the exe: run `cargo build -p openexplorer` before snapshots.
- The Procurar pasta window (`sync-picker`) can't be captured headless (it comes out black).

## Text

- No literal text in the UI: every word is a catalog key (`t!`, `tr!`, `tn!`) in every
  language's catalog in `crates/i18n/locales/app/`, keys sorted, English the source.
- Sentence case, short labels, no trailing period on labels and titles.
- Long instructions don't fill the screen: they go behind an (i) tip (see the reference).

## Checks before showing the result

- `cargo build`, `cargo test -p openexplorer` and `cargo clippy -p openexplorer` (no new
  warnings).
- Sources are CRLF: edit with the Edit tool or Python with `newline=''`; check with
  `git ls-files --eol` that nothing became LF or mixed.
- The window at its narrowest (900×700) still fits: nothing cut, nothing pushed outside.
