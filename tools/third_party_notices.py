#!/usr/bin/env python3
"""Writes crates/app/THIRD-PARTY-NOTICES.txt: every package the app is built from (all
platforms), its license, and the license texts, copied from the files in the packages' sources.

    python tools/third_party_notices.py           regenerate the file
    python tools/third_party_notices.py --check   exit 1 when the file's set of package names
                                                  differs from the build's (versions don't count)

Python 3 standard library only. Needs `cargo` and the sources in Cargo's caches (any build or
`cargo fetch` puts them there). Workspace crates (under `crates/`) are left out: the file never
states a license for Open Explorer itself.

Where the texts come from, in order:
1. The package's own files: LICENSE*, LICENCE*, COPYING*, NOTICE*, UNLICENSE (and a LICENSES
   folder) beside its Cargo.toml, its `license-file`, and the nested notices in NESTED.
2. A Rune crate (a git package under the checkout's `crates/`): the repository root's files.
3. Another package of the build with the same repository and license that has files.
4. The license's standard text, copied from another package's file: for MIT, a line naming the
   authors from Cargo.toml plus the MIT body most packages carry; for licenses without a holder
   in them (Apache-2.0, MPL-2.0...), the text most packages carry. Licenses whose text names a
   holder (BSD, ISC, Zlib) have no standard text.
A package left without text for its license expression fails the run, listed.

Texts that differ only in their holder's lines (the title and copyright lines above an MIT, BSD
or ISC body, and copyright lines anywhere) print their common body once, after each package's
own lines copied from its file; a text whose body differs prints in full. The lines the script
writes itself fit in 80 columns, the width the app's viewer shows.

The bundled fonts, icons and data files (BUNDLED) get their own section; a listed notice file
that is missing fails the run.
"""

import collections
import json
import os
import re
import subprocess
import sys
import textwrap
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "crates" / "app" / "THIRD-PARTY-NOTICES.txt"
APP = "openexplorer"

HEADER = "Open Explorer uses the following open-source software. Their licenses follow."
WIDTH = 80  # the viewer shows the file in 80 columns of monospace text
RULE = "=" * 78
THIN = "-" * 78

LICENSE_FILE_NAME = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)", re.IGNORECASE)

# License notices inside a package's sources, for code copied into it (paths relative to the
# package). A path that a version doesn't have is skipped.
NESTED = {
    "ring": ["third_party/fiat/LICENSE", "src/polyfill/once_cell/LICENSE-APACHE",
             "src/polyfill/once_cell/LICENSE-MIT"],
    "tracing-core": ["src/spin/LICENSE"],
    "zerocopy": ["src/third_party/rust/LICENSE-APACHE", "src/third_party/rust/LICENSE-MIT"],
    "regex-syntax": ["src/unicode_tables/LICENSE-UNICODE"],
    "wayland-protocols": ["protocols/COPYING"],
    "wayland-protocols-plasma": ["plasma-wayland-protocols/LICENSES/BSD-3-Clause.txt",
                                 "plasma-wayland-protocols/LICENSES/CC0-1.0.txt",
                                 "plasma-wayland-protocols/LICENSES/LGPL-2.1-or-later.txt",
                                 "plasma-wayland-protocols/LICENSES/MIT-CMU.txt",
                                 "plasma-wayland-protocols/LICENSES/MIT.txt"],
}

