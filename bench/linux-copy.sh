#!/bin/bash
# Run by bench/linux-copy.ps1 inside WSL. Usage: linux-copy.sh <dir with old.tar and new.tar> <rounds>
set -u -o pipefail
dir=$1; rounds=$2
w=~/oe-bench
b=$w/run
shm=/dev/shm/oe-bench
fail() { echo "FAILED: $*" >&2; rm -rf "$shm" "$b"; exit 1; }
rm -rf "$w/old" "$w/new" "$b" && mkdir -p "$w/old" "$w/new" "$b" || fail "can't make $w"
tar -xf "$dir/old.tar" -C "$w/old" && tar -xf "$dir/new.tar" -C "$w/new" || fail "can't unpack the trees"
export CARGO_TARGET_DIR=$w/target
unset DISPLAY WAYLAND_DISPLAY
for side in old new; do
    # Both sides share the target dir: remove the last binary so a failed build can't leave the other's.
    rm -f "$CARGO_TARGET_DIR/release/openexplorer"
    (cd "$w/$side" && cargo build --release -p openexplorer 2>&1 | grep -E '^error|Finished') || fail "the $side build"
    [ -x "$CARGO_TARGET_DIR/release/openexplorer" ] || fail "the $side build made no binary"
    cp "$CARGO_TARGET_DIR/release/openexplorer" "$b/$side"
done
# The runs read and write settings of their own, never the distro user's.
export XDG_CONFIG_HOME=$b/config XDG_DATA_HOME=$b/data
cd "$b" && mkdir -p small mid big || fail "can't make the data sets"
for i in $(seq 0 1999); do head -c 65536 /dev/urandom > small/f$i.bin; done
for i in $(seq 0 39); do head -c 16777216 /dev/urandom > mid/f$i.bin; done
head -c 1073741824 /dev/urandom > big/one.bin
# One timed copy; prints the seconds, or stops the whole run when the copy fails.
run() {
    rm -rf "$3"; sync
    local s; s=$(date +%s.%N)
    "$b/$1" copy "$2" "$3" >/dev/null 2>&1 || fail "$1 copy $2"
    python3 -c "print(round($(date +%s.%N) - $s, 3))"
}
for set in small mid big; do
    for where in ext4 shm; do
        if [ $where = ext4 ]; then d=$b/dst; else d=$shm/dst; fi
        mkdir -p "$(dirname "$d")"
        o=(); n=()
        # One untimed copy each first, so neither side pays for reading the set cold.
        run old $set "$d" >/dev/null || exit 1
        run new $set "$d" >/dev/null || exit 1
        for _ in $(seq "$rounds"); do
            t=$(run old $set "$d") || exit 1; o+=("$t")
            t=$(run new $set "$d") || exit 1; n+=("$t")
        done
        rm -rf "$d"
        python3 -c "
import statistics as s
o = [float(x) for x in '${o[*]}'.split()]; n = [float(x) for x in '${n[*]}'.split()]
print(f'$set -> $where: old median {s.median(o):.3f} s {o}  new median {s.median(n):.3f} s {n}')"
    done
done
"$b/new" copy big "$shm/chk" >/dev/null 2>&1 || fail "new copy big for the check"
cmp big/one.bin "$shm/chk/one.bin" || fail "the 1 GB copy differs"
echo "the 1 GB copy is identical"
rm -rf "$shm" "$b"
