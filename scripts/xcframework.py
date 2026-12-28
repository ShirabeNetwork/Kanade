"""Make an .xcframework of dynamic libraries, and a zip of it.

    python3 scripts/xcframework.py <name> <identifier> <version> <headers>
        <directory> [--macos <library>...] [--ios <library>...]
        [--simulator <library>...]

The libraries of a platform are for one processor each. Needs macOS with
Xcode. The same libraries always give the same zip, which a Swift package
names by its checksum.
"""

import argparse
import pathlib
import plistlib
import shutil
import stat
import subprocess
import zipfile

PLATFORMS = {
    "macos": {"CFBundleSupportedPlatforms": ["MacOSX"], "LSMinimumSystemVersion": "13.0"},
    "ios": {"CFBundleSupportedPlatforms": ["iPhoneOS"], "MinimumOSVersion": "15.0"},
    "simulator": {"CFBundleSupportedPlatforms": ["iPhoneSimulator"], "MinimumOSVersion": "15.0"},
}


def run(*command):
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout


def framework(options, platform, libraries, out):
    """Write <name>.framework into the directory. Returns the path of its library there."""
    name = options.name
    top = out / f"{name}.framework"
    # Only macOS has versions, and wants them.
    content = top / "Versions" / "A" if platform == "macos" else top
    resources = content / "Resources" if platform == "macos" else content
    resources.mkdir(parents=True)
    run("lipo", "-create", *libraries, "-output", str(content / name))
    inside = content.relative_to(out) / name
    run("install_name_tool", "-id", f"@rpath/{inside}", str(content / name))
    shutil.copytree(options.headers, content / "Headers")
    (content / "Modules").mkdir()
    headers = sorted(h.name for h in options.headers.glob("*.h"))
    (content / "Modules" / "module.modulemap").write_text(
        f"framework module {name} {{\n"
        + "".join(f'    header "{header}"\n' for header in headers)
        + "    export *\n}\n"
    )
    number = options.version.partition("-")[0]
    with open(resources / "Info.plist", "wb") as file:
        plistlib.dump({
            "CFBundleDevelopmentRegion": "en",
            "CFBundleExecutable": name,
            "CFBundleIdentifier": options.identifier,
            "CFBundleInfoDictionaryVersion": "6.0",
            "CFBundleName": name,
            "CFBundlePackageType": "FMWK",
            # Three numbers at most.
            "CFBundleShortVersionString": ".".join(number.split(".")[:3]),
            "CFBundleVersion": ".".join(number.split(".")[-3:]),
            **PLATFORMS[platform],
        }, file)
    if platform == "macos":
        (top / "Versions" / "Current").symlink_to("A")
        for link in (name, "Headers", "Modules", "Resources"):
            (top / link).symlink_to(pathlib.Path("Versions") / "Current" / link)
    # An app signs it again. Without any, its own programs cannot load it.
    run("codesign", "--force", "--sign", "-", "--timestamp=none", str(top))
    return inside


def pack(directory, archive):
    """The same content gives the same bytes."""
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as file:
        for path in sorted(directory.rglob("*")):
            info = zipfile.ZipInfo(str(path.relative_to(directory.parent)), (1980, 1, 1, 0, 0, 0))
            info.create_system = 3
            if path.is_symlink():
                info.external_attr = (stat.S_IFLNK | 0o755) << 16
                file.writestr(info, str(path.readlink()))
            elif path.is_file():
                info.compress_type = zipfile.ZIP_DEFLATED
                mode = 0o755 if path.stat().st_mode & 0o100 else 0o644
                info.external_attr = (stat.S_IFREG | mode) << 16
                file.writestr(info, path.read_bytes())


def main(options):
    out = options.directory / f"{options.name}.xcframework"
    shutil.rmtree(out, ignore_errors=True)
    available = []
    for platform in PLATFORMS:
        libraries = getattr(options, platform)
        if not libraries:
            continue
        processors = sorted(processor for l in libraries for processor in run("lipo", "-archs", l).split())
        identifier = ("macos-" if platform == "macos" else "ios-") + "_".join(processors)
        identifier += "-simulator" * (platform == "simulator")
        inside = framework(options, platform, libraries, out / identifier)
        available.append({
            "BinaryPath": str(inside),
            "LibraryIdentifier": identifier,
            "LibraryPath": f"{options.name}.framework",
            "SupportedArchitectures": processors,
            "SupportedPlatform": "macos" if platform == "macos" else "ios",
            **({"SupportedPlatformVariant": "simulator"} if platform == "simulator" else {}),
        })
    with open(out / "Info.plist", "wb") as file:
        plistlib.dump({
            "AvailableLibraries": available,
            "CFBundlePackageType": "XFWK",
            "XCFrameworkFormatVersion": "1.0",
        }, file)
    archive = options.directory / f"{options.name}.xcframework.zip"
    pack(out, archive)
    print(archive)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("name")
    parser.add_argument("identifier")
    parser.add_argument("version")
    parser.add_argument("headers", type=pathlib.Path)
    parser.add_argument("directory", type=pathlib.Path)
    for platform in PLATFORMS:
        parser.add_argument(f"--{platform}", nargs="+", default=[])
    main(parser.parse_args())
