# Changelog

[Português](CHANGELOG.pt-BR.md)

## 0.9.0 - 2026-12-04

Open Explorer 0.9.0 previews files on Space, keeps encrypted folders on servers and clouds, runs scheduled tasks even with the app closed, and brings a command line modeled on rclone.

### Quick preview

- Space on a file shows it over the window, from your computer, the clouds and servers. Its buttons go to the previous and next file.
- Images open in their usual formats and also in TIFF, AVIF and JPEG XL. On Windows, HEIC, camera RAW and very large images show through Windows' own thumbnail.
- Text, code and Markdown files show on a sheet, and PDFs page by page. Chinese, Japanese and Korean text in a PDF that doesn't carry its fonts is drawn in the system's fonts.

### Encrypted folders

- New encrypted folder makes a folder whose files are encrypted on this computer before they go to a server or cloud. With its password, the pane shows its files as in any folder.
- Open as encrypted folder opens one made by rclone, which uses the same format.
- The password can be kept in this computer's credential store, never in a file. Reconnecting an account also reconnects the encrypted folders on it.

### Scheduled tasks

- Scheduled tasks copy, move or sync folders once at a set time, every few days, weeks or months, or each time you sign in to the computer.
- Tasks run even with Open Explorer closed, on Windows (the portable copy too), Linux and macOS. A task that couldn't run at its time shows as Skipped.

### Command line

- A command line modeled on rclone reaches every place the panes do: list, create folders, copy, move, sync, check, delete, show the space used and measure the speed, with `--dry-run` and `--json` where they apply.
- On Windows, `openexplorer-cli` is on the PATH after installing, and `copy -P` shows the progress as it goes.

### Other improvements

- Renames on Google Drive, OneDrive, Dropbox, MEGA and servers show in the pane as each item is confirmed.
- The address field has the app's own right-click menu: Cut, Copy, Paste, Paste and go and Select all, with icons and shortcuts.
- A right-click menu opens at once where you click, even while another one is closing.
- The mouse wheel's scroll starts at once instead of easing in, in every window.
- A click on a list's scroll bar track moves exactly by the rows in view.
- Screen readers count a folder of the tree among its siblings.
- Options › General › About lists the third-party licenses.

### Fixes

- In List view, where the items run in columns from left to right, the mouse wheel did nothing. It now scrolls the columns sideways, as in Windows Explorer.
- Sync could lose a file whose name differs only in letter case between the two sides, such as Docs\a.txt and docs\a.txt: it took them for two files, copying one and deleting the other. It now takes them for the same file.
- A copy on the computer stopped half-way (the window closed, the app ended) could leave a short file under the real name. Big files now take their name only once whole.
- On Linux and macOS, Cancel waited for the file being copied to finish, even a file of several gigabytes. It now stops mid-file and takes the half-copied file away.
- On Linux and macOS, a copied file got today's date, so a sync right after copied everything again. Copies now keep the original's date.
- On Linux, cloud accounts had to sign in again after every restart. Sign-ins are now kept in the system's keyring (GNOME Keyring, KWallet).
- On Linux and macOS, Transfers and the copy messages wrote paths with a backslash, as in "Server\file.txt". They now use "/".
- On a deep path in a narrow window, the address bar shrank every step until only the arrows were left. The open folder now keeps its name.
- With the light theme on a Windows set to dark apps, some menus and tooltips drawn by Windows came out dark. They now follow the theme chosen in Options.

## 0.8.0 - 2026-12-01

Open Explorer 0.8.0 gives the whole app one new look, drops files into the folders of the tree and the list, and picks up where it left off after the computer sleeps.

### Before you update

- On Windows, if you're on 0.6.0 or older and your user name has letters like ã, é or ç, the automatic update fails. Download the 0.8.0 installer from this release's page and run it once; your settings and accounts stay.

### A new look

- Options, Sync and Add account are laid out in cards, with one look across the app.
- Accounts lists each account across the full width, with a shorter quota line and its buttons showing when the pointer is over it.
- Dialogs are smaller and fit what they ask, such as New folder, Properties, Delete, Share and the question before quitting.
- Right-click menus and the app's other menus share one look: white, rounder, with a faint border.
- Transfers show each item's state in a colored pill, with a summary bar on top and a cancel button on each row.
- Sync shows the sync's name and buttons in a header and its counts in chips, and Filter uses switches.
- Batch rename picks its mode in a segmented control, and its Rules come in groups with a search.

### Drag and drop

