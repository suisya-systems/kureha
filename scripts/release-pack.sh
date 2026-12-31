#!/bin/sh
# Put a finished `kureha` file into the archive that a release hands out, with the licences of what
# is built into it (kureha#458, docs/release.md, section 6).
#
#   sh scripts/release-pack.sh <kureha> <version> <system> <folder>
#
# <version> is that of the release, with no "v" (0.1.0). <system> is one of macos-arm64,
# macos-x86_64, linux-x86_64 and linux-arm64. The archive is <folder>/kureha-<version>-<system>.tar.gz
# and holds `kureha`, `LICENSE` and `THIRD-PARTY-LICENSES.txt`, and for Linux `apparmor-kureha`.
#
# The licences are read from the sources cargo built from, so it runs where the file was built, with
# the same Cargo.lock and the same Rust. It needs python3. A library with no licence text stops it:
# the library is named on stderr, the exit status is not 0, and no archive is written.
#
# What it does not show: that the file is one for <system>, or that it is sound. That is
# scripts/release-check.sh.
set -eu
LC_ALL=C
export LC_ALL
# Without it the tar of macOS adds files of its own for what macOS keeps beside a file.
COPYFILE_DISABLE=1
export COPYFILE_DISABLE

refuse() {
    echo "release-pack: $1" >&2
    exit 1
}

if [ $# -ne 4 ]; then
    echo "usage: sh scripts/release-pack.sh <kureha> <version> <system> <folder>" >&2
    exit 2
fi
kureha=$1
version=$2
system=$3
[ -f "$kureha" ] || refuse "there is no file $kureha"
[ -d "$4" ] || refuse "there is no folder $4"
folder=$(cd "$4" && pwd -P)
case $version in
[0-9]*) ;;
*) refuse "\"$version\" is no version: it begins with a digit, with no v" ;;
esac
case $version in
*[!0-9A-Za-z.-]*) refuse "\"$version\" is no version" ;;
esac
case $system in
macos-arm64) target=aarch64-apple-darwin ;;
macos-x86_64) target=x86_64-apple-darwin ;;
linux-x86_64) target=x86_64-unknown-linux-gnu ;;
linux-arm64) target=aarch64-unknown-linux-gnu ;;
*) refuse "\"$system\" is no system kureha is released for" ;;
esac

here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/kureha-release-pack.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
mkdir "$work/in"

cp "$kureha" "$work/in/kureha"
cp "$here/../LICENSE" "$work/in/LICENSE"
set -- kureha LICENSE THIRD-PARTY-LICENSES.txt
case $system in
linux-*)
    cp "$here/apparmor-kureha" "$work/in/apparmor-kureha"
    set -- "$@" apparmor-kureha
    ;;
esac

# In the project's folder, so that its Cargo.lock and its Rust are the ones asked.
(cd "$here/.." && python3 -I - "$target" "$work/in/THIRD-PARTY-LICENSES.txt") <<'PYTHON'
import html.parser
import json
import os
import re
import subprocess
import sys

target, out = sys.argv[1:]


def refuse(why):
    sys.exit("release-pack: " + why)


def said(*command):
    ran = subprocess.run(command, stdout=subprocess.PIPE)
    if ran.returncode != 0:
        refuse("`%s` failed" % " ".join(command))
    return ran.stdout.decode()


def read(path):
    with open(path, "rb") as f:
        return f.read()


# The whole name of a file that holds a licence: LICENSE, COPYING.md, or with the licences' own names
# and versions, LICENSE-APACHE-2.0.txt. A library whose licence has a name this does not know stops
# the script: read that file, and add its name here.
LICENCE = re.compile(r"((un)?licen[cs]es?|copying)"
                     r"([-_.](mit|apache|0?bsd|isc|zlib|boost|bsl|mpl|unicode|unlicense|cc0)"
                     r"([-_]?v?[0-9]+(\.[0-9]+)*([-_]clause)?)?)*"
                     r"(\.(md|txt|rst|html))?", re.I)
# What is handed out with it, by the start of the name: rather one file too many than a notice too few.
NOTICE =re.compile(r"(un)?licen[cs]e|copying|notice|copyright", re.I)


