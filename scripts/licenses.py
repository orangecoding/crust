#!/usr/bin/env python3
"""Prints the licenses of everything that ends up in the app apart from Crust itself.

Reads the packages from Cargo and their texts from the sources Cargo has downloaded. Stops with an
error if a text is missing, so that no release goes out without it. Only the one of Rust's standard
library may be missing, because Rust from Homebrew comes without it. With --release it may not.
"""

import html.parser
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# These packages come without the text of their license, so it lies in resources/licenses. The one of
# objc2 was added to its repository after the versions used here, in commit ee9a7ad. The MIT license is
# one of the choices for all of its packages.
KEPT_HERE = {"https://github.com/madsmtm/objc2": "objc2"}

LICENSE = re.compile(r"(un)?licen[sc]e|copying", re.I)
WANTED = re.compile(LICENSE.pattern + r"|copyright|notice", re.I)
LINE = "=" * 80


def run(*command):
    done = subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE, encoding="utf-8")
    return done.stdout


def read(path):
    with open(path, encoding="utf-8") as file:
        return "\n".join(line.rstrip() for line in file.read().strip("\n").splitlines())


def packages():
    """Everything the app is linked with. Tools that only build or test it are left out."""
    host = re.search(r"^host: (.*)$", run("rustc", "-vV"), re.M).group(1)
    data = json.loads(
        run("cargo", "metadata", "--format-version=1", "--locked", "--filter-platform", host)
    )
    needs = {
        node["id"]: [
            dep["pkg"]
            for dep in node["deps"]
            if any(kind["kind"] is None for kind in dep["dep_kinds"])
        ]
        for node in data["resolve"]["nodes"]
    }
    root = data["resolve"]["root"]
    found, open_ends = set(), [root]
    while open_ends:
        package = open_ends.pop()
        if package not in found:
            found.add(package)
            open_ends += needs[package]
    used = [p for p in data["packages"] if p["id"] in found - {root}]
    return sorted(used, key=lambda p: (p["name"], p["version"]))


def texts(package):
    """The names and contents of the license files of a package."""
    folder = os.path.dirname(package["manifest_path"])
    if not any(LICENSE.match(name) for name in os.listdir(folder)):
        kept = KEPT_HERE.get(package["repository"], "-")
        folder = os.path.join(ROOT, "resources", "licenses", kept)
    names = sorted(os.listdir(folder)) if os.path.isdir(folder) else []
    found = [(name, read(os.path.join(folder, name))) for name in names if WANTED.match(name)]
    # A few packages only have a file that names another one, which is not a license.
    if not any(len(text) > 500 for name, text in found if LICENSE.match(name)):
        sys.exit(
            f"{package['name']} {package['version']} ({package['license']}) comes without a license "
            f"text. Put it into resources/licenses and name its place in scripts/licenses.py."
        )
    return found


class Text(html.parser.HTMLParser):
    """Turns the page about Rust's standard library into text and prints every license once."""

    def __init__(self):
        super().__init__()
        self.lines, self.licenses, self.pre = [""], {}, None

    def handle_starttag(self, tag, _):
        if tag == "pre":
            self.pre = ""
        elif tag in ("h1", "h2", "h3", "h4", "p", "li", "summary"):
            self.lines += ["", ""] if tag.startswith("h") else [""]

    def handle_endtag(self, tag):
        if tag == "pre" and self.pre is not None:
            text = self.pre.strip("\n")
            number = self.licenses.setdefault(text, len(self.licenses) + 1)
            self.lines += [f"See text {number} at the end.", ""]
            self.pre = None

    def handle_data(self, data):
        if self.pre is not None:
            self.pre += data
        else:
            self.lines[-1] += re.sub(r"\s+", " ", data)


def standard_library():
    path = os.path.join(run("rustc", "--print", "sysroot").strip(), "share/doc/rust")
    path = os.path.join(path, "COPYRIGHT-library.html")
    if not os.path.exists(path):
        missing = f"The license of Rust's standard library is missing, expected it in {path}."
        if "--release" in sys.argv[1:]:
            sys.exit(f"{missing} Rust from rustup has it.")
        print(f"{missing} Fine for this Mac, but do not pass the app on.", file=sys.stderr)
        return "This app was built with a Rust that comes without the text of its license."
    page = Text()
    page.feed(re.sub(r"(?s)<(head|style|script)\b.*?</\1>", "", read(path)))
    page.close()
    body = re.sub(r"\n{3,}", "\n\n", "\n".join(line.strip() for line in page.lines)).strip()
    if len(page.licenses) < 2:
        sys.exit(f"Found no license texts in {path}, its format must have changed.")
    ends = [f"{'-' * 80}\nText {n}\n\n{text}" for text, n in page.licenses.items()]
    return "\n\n".join([body] + ends)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    used = packages()
    owners = {}
    for package in used:
        for name, text in texts(package):
            owners.setdefault(text, []).append(f"{package['name']} {package['version']} ({name})")

    print("Crust contains the work of many other people. These are their licenses.\n")
    print(f"First come {len(used)} Rust packages, then the standard library of Rust.\n")
    for package in used:
        print(f"{package['name']} {package['version']}: {package['license']}")
        print(f"    {package['repository'] or package['homepage'] or ''}".rstrip())
    for text, names in owners.items():
        print(f"\n{LINE}\n" + "\n".join(names) + f"\n{LINE}\n\n{text}")
    print(f"\n{LINE}\nThe standard library of Rust\n{LINE}\n\n{standard_library()}")


main()
