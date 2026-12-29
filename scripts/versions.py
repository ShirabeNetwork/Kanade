"""Check that the version is the same everywhere, and that the notes fit it.

docs/releasing.md says what has to change with a release.
"""

from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent.parent
VERSION = r"\d+\.\d+\.\d+(?:-[0-9A-Za-z]+(?:\.\d+)?)?"
# What names a version of kanade that somebody is supposed to install.
INSTALL = re.compile(
    r"(?:libkanade-|kanade-maven-|kanade-android:|ffi/go@v|Kanade --version |shirabe-kanade@="
    r"|shirabe-kanade = \{ version = \"=|exact: \"|exact(?: version)? `|--branch v|^version=)"
    rf"({VERSION})", re.M)

manifest = (ROOT / "Cargo.toml").read_text("utf-8")
version = re.search(r'^version = "(.*)"$', manifest, re.M)[1]
wrong = [f"Cargo.toml: {name} is {found}" for name, found in
         re.findall(r'^(kanade-\w+) = .*version = "=(.*?)"', manifest, re.M) if found != version]

seen = 0
for pattern in ["README*.md", "crates/*/README.md", "docs/integration/*.md", "skills/kanade/**/*.md"]:
    for path in sorted(ROOT.glob(pattern)):
        for match in INSTALL.finditer(path.read_text("utf-8")):
            seen += 1
            if match[1] != version:
                wrong.append(f"{path.relative_to(ROOT)}: {match[0]!r}")

notes = (ROOT / ".github/release-notes.md").read_text("utf-8")
if not notes.startswith(f"## Kanade {version}\n"):
    wrong.append(".github/release-notes.md is not about this version")
if not re.search(r"^### (Breaking changes|Compatibility)$", notes, re.M):
    wrong.append(".github/release-notes.md says neither what breaks nor what is compatible")

assert seen > 20, seen
if wrong:
    raise SystemExit(f"The version is {version}. See docs/releasing.md.\n" + "\n".join(wrong))
print(f"{version} in {seen} places, and in the notes")