- Drop files onto a folder in the tree or the list to put them in it. The folder lights up while the drag is over it.
- Where the items can't go, the pointer turns into the red "can't drop" sign, and the app says why.
- On Windows, Google Drive, cloud and server items you drag show the move, copy and can't-drop pointers over the whole window.
- The mouse wheel and the edges of the list scroll it while you drag.

### Google Drive

- Each item a move, copy or rename handles leaves one pane and shows in the other as soon as Google confirms it, also in panes open on the same folder.
- Dragging or cutting items from search results moves them instead of copying.

### Search

- The search field has a × that empties it and leaves the results, on your computer, on servers and on Google Drive.
- On Google Drive, Enter on an emptied search field leaves the results and goes back to where you started searching.
- In a folder opened from Google Drive search results, an emptied field and Enter, Esc or the × go back to the results first.

### Sleep and wake

- After the computer wakes up, the app waits for the network, connects to servers and Telegram again, and the cloud folders on screen catch up a few seconds later.
- A transfer the sleep cut off runs again where a second try is safe.
- While the screen is locked, Backblaze B2 and Telegram stop looking for changes, as they do while another window is in front.

### Other improvements

- From this version on, the update window shows the release notes in the app's language.
- From this version on, updates on Windows install without showing the installer's window. Windows may still ask for administrator permission.
- Dragging the scroll bar's thumb moves the list the way the pointer goes, and scrolling takes less work.
- The text cursor blinks at your system's rate.
- Enter presses the focused button in every window.
- The arrow keys move between the cards in Add account.
- Name fields stop at 255 characters, the longest name Windows allows.
- A size always stays on one line.
- When the system shuts down or signs you out, the app starts nothing new while it closes.

## 0.7.2 - 2026-11-30

Open Explorer 0.7.2 moves or copies what you drag between panes by where it goes, and copies between two Google Drive accounts.

### Before you update

- On Windows, if you're on 0.6.0 or older and your user name has letters like ã, é or ç, the automatic update fails. Download the 0.7.2 installer from this release's page and run it once; your settings and accounts stay.

### Drag and drop

- Dragging between panes moves within one place and copies between places. One place is one drive on your computer, one cloud account or one server.
- Files on your computer work as before: the same drive moves, another drive or a cloud copies.
- On Windows, items dragged from a Google Drive, cloud or server pane now move within the same account. Before, they were always copied.
- Between two Google Drive accounts, a drag moves when one of them can move items in both folders, such as a shared drive both accounts are in. Otherwise it copies, and the original stays where it was.
- Hold Ctrl to copy instead.
- Items dragged from a Google Drive, cloud or server pane land in the pane under the pointer, with one, two or four panes, and over its tabs too.

### Google Drive between accounts

- Copy and Paste, Cut and Paste, and the arrows between the panes now work between two Google Drive accounts.
- When one of the accounts can reach both folders, Google copies or moves the items itself, without downloading them.
- Otherwise the app downloads the items from one account and uploads them to the other.
- Google Docs, Sheets and Slides copied that way arrive as Word, Excel and PowerPoint files, and Cut leaves their originals where they are.
- Items from several accounts pasted into one folder go one account after another, so a name already taken is asked about instead of used twice.

### Fixes

- Copying search results from several Google Drive accounts to a server no longer lets a file write over another one with the same name.

## 0.7.1 - 2026-11-30

Open Explorer 0.7.1 gets ready for more languages, gives Sync a folder picker window of its own, and shows your system's icons on Linux and macOS.

### Before you update

- On Windows, if you're on 0.6.0 or older and your user name has letters like ã, é or ç, the automatic update fails. Download the 0.7.1 installer from this release's page and run it once; your settings and accounts stay.

### Languages

- Options lists the languages in a drop-down, ready for the ones coming next.
- On Automatic, the app follows your system's languages: Portuguese for Portuguese from any country, English otherwise.
- Counts read right in each language, such as "1 item" and "2 items".
- Dates, decimal points and digit grouping follow the language.
- Text field menus and the window's buttons follow the language too.

### Sync

- Browse opens a window of its own with a full explorer pane: address bar, tree, list, New folder and Properties. Move and resize it; it keeps its size.
- Browse starts from This PC or from any account or server you connected.
- Type or paste a folder's full path in either side's field. A path that isn't a folder is marked, and Compare waits until you fix it.
- The toolbar groups its buttons and wraps on a narrow window.
- The footer shows what Sync is doing, then the items and the bytes to copy, each with its progress.
- A comparison lists the left side first, then what only the right side has.

### Icons

