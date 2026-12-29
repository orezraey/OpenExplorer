<div align="center">

<img src="crates/app/assets/icon.png" alt="" height="96">

# Open Explorer

[![Latest release](https://img.shields.io/github/v/release/orezraey/OpenExplorer?style=flat-square&label=Release)](https://github.com/orezraey/OpenExplorer/releases/latest)
![Windows, Linux, macOS](https://img.shields.io/badge/Platforms-Windows%20%7C%20Linux%20%7C%20macOS-0078d4?style=flat-square)
![Rust](https://img.shields.io/badge/Rust-b7410e?style=flat-square&logo=rust&logoColor=white)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-blue?style=flat-square)](LICENSE)

A file manager with up to four panes, and Google Drive, OneDrive, Dropbox, Box, MEGA, Backblaze B2,
S3-compatible storage, Telegram, Seafile, SFTP, SMB, FTP and WebDAV built in. Written in Rust.

[Features](#features) • [Install](#install) • [Speed](#speed-against-air-explorer) • [Adding accounts](#adding-accounts) • [Command line](#command-line) • [Building](#building-from-source) • [License](#license)

[Português](README.pt-BR.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-en-dark.png">
  <img src="docs/screenshots/main-en-light.png" alt="Open Explorer with a project folder on the computer on the left, the same project on Google Drive on the right, and uploads running in the transfer queue." width="880">
</picture>

</div>

Open Explorer shows your computer and your cloud accounts side by side, and copies and moves
files between any of them. It beat Air Explorer 6.0 in all 37 measurements of an automated
comparison, with a median of 4.8 times less time, and it starts in 0.17 s.

## Features

- One, two or four panes, each with its own tabs, folder tree and history. Each pane shows its
  files as Extra large, Large or Medium icons, as a List, or in Details.
- Free space at a glance: the tree's Drives group shows a bar under each disk, and each Google
  Drive, OneDrive, Dropbox and MEGA account with a quota a bar of it. This PC shows the disks as Windows Explorer does, with the clouds
  you pick beside them.
- As many accounts as you like in each cloud: Google Drive (shared drives, starred, sharing,
  trash), OneDrive (personal, work and school), Dropbox (personal and team), Box (OAuth 2.0,
  trash, shared links and chunked uploads), MEGA (with
  two-factor sign-in and public links), Backblaze B2, S3-compatible storage (Amazon S3, Wasabi,
  iDrive e2, Cloudflare R2, Alibaba Cloud OSS, Flexible Engine and custom endpoints), Telegram
  and Seafile (native REST API v2/v2.1, two-factor sign-in and encrypted libraries).
- SFTP, FTP and FTPS, WebDAV, Nextcloud and ownCloud.
- Shared folders of a NAS or a Windows computer (SMB), on Linux and macOS too.
- Thirteen WebDAV clouds come ready to add, so you type only your login: Koofr, pCloud (US and
  EU), Yandex Disk, Mail.ru Cloud, MagentaCLOUD, HiDrive (STRATO and IONOS), kDrive, Stack,
  InfiniCLOUD, Mail.com Cloud and Onlime limeDRIVE. The form says which password to use: several
  need an app password made on their website.
- Copy and move between any two places, with a transfer queue. You set how many files go at
  once, from 1 to 10. When a name is already taken at the destination, Open Explorer asks
  whether to replace, skip, keep both or copy only newer files. Folders that already exist are
  merged.
- Instant file name search on local NTFS drives, like Everything. Google Drive search covers a
  folder, a whole account or every account at once; MEGA and servers can be searched too.
- Open folders of Google Drive, OneDrive, Dropbox, MEGA and Seafile update when files change
  elsewhere.
- Undo and redo for renames, moves, deletes and copies.
- Drag and drop to and from Windows Explorer.
- Updates itself from GitHub. Each release is signed, and Open Explorer checks the signature
  before it installs one.
- English and Portuguese.

When a name is taken at the destination:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/conflict-en-dark.png">
  <img src="docs/screenshots/conflict-en-light.png" alt="The window that asks what to do when a file with the same name is already at the destination: replace, skip, keep both, or copy only newer files." width="640">
</picture>

A search of every Google account at once:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/search-en-dark.png">
  <img src="docs/screenshots/search-en-light.png" alt="A Google Drive search of every account, with the account and folder of each result in the Location column." width="640">
</picture>

## Install

Download the latest version from [Releases](https://github.com/orezraey/OpenExplorer/releases/latest):

| File | What it is |
| --- | --- |
| `OpenExplorer-<version>-windows-x64-setup.exe` | Windows installer, with a Start menu shortcut and an uninstaller |
| `OpenExplorer-<version>-windows-x64-portable.exe` | Windows, runs without installing |
| `OpenExplorer-<version>-linux-x64.tar.gz` | Linux |
| `OpenExplorer-<version>-macos-universal.zip` | macOS, Intel and Apple silicon |

> [!WARNING]
> The Windows files aren't code-signed yet, so SmartScreen warns the first time you run them.
> The Linux and macOS builds are experimental, and macOS has no local file search.

The first local search offers to install the search service, which needs administrator rights
once. To remove it, run as administrator:

```
"%ProgramFiles%\OpenExplorer\openexplorer-index.exe" index uninstall
```

## Speed against Air Explorer

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/bench/speed-en-dark.svg">
  <img src="docs/bench/speed-en-light.svg" alt="Time to finish nine tasks, Open Explorer against Air Explorer: from 1.1 to 25 times faster." width="880">
</picture>

Measured on 25 and 26 November 2026 on one Windows 11 PC with an internet connection of about
1 Gbit/s, against the free version of Air Explorer 6.0.0. Both apps moved 2 files at a time,
the free version's limit. [`bench/compare.ps1`](bench/compare.ps1) drives both apps through
Windows UI Automation, as a screen reader would, so neither app was changed and anyone can run
it again. Each number is the median of several runs. Downloads were timed in alternating pairs,
because the connection's speed changes from minute to minute. The closest result, a 500 MiB
download from Dropbox, won 4 of 5 alternating rounds.

Open Explorer's time in bold, then Air Explorer's:

| | Google Drive | OneDrive | Dropbox | MEGA |
| --- | --- | --- | --- | --- |
| Open a folder of 5,000 files, first time | **4.7 s** · 20.3 s | **6.6 s** · 37.3 s | **2.7 s** · 6.0 s | **0.03 s** · 0.18 s |
| Open a folder of 1,000 folders, first time | **1.1 s** · 4.0 s | **0.03 s** · 12.1 s | **0.55 s** · 1.17 s | **0.03 s** · 0.17 s |
| Download a 500 MiB file | **6.1 s** · 8.3 s | **16.2 s** · 80.2 s | **7.9 s** · 8.5 s | **9.9 s** · 20.2 s |
| Download 100 folders | **0.47 s** · 2.3 s | **0.09 s** · 2.3 s | **0.10 s** · 2.4 s | **0.10 s** · 2.4 s |
| Upload a 100 MiB file | **4.6 s** · 7.3 s | **7.5 s** · 12.8 s | **3.0 s** · 4.9 s | **4.9 s** · 11.0 s |
| Upload 100 files of 512 KiB | **79 s** · 109 s | **44 s** · 87 s | **6.0 s** · 41 s | **66 s** · 108 s |

| | Open Explorer | Air Explorer 6.0 (free) |
| --- | --- | --- |
| Start | **0.17 s** | 3.1 s |
| Memory, idle | **189 MB** | 240 MB |
| Open `C:\Windows\System32` (5,040 items) | **0.03 s** | 0.21 s |
| Open `C:\Windows\WinSxS` (28,491 items) | **0.16 s** | 1.09 s |
| Open a cloud folder of 5,000 files again | **0.03 to 0.06 s** | 0.16 to 0.17 s |
| Download a 2 GiB file from Google Drive | **19.9 s** | 33.1 s |
| Accounts in each cloud | **As many as you like** | One |
| Files moved at once | **You choose, 1 to 10** | 2 |

Every measurement and how it was taken is in
[`bench/results/comparison.csv`](bench/results/comparison.csv). [`bench/README.md`](bench/README.md)
says how to run the comparison.

## Adding accounts

Every account starts at Add account. MEGA, Seafile and the servers need only their sign-in
details. The clouds below need a step in the browser or a key.

### Google Drive

Add account → Google Drive → Connect in browser. Google shows an "app isn't verified" warning
until it finishes verifying Open Explorer: click Advanced → Go to Open Explorer. Until then,
Google also allows at most 100 users.

To use an OAuth client of your own instead, or when you build from source:

1. Create a project in the [Google Cloud console](https://console.cloud.google.com) and enable
   the Google Drive API.
2. Set up the OAuth consent screen as External. In Testing, add your account as a test user;
   Google signs out Testing apps every 7 days.
3. Create an OAuth client ID of type Desktop app and download its JSON.
4. In Open Explorer, go to Add account → Google Drive → Change Client ID and paste the JSON.

Each account keeps the client it signed in with.

### OneDrive

Add account → OneDrive opens Microsoft's sign-in in the browser. Pick the account (personal, work
or school) and allow Open Explorer to access your files.

Microsoft Graph can't list or restore a work or school account's recycle bin, so Open Explorer
reads it through SharePoint's REST API. Open the account's Trash and click Authorize in browser;
some organizations need an administrator to grant consent. Trash then lists what was deleted,
from where and when, with Restore, Delete permanently and Empty trash, and Undo brings back what
Open Explorer deleted. Without that step the account works, but shows no Trash. Personal accounts
have no Trash, because Graph doesn't list theirs, but Undo still restores what you delete. The
Personal Vault opens only on Microsoft's website or app.

<details>
<summary>Using an app registration of your own</summary>

Register an app in Microsoft Entra for "Accounts in any organizational directory and personal
Microsoft accounts", with the platform "Mobile and desktop applications" and `http://localhost`,
public client flows on, Graph `Files.ReadWrite.All`, `offline_access` and `User.Read`, and
SharePoint `AllSites.Write`. Then save `{"client_id": "…"}` to
`%APPDATA%\OpenExplorer\onedrive-client.json` or set `OPENEXPLORER_ONEDRIVE_CLIENT_ID`.

</details>

### Dropbox

Add account → Dropbox opens Dropbox's sign-in in the browser. Allow Open Explorer there.

<details>
<summary>Using an app of your own</summary>

Create an app in the Dropbox App Console with Scoped access and Full Dropbox, the scopes
`account_info.read`, `files.metadata.*`, `files.content.*` and `sharing.*`, and the redirect URI
`http://localhost:53719`. Then save `{"app_key": "…"}` to
`%APPDATA%\OpenExplorer\dropbox-client.json` or set `OPENEXPLORER_DROPBOX_APP_KEY`.

</details>

### Box

Create a Custom App (Standard OAuth 2.0) in the [Box Developer Console](https://app.box.com/developers/console)
with redirect URI `http://localhost:53721`. Enter its Client ID and Client Secret in
Add account → Box and finish signing in in your browser, or save
`{"client_id": "…", "client_secret": "…"}` to `%APPDATA%\OpenExplorer\box-client.json`
(or set `OPENEXPLORER_BOX_CLIENT_ID` and `OPENEXPLORER_BOX_CLIENT_SECRET`).
Deleting moves items into Box's Trash, where they can be restored or deleted permanently.

### Backblaze B2

Make an application key under Application Keys on the Backblaze website. It can cover every
bucket, one bucket or one prefix. Seeing and downloading need `listBuckets`, `listFiles` and
`readFiles`. Uploading, making folders, renaming and deleting need `writeFiles`, and Delete every
version needs `deleteFiles`. Then go to Add account → Backblaze B2 and enter the key ID and the
application key, which the website shows only once.

### S3-compatible storage

Go to Add account → S3-compatible storage and pick a provider preset (Amazon S3, Wasabi,
iDrive e2, Cloudflare R2, Alibaba Cloud OSS, Flexible Engine, or a custom endpoint), then enter
the region, access key ID and secret access key. Setting an optional bucket connects directly
when the key does not have `s3:ListAllMyBuckets`. Browsing, downloading, uploading and deleting
use `s3:ListAllMyBuckets`, `s3:ListBucket`, `s3:GetObject`, `s3:PutObject` and `s3:DeleteObject`.
The secret access key is stored in the system's credential store.

> [!CAUTION]
> Deleting on S3-compatible storage is permanent unless the bucket has versioning enabled. From
> the command line, `deletefile`, `purge` and `sync` deletions require `--permanent`.

### Telegram

Telegram keeps your files in a private channel of your own account. Each person registers their
own Telegram app:

1. Sign in at [my.telegram.org](https://my.telegram.org/apps) with your phone number and open
   API development tools.
2. Create an app with any name that doesn't contain the word Telegram, and the platform Desktop.
3. In Open Explorer, go to Add account → Telegram, enter the api_id, the api_hash and your phone,
   then the code Telegram sends. Accounts with two-step verification also ask for its password.

Your other chats show beside the channel, read-only, as folders of months with the files sent in
each.

> [!CAUTION]
> Deleting on Telegram is permanent. There is no trash to restore from.

### Seafile

Add account → Seafile connects directly through Seafile's native REST API (v2/v2.1) with your
server URL, e-mail (or username) and password, plus a 6-digit code when two-factor
authentication is enabled. Only the API access token is stored in the system's credential store.
Opening an encrypted library prompts for its library password, which stays in memory only and
is never written to disk. Deleting removes items into the Seafile library's trash and history.

## Command line

Open Explorer also works from the command line, with rclone's command names, for scripts, AI
agents or measuring how fast a download or upload goes. It uses the accounts and servers already
added in the app, opens no window, and saves nothing to the app's settings or history. Examples,
with a made-up account:

```
openexplorer-cli listremotes --long
openexplorer-cli lsjson "gdrive-ana@example.com:Photos/2026"
openexplorer-cli mkdir "NAS:Backup/2026"
openexplorer-cli copy "C:\Photos\2026" "dropbox-ana@example.com:Backup/Photos" --transfers 4 -P
openexplorer-cli move "C:\Photos\2025" "gdrive-ana@example.com:Photos/2025" --dry-run
openexplorer-cli copy "C:\Videos" "NAS:Videos" --transfers 4 --json
openexplorer-cli check "C:\Photos\2026" "dropbox-ana@example.com:Backup/Photos"
openexplorer-cli sync "C:\Photos\2026" "dropbox-ana@example.com:Backup/Photos" --dry-run
openexplorer-cli speedtest "gdrive-ana@example.com:" --size 256M --files 4 --transfers 4
```

That is on Windows; on Linux and macOS, type `openexplorer` instead of `openexplorer-cli`.

The commands, explained one by one by `openexplorer-cli <command> --help`:

- Accounts: `version`, `listremotes [--long]`, `about <remote:|path> [--json]`.
- Listing: `lsf <path> [--dirs-only|--files-only] [-R] [--max-depth N]`,
  `lsjson <path> [-R] [--max-depth N]`, `lsd <path> [-R] [--max-depth N]`,
  `ls <path> [--max-depth N]`, `lsl <path> [--max-depth N]`, `size <path> [--json]`.
- Comparing and measuring: `check <source> <dest> [--one-way]`,
  `speedtest <folder> [--size 100M] [--files N] [--transfers N] [--json]`.
- Changing: `mkdir <path>`, `touch <path...>`, `extract <archive> [dest] [--here]`,
  `compress <source...> <dest.zip>`, `copy` and `copyto <source> <dest> [--transfers N] [-u] [-v] [-P]
  [--json]`, `move` and `moveto <source> <dest> [--transfers N] [-u] [-v] [-P] [--dry-run]
  [--json]`, `sync <source> <dest> [--dry-run] [-u] [--permanent] [--json]`,
  `deletefile <file> [--dry-run] [--permanent]`, `purge <folder> [--dry-run] [--permanent]`.
- `help`.

A path is a local path or `<remote>:<folders>`, with the folders as the address bar shows them.
`listremotes` shows the remotes' names:

- Google Drive, OneDrive, Dropbox and MEGA: `gdrive-`, `onedrive-`, `dropbox-` or `mega-` and
  the account's email.
- Backblaze B2, S3-compatible storage, Telegram and Seafile: `b2-`, `s3-`, `telegram-` or
  `seafile-` and the account's name in the folder tree.
- FTP, SFTP, SMB and WebDAV servers: their name in Open Explorer. When two have the same name, rename
  one.

`lsf` and `lsjson` list one folder; `-R` goes into its subfolders, and `--max-depth N` stops N
levels down (1 is the folder alone). `lsd` lists folders with their dates, `ls` every file below
with its size, `lsl` the same with dates, and `size` counts the files and bytes below a path.
Listings, `check` and `sync` read at most 64 folder levels down; when they reach that, they print
a notice and don't read deeper. `about` shows a cloud account's space: total, used, free and, when
the service reports it, in the trash. It works for Google Drive, MEGA, Dropbox, OneDrive and
Seafile, and on a local path shows the disk holding it; elsewhere it answers that it isn't supported. `check` compares two folders by whether each file is on both sides and by its
size, not its date, prints each difference, and ends with exit code 1 when anything differs;
`--one-way` ignores files that are only in the destination.

`mkdir <path>` creates a folder (and missing parent folders). `touch <path...>` creates one or
more empty files in existing folders (on local disks, Google Drive and connected servers) and
refuses if any target already exists. `extract <archive> [dest] [--here]` unpacks local archives
using the configured extractor (HatchZip, 7-Zip, NanaZip, WinRAR, PeaZip, Bandizip, custom
executable, or the OS built-in tool) into a folder named after the archive beside it, into
`[dest]`, or into the archive's own folder with `--here`, refusing unsafe paths and overwrites.
`compress <source...> <dest.zip>` packs local files or folders into a new `.zip` archive using the
OS archive tool and refuses to overwrite an existing destination.

`copy` copies a file, or what a folder holds, into the destination folder, and creates that
folder when it's missing. Files already at the destination are skipped, like rclone's
`--ignore-existing`. With `-u` (`--update`), a file replaces the one at the destination when it
is at least a second newer, as the app's Replace does. Google Drive keeps what was replaced: as
an earlier version when uploading, in its trash when copying within the account; elsewhere,
the PC included, the replaced file is overwritten and doesn't go to a trash. Without `-u`,
`copy` never deletes or overwrites anything. At the end it prints the bytes moved and their
average speed, how many items were copied, replaced, skipped or failed (counting what sits at
the top of the source, a folder once), the time taken and how many transfers ran at once. `--transfers` sets how many files go at once on uploads and downloads,
from 1 to 10 (without it, the number set in the app); `-v` adds a line for each item. `-P`
(`--progress`) shows a live line while it copies: the bytes done out of the total, the
percentage, the current speed, the time left when it's known and the time so far. In a terminal
the line is redrawn in place; when the output is captured, a new line comes each second.

`move` works like `copy`, and each item leaves the source only after it has arrived. Items
skipped because they already exist at the destination, or with `-u` not newer than the one
there, stay at the source. What leaves the PC goes to the Recycle Bin, what leaves Google Drive
goes to its trash, and from other places it goes as the app's Cut does: off FTP, SFTP, SMB and WebDAV
servers and Telegram, which keep no trash, each item is deleted for good once it has arrived, as
in rclone.

`copyto` and `moveto` copy or move one file or folder under a new name: the last part of the
destination is the name it gets. They refuse when that name is already taken, or when the
destination folder already holds something with the source's name, so `copyto` can't make a
copy under a new name in the source's own folder. `moveto` within the same folder is a rename;
a rename that only changes upper and lower case depends on the server accepting it.

`deletefile` sends one file, and `purge` one folder with everything in it, to the Recycle Bin or
the service's trash. Where deleting would be permanent (FTP, SFTP, SMB and WebDAV servers, Telegram,
network shares, MEGA's Rubbish Bin, and the PC when "Don't move local files to the Recycle Bin"
is on in the app) they refuse unless given `--permanent`, which deletes for good there and can't
be undone. Where there is a trash, things go to it, with `--permanent` too. They always refuse the
root of a disk or account, a folder given to `deletefile` and a file given to `purge`. With
`--dry-run`, `move`, `moveto`, `deletefile` and `purge` only show what they would do, a
permanent delete included, and change nothing.

`sync` makes the destination folder identical to the source folder, one way, through the app's
own Sync engine in Mirror mode (with `-u`, Mirror update). Files missing at the destination are
copied, files whose size or date (by more than 2 seconds) differs are replaced, and what only the
destination has is deleted; with `-u` (`--update`), a destination file newer than the source's is
kept instead. The source is never changed, and nothing is saved to the app's syncs or settings.
The source must be a folder (`copyto` takes a single file); the destination is created when it's
missing. Two folders that overlap (the same folder, or one inside the other) are refused before
anything changes. Copies and replacements run first, and the deletions only if every copy
succeeded; otherwise nothing is deleted and the exit code is 1. Deletions go to the Recycle Bin or
the service's trash where the destination has one, with `--permanent` too. Where deleting would be
permanent (the same places as for `deletefile` and `purge`), `sync` refuses before changing
anything unless given `--permanent`, which deletes for good there. Hidden items are copied and
deleted like any other, whatever "Show hidden files" says in the app, as in the listings. Links and junctions are not followed: a path that is a link on either side is left
alone, with what is under it, and a notice says so.

With `--dry-run`, `sync` lists what it would copy, replace and delete, each deletion saying
whether it goes to a trash or is permanent, and ends with the totals (with `-u`, also how many
newer files it would keep); it changes nothing, and a missing destination is not created. It
refuses permanent deletions without `--permanent` as the real run does. With `--json`, the totals
come as one JSON object on standard output instead of the closing summary: `bytes`, `seconds`,
`bytes_per_second`, `copied`, `replaced`, `deleted`, `kept`, `case_kept` and `errors`. `--json`
and `--dry-run` can't go together. Counts are of files and folders.

Where a side ignores letter case, an item whose name differs from the other side's only in case
is taken for the same item: the two are compared as one, so it is replaced, kept (with `-u`) or
left as it is, and never deleted. A file against a folder can't be paired that way: copying the
source's fails and is reported as an error, and then nothing is deleted. Windows and macOS disks,
OneDrive, Dropbox, Telegram and SMB ignore case, and Google Drive keeps such names apart. On FTP, SFTP
and WebDAV servers, MEGA, B2 and Seafile the command line can't tell (an FTP, SFTP or WebDAV server
on Windows ignores case), so there `sync` keeps an item spelled otherwise under its own name and
never deletes it: each one is reported, and the totals count them (`case_kept`). The app's Sync
window pairs names on disks and clouds the same way, but not on servers. Names that differ only in
how their accented letters are encoded (Unicode normalization) are not paired.

`speedtest <folder>` measures upload and download separately. It makes files of random data on
the PC (one of 100 MiB unless `--size` and `--files` say otherwise; K, M and G count in 1024s),
uploads them into a new `oe-speedtest-…` folder inside the given folder, downloads them back and
checks that they came back identical (size and SHA-256); the exit code is 1 when they didn't.
Then it deletes that folder for good, after checking that it holds only its own files; if it
holds anything else, it leaves the folder and says where. Ctrl+C stops it and still deletes both
folders; a second Ctrl+C, or ending the process, leaves that folder behind and its temporary
`oe-speedtest-…` folder on the PC.

With `--json`, `copy`, `copyto`, `move` and `moveto` print their totals as one JSON object on
standard output instead of the closing summary, handy for measuring speed in a script: `bytes`,
`seconds`, `bytes_per_second`, `copied` or `moved`, `replaced`, `skipped`, `errors`,
`transfers` and `connections`, and for moves also `partly_moved` and `kept`. `sync`,
`speedtest`, `about` and `size` take `--json` too.

Messages are in the system's language. The exit code is 0 when everything worked, 1 on an error
(a refusal included), 2 when the command was typed wrong and 130 when Ctrl+C stopped it (on
Linux and macOS the command ends by the signal itself, which the shell shows as 130 for Ctrl+C).

Ctrl+C during a copy, move or sync stops it cleanly: the files being copied are taken away and
nothing else starts, so no half-copied file is left under its real name; a sync deletes nothing
after it. A second Ctrl+C ends the command at once. Large files (16 MiB or more) copied to the
PC are written under a temporary name and renamed when whole, so even ending the process
outright leaves no broken file under the real name.

On Windows, the installer puts `openexplorer-cli.exe` next to the app and adds the app's folder
to the PATH. Terminals that were already open don't see the new PATH: open a new one.
`openexplorer-cli` waits for the command and prints like any console program; Ctrl+C or closing
the terminal stops the work. With no command, it shows the help. Uninstalling removes it and the
PATH entry.

The portable file has no `openexplorer-cli`. Give it the command directly: scripts and AI agents
that capture the output get all of it, but typed by hand the prompt can come back before the
output, so in PowerShell add `| Out-String`:

```powershell
& .\OpenExplorer-<version>-windows-x64-portable.exe listremotes --long | Out-String
```

## Building from source

Install Rust with [rustup](https://rustup.rs). `rust-toolchain.toml` pins the toolchain version.

```
cargo build --release
cargo test --workspace
```

The UI framework, [Rune](https://github.com/anomalyco/rune), comes from its `dev` branch, pinned
in `Cargo.lock`.

## License

Open Explorer is free software under the [GNU General Public License, version 3](LICENSE) or any
later version. You may use it, share it, change it and sell it. Anyone who gives others a changed
version must share its source code under the same license.
