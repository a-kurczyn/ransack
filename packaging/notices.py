#!/usr/bin/env python3
"""Writes THIRD-PARTY-NOTICES.txt: the licences of everything built into Ransack.

Run from the project folder after changing dependencies.
"""
import json
import pathlib
import re
import subprocess

TARGET = "x86_64-unknown-linux-gnu"


def cargo(*args):
    return subprocess.run(["cargo", *args], check=True, capture_output=True, text=True).stdout


# Only what is linked in: no dev or build dependencies.
tree = cargo("tree", "--locked", "-e", "normal", "--target", TARGET, "--prefix", "none", "--format", "{p}")
linked = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
packages = json.loads(cargo("metadata", "--locked", "--format-version", "1"))["packages"]
packages = sorted(
    (p for p in packages if (p["name"], "v" + p["version"]) in linked and p["name"] != "ransack"),
    key=lambda p: (p["name"], p["version"]),
)

named = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense|ofl|ufl)", re.I)
texts = {}  # text -> the packages that carry it
without = []
for package in packages:
    root = pathlib.Path(package["manifest_path"]).parent
    label = f'{package["name"]} {package["version"]}'
    found = False
    for path in sorted(root.rglob("*")):
        # Some font licences are named after the font.
        licence = named.search(path.name) or path.name in {"Hack-Regular.txt", "egui-icons.txt"}
        if path.is_file() and licence and path.suffix not in {".rs", ".py", ".sh"}:
            text = path.read_text(errors="replace").replace("\r\n", "\n").strip()
            if text:
                texts.setdefault(text, []).append(f"{label} ({path.relative_to(root)})")
                found = True
    if not found:
        without.append(package)

MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software
and associated documentation files (the "Software"), to deal in the Software without
restriction, including without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING
BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""
rule = "=" * 78
out = [
    "Ransack includes the software and fonts below, each under its own licence.",
    "",
    *(f'{p["name"]} {p["version"]}: {p["license"]}' for p in packages),
]
if without:
    out += ["", rule, "These carry no licence file of their own. Their authors:", ""]
    out += [f'{p["name"]} {p["version"]}: {", ".join(p["authors"]) or p["repository"]}' for p in without]
    out += ["", "Where they name the MIT licence:", "", MIT]
    out += ["", "The Apache License 2.0 appears below, with other packages."]
for text, users in sorted(texts.items(), key=lambda item: item[1][0]):
    out += ["", rule, *users, rule, "", text]
# Written from the copyright files that build-appimage.sh puts in target/portable.
out += ["", rule, "", pathlib.Path("packaging/library-notices.txt").read_text().strip()]
pathlib.Path("THIRD-PARTY-NOTICES.txt").write_text("\n".join(out) + "\n")
print(f"{len(packages)} packages, {len(texts)} texts, {len(without)} without a licence file")
for p in without:
    print("  ", p["name"], p["license"])