# Fonts, icons and data files compiled into the app, and the file holding their notice.
# package: whose sources hold the file ("openexplorer" is the app's own crate)
# base: "package" (its folder) or "repo" (the root of its git checkout)
# extract: None (whole file), "md-chromium" (the Markdown section whose heading names Chromium) or
#          "comment-after-license" (the // comment block after "Their licence:")
# feature: (package, feature) the asset needs, or None
BUNDLED = [
    dict(package="hayro-font", base="package", path="assets/LICENSE_FOXIT", extract=None,
         feature=None,
         what="Foxit standard PDF fonts (FoxitSans, FoxitSerif, FoxitFixed, FoxitSymbol, "
              "FoxitDingbats and their styles), embedded by hayro-font to draw PDFs"),
    dict(package="hayro-cmap", base="package", path="assets/LICENSE.txt", extract=None,
         feature=None,
         what="Adobe CMap resources (assets/cmaps.brotli), embedded by hayro-cmap to read PDF "
              "text encodings"),
    dict(package="hayro-interpret", base="package", path="assets/CGATS_LICENSE.txt",
         extract=None, feature=None,
         what="Colour profiles in hayro-interpret's assets folder "
              "(CGATS001Compat-v2-micro.icc, LAB.icc)"),
    dict(package="hayro-jpeg2000", base="package", path="assets/LICENSE.txt", extract=None,
         feature=None,
         what="Colour profiles in hayro-jpeg2000's assets folder (CGATS001Compat-v2-micro.icc, "
              "ProPhoto-v2-micro.icc, LAB.icc)"),
    dict(package="rune", base="package", path="assets/Inter-LICENSE.txt", extract=None,
         feature=("rune-text", "embedded-fonts"),
         what="Inter font (Regular, Medium, SemiBold), embedded by Rune's text engine"),
    dict(package="rune", base="repo", path="THIRD_PARTY_NOTICES.md", extract="md-chromium",
         feature=None,
         what="Mouse cursor images derived from Chromium's cursors, embedded by Rune "
              "(from Rune's THIRD_PARTY_NOTICES.md)"),
    dict(package="rune-highlights", base="package", path="vendor/LICENSE.md", extract=None,
         feature=None,
         what="highlights.wasm from the npm package @pierre/highlights (syntax highlighting), "
              "translated into rune-highlights"),
    dict(package="rune-kit", base="package", path="assets/math/FONT_NOTICE.txt", extract=None,
         feature=("rune-kit", "math"),
         what="KaTeX math fonts, embedded by rune-kit"),
    dict(package="rune-kit", base="package", path="assets/math/OFL.txt", extract=None,
         feature=("rune-kit", "math"),
         what="KaTeX math fonts, embedded by rune-kit"),
    dict(package=APP, base="package", path="assets/flags/LICENSE", extract=None, feature=None,
         what="Flag icons — lipis/flag-icons, used by the media rename's language flags"),
    dict(package=APP, base="package", path="src/icons.rs", extract="comment-after-license",
         feature=None,
         what="Lucide icons (toolbar, menus and interface icons), drawn by Open Explorer"),
]

# Standard texts: for each license id, how to tell its file by name and what its text holds.
STANDARD = {
    "Apache-2.0": ("APACHE", ["Apache License", "Version 2.0"]),
    "Apache-2.0 WITH LLVM-exception": (None, ["Apache License", "LLVM Exceptions"]),
    "MPL-2.0": ("MPL", ["Mozilla Public License Version 2.0"]),
    "BSL-1.0": ("BSL", ["Boost Software License - Version 1.0"]),
    "Unlicense": ("UNLICENSE", ["This is free and unencumbered software"]),
    "CC0-1.0": ("CC0", ["CC0 1.0 Universal"]),
    "LGPL-2.1-or-later": ("LGPL", ["GNU LESSER GENERAL PUBLIC LICENSE", "Version 2.1"]),
}
MIT_BODY_START = "Permission is hereby granted"


def fail(lines):
    for line in lines:
        print(line, file=sys.stderr)
    sys.exit(1)


def read_text(path):
    data = Path(path).read_bytes()
    try:
        text = data.decode("utf-8-sig")
    except UnicodeDecodeError:
        text = data.decode("latin-1")
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    return "\n".join(line.rstrip() for line in text.split("\n")).strip("\n")


def normalized(text):
    return " ".join(text.split())


def metadata():
    run = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked"],
                         cwd=ROOT, capture_output=True)
    if run.returncode != 0:
        fail(["cargo metadata failed:", run.stderr.decode("utf-8", "replace")])
    return json.loads(run.stdout.decode("utf-8"))


