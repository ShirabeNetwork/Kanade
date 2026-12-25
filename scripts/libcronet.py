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

RELEASE = "https://github.com/ShirabeNetwork/Kanade-Cronet/releases/download/v154.0.8037.49-2"
CHROMIUM = "154.0.8037.49"
SHA256 = {
    "linux-arm64": "36d0d9a26fe43c5fdabd0e2dfbd15b9704b3f0a42cd2eb6bf34c1c074adbb652",
    "linux-x64": "a91d88109681594d68567a064e56fec0263442b07ba7747b20f461c2d6a8173e",
    "macos-arm64": "85c2099baa1b58fc26195a26a5750d9c5c39250db4a44040c7a74e4cd96fccb0",
    "macos-x64": "dc46ab62b38f7a6a8d9f3062c49d6d2ef8c2bc5703d02236e73fb907dae10bb6",
    "windows-x64": "eb2f2dac9e5f0f46f8b4fa8dfc4e1d0670b5e5fda0a02caa1a0aeab66ba545cc",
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