def texts(root):
    """The licences and notices in a library's folder, as (path in it, text). Also those of the
    code of others it carries in folders of its own."""
    def unread(error):
        refuse("a folder of a library cannot be read: %s" % error)

    found = []
    for folder, below, names in os.walk(root, onerror=unread):
        below.sort()
        for name in sorted(names):
            if NOTICE.match(name) and not name.endswith(".rs"):
                path = os.path.join(folder, name)
                found.append((os.path.relpath(path, root), read(path)))
    return found


# What `cargo tree` names is what is built into the file: the normal dependencies for this system,
# with the features kureha has. Where their sources are is known only to `cargo metadata`.
tree = said("cargo", "tree", "--locked", "--color", "never", "--edges", "normal", "--target", target,
            "--prefix", "none", "--no-dedupe", "--format", "{p}")
metadata = json.loads(said("cargo", "metadata", "--locked", "--color", "never", "--format-version", "1",
                           "--filter-platform", target))
packages = {}
for package in metadata["packages"]:
    packages.setdefault((package["name"], "v" + package["version"]), []).append(package)
lines = [tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()]
if not lines:
    refuse("`cargo tree` names nothing")
# The first line is kureha itself.
libraries = sorted(set(lines[1:]) - {lines[0]})

parts = []
bare = []
for key in libraries:
    if key not in packages:
        refuse("`cargo metadata` does not know the library %s %s" % key)
    for package in packages[key]:
        name = "%s %s" % (package["name"], package["version"])
        found = texts(os.path.dirname(package["manifest_path"]))
        # Its own licence stands at the top of its folder. One further down is that of other code.
        if not any(os.sep not in path and LICENCE.fullmatch(path) and text.strip() for path, text in found):
            bare.append(name)
        parts.append((name, package["license"] or "see its text", found))
if bare:
    refuse("no licence text in the source of: " + ", ".join(bare))


# Rust's own library. The compiler comes with a page of its notices and with the texts it names.
class Page(html.parser.HTMLParser):
    def __init__(self):
        super().__init__()
        self.words = []
        self.head = False

    def handle_starttag(self, tag, attrs):
        self.head = self.head or tag == "head"

    def handle_endtag(self, tag):
        self.head = self.head and tag != "head"

    def handle_data(self, data):
        if not self.head:
            self.words.append(data)


rust = os.path.join(said("rustc", "--print", "sysroot").strip(), "share", "doc", "rust")
try:
    page = Page()
    page.feed(read(os.path.join(rust, "COPYRIGHT-library.html")).decode())
    page.close()
    notices = re.sub(r"[ \t]+\n", "\n", "".join(page.words))
    notices = re.sub(r"\n{3,}", "\n\n", notices).strip() + "\n"
    # Of the files in Rust's own tree the page names the licence alone; of the libraries built into
    # Rust's it holds the text.
    own = notices.partition("The following licenses cover the in-tree source files")[2]
    own = own.partition("Out-of-tree dependencies")[0]
    named = set()
    for line in re.findall(r"^\s*License: (.+)$", own, re.M):
        named |= set(re.findall(r"[A-Za-z0-9.+-]+", line)) - {"AND", "OR", "WITH"}
    if not named:
        refuse("Rust's page of notices names no licence of Rust's own library")
    found = [("COPYRIGHT-library.html", notices.encode())]
    for name in sorted(named):
        found.append((name + ".txt", read(os.path.join(rust, "licenses", name + ".txt"))))
except OSError as error:
    refuse("no licence text of Rust's own library: %s" % error)
release = said("rustc", "--version").strip()
parts.insert(0, ("Rust's own library, of " + release, "see its text", found))

with open(out, "wb") as f:
    f.write(b"The licences of what is built into this kureha beside its own code, whose licence is in LICENSE.\n")
    for name, licence, found in parts:
        f.write(("\n%s\n%s\nLicence: %s\n" % ("=" * 80, name, licence)).encode())
        for path, text in found:
            f.write(("\n--- %s: %s\n\n" % (name, path)).encode())
            f.write(text.rstrip() + b"\n")
PYTHON

chmod 755 "$work/in/kureha"
(cd "$work/in" && chmod 644 LICENSE THIRD-PARTY-LICENSES.txt)
[ ! -f "$work/in/apparmor-kureha" ] || chmod 644 "$work/in/apparmor-kureha"
archive=kureha-$version-$system.tar.gz
tar -czf "$work/$archive" -C "$work/in" "$@"
mv "$work/$archive" "$folder/$archive"
echo "release-pack: made $folder/$archive"