- On Linux, files, folders, drives, This PC and your user folders show your icon theme's icons.
- On macOS, they show the system's icons, as Finder does.
- The title bar shows the app icon.
- The Windows installer shows the app icon instead of Inno Setup's pictures.
- Shared drives show the same folder icon as My Drive.

### Other improvements

- The update window shows the release notes formatted, with headings, bullets and links.
- The toolbar ends with Options; the app name stays in the title bar.
- A Google Drive folder you opened before shows its subfolders in the tree at once.

### Fixes

- Koofr's and Onlime's logos show in their own colors.
- Only web links in the release notes open.
- A tree row's highlight now reaches the tree's edge.

## 0.7.0 - 2026-11-30

Open Explorer 0.7.0 adds folder sync and batch rename, and drag and drop now works like Windows Explorer.

### Before you update

- On Windows, if your user name has letters like ã, é or ç, the automatic update from 0.6.0 or older fails. Download the 0.7.0 installer from this release's page and run it once; your settings and accounts stay. From then on, updates install on their own.

### Folder sync

- New Sync tab: compare two folders and make them match.
- Each side can be a folder on your computer, in a cloud or on a server.
- Mirror one side, sync both ways, or set your own rules.
- Compare by date and size, or by content.
- See every change before it happens, and turn off the ones you don't want.
- Filter by name, date, size and subfolder.
- Save folder pairs to run them again later.
- Files deleted from your computer go to the Recycle Bin.
- Files sent to a server keep their original dates.

### Batch rename

- Select several files and press F2 to rename them all at once.
- Find and replace, with regular expressions if you want them.
- Name series and movies with data from TMDB or TVDB, with presets for Plex, Jellyfin and anime. You need your own TMDB or TVDB API key.
- Build a list of rules: insert, delete, replace, change case, add numbers, reformat dates and more.
- See every new name before you rename, and undo with Ctrl+Z.
- Works on your computer, on Google Drive and on servers, and stays fast with thousands of files.

### Drag and drop

- Files dragged inside the app move when they stay on the same drive, and copy to another drive or a cloud.
- Hold Shift to move or Ctrl to copy.
- On Windows, the text under the dragged files says what will happen: Copy to, Move to or Upload to.
- Files dragged in from other apps are always copied, so nothing is lost.
- Files dragged out to Explorer on the same drive move, and the Recycle Bin accepts them.
- On Windows, the mouse wheel scrolls the list while you drag.
- If files can't be dropped somewhere, the status bar says why.

### This PC

- This PC opens in the pane and lists your drives.
- USB drives, network drives and mounted drives show up as soon as you connect them.
- A search from This PC looks through the whole computer.

### Other improvements

- OneDrive shows folder sizes in the list and in Properties.
- Telegram downloads are faster, especially for many small files.
- The app follows your system's text size setting on Windows and GNOME.
- The window opens where you left it, even after a crash.
- Scroll bars have arrows and no longer cover the last column or row.
- Tooltips show their keyboard shortcuts as keys.
- The Back and Forward keys on your keyboard go back and forward.
- Paste and go in the address bar's right-click menu.
- A folder found by a Google Drive search opens where it really is.
- Screen readers can tell which folder is open.

### Fixes

- Switching folders no longer shows the old folder fading out over the new one.
- On Linux, renaming a file can no longer replace another file whose name differs only in case.
- On Linux, the window no longer pauses the first time a name needs an uncommon font.
- Better support for FTP servers that don't list their features properly.
- Bug fixes and other minor improvements.

## 0.6.0 - 2026-11-26

### Added

* When a file with the same name is already where a copy, move, download or upload goes, a
  window asks what to do: replace it, leave it, keep both (it shows the new name, as
  `file (2).ext`), or copy only the files that are newer. It shows both files' size and date,
  marks the newer one, and Apply to all conflicts answers once for the rest. Cancel stops the
  items not yet started. It works between the computer, Google Drive, the other clouds and the
  servers, in every direction. Rows left out show Skipped in the transfer queue.
* A folder that already exists at the destination is merged with the one that arrives, instead
  of a second copy beside it. On the computer and on servers, a replaced file is written in full
  before the old one goes, so a cancel or a dropped connection leaves the old one.
* Google Drive search can look in the current folder, in the whole account (My Drive, Shared
  with me and every shared drive), or in all your Google accounts at once, from a menu in the
  search bar. Results come in as each account answers, and an account that fails doesn't stop
  the others. The Location column says where each item is, with its account when the search
  covers several.
* Open Explorer has its own icon in the window, the taskbar, the installer and the macOS app.
  On Windows and Linux an icon in the notification area opens the window or quits; Quit asks
  first while transfers run.
