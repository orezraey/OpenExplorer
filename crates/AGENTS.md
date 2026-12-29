# Crates Source Atlas

All 14 workspace crates under `crates/`, ordered from shared foundation to providers and the
application binary. Put new code in the crate that owns the responsibility; read
[crates/app/AGENTS.md](app/AGENTS.md) before touching `crates/app/src/`.

## Foundation & Platform Services

### `crates/cloud` (`openexplorer-cloud`)
- **Owns**: Shared primitives for cloud account crates: sealed on-disk caches (`sealed`), compact
  varints (`varint`), bounded parallel execution (`each`), and chunked file reading (`fill`).
- **Must NOT own**: Provider-specific API protocols, OAuth/credential storage, UI, or pane state.

### `crates/i18n` (`openexplorer-i18n`)
- **Owns**: Translation catalogs (`locales/locales.json`, `locales/app/<id>.json`), compile-time
  `t!`/`tr!`/`tn!`/`key!` macros and placeholder verification, CLDR plurals, `decimal`/`grouped`
  number formatting, and `test-portuguese`.
- **Must NOT own**: UI widgets, hardcoded English/Portuguese business strings outside catalogs,
  or changelog files (`CHANGELOG*.md` live at repo root).

### `crates/index` (`openexplorer-index`)
- **Owns**: Fast local filesystem search index (Windows NTFS `$MFT` + USN journal service, Linux
  directory walker + inotify/Unix socket service), wire protocol (`proto`), and fold/tree search.
- **Must NOT own**: Pane UI, cloud/remote search, or its own standalone binary (runs via
  `openexplorer index`).

## Cloud & Remote Protocol Crates

All provider crates expose blocking APIs; `crates/app` runs them on background threads.

### `crates/remote` (`openexplorer-remote`)
- **Owns**: Unified `Conn` / `Pool` / `Server` / `Protocol` / `Store` abstraction over FTP/FTPS,
  SFTP (`russh-sftp`), SMB (`smb2`), WebDAV (`quick-xml`), encrypted folder wrapping (`crypt`), TLS handling
  (`tls`), OS keyring passwords, and the adapter bridges to `b2`, `box`, `dropbox`, `mega`, `onedrive`,
  `s3`, `seafile`, and `telegram`.
- **Must NOT own**: Pane UI, transfer queue UI, sync rules, or provider-specific REST/crypto
  details (those stay in the provider crate).

### `crates/gdrive` (`openexplorer-gdrive`)
- **Owns**: Google Drive v3 client: loopback PKCE OAuth + keyring refresh tokens, listings/search,
  changes feed, quota, sharing permissions, segmented downloads, uploads, and Drive bench helpers.
- **Must NOT own**: Pane state, local cache eviction UI, or app settings (`settings.json`).

### `crates/onedrive` (`openexplorer-onedrive`)
- **Owns**: Microsoft Graph OneDrive client (personal + work/school): PKCE OAuth, keyring tokens,
  SharePoint REST recycle-bin support, listings/changes, resumable downloads/uploads, sharing.
- **Must NOT own**: App-level account UI or `servers.rs` pane plumbing.

### `crates/dropbox` (`openexplorer-dropbox`)
- **Owns**: Dropbox API v2 blocking client (`ureq`), PKCE OAuth, keyring refresh tokens, batch
  ops, upload sessions, delta changes, sharing, and the `fake` test server (`feature = "fake"`).
- **Must NOT own**: App pane state, UI dialogs, or non-Dropbox sync logic.

### `crates/mega` (`openexplorer-mega`)
- **Owns**: MEGA JSON API client (`g.api.mega.co.nz/cs`) with client-side AES/HKDF/PBKDF2/RSA
  crypto, 2FA login, keyring sessions, sealed tree cache, uploads/downloads, and public links.
- **Must NOT own**: App pane state, generic cache settings UI, or `remote::Conn` wiring.

### `crates/b2` (`openexplorer-b2`)
- **Owns**: Backblaze B2 native v4 API client (`ureq`), application-key keyring storage, bucket/
  prefix folder handling (`.bzEmpty`), versioned deletes/hides, server-side copy, multipart uploads.
- **Must NOT own**: Generic S3 abstractions, app UI, or `servers.rs` transfer orchestration.

### `crates/box` (`openexplorer-box`)
- **Owns**: Box API v2.0 blocking client (`ureq`): OAuth 2.0 loopback flow + single-use refresh
  token rotation in keyring, paginated listings, quota, mkdir, rename/move, server-side copy,
  trash/restore/permanent delete, direct multipart (< 50 MB) and concurrent chunked upload
  sessions (>= 50 MB), resumable Range downloads (`read_range`), shared links, events polling,
  sealed disk cache, and `fake` test server (`feature = "fake"`).
- **Must NOT own**: App pane UI, `servers.rs` transfer orchestration, or `remote::Conn` wiring.

### `crates/telegram` (`openexplorer-telegram`)
- **Owns**: Telegram MTProto client (`grammers`) using a private channel as storage plus read-only
  `chats` view, dedicated per-account tokio runtime (blocked behind sync API), sealed tree cache,
  flood-wait pacing, and `fake` channel test support (`feature = "fake"`).
- **Must NOT own**: App pane UI, global tokio runtime for other providers, or sync engine logic.

### `crates/s3` (`openexplorer-s3`)
- **Owns**: Blocking S3-compatible object storage client (`ureq`) with AWS SigV4 signing, presets
  (Amazon S3, Wasabi, iDrive e2, Cloudflare R2, Alibaba Cloud OSS, Flexible Engine, custom),
  OS keyring credentials, sealed disk listing cache, paginated `ListObjectsV2` delimiter listings,
  single and parallel multipart uploads, resumable and work-stealing segmented `Range` downloads,
  `read_range` preview streaming, server-side `CopyObject` / `UploadPartCopy`, batch `POST ?delete`
  (with `501` fallback), and `fake` test server (`feature = "fake"`).
- **Must NOT own**: App pane UI, `servers.rs` transfer orchestration, or `remote::Conn` wiring.

### `crates/seafile` (`openexplorer-seafile`)
- **Owns**: Seafile REST API (v2/v2.1) blocking client: URL + e-mail + password (+ optional 2FA
  OTP), library listings (including encrypted and read-only shared libraries), `head_commit_id`/
  `dir_id` sealed disk cache, Range-resumable downloads, single/chunked multipart uploads,
  server-side copy/move/batch ops, quota, and `fake` test server (`feature = "fake"`).
- **Must NOT own**: App pane UI, `servers.rs` transfer orchestration, or `remote::Conn` wiring.

## Application & Launcher

### `crates/app` (`openexplorer`)
- **Owns**: The desktop GUI (`rune` + `rune-kit`), panes, trees, tabs, transfers, sync, scheduled
  tasks, encrypted folders, file comparison, batch rename, quick preview, plugins, settings,
  self-updater, tray, drag-and-drop, and `cli.rs` rclone-style CLI.
- **Must NOT own**: Raw cloud HTTP/MTProto/SFTP/WebDAV wire protocols (keep protocol logic in
  the provider crate). See [crates/app/AGENTS.md](app/AGENTS.md) for internal module boundaries.

### `crates/cli-launcher` (`openexplorer-cli`)
- **Owns**: Tiny Windows console wrapper (`openexplorer-cli.exe`) that spawns sibling
  `openexplorer.exe`, attaches a kill-on-close Job Object, forwards Ctrl+C, and returns its exit code.
- **Must NOT own**: CLI argument parsing, command execution, or file/cloud logic (all in `crates/app/src/cli.rs`).
