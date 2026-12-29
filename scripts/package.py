"""Pack a program or the library for a release.

    python3 scripts/package.py <program> <rust target> <system>-<processor>
    python3 scripts/package.py libkanade <rust target> <system>-<processor>

Takes the program from target/<rust target>/release and writes
dist/<program>-<version>-<system>-<processor>, as a directory and packed.
Whatever is linked into the program comes with its licence. libcronet is not:
it has archives of its own. The library comes with the one in libcronet/.
"""

import json
import pathlib
import re
import shutil
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
LIBRARY = {"macos": "libcronet.dylib", "ios": "libcronet.dylib", "windows": "libcronet.dll"}
# What Cargo calls the packages of the programs that have another name there.
PACKAGE = {"kanade-client": "shirabe-kanade", "libkanade": "kanade-ffi"}
LICENCE_FILE = re.compile(r"(un)?licen[cs]e|copying|copyright|notice", re.I)


def run(*command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True).stdout


def linked(metadata, program):
    """The packages that end up in the program, without tests and build scripts."""
    packages = {p["id"]: p for p in metadata["packages"]}
    dependencies = {n["id"]: n["deps"] for n in metadata["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] == program]
    seen = set()
    while todo:
        package = todo.pop()
        if package not in seen:
            seen.add(package)
            todo += [
                d["pkg"] for d in dependencies[package]
                if any(kind["kind"] is None for kind in d["dep_kinds"])
            ]
    return sorted((packages[i] for i in seen), key=lambda p: (p["name"], p["version"]))


def licences(packages):
    """One text with the licence files of all packages, equal ones only once."""
    texts = {}
    for package in packages:
        if package["source"] is None:  # kanade's own
            continue
        name = f"{package['name']} {package['version']}"
        directory = pathlib.Path(package["manifest_path"]).parent
        files = sorted(f for f in directory.iterdir() if f.is_file() and LICENCE_FILE.match(f.name))
        if not files:
            sys.exit(f"no licence text for {name}")
        for file in files:
            texts.setdefault(file.read_text("utf-8", "replace").strip(), []).append(name)
    line = "=" * 78
    return "This program contains the following Rust packages.\n" + "".join(
        f"\n{line}\n{', '.join(names)}\n{line}\n\n{text}\n" for text, names in texts.items()
    )


def add_program(out, program, built, system):
    executable = program + ".exe" * (system == "windows")
    shutil.copy(built / executable, out)
    config = program.removeprefix("kanade-") + ".toml"
    example = (ROOT / "examples" / config).read_text("utf-8")
    if system in LIBRARY:
        example = example.replace("libcronet.so", LIBRARY[system])
    (out / config).write_text(example, "utf-8")
    if program == "kanade-server":
        for file in ("envoy-front.yaml", "envoy-front-tcp.yaml"):
            shutil.copy(ROOT / "examples" / file, out)
        skill = ROOT / "skills" / "kanade"
        shutil.copy(skill / "references" / "dual-envoy.md", out)
        shutil.copy(skill / "scripts" / "verify-deployment.py", out)


def add_library(out, built, system):
    for directory in ("include", "lib", "example"):
        (out / directory).mkdir()
    shutil.copy(ROOT / "ffi" / "c" / "include" / "kanade.h", out / "include")
    shutil.copy(ROOT / "ffi" / "c" / "examples" / "example.c", out / "example")
    shutil.copy(ROOT / "ffi" / "README.md", out)
    if system == "windows":
        shutil.copy(built / "kanade.dll", out / "lib")
        # The other half of it, for the linker.
        shutil.copy(built / "kanade.dll.lib", out / "lib" / "kanade.lib")
    else:
        suffix = "dylib" if system in ("macos", "ios") else "so"
        shutil.copy(built / f"libkanade.{suffix}", out / "lib")
    shutil.copy(ROOT / "libcronet" / LIBRARY.get(system, "libcronet.so"), out / "lib")
    shutil.copy(ROOT / "libcronet" / "LICENSES.txt", out / "licenses" / "libcronet.txt")


def main(program, triple, target):
    metadata = json.loads(run(
        "cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", triple,
    ))
    package = PACKAGE.get(program, program)
    packages = linked(metadata, package)
    version = next(p["version"] for p in packages if p["name"] == package)
    name = f"{program}-{version}-{target}"
    out = ROOT / "dist" / name
    shutil.rmtree(out, ignore_errors=True)
    shutil.copytree(ROOT / "licenses", out / "licenses")
    for file in ("LICENSE", "COPYING", "NOTICE"):
        shutil.copy(ROOT / file, out)
    (out / "licenses" / "rust-packages.txt").write_text(licences(packages), "utf-8")
    sysroot = pathlib.Path(run("rustc", "--print", "sysroot").decode().strip())
    shutil.copy(
        sysroot / "share" / "doc" / "rust" / "COPYRIGHT-library.html",
        out / "licenses" / "rust-standard-library.html",
    )

    system = target.partition("-")[0]
    built = ROOT / "target" / triple / "release"
    if program == "libkanade":
        add_library(out, built, system)
    else:
        add_program(out, program, built, system)
    form = "zip" if system == "windows" else "gztar"
    print(shutil.make_archive(str(out), form, out.parent, name))


if len(sys.argv) != 4:
    sys.exit(__doc__)
main(*sys.argv[1:])
