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
snap 06-batch-rename --window batch-rename --scene rename-simple
snap 07-options --scene options
snap 08-add-account --window add-account --scene add-account