* The transfer queue has Clear finished.

### Changed

* Finished transfers stay in the queue until you clear them. Clear finished automatically moved
  from Options › General to Options › Transfers and is off unless you turn it on.

### Fixed

* Cut from Starred, Recent, Shared with me or a search, then paste, moves the items from their
  own folder. Before, each row failed and the items stayed where they were. An item only shared
  with the account, in none of its folders, can't be moved, and the row suggests Copy.
* Restore defaults in Options also resets the limits of transfers already running.

## 0.5.1 - 2026-11-26

### Fixed

* Uploads and downloads at the same time keep to the numbers set in Options › Transfers. Each
  new copy started while another ran brought as many again, so two batches of 4 uploads sent 8
  files at once. The limit now counts every batch together, on Google Drive and on the other
  clouds and servers, and a change to it applies at once.
* A transfer cancelled while it waits for another to finish ends at once.

## 0.5.0 - 2026-11-26

### Added

* One, two or four panes, from View in the toolbar. Four show in a 2×2 grid, each with its own
  tabs, tree and history.
* Each pane shows its files as Explorer does: Extra large, Large or Medium icons, List or
  Details, from the button at the right of the pane's bar. A click on the icon goes to the next
  view, the arrow beside it picks one.
* Open Explorer updates itself. Once a day it looks for a new release on GitHub, downloads it in
  the background and installs it at the next start, or at once with Restart to update. Each
  release is signed, and the signature is checked again just before installing. Options ›
  General has Update automatically and Check for updates.
* Google Drive works without a client of your own: Add account → Google Drive → Connect in
  browser. Until Google verifies the app, it shows a warning (Advanced → Go to Open Explorer).
  A client of your own still works, and each account keeps the one it signed in with.
* Thirteen clouds that speak WebDAV are ready to add, with their logos: Koofr, InfiniCLOUD,
  MagentaCLOUD, Mail.ru Cloud, Yandex Disk, Stack, Onlime limeDRIVE, HiDrive (STRATO and IONOS),
  kDrive, pCloud US and EU, and Mail.com Cloud. You type only your login.
* Animations, each with its own switch in Options › Animations: the hover highlight glides from
  row to row, copied or cut items swing for a moment and cut ones fade, the keyboard's
  selection glides, rows slide to their place when the list is sorted, and the tree's arrows
  turn. Rows can have stripes.
* Zoom in Details with Ctrl and the wheel, Ctrl+= and Ctrl+-, or a pinch; Ctrl+0 or the
  percentage in the status bar goes back to 100%.
* Details' columns can be put in another order by dragging their header.
* macOS: Cmd+Q, Quit in the Dock and logging out ask first while transfers run, as closing the
  window does.
* Linux: a right click in a text field shows Cut, Copy and Paste, also in the add-account
  window.
* Options › Experimental: an acrylic background on macOS and Linux, and on Windows, content
  that keeps up while the window's left or top edge is dragged.
* `openexplorer --version` prints the version.

### Changed

* Open Explorer is faster than Air Explorer in all 37 measurements of an automated comparison,
  with a median of 4.8 times less time. The README shows the figures.
* Big Google Drive downloads come in 8 parallel parts. A part that ends takes over the rest of
  a slow or stalled one.
* A Drive folder being downloaded reads its subfolders many at a time.
* Big OneDrive folders are read from both ends and show page by page. A OneDrive folder
  download reads its folders ahead, and uploads go in 56.25 MiB parts.
* MEGA uploads go in pieces, several at once: 100 MiB went from 27.9 s to 4.9 s.
* Dropbox sends a file up to 150 MiB in one request: 100 MiB went from 9.8 s to 3.0 s.
* Context menus are spaced as Windows 11's, with a thin border.
* The field menus and the window buttons' names for screen readers are in Portuguese while the
  interface is.
* List and the hover highlight cost the window far less: a list of 2,000 items in List view
  takes about 7 times less time per update while transfers run.

### Fixed

* A file downloaded twice into one folder at once failed with "The system cannot find the file
  specified"; both copies finish now.
* A download with a Drive folder and a shortcut to it saved the second one empty.
* A typed Drive path could lead to a folder renamed, moved or deleted elsewhere.
* Cancelling a Dropbox upload no longer waits for the whole file to be read.
* macOS and Linux: a window closed on a display that is gone opens in the middle of the screen.

## 0.4.0 - 2026-11-25

### Added

