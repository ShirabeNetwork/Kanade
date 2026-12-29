"""Fetch the libcronet that kanade is tested with.

    python3 scripts/libcronet.py <system>-<processor> [directory]

Unpacks it into the directory, libcronet/ if none is given, with its headers
and licences. Systems and processors are the keys of SHA256.
"""

import hashlib
import io
import pathlib
import sys
import tarfile
import urllib.request

RELEASE = "https://github.com/ShirabeNetwork/Kanade-Cronet/releases/download/v154.0.8037.49-3"
CHROMIUM = "154.0.8037.49"
SHA256 = {
    "android-arm": "07b788de02b0239ccca8f63ea301377b3b8807f48da3a80978ca0ab118cce5a0",
    "android-arm64": "a3035b9103236f4070ed87d0b6d4d148938d69aa4d64578726b5f9674eca12f5",
    "android-x64": "69e433ea30616d8946a7b8e39b7ad2e51ffe25fdc7d01e5955510560f00e47bd",
    "ios-arm64": "2e4041be311efe3f27ce41c18a9273ecc4b194c92fbc0b9ff20bfac358f090b6",
    "ios-arm64-simulator": "5fa2908d0e1ab0687ebeb7cbded59ffaf4192be9d00412f253b3c260021c8693",
    "ios-x64-simulator": "f5e486993d5e71b7d7ec447a3dba18669436ea91c5cafd95d19bf283d6c19c5b",
    "linux-arm64": "a5efed3758c4dece0a626081bdd8b434b93d267676d3855ff499a55c6579374d",
    "linux-x64": "679b197c2eca30e31128ce5a300764605be8dd72789bebd59ab0b86f4b7091d4",
    "macos-arm64": "6285b3de6d5e7ce103e16921317cf8cd44c87ec596953963c48807e6853c8b6e",
    "macos-x64": "42df01c77e39d6e1ccd8bc4eeee4b83298455a8d4e344caa1a74cdc5b7bafede",
    "windows-x64": "512699c9c681aa4d453f4aceb495c254d77f93eeff13d8c6171ee63cb51dae37",
}


def main(target, directory="libcronet"):
    name = f"libcronet-{CHROMIUM}-{target}"
    with urllib.request.urlopen(f"{RELEASE}/{name}.tar.gz", timeout=60) as response:
        archive = response.read()
    digest = hashlib.sha256(archive).hexdigest()
    if digest != SHA256[target]:
        sys.exit(f"{name}: expected {SHA256[target]}, got {digest}")
    with tarfile.open(fileobj=io.BytesIO(archive)) as files:
        for member in files.getmembers():
            member.name = member.name.removeprefix(name).lstrip("/") or "."
            files.extract(member, pathlib.Path(directory), filter="data")


if len(sys.argv) < 2 or sys.argv[1] not in SHA256:
    sys.exit(__doc__)
main(*sys.argv[1:])
