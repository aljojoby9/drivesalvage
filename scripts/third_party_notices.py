#!/usr/bin/env python3
"""Writes THIRD-PARTY-NOTICES.txt: the licences of everything built into DriveSalvage.

Run it after changing a dependency. `--check` only reports whether the file is up to date.
"""

import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "THIRD-PARTY-NOTICES.txt"
TARGETS = ["x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-apple-darwin"]
# Fonts come with a text file named after them.
LICENCE_FILE = re.compile(r"licen[sc]e|copying|copyright|notice|(^|/)fonts/.*\.txt$", re.I)
# A licence outside this list needs a person to read it first.
ACCEPTED = {
    "0BSD", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "BSL-1.0", "ISC", "MIT", "OFL-1.1",
    "Ubuntu-font-1.0", "Unicode-3.0", "Unlicense", "Zlib",
}
MIT = """MIT License

Copyright (c) {holder}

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
RUST_AUTHORS = """The Rust Project Developers
Copyright (c) 2003-2019 University of Illinois at Urbana-Champaign
Copyright (c) 2014 Alex Crichton
Copyright (c) 2015 Andrew Gallant
Copyright (c) 2016 Amanieu d'Antras
Copyright (c) 2019 The Crossbeam Project Developers"""
# AccessKit's packages say they contain this code but leave its licence out.
CHROMIUM = """Copyright 2015-2021 The Chromium Authors. All rights reserved.
Copyright 2013 The Flutter Authors. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Google Inc. nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""
INTRO = """DriveSalvage contains the open-source software listed below. Thank you to everyone who
wrote it. Each licence is printed once, under the names of the parts it applies to.
"""


def cargo(*args):
    result = subprocess.run(["cargo", *args, "--locked"], cwd=ROOT, stdout=subprocess.PIPE, check=True)
    return result.stdout.decode("utf-8")


def shipped_packages():
    """Third-party crates that end up in the programs; build tools and macros do not."""
    shipped = set()
    for target in TARGETS:
        tree = cargo("tree", "--workspace", "--edges", "normal,no-proc-macro", "--target", target,
                     "--prefix", "none", "--format", "{p}")
        shipped |= {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
    packages = json.loads(cargo("metadata", "--format-version", "1"))["packages"]
    chosen = [p for p in packages if p["source"] and (p["name"], "v" + p["version"]) in shipped]
    return sorted(chosen, key=lambda p: (p["name"], p["version"]))


def tidy(text):
    lines = [line.rstrip() for line in text.replace("\f", "\n").splitlines()]
    return re.sub(r"\n{3,}", "\n\n", "\n".join(lines)).strip()


def licence_texts(package):
    folder = Path(package["manifest_path"]).parent
    # Sorted as text, because Windows and Linux order paths differently.
    names = sorted(f.relative_to(folder).as_posix() for f in folder.rglob("*") if f.is_file())
    return [
        tidy((folder / name).read_text(encoding="utf-8", errors="replace"))
        for name in names
        if LICENCE_FILE.search(name) and not name.endswith(".rs") and "tests" not in name.split("/")
        # Only ever offered as an alternative to a licence that is accepted below.
        and "GPL" not in name
    ]


def accepted(expression):
    plain = re.sub(r"[()]", " ", expression.replace("/", " OR ").replace(" WITH LLVM-exception", ""))
    return all(
        any(choice.strip() in ACCEPTED for choice in required.split(" OR "))
        for required in plain.split(" AND ")
    )


def main():
    packages = shipped_packages()
    texts = {p["id"]: licence_texts(p) for p in packages}
    standard = {}
    for name, start in [("Apache-2.0", "Apache License"), ("BSL-1.0", "Boost Software License")]:
        standard[name] = min((t for ts in texts.values() for t in ts if t.startswith(start)), key=len)

    found_parts = [
        ("The Rust standard library", "MIT OR Apache-2.0", "https://www.rust-lang.org",
         [MIT.format(holder=RUST_AUTHORS)]),
        ("Parts of Chromium and Flutter in accesskit", "BSD-3-Clause", "https://www.chromium.org",
         [CHROMIUM]),
    ]
    for p in packages:
        if not p["license"] or not accepted(p["license"]):
            sys.exit(f"{p['name']} {p['version']}: read its licence first: {p['license']}")
        found = texts[p["id"]]
        if not found:
            if "MIT" in p["license"]:
                people = [re.sub(r"\s*<.*?>", "", a) for a in p["authors"]]
                found = [MIT.format(holder=", ".join(people) or f"the {p['name']} contributors")]
            else:
                found = [standard[p["license"]]]
        link = p["repository"] or p["homepage"] or f"https://crates.io/crates/{p['name']}"
        found_parts.append((f"{p['name']} {p['version']}", p["license"], link, found))

    parts = defaultdict(list)
    wording = {}
    for name, licence, link, found in found_parts:
        for text in found:
            key = re.sub(r"\W+", "", text).lower()
            wording.setdefault(key, text)
            label = f"{name} ({licence})\n    {link}"
            if label not in parts[key]:
                parts[key].append(label)

    rule = "=" * 88
    sections = [INTRO]
    for key, labels in sorted(parts.items(), key=lambda item: item[1][0].lower()):
        sections.append("\n".join([rule, *labels, "-" * 88, "", wording[key], ""]))
    output = "\n".join(sections)

    if "--check" in sys.argv[1:]:
        if not OUTPUT.exists() or OUTPUT.read_text(encoding="utf-8") != output:
            sys.exit(f"{OUTPUT.name} is out of date: run python {Path(__file__).name}")
        print(f"{OUTPUT.name} is up to date")
        return
    OUTPUT.write_text(output, encoding="utf-8", newline="\n")
    print(f"{len(found_parts)} parts, {len(parts)} licence texts, {len(output) // 1024} KB")


if __name__ == "__main__":
    main()
