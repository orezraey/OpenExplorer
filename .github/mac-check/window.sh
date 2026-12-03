#!/usr/bin/env bash
# The real window on the Mac's screen: open the app on the sample folder, picture it, then try
# Cmd+F, a search and F2 through System Events and picture each. macOS may refuse the keys or
# the pictures to a script (Accessibility, Screen Recording); what happened goes to steps.txt.
#
#   bash .github/mac-check/window.sh <openexplorer executable>
set -u
exe=$1
log="$OUT/steps.txt"
say() { echo "window: $*" | tee -a "$log"; }
shot() {
    if screencapture -x "$OUT/window-$1.png"; then say "picture window-$1.png"; else say "screencapture refused for window-$1.png"; fi
}
keys() {
    if osascript -e "tell application \"System Events\" to $1" 2>>"$log"; then say "sent: $1"; else say "System Events refused: $1"; fi
}

"$exe" --scene ops >"$OUT/window-app.log" 2>&1 &
pid=$!
say "started pid $pid"
sleep 20
if ! kill -0 "$pid" 2>/dev/null; then
    say "the app quit by itself; its output is in window-app.log"
    exit 1
fi
osascript -e "tell application \"System Events\" to set frontmost of (first process whose unix id is $pid) to true" 2>>"$log" \
    && say "brought to the front" || say "could not bring it to the front"
sleep 2
say "frontmost app: $(osascript -e 'tell application "System Events" to name of first process whose frontmost is true' 2>&1)"
shot 01-open

keys 'keystroke "f" using command down'
sleep 1
keys 'keystroke "foto"'
sleep 3
shot 02-search

keys 'key code 53' # Escape
sleep 1
keys 'keystroke "notas"'
sleep 1
keys 'key code 120' # F2
sleep 2
shot 03-rename

keys 'key code 53'
sleep 1
kill "$pid" 2>/dev/null
wait "$pid" 2>/dev/null
say "done"
