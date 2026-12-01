"""PostToolUse hook: after an edit, flag what breaks two house rules of AGENTS.md.

- A Rust source under crates/ with bare-LF lines: mixed endings anywhere, all-LF on Windows,
  where the working copy is CRLF.
- The translation catalogs (crates/i18n/locales/app/<id>.json, one per language listed in
  crates/i18n/locales/locales.json) when one doesn't parse, is missing, or doesn't have the same
  keys as en.json, the source. A plural counts by its base (`base.one`, `base.other`), since each
  language has the forms of its own grammar.

Silent when all is well. Any doubt (unexpected input, unreadable file) also stays silent: the
hook only warns, it never blocks.
"""
from __future__ import annotations

import json
import os
import re
import sys

LOCALES = "/crates/i18n/locales/"
SOURCE = "en"
# The plural forms a key can end in (as crates/i18n/build.rs reads them).
FORMS = ("zero", "one", "two", "few", "many", "other")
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


def base(key: str) -> str:
    head, _, form = key.rpartition(".")
    return head if head and form in FORMS else key


def listed(keys: list[str]) -> str:
    return ", ".join(keys[:SHOWN]) + (", …" if len(keys) > SHOWN else "")


def catalogs(root: str) -> str | None:
    locales = root + LOCALES
    try:
        with open(locales + "locales.json", encoding="utf-8") as file:
            ids = [entry["id"] for entry in json.load(file)["locales"]]
    except json.JSONDecodeError as error:
        return f"{locales}locales.json is not valid JSON: {error}."
    keys = {}
    problems = []
    for id in [SOURCE] + [id for id in ids if id != SOURCE]:
        name = f"{locales}app/{id}.json"
        try:
            with open(name, encoding="utf-8") as file:
                keys[id] = {base(key) for key in json.load(file)}
        except FileNotFoundError:
            problems.append(f"{id} is in locales.json but app/{id}.json doesn't exist")
        except json.JSONDecodeError as error:
            return f"{name} is not valid JSON: {error}."
    for id in keys:
        if id == SOURCE:
            continue
        missing = sorted(keys[SOURCE] - keys[id])
        extra = sorted(keys[id] - keys[SOURCE])
        if missing:
            problems.append(f"{len(missing)} key(s) of {SOURCE}.json missing from {id}.json: {listed(missing)}")
        if extra:
            problems.append(f"{len(extra)} key(s) in {id}.json that {SOURCE}.json lacks: {listed(extra)}")
    if not problems:
        return None
    return (
        "Translation catalogs differ. " + "; ".join(problems) + ". Every key goes in every "
        "language's catalog, sorted; if the other files are your next edits, carry on."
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
    elif path.startswith(root + LOCALES) and path.endswith(".json"):
        message = catalogs(root)
    if message:
        print(json.dumps({
            "hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": message}
        }))


if __name__ == "__main__":
    try:
        main()
    except Exception:
        pass
