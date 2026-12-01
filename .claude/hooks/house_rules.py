"""PostToolUse hook: after an edit, flag what breaks two house rules of AGENTS.md.

- A Rust source under crates/ with bare-LF lines: mixed endings anywhere, all-LF on Windows,
  where the working copy is CRLF.
- A translation catalog (crates/i18n/locales/app/en.json or pt-BR.json) that doesn't parse, or
  has keys the other one lacks.

Silent when all is well. Any doubt (unexpected input, unreadable file) also stays silent: the
hook only warns, it never blocks.
"""
from __future__ import annotations

import json
import os
import re
import sys

CATALOGS = ("en.json", "pt-BR.json")
SHOWN = 8


def normalize(path: str) -> str:
    path = path.replace("\\", "/")
    drive = re.match(r"^/([a-zA-Z])/", path)
    if drive:
        path = drive.group(1) + ":/" + path[3:]
    return path


def line_endings(path: str) -> str | None:
    with open(path, "rb") as file:
        data = file.read()
    crlf = data.count(b"\r\n")
    bare = data.count(b"\n") - crlf
    if not bare or (not crlf and os.name != "nt"):
        return None
    lines = []
    for number, line in enumerate(data.split(b"\n")[:-1], 1):
        if not line.endswith(b"\r"):
            lines.append(str(number))
            if len(lines) == SHOWN:
                break
    kind = "mixed line endings" if crlf else "LF line endings (the working copy is CRLF)"
    return (
        f"{path} now has {kind}: {bare} bare-LF line(s), first at line(s) {', '.join(lines)}. "
        "Rewrite it as CRLF (Python with newline='' writing \\r\\n), and don't edit sources "
        "with sed -i, printf or cat >> from Git Bash."
    )


def catalogs(path: str) -> str | None:
    folder = os.path.dirname(path)
    keys = {}
    for name in CATALOGS:
        try:
            with open(os.path.join(folder, name), encoding="utf-8") as file:
                keys[name] = set(json.load(file))
        except json.JSONDecodeError as error:
            return f"{folder}/{name} is not valid JSON: {error}."
    problems = []
    for name, other in (CATALOGS, CATALOGS[::-1]):
        missing = sorted(keys[name] - keys[other])
        if missing:
            listed = ", ".join(missing[:SHOWN]) + (", …" if len(missing) > SHOWN else "")
            problems.append(f"{len(missing)} key(s) in {name} but not in {other}: {listed}")
    if not problems:
        return None
    return (
        "Translation catalogs differ. " + "; ".join(problems) + ". Every key goes in both "
        "files, sorted; if the other file is your next edit, carry on."
    )


def main() -> None:
    data = json.loads(sys.stdin.buffer.read().decode("utf-8"))
    path = (data.get("tool_input") or {}).get("file_path")
    if not isinstance(path, str) or not path:
        return
    path = normalize(path)
    if not os.path.isfile(path) or "/target/" in path or "/crates/" not in path:
        return
    # Only Open Explorer's own files: other repositories (a Rune checkout) have crates/ too.
    root = path[: path.index("/crates/")]
    if not os.path.isfile(root + "/crates/i18n/locales/app/en.json"):
        return
    message = None
    if path.endswith(".rs") and "/crates/" in path:
        message = line_endings(path)
    elif path.endswith(tuple("/crates/i18n/locales/app/" + name for name in CATALOGS)):
        message = catalogs(path)
    if message:
        print(json.dumps({
            "hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": message}
        }))


if __name__ == "__main__":
    try:
        main()
    except Exception:
        pass