def dependencies(meta):
    """The packages the app is built from (normal and build dependencies, every platform),
    without the workspace's crates, and each package's enabled features."""
    members = set(meta["workspace_members"])
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    roots = [i for i in members if packages[i]["name"] == APP]
    if len(roots) != 1:
        fail([f"no workspace package named {APP}"])
    seen, stack = set(), list(roots)
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            if any(kind["kind"] in (None, "build") for kind in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    deps = [packages[i] for i in seen if i not in members]
    features = collections.defaultdict(set)
    for i in seen:
        features[packages[i]["name"]].update(nodes[i]["features"])
    app = packages[roots[0]]
    return sorted(deps, key=lambda p: (p["name"], p["version"])), features, app


def package_dir(package):
    return Path(package["manifest_path"]).parent


def checkout_root(package):
    """The root of a git package's checkout (~/.cargo/git/checkouts/<repo>/<rev>), or None."""
    if not (package.get("source") or "").startswith("git+"):
        return None
    for parent in Path(package["manifest_path"]).parents:
        if parent.parent.parent.name == "checkouts":
            return parent
    return None


def license_files(folder):
    found = []
    if not folder.is_dir():
        return found
    for entry in sorted(folder.iterdir(), key=lambda e: e.name):
        if not LICENSE_FILE_NAME.match(entry.name):
            continue
        if entry.is_file():
            found.append(entry)
        elif entry.is_dir():
            found.extend(sorted((f for f in entry.iterdir() if f.is_file()), key=lambda f: f.name))
    return found


def resolve_pointer(path, root):
    """Git symlinks checked out on Windows are plain files containing a relative path;
    follow one that stays inside the package's checkout root (or folder)."""
    text = read_text(path)
    if len(text) < 200 and "\n" not in text and text:
        base = (root or path.parent).resolve()
        try:
            target = (path.parent / text).resolve()
            if target.is_file() and target.is_relative_to(base):
                return target
        except OSError:
            pass
    return path


def own_files(package):
    folder = package_dir(package)
    root = checkout_root(package)
    files = license_files(folder)
    if package.get("license_file"):
        extra = (folder / package["license_file"]).resolve()
        if extra.is_file() and extra not in [f.resolve() for f in files]:
            files.append(extra)
    for nested in NESTED.get(package["name"], []):
        path = folder / nested
        if path.is_file():
            files.append(path)
    return [resolve_pointer(f, root) for f in files]


# --- license expressions ---------------------------------------------------------------------

def parse_expression(expression):
    """An SPDX expression as ("or"|"and", [nodes]) or ("id", name); "/" reads as OR."""
    tokens = re.findall(r"\(|\)|[^\s()]+", expression.replace("/", " OR "))
    position = 0

    def peek():
        return tokens[position] if position < len(tokens) else None

    def take():
        nonlocal position
        position += 1
        return tokens[position - 1]

    def factor():
        if peek() == "(":
            take()
            node = alternatives()
            take()
            return node
        name = take()
        if peek() == "WITH":
            take()
            name = f"{name} WITH {take()}"
        return ("id", name)

    def conjunction():
        parts = [factor()]
        while peek() == "AND":
            take()
            parts.append(factor())
        return parts[0] if len(parts) == 1 else ("and", parts)

    def alternatives():
        parts = [conjunction()]
        while peek() == "OR":
            take()
            parts.append(conjunction())
        return parts[0] if len(parts) == 1 else ("or", parts)

    return alternatives()


def ids_of(node):
    if node[0] == "id":
        return [node[1]]
    return [name for part in node[1] for name in ids_of(part)]


def covered(node, have):
    if node[0] == "id":
        return node[1] in have
    if node[0] == "or":
        return any(covered(part, have) for part in node[1])
    return all(covered(part, have) for part in node[1])


# --- standard texts ----------------------------------------------------------------------------

def file_license(path, package_files, expression):
    """Which license a file holds, by its name, or by the package's single license."""
    upper = path.name.upper()
    for spdx, (marker, _) in STANDARD.items():
        if marker and marker in upper:
            return spdx
    if "MIT" in upper:
        return "MIT"
    if expression and len(package_files) == 1 and " " not in expression.strip() and "/" not in expression:
        return expression.strip()
    return None


def standard_texts(owned):
    """The standard text of each license: the one most packages carry, from their files."""
    pools = collections.defaultdict(collections.Counter)
    first = {}
    for package, files in owned:
        for path in files:
            spdx = file_license(path, files, package.get("license"))
            if spdx is None:
                continue
            text = read_text(path)
            if spdx == "Apache-2.0" and "LLVM Exceptions" in text:
                spdx = "Apache-2.0 WITH LLVM-exception"
            if spdx == "MIT":
                start = text.find(MIT_BODY_START)
                if start < 0:
                    continue
                text = text[start:]
            elif spdx in STANDARD:
                if not all(needle in text for needle in STANDARD[spdx][1]):
                    continue
            else:
                continue
            key = normalized(text)
            pools[spdx][key] += 1
            first.setdefault((spdx, key), text)
    chosen = {}
    distinct_mit_bodies = len(pools["MIT"])
    for spdx, counter in pools.items():
        key = sorted(counter.items(), key=lambda kv: (-kv[1], kv[0]))[0][0]
        chosen[spdx] = first[(spdx, key)]
    return chosen, distinct_mit_bodies


def authors_line(package):
    names = [re.sub(r"\s*<[^>]*>", "", a).strip() for a in package.get("authors") or []]
    names = [n for n in names if n]
    if names:
        return "Copyright (c) " + ", ".join(names), False
    where = package.get("repository") or package.get("homepage") or ""
    return f"Copyright (c) the authors of {package['name']} {where}".rstrip(), True


def git_url(package):
    """A git package's repository, from its source (git+https://...?branch=x#rev)."""
    source = package.get("source") or ""
    if not source.startswith("git+"):
        return None
    return re.split(r"[?#]", source[4:], maxsplit=1)[0]


def expression_key(package):
    return " ".join((package.get("license") or "").replace("/", " OR ").split())


def repository_key(package):
    url = (package.get("repository") or "").strip().lower().rstrip("/")
    return url[:-4] if url.endswith(".git") else url


# --- the notices -------------------------------------------------------------------------------

def texts_for(deps):
    """Each package's license texts: [(text, note)], note saying where a borrowed text came from."""
    owned = [(p, own_files(p)) for p in deps]
    standard, distinct_mit_bodies = standard_texts([(p, f) for p, f in owned if f])
    by_repository = collections.defaultdict(list)
    for package, files in owned:
        if files and repository_key(package):
            by_repository[(repository_key(package), expression_key(package))].append(package)

    result, problems, skipped, anonymous, tiny = {}, [], [], [], []
    for package, files in owned:
        label = f"{package['name']} {package['version']}"
        expression = package.get("license")
        if files:
            result[label] = [(read_text(f), None) for f in files]
            if all(len(read_text(f)) < 200 for f in files):
                tiny.append(label)
            continue
        root = checkout_root(package)
        if root is not None and package_dir(package).relative_to(root).parts[:1] == ("crates",):
            files = license_files(root)
            if files:
                result[label] = [(read_text(f), "repository root") for f in files]
                continue
        siblings = by_repository.get((repository_key(package), expression_key(package)), [])
        if siblings:
            sibling = siblings[0]
            result[label] = [(read_text(f), f"from {sibling['name']} {sibling['version']}")
                             for f in own_files(sibling)]
            continue
        if not expression:
            problems.append(f"{label}: no license expression and no license file")
            continue
        tree = parse_expression(expression)
        have, texts = set(), []
        for spdx in sorted(set(ids_of(tree))):
            if spdx == "MIT" and "MIT" in standard:
                line, nameless = authors_line(package)
                if nameless:
                    anonymous.append(label)
                texts.append((line + "\n\n" + standard["MIT"], "authors from Cargo.toml + standard MIT text"))
                have.add(spdx)
            elif spdx in standard and spdx != "MIT":
                texts.append((standard[spdx], f"standard {spdx} text"))
                have.add(spdx)
            else:
                skipped.append(f"{label}: {spdx}")
        if not covered(tree, have):
            problems.append(f"{label}: no license file, and no standard text for {expression}")
            continue
        result[label] = texts
    problems += [f"{label}: its license files are only pointers (under 200 characters each)"
                 for label in tiny]
    if problems:
        fail(["Packages without a license text:"] + ["  " + p for p in problems])
    return result, distinct_mit_bodies, skipped, anonymous


def extract(text, how, where):
    lines = text.split("\n")
    if how == "md-chromium":
        start = next((i for i, l in enumerate(lines) if l.startswith("## ") and "Chromium" in l), None)
        if start is None:
            fail([f"{where}: no section about Chromium"])
        end = next((i for i in range(start + 1, len(lines))
                    if lines[i].startswith("## ") or lines[i].strip() == "---"), len(lines))
        return "\n".join(lines[start:end]).strip("\n")
    if how == "comment-after-license":
        start = next((i for i, l in enumerate(lines) if "Their licence:" in l), None)
        if start is None:
            fail([f"{where}: no comment saying 'Their licence:'"])
        body = []
        for line in lines[start + 1:]:
            if not line.startswith("//"):
                break
            body.append(line[3:] if line.startswith("// ") else line[2:])
        return "\n".join(body).strip("\n")
    return text


def bundled(deps, features, app):
    by_name = {}
    for package in deps:
        by_name.setdefault(package["name"], package)
    by_name[APP] = app
    entries, problems = [], []
    for entry in BUNDLED:
        package = by_name.get(entry["package"])
        if package is None:
            continue
        if entry["feature"] and entry["feature"][1] not in features.get(entry["feature"][0], ()):
            continue
        base = package_dir(package) if entry["base"] == "package" else checkout_root(package)
        path = base / entry["path"] if base else None
        where = f"{entry['package']}: {entry['path']}"
        if path is None or not path.is_file():
            problems.append(f"{where} is missing")
            continue
        entries.append((entry["what"] + f" [{where}]", extract(read_text(path), entry["extract"], where)))
    if problems:
        fail(["Bundled notices missing:"] + ["  " + p for p in problems])
    return entries


def grouped(pairs):
    """[(text, label)] -> [(text, [labels])], one per distinct text (whitespace ignored)."""
    groups, order = {}, []
    for text, label in pairs:
        key = normalized(text)
        if key not in groups:
            groups[key] = (text, [])
            order.append(key)
        if label not in groups[key][1]:
            groups[key][1].append(label)
    result = [groups[k] for k in order]
    return sorted(result, key=lambda g: (-len(g[1]), g[1][0]))


# Where the body of a license starts: the lines above it (title, copyright) belong to the file's
# holder. And a copyright line anywhere else: "Copyright" with a year or (c), or (c)/© with a
# year; the templates' "Copyright [yyyy] [name of copyright owner]" stays in the body.
BODY_START = re.compile(r"^\s*(Permission is hereby granted|Redistribution and use in source and "
                        r"binary forms|Permission to use, copy, modify, and(/or)? distribute)")
COPYRIGHT_LINE = re.compile(r"^\s*(Copyright\s*(\([cC]\)|©|\d)|Copyright\b.*\b\d{4}\b|"
                            r"\([cC]\)\s*\d|©\s*\d)")
PLACEHOLDER = re.compile(r"\[yyyy\]|\[name of copyright owner\]|<year>|<copyright holders>|"
                         r"\{yyyy\}|\{name of copyright owner\}", re.IGNORECASE)


def split_holder(text):
    """(the holder's lines, the body): the lines above the body's start and the copyright lines
    elsewhere, verbatim, and the rest. Joined back they hold every line of the text."""
    lines = text.split("\n")
    start = next((i for i, line in enumerate(lines) if BODY_START.match(line)), 0)
    holder = [line for line in lines[:start] if line.strip()]
    if len(holder) > 12:
        # More than a title and copyright lines above (another license's text, say): no split.
        start, holder = 0, []
    body = []
    for line in lines[start:]:
        if COPYRIGHT_LINE.match(line) and not PLACEHOLDER.search(line):
            holder.append(line)
        else:
            body.append(line)
    body = re.sub(r"\n{3,}", "\n\n", "\n".join(body)).strip("\n")
    return holder, body


def by_body(groups):
    """Distinct texts that differ only in their holders' lines, as one shared body:
    [("full", text, labels)] or [("shared", body, [(labels, holder lines)])]."""
    bodies, order = {}, []
    for text, labels in groups:
        holder, body = split_holder(text)
        key = normalized(body)
        if key not in bodies:
            bodies[key] = []
            order.append(key)
        bodies[key].append((text, labels, holder, body))
    result = []
    for key in order:
        members = bodies[key]
        if len(members) == 1:
            text, labels, _, _ = members[0]
            result.append(("full", text, labels))
        else:
            members.sort(key=lambda m: (bool(m[2]), m[1][0]))
            result.append(("shared", members[0][3], [(m[1], m[2]) for m in members]))
    count = lambda g: len(g[2]) if g[0] == "full" else sum(len(l) for l, _ in g[2])
    first = lambda g: g[2][0] if g[0] == "full" else g[2][0][0][0]
    return sorted(result, key=lambda g: (-count(g), first(g)))


def wrapped(text):
    return textwrap.wrap(text, width=WIDTH, subsequent_indent="  ", break_on_hyphens=False,
                         break_long_words=False)


def package_lines(package):
    """`name version  (license)` then the repository indented, all within WIDTH columns; a
    license that doesn't fit goes on its own indented line, and a URL longer than the width
    stays whole (it can't be broken and still work)."""
    first = f"{package['name']} {package['version']}"
    license = f"({package.get('license') or 'no license expression'})"
    if len(first) + 2 + len(license) <= WIDTH:
        lines = [f"{first}  {license}"]
    else:
        lines = [first] + textwrap.wrap(license, width=WIDTH, initial_indent="    ",
                                        subsequent_indent="    ", break_long_words=False)
    url = package.get("repository") or package.get("homepage") or git_url(package) or "-"
    lines.append(" " * max(0, min(4, WIDTH - len(url))) + url)
    return lines


def render(meta):
    deps, features, app = dependencies(meta)
    texts, distinct_mit_bodies, skipped, anonymous = texts_for(deps)
    own = [HEADER, "", RULE, f"Packages ({len(deps)})", RULE, ""]
    for package in deps:
        own += package_lines(package)
    own.append("")
    out = list(own)

    pairs = []
    for label, items in texts.items():
        for text, note in items:
            pairs.append((text, f"{label} ({note})" if note else label))
    groups = by_body(grouped(pairs))
    heading = [RULE, f"License texts ({len(groups)})", RULE]
    own += heading
    out += heading + [""]
    for kind, text, members in groups:
        if kind == "full":
            heading = [THIN] + wrapped("Used by: " + ", ".join(members)) + [THIN]
            own += heading
            out += heading + ["", text, ""]
            continue
        intro = wrapped("Shared by the packages below. Each one's own lines (title, copyright) "
                        "are copied from its file; the common text follows.")
        own += [THIN] + intro
        out += [THIN] + intro + [""]
        for labels, holder in members:
            names = wrapped(", ".join(labels) + (":" if holder else ": (no lines of their own)"))
            own += names
            out += names + holder + [""]
        own.append(THIN)
        out[-1:] = [THIN, "", text, ""]

    assets = grouped([(text, what) for what, text in bundled(deps, features, app)])
    heading = [RULE, "Bundled fonts and data", RULE]
    own += heading
    out += heading + [""]
    for text, whats in assets:
        heading = [THIN] + [line for what in whats for line in wrapped(what)] + [THIN]
        own += heading
        out += heading + ["", text, ""]

    # The lines this script writes (not the copied license texts) fit the viewer's width;
    # only a repository URL longer than the width may pass it.
    too_wide = [line for line in own if len(line) > WIDTH and not re.fullmatch(r"\S+", line)]
    if too_wide:
        fail([f"lines wider than {WIDTH} columns:"] + ["  " + line for line in too_wide])

    document = "\n".join(out).rstrip("\n") + "\n"
    home = str(Path.home())
    for private in {home, home.replace("\\", "/")}:
        if private and private.lower() in document.lower():
            fail(["the notices would hold a local path (home folder); refusing to write"])
    stats = dict(packages=len(deps), texts=len(groups), assets=len(assets),
                 distinct_mit_bodies=distinct_mit_bodies, skipped=skipped, anonymous=anonymous,
                 borrowed=sum(1 for items in texts.values() if any(n for _, n in items)))
    return document, stats


def package_names(document):
    names, inside = set(), False
    for line in document.split("\n"):
        line = line.rstrip("\r")
        if line.startswith("Packages ("):
            inside = None
            continue
        if inside is None:
            if line == RULE:
                continue
            if line == "":
                inside = True
                continue
        if inside is True:
            if line == "":
                break
            # "name version  (license)" or "name version"; indented lines and URLs aren't names.
            match = re.match(r"([A-Za-z0-9_.+-]+) \S+(  \(.*\))?$", line)
            if match:
                names.add(match.group(1))
    return names


def main():
    check = "--check" in sys.argv[1:]
    document, stats = render(metadata())
    if check:
        if not OUT.is_file():
            fail([f"{OUT.relative_to(ROOT)} is missing: run python tools/third_party_notices.py"])
        current = package_names(OUT.read_text(encoding="utf-8"))
        wanted = package_names(document)
        if current != wanted:
            lines = [f"{OUT.relative_to(ROOT)} is out of date: run python tools/third_party_notices.py"]
            lines += [f"  missing: {n}" for n in sorted(wanted - current)]
            lines += [f"  no longer used: {n}" for n in sorted(current - wanted)]
            fail(lines)
        print(f"{OUT.relative_to(ROOT)} lists the build's {len(wanted)} package names")
        return
    with open(OUT, "w", encoding="utf-8", newline="") as file:
        file.write(document.replace("\n", "\r\n"))
    print(f"wrote {OUT.relative_to(ROOT)}: {len(document.encode('utf-8'))} bytes, "
          f"{stats['packages']} packages, {stats['texts']} distinct license texts, "
          f"{stats['assets']} bundled notices")
    print(f"  {stats['borrowed']} packages without their own license file got a borrowed text")
    print(f"  {stats['distinct_mit_bodies']} distinct MIT bodies among the packages' MIT files")
    for line in stats["skipped"]:
        print(f"  no text for an alternative: {line}")
    for line in stats["anonymous"]:
        print(f"  MIT without authors in Cargo.toml: {line}")


if __name__ == "__main__":
    main()
