"""Writes THIRD_PARTY_LICENSES.txt: the licence and copyright texts of every Rust
crate linked into the Windows exe.

    python installer/notices.py           rewrite the file (after dependencies change)
    python installer/notices.py --check   fail if it is out of date (build.ps1 does this)

Both fail on a crate whose licence is copyleft or unknown, unless it is explained
in EXPLAINED below.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "THIRD_PARTY_LICENSES.txt"
TARGET = "x86_64-pc-windows-msvc"

PERMISSIVE = {
    "MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause",
    "ISC", "Zlib", "Unicode-3.0", "Unlicense", "0BSD",
}
# Crates allowed under a licence that is not in PERMISSIVE, and why.
SLINT = "LicenseRef-Slint-Royalty-free-2.0"
EXPLAINED = [
    # Slint is offered as GPL-3.0 OR royalty-free OR paid. iNotch takes the
    # royalty-free licence, which asks for attribution (see THIRD_PARTY_NOTICES.md).
    (re.compile(r"^(slint|i-slint-.+)$"), SLINT),
]
# Crates published without a licence file: the MIT text is written out for them,
# with the authors their manifest names.
NO_FILE = {"lyon_algorithms", "lyon_extra", "lyon_geom", "lyon_path", "taffy"}

MIT = """MIT License

Copyright (c) {authors}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""

LICENCE_FILE = re.compile(r"(?i)(licen[sc]e|copying|unlicense|notice|copyright)")


def cargo(*args):
    return subprocess.run(["cargo", *args], cwd=ROOT, capture_output=True, encoding="utf-8", check=True).stdout


def allowed(expression, crate):
    """True if the SPDX expression can be met with permissive or explained licences."""
    extra = {licence for pattern, licence in EXPLAINED if pattern.match(crate)}
    tokens = re.findall(r"\(|\)|[^\s()]+", expression.replace("/", " OR "))

    def either():
        ok = both()
        while tokens and tokens[0] == "OR":
            tokens.pop(0)
            ok = both() or ok
        return ok

    def both():
        ok = one()
        while tokens and tokens[0] == "AND":
            tokens.pop(0)
            ok = one() and ok
        return ok

    def one():
        token = tokens.pop(0)
        if token == "(":
            ok = either()
            tokens.pop(0)
            return ok
        if tokens and tokens[0] == "WITH":
            tokens.pop(0)
            token += " WITH " + tokens.pop(0)
        return token in PERMISSIVE or token in extra

    return bool(tokens) and either() and not tokens


def licence_files(folder, slint):
    found = []
    for path in sorted(folder.iterdir(), key=lambda p: p.name.lower()):
        if not LICENCE_FILE.match(path.name):
            continue
        if path.is_dir():
            found += sorted((f for f in path.rglob("*") if f.is_file()), key=lambda p: p.name.lower())
        else:
            found.append(path)
    # Of Slint's three licences, only the one iNotch uses.
    return [f for f in found if not slint or SLINT in f.name]


def build():
    meta = json.loads(cargo("metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET))
    packages = {(p["name"], p["version"]): p for p in meta["packages"]}
    # Normal dependencies only, without proc macros: what ends up in the exe.
    tree = cargo("tree", "--locked", "--target", TARGET, "--edges", "normal,no-proc-macro",
                 "--prefix", "none", "--format", "{p}")
    linked = sorted({(line.split()[0], line.split()[1][1:]) for line in tree.splitlines() if line.strip()})

    listed, texts, refused = [], {}, []

    def add(text, crate):
        text = "\n".join(line.rstrip() for line in text.replace("\r", "").strip("\n").split("\n"))
        texts.setdefault(text, []).append(crate)

    for key in linked:
        package = packages[key]
        if package["source"] is None:  # iNotch itself
            continue
        name, version = key
        crate = f"{name} {version}"
        expression = package["license"] or ""
        if not allowed(expression, name):
            refused.append(f"{crate}: {expression or 'no licence declared'}")
            continue
        used = next((f"  used under {lic}" for pattern, lic in EXPLAINED if pattern.match(name)), "")
        listed.append(f"  {crate}  ({expression}){used}  {package['repository'] or ''}".rstrip())
        files = licence_files(Path(package["manifest_path"]).parent, bool(used))
        for path in files:
            add(path.read_text(encoding="utf-8", errors="replace"), crate)
        if not files:
            if name not in NO_FILE or "MIT" not in expression or not package["authors"]:
                refused.append(f"{crate}: no licence file")
                continue
            authors = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in package["authors"])
            add(MIT.format(authors=authors), crate)

    if refused:
        sys.exit("Licences to look at:\n  " + "\n  ".join(refused))

    out = ("Licences of the Rust crates built into inotch.exe\n\n"
           "Written by installer/notices.py. See THIRD_PARTY_NOTICES.md for everything else\n"
           "iNotch uses, and RUST-LIBRARY-NOTICES.html (installed beside iNotch) for the\n"
           "Rust standard library.\n\n" + "\n".join(listed) + "\n")
    for text, crates in sorted(texts.items(), key=lambda item: item[1][0]):
        rule = "=" * 78
        out += f"\n{rule}\n" + "\n".join(crates) + f"\n{rule}\n\n{text}\n"
    return out, len(listed), len(texts)


def main():
    out, crates, texts = build()
    if "--check" in sys.argv:
        if not OUT.exists() or OUT.read_text(encoding="utf-8") != out:
            sys.exit(f"{OUT.name} is out of date: run python installer/notices.py and commit it")
        print(f"{OUT.name} is up to date ({crates} crates)")
    else:
        OUT.write_text(out, encoding="utf-8", newline="\n")
        print(f"wrote {OUT.name}: {crates} crates, {texts} licence texts, {len(out)} characters")


if __name__ == "__main__":
    main()
