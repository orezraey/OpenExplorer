---
name: command-line
description: Playbook for Open Explorer's rclone-style command line (`crates/app/src/cli.rs`): adding a command or a flag, changing one, and deciding whether a new user action gets one. Use it whenever a change adds or changes something a user does to files, folders or accounts (copy, move, rename, delete, share, encrypt, sync, a new service) and its plan must say whether the command line gets it, when touching a command's flags, output or help, or when a new protocol stops `cli.rs` from compiling.
---

# Adding or changing a command

`openexplorer <command>` runs rclone's commands on the accounts and servers added in the app,
without a window. It all lives in `crates/app/src/cli.rs`; the Windows launcher
(`crates/cli-launcher`) forwards every argument and needs nothing for a new command. Engine
changes reach the commands by themselves; a new action reaches them only when someone decides.

Keep it simple ([../../shared/keep-it-simple.md](../../shared/keep-it-simple.md)): the closest
existing command sets the shape, the flags and the output of a new one.

## Deciding: same pull request, follow-up or never

Every change that adds or changes something a user does to files, folders or accounts says in
its plan whether the command line gets it (`AGENTS.md`, *Command line*):

- **In the same pull request**, or **in a follow-up**, named in the plan.
- **Never**, only for what makes sense on screen alone, with the reason: it changes how things
  look or are arranged and nothing in a file, folder or account (previews, layout, panes and
  tabs, hover, themes, selection gestures, window placement). Changing files, folders or
  accounts, or reading what a script would want (listings, sizes, space), is never screen-only.
- A new way to reach something a command already does (a menu, a shortcut, a drag) answers by
  naming that command.

## Before writing code

