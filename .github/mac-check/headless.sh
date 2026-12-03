#!/usr/bin/env bash
# Pictures from the app's own renderer, no window: the sample folder of the `ops` scene (its
# icons come from the system), a search, a rename by keys (then checked on disk), and some
# dialogs. Each command is independent; failures go to steps.txt and the next one runs.
#
#   bash .github/mac-check/headless.sh <openexplorer executable>
set -u
exe=$1
here=$(cd "$(dirname "$0")" && pwd)
log="$OUT/steps.txt"
say() { echo "headless: $*" | tee -a "$log"; }
snap() { # [theme=dark] snap <picture name> <arguments…>
    local name=$1
    shift
    if "$exe" "$@" --snap "$OUT/headless-$name.png" --theme "${theme:-light}" --size 1280x800 --scale 2 --settle >>"$OUT/headless-app.log" 2>&1; then
        say "picture headless-$name.png"
    else
        say "FAILED headless-$name.png (exit $?); see headless-app.log"
    fi
}
# The folder the `ops` scene fills (std::env::temp_dir() is $TMPDIR on macOS).
folder="${TMPDIR:-/tmp}"
folder="${folder%/}/openexplorer-ops-scene"

snap 01-folder --scene ops
theme=dark snap 02-folder-dark --scene ops
snap 03-search --scene ops --script "$here/search.json" --at mark:end
snap 04-rename-typing --scene ops --script "$here/rename.json" --at mark:typed
snap 05-renamed --scene ops --script "$here/rename.json" --at mark:end
say "after the rename, the folder holds:"
ls -la "$folder" 2>&1 | tee -a "$log"
if [ -e "$folder/lista.txt" ] && [ ! -e "$folder/notas.txt" ]; then
    say "RENAME OK: notas.txt became lista.txt on disk"
else
    say "RENAME NOT DONE on disk (expected lista.txt instead of notas.txt)"
fi

# An upload and a download with a WebDAV server on this Mac (rclone, the `transfer` scene's
# 127.0.0.1:28095): enviar.txt goes up by Cmd+C and Cmd+V, then baixar.txt comes down.
server="${TMPDIR:-/tmp}"
server="${server%/}/openexplorer-transfer-server"
local_dir="${TMPDIR:-/tmp}"
local_dir="${local_dir%/}/openexplorer-transfer-scene"
# Each run gets a new server on a new folder: rclone keeps a folder's listing for minutes, so a
# file removed under it would still show (and the upload stop at "already exists").
start_server() {
    rm -rf "$server" && mkdir -p "$server" && echo "Um arquivo pequeno para baixar do servidor." >"$server/baixar.txt"
    rclone serve webdav "$server" --addr 127.0.0.1:28095 --dir-cache-time 0s >>"$OUT/rclone.log" 2>&1 &
    rclone_pid=$!
    sleep 3
}
rclone_pid=
stop_server() {
    [ -n "$rclone_pid" ] || return 0
    kill "$rclone_pid" 2>/dev/null
    wait "$rclone_pid" 2>/dev/null
    rclone_pid=
}
show() {
    say "the server holds:"
    ls -la "$server" 2>&1 | tee -a "$log"
    say "the local folder holds:"
    ls -la "$local_dir" 2>&1 | tee -a "$log"
}
if command -v rclone >/dev/null || brew install rclone >>"$OUT/headless-app.log" 2>&1; then
    start_server
    snap 06-uploaded --scene transfer --script "$here/transfer.json" --at mark:uploaded
    stop_server
    show
    if [ -e "$server/enviar.txt" ]; then say "UPLOAD OK: enviar.txt reached the server"; else say "UPLOAD NOT DONE: enviar.txt is not on the server"; fi
    start_server
    snap 07-downloaded --scene transfer --script "$here/transfer.json" --at mark:end
    stop_server
    show
    if [ -e "$local_dir/baixar.txt" ]; then say "DOWNLOAD OK: baixar.txt reached the local folder"; else say "DOWNLOAD NOT DONE: baixar.txt is not in the local folder"; fi
else
    say "FAILED to install rclone: no upload or download tried"
fi

snap 08-batch-rename --window batch-rename --scene rename-simple
snap 09-options --scene options
snap 10-add-account --window add-account --scene add-account
