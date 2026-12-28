"""Make the NuGet package from what scripts/library.sh made.

    python3 scripts/nuget.py <version> <directory>

Takes every dist/libkanade-*/ there is that .NET has a name for.
"""

import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
# What .NET calls the systems.
NAMES = {
    "linux-x64": "linux-x64",
    "linux-arm64": "linux-arm64",
    "macos-arm64": "osx-arm64",
    "macos-x64": "osx-x64",
    "windows-x64": "win-x64",
    "android-arm64": "android-arm64",
    "android-arm": "android-arm",
    "android-x64": "android-x64",
}


def main(version, directory):
    with tempfile.TemporaryDirectory() as work:
        natives = pathlib.Path(work)
        for target, name in NAMES.items():
            sdk = ROOT / "dist" / f"libkanade-{version}-{target}"
            if not sdk.is_dir():
                print(f"without {target}")
                continue
            out = natives / "runtimes" / name / "native"
            out.mkdir(parents=True)
            for library in (sdk / "lib").iterdir():
                # Only a linker needs that one.
                if library.suffix != ".lib":
                    shutil.copy(library, out)
            shutil.copytree(sdk / "licenses", natives / "licenses" / name)
        subprocess.run(
            ["dotnet", "pack", "ffi/csharp/Kanade", "-c", "Release", "-o", str(pathlib.Path(directory).resolve()),
             f"-p:Version={version}", f"-p:Natives={natives}"],
            cwd=ROOT, check=True,
        )


if len(sys.argv) != 3:
    sys.exit(__doc__)
main(*sys.argv[1:])
