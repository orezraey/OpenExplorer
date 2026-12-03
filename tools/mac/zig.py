"""The C compiler and archiver tools/mac-check.ps1 gives ring's build script for macOS.

`zig cc` stands in for Apple's clang. It is called as `zig.py cc <clang args>` or
`zig.py ar <ar args>` (from cc.cmd and ar.cmd). The flags cc-rs adds for Apple's own toolchain,
which zig rejects or sets itself, are dropped. zig comes from PATH (winget install zig.zig).
"""
import shutil
import subprocess
import sys

zig = shutil.which("zig")
if not zig:
    sys.exit("zig isn't on PATH: winget install zig.zig")

tool, rest = sys.argv[1], sys.argv[2:]
if tool == "ar":
    sys.exit(subprocess.call([zig, "ar"] + rest))

args, skip = [], False
for a in rest:
    if skip:
        skip = False
        continue
    if a in ("-arch", "-target"):
        skip = True
        continue
    if a.startswith("--target=") or a.startswith("-mmacosx-version-min=") or a == "-gfull":
        continue
    args.append(a)
sys.exit(subprocess.call([zig, "cc", "-target", "aarch64-macos"] + args))