1. **Names from rclone**: its command and flag names (`copyto`, `purge`, `--dry-run`,
   `-u`/`--update`, `-P`/`--progress`, `--transfers`, `-R`, `--max-depth`, `--one-way`) and,
   where rclone has the same command, its output layout (`lsf` folders end in `/`, `lsjson`'s
   `Path`, `Name`, `Size`, `ModTime`, `IsDir`, the `ls`/`lsl`/`lsd` columns). A flag rclone
   lacks gets a plain name, as `--permanent`. Where the app is safer than rclone's default, keep
   the app's way and say it in rclone's terms (`copy` skips existing files, "like rclone's
   `--ignore-existing`").
2. **Find the function the GUI calls** for the action, and the closest command to follow.

## Building it

- **Wiring**: the name in `handles` (or the app opens its window), a `Command` variant, a
  `HelpTopic`, its arm in `parse_args` (`--help`/`-h` first) and in `execute`, and its help in
  `help_text_with`. A wrong flag or count (`cli.unknown_flag`, `err_missing_arg`,
  `err_too_many_args`) is refused before anything runs.
- **The app's code, never a second implementation**:
  - copies and moves: `actions::transfer_to`, through `run_transfer_locs`, conflicts answered by
    `actions::answer_conflict` (`Choice::Skip`, `Choice::ReplaceNewer` with `-u`);
  - deletes: `actions::ask_delete_item`, then `actions::delete`, or `actions::purge` when it
    opened `Dialog::Purge`;
  - renames: `actions::ask_rename_item` + `actions::submit_name` (`rename_via_app`), the name
    checked by `actions::name_problem`;
  - comparing and mirroring: the Sync engine (`sync::start_compare`, `sync::start_sync`);
  - listings: the pane loader, `crate::switch` + `crate::poll` (`list_pane`), and
    `sync::scan_location_limited` below the first level; missing folders: `ensure_folder`.

  Poll as the window would, and answer every dialog the action opens: one left open hangs it.
- **Headless state** from `init_state`: memory-only cache, empty history, hidden items shown.
  Nothing is saved, neither settings, history nor syncs: change a setting in memory only, as
  `apply_transfer_limit` does, and keep a sync pair out of the saved ones
  (`active_saved_id = None`).
- **Remotes**: Google Drive accounts are `gdrive-<email>` (`collect_remotes`); every other
  account and server is named by `server_remote_name`, an exhaustive `match` on `Protocol`, so a
  new protocol doesn't compile until the command line names it (its label: `server_service`).
  Paths print back through `display_location` / `display_item`.
- **`about`** reads the space of Google Drive, MEGA, Dropbox and OneDrive, and of the disk
  holding a local path (`mounts::space`, what Este Computador shows), and answers
  `cli.about_not_supported` elsewhere (B2, Telegram, servers). `cmd_about` names every
  `Protocol`, so a new one doesn't compile until it reports space or says it can't.

## Safety every command keeps

- **`--dry-run`** on what deletes, moves or mirrors (`move`, `moveto`, `sync`, `deletefile`,
  `purge`; `copy` and `copyto` have none): each planned change on standard output, nothing
  created, not even a missing destination.
- **Permanent deletes need `--permanent`**, decided by `actions::deletes_for_good` as the app's
  Delete decides (directly in `sync`, through `ask_delete_item` in `deletefile` and `purge`).
  The refusal comes before `--dry-run` and before any change; where there is a trash,
  `--permanent` still uses it.
- **Overlapping folders are refused** before anything is created: `check_dest_relation` (the
  same folder, or the destination inside the source) and, for `sync`, the source inside the
  destination (`cli.source_inside_dest`).
- **Nothing is deleted after a failed copy**: a move takes each item off the source only after
  it arrived; `sync` runs the copies with its deletions switched off, and the deletions only
  when every copy is `Done` (`cli.sync_deletes_skipped`).
- **A delete or a rename is proved by listing again** (`cmd_delete`, `run_purge_and_verify`,
  `rename_via_app`): an item still there is an error, whatever the status said.
- **Names that differ only in case or accents** (`Docs` / `docs`, `ção` / `ÇÃO`) compare with
  `names_match`: folded on Windows disks and servers, exact on Google Drive; on the PC the disk
  decides (`dest_has_name`), and `sync` pairs them in `case_twins`. NFC and NFD spellings are
  not paired: say what the command does with them.
- **Links and junctions are never followed**: listings skip them with `cli.notice_skipped_link`
  (`is_local_link`), and `sync` leaves a link, and what is under it, alone.
- **Roots are refused** as what to delete or as a `copyto`/`moveto` target
  (`cli.cant_delete_root`, `cli.invalid_dest_path`).

## Output

- Every word is `t!`, `tr!` or `tn!` with a `cli.*` key in every catalog
  (`crates/i18n/locales/app/<id>.json`), in the system's language. What a script reads goes to
  standard output (listings, `size`, `about`, `speedtest`, dry-run plans, `--json`); per-item
  lines, notices, progress and the closing totals of copies, moves, `check` and `sync` go to
  standard error.
- `--json` prints one object on standard output instead of the closing totals, from a
  `#[derive(Serialize)]` struct with fixed English keys (`TransferStatsJson`, `SyncStatsJson`),
  the same in every language. `--json` with `--dry-run` is a usage error
  (`cli.json_and_dry_run`).
- Exit codes are the constants atop `cli.rs`: `EXIT_OK` (0) when everything worked, `EXIT_ERR`
  (1) on an error, a refusal, a failed item or a difference found by `check`, `EXIT_USAGE` (2)
  when the command was typed wrong.
- A command that transfers through `run_transfer_locs` takes `-P` (`ProgressLine`: redrawn in a
  terminal, a line a second when captured), `-v` and `--transfers N`, as `copy`, `copyto`,
  `move` and `moveto` do.

## Help and README

- The command's help is `cli.help_<command>` in every catalog, with `{{name}}` for the program's
  name (`OPENEXPLORER_CLI_NAME`, set by the launcher), and a line in `cli.help_main`.
- Both READMEs' *Command line* / *Linha de comando*: the list of commands, what it does and
  refuses, its `--json` keys, with the same meaning in both.

## Proving it

- The tests sit in `cli.rs` and run parser and command together with
  `run_on(&mut s, &[...])`, on `clean_state()` (no saved accounts or servers) and `TempDir`
  folders. Clouds through the fakes: Dropbox (`DropboxFake::start()`,
  `openexplorer_dropbox::account::adopt`, `Server::dropbox`) and Telegram (`TelegramFake`,
  `openexplorer_telegram::open::adopt`, `Server::telegram`; it has no trash, so it covers the
  permanent paths). Local deletes set `skip_recycle_bin = true`, so the maintainer's Recycle
  Bin stays as it was.
- Compare with `tr!`/`tn!` of the key, never English text: the tests read Portuguese.
- Servers: the ignored tests start `rclone serve webdav` on a fixed port and stop it by its own
  handle. Run them by full path, such as `mbx test -p openexplorer -- --ignored
  cli::tests::webdav_rclone_cli_roundtrip` (and `cli::tests::sync_webdav_rclone_roundtrip`).
- Give each guard a test that its refusal changed nothing (the tree before and after, as
  `tree_of` reads it). The test must fail without the guard; check that once.

## Parity check

The two right-click menus, the file list's (`ui::context`) and the folder tree's
(`ui::tree_context`), build each item from an `actions::Act`, which says it with `label()`.
`cli::tests::parity` matches every `Act`, with no `_` arm, to `Parity::Cli(&[commands])` or
`Parity::GuiOnly("reason")`, so a new `Act` stops the tests from building (E0004) until it is
answered. `menu_actions_name_real_commands` runs over `Act::ALL` (under `#[cfg(test)]`) and
checks that each named command is a real one with its own help, and that each `GuiOnly` gives a
reason.

**Adding a menu action**: add the variant and its `label()` to the `acts!` list in
`actions.rs` (`Act::ALL` follows on its own), then answer it in `parity`.

Limits: the check only bites when the tests are built. A raw `MenuItem::new(..)` written in
those two menus still compiles and skips it, so build every item there from an `Act`. It covers
the two right-click menus alone; tabs, the toolbar, the rename windows and drops rely on the
plan's answer (`AGENTS.md`, *Command line*, and the plan-checker).