* Telegram accounts. Files are kept in a private channel of your own account, each folder a
  message and each file a document, as Telegram-Drive does. You register your own app at
  my.telegram.org and type its api_id and api_hash once; they stay in Windows' credential
  store. Copy, move, rename and delete (for good: Telegram has no bin), over up to 8
  connections at once with Premium (4 on a free account). "Telegram chats", at the top of the
  account, shows Saved Messages, chats, groups and channels, read-only, with their files by
  month.
* Tabs in each pane. Ctrl+T or + opens a picker with This PC, Documents, Pictures and every
  connected account and server; Ctrl+W closes a tab. Each tab keeps its folder, history,
  selection and search.
* An Accounts tab beside Explore lists every account and server with its storage, filters them
  by provider or by name, and opens, edits or removes each one.
* Adding or editing an account opens a window of its own, with Personal, Business and NAS tabs
  and a search, and the main window stays usable beside it.
* A right-click menu on the folder tree: Expand/Collapse, Cut, Copy, Paste, Delete, Rename, New
  folder and Properties.
* Buttons in each pane to hide the folder tree and to make a new folder.
* F5 reloads the folder, or every account's storage on the Accounts tab. The mouse's back and
  forward buttons step through a pane's history.
* Options › Experimental: a translucent background on Windows 11 (Mica, Mica Alt or Acrylic)
  around the panes, in the folder tree and in the status bar, and a highlighter on search
  results.

### Changed

* Icons are Windows' own at the size Explorer draws them, This PC's and those of special
  folders such as Documents and Downloads included.
* The main window has a title bar of its own, and reopens where it was closed, maximized if it
  was.
* Closing the window while transfers run asks first.
* The file list and the folder tree scroll sideways, and long names in the tree are no longer
  cut.
* The Desktop starts collapsed in the folder tree.
* While a folder loads, the pointer shows the busy circle, as in Explorer.
* The transfer queue takes about 6.5 times less CPU while transfers run.
* The first launch after installing starts about a second sooner.
* With the Automatic theme, switching Windows between light and dark is followed at once.

### Fixed

* A folder with thousands of subfolders froze the window while their icons were looked up:
  C:\Windows\WinSxS took 1.76 s, now 8 ms.
* The mouse wheel over a scroll bar scrolls again.
* A search that was left stops showing results at once.

## 0.3.0 - 2026-11-19

### Added

* OneDrive accounts, personal and work or school. Sign in through the browser and allow Open
  Explorer: nothing to register or paste. Copy, move, rename, delete to the recycle bin with
  undo, sharing links and the storage in the status bar. On work and school accounts the
  Lixeira lists what was deleted, where from and when, with Restore, Delete permanently and
  Empty trash. Open folders update when something changes elsewhere.
* Dropbox accounts, personal and team. Sign in through the browser, nothing to paste. Copies,
  moves, deletes and uploads of many items go in batches; deleting can be undone, folders
  included, and "Deleted items…" on a folder lists what was deleted there to bring it back.
  Shared links, the storage in the status bar, and open folders that update when something
  changes elsewhere.
* Backblaze B2 keys. Buckets and folders, with the size of each shown without opening it.
  Large uploads go in parallel parts and pick up where they stopped; "Unfinished uploads…"
  on a bucket shows, resumes or cancels them. Deleting hides the files and can be undone;
  "Delete every version" deletes for good.
* Options › Cache shows how much room the caches take and clears them.

### Changed

* MEGA accounts start much faster: the decrypted tree is kept on disk, sealed, and a start
  reads only what changed. It also takes about a fifth of the memory.
* Reopening a Google Drive folder that didn't change no longer reads it again.
* The folder tree shows a cloud account's folders at once from what the account keeps.

### Fixed

* After F2, a click on another item left the rename open and the arrow keys stopped working
  in both panes.
* A transfer's progress bar could jump when a part was sent again.

## 0.2.0 - 2026-11-18

### Added

* MEGA accounts. Sign in with e-mail and password, with two-factor codes too, and add as many
  accounts as you like. Browse Cloud Drive, Rubbish Bin and folders shared with you; create
  folders, rename, delete to the Rubbish Bin and restore. Copy and move between MEGA, your
  computer, Google Drive, servers and other MEGA accounts, drag and drop to and from Windows
  Explorer, undo, search, and public links to files. Files are encrypted and decrypted on your
  computer, and open folders update when something changes elsewhere.

### Changed

* The transfer queue shows why a transfer failed, in the row itself, instead of only "Error".

### Fixed

* A batch on a server (move, cut and paste, delete) no longer loses track of items whose path
  changes while it runs.

## 0.1.0 - 2026-11-18

First release.
