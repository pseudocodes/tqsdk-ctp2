"""Validate the complete release set. Run before artifacts reach the publisher."""
from email.parser import BytesParser
import hashlib
from pathlib import Path
import sys
import tarfile
from zipfile import ZipFile

from packaging.utils import canonicalize_name, parse_sdist_filename, parse_wheel_filename
from packaging.version import Version

from verify_wheels import SDK, verify


def check_metadata(raw, version):
    meta = BytesParser().parsebytes(raw)
    if canonicalize_name(meta["Name"]) != "tqsdk-ctp2" or Version(meta["Version"]) != version:
        raise ValueError("Distribution metadata does not match its filename")


def check(directory, tag=None):
    wheels = list(directory.glob("*.whl"))
    sdists = list(directory.glob("*.tar.gz"))
    if len(wheels) != 4 or len(sdists) != 1 or set(directory.iterdir()) != set(wheels + sdists):
        raise ValueError("Expected exactly four platform wheels and one source distribution")
    sdist, = sdists
    name, version = parse_sdist_filename(sdist.name)
    if name != "tqsdk-ctp2" or (tag is not None and tag != f"v{version}"):
        raise ValueError("Project name or release tag does not match the source distribution")
    targets = set()
    for path in wheels:
        project, wheel_version, _, tags = parse_wheel_filename(path.name)
        if project != name or wheel_version != version or any(
                t.interpreter != "cp39" or t.abi != "abi3" for t in tags):
            raise ValueError(f"Unexpected project, version or ABI in {path.name}")
        platforms = {t.platform for t in tags}
        if platforms in ({"manylinux_2_17_x86_64"}, {"manylinux2014_x86_64"},
                         {"manylinux2014_x86_64", "manylinux_2_17_x86_64"}):
            targets.add("linux")
        elif len(platforms) == 1:
            targets.update(platforms)
        else:
            raise ValueError(f"Unexpected wheel tags {platforms}")
        verify(path)
        with ZipFile(path) as archive:
            meta, = [n for n in archive.namelist() if n.endswith(".dist-info/METADATA")]
            check_metadata(archive.read(meta), version)
    if targets != {"linux", "win_amd64", "macosx_10_15_x86_64", "macosx_11_0_arm64"}:
        raise ValueError(f"Incomplete platform coverage: {targets}")
    expected = dict(line.split("  ", 1)[::-1] for line in (SDK / "SHA256SUMS").read_text().splitlines())
    with tarfile.open(sdist) as archive:
        prefix = sdist.name[:-7] + "/"
        check_metadata(archive.extractfile(prefix + "PKG-INFO").read(), version)
        for rel, digest in expected.items():
            with archive.extractfile(prefix + "vendor/ctp/6.7.13/" + rel) as asset:
                if hashlib.sha256(asset.read()).hexdigest() != digest:
                    raise ValueError("Source distribution contains a modified vendor library")
    print(f"Verified four wheels and the source distribution for {version}")


if __name__ == "__main__":
    check(Path(sys.argv[1]), *sys.argv[2:])
