"""Validate the complete release set. Run before artifacts reach the publisher."""
from email.parser import BytesParser
import hashlib
from pathlib import Path
import sys
import tarfile
from zipfile import ZipFile

from packaging.tags import parse_tag
from packaging.utils import canonicalize_name, parse_sdist_filename, parse_wheel_filename
from packaging.version import Version

from verify_wheels import SDK, verify


RELEASE_PLATFORMS = {"linux", "win_amd64", "macosx_11_0_arm64"}
PYTHON_TAGS = {f"cp3{minor}" for minor in range(10, 15)}
RELEASE_MATRIX = {(py, platform) for py in PYTHON_TAGS for platform in RELEASE_PLATFORMS}
LICENSE_FILES = ("LICENSE", "NOTICE")
ROOT = Path(__file__).resolve().parents[1]


def check_metadata(raw, version):
    meta = BytesParser().parsebytes(raw)
    if canonicalize_name(meta["Name"]) != "tqsdk-ctp2" or Version(meta["Version"]) != version:
        raise ValueError("Distribution metadata does not match its filename")
    if meta.get("Requires-Python") != ">=3.10":
        raise ValueError("Distribution must declare Python >=3.10")
    if (meta.get("License-Expression") != "Apache-2.0 AND LicenseRef-CTP-SDK"
            or not set(LICENSE_FILES).issubset(meta.get_all("License-File", []))):
        raise ValueError("Missing project license or bundled CTP notice in metadata")


def check_license_file(name, contents):
    if contents.replace(b"\r\n", b"\n") != (ROOT / name).read_bytes().replace(b"\r\n", b"\n"):
        raise ValueError(f"Distribution contains an unexpected {name}")


def check(directory, tag=None):
    wheels = list(directory.glob("*.whl"))
    sdists = list(directory.glob("*.tar.gz"))
    if len(wheels) != len(RELEASE_MATRIX) or len(sdists) != 1 or set(directory.iterdir()) != set(wheels + sdists):
        raise ValueError(f"Expected exactly {len(RELEASE_MATRIX)} CPython/platform wheels and one source distribution")
    sdist, = sdists
    name, version = parse_sdist_filename(sdist.name)
    if name != "tqsdk-ctp2" or (tag is not None and tag != f"v{version}"):
        raise ValueError("Project name or release tag does not match the source distribution")
    targets = set()
    for path in wheels:
        project, wheel_version, build_tag, tags = parse_wheel_filename(path.name)
        py_tags = {t.interpreter for t in tags}
        if (project != name or wheel_version != version or build_tag or len(py_tags) != 1
                or not py_tags <= PYTHON_TAGS or any(t.abi != t.interpreter for t in tags)):
            raise ValueError(f"Unexpected project, version or CPython ABI in {path.name}")
        py, = py_tags
        platforms = {t.platform for t in tags}
        if platforms <= {"manylinux_2_17_x86_64", "manylinux2014_x86_64"}:
            platform = "linux"
        elif len(platforms) == 1:
            platform, = platforms
        else:
            raise ValueError(f"Unexpected wheel platforms {platforms}")
        targets.add((py, platform))
        verify(path)
        with ZipFile(path) as archive:
            meta, = [n for n in archive.namelist() if n.endswith(".dist-info/METADATA")]
            check_metadata(archive.read(meta), version)
            wheel_meta = BytesParser().parsebytes(archive.read(meta.rsplit("/", 1)[0] + "/WHEEL"))
            declared_tags = {tag for raw in wheel_meta.get_all("Tag", []) for tag in parse_tag(raw)}
            if declared_tags != tags:
                raise ValueError(f"WHEEL tags disagree with the filename: {path.name}")
            for license_file in LICENSE_FILES:
                check_license_file(license_file, archive.read(meta.rsplit("/", 1)[0] + "/licenses/" + license_file))
    if targets != RELEASE_MATRIX:
        raise ValueError(f"Unexpected release matrix: missing {RELEASE_MATRIX - targets}, extra {targets - RELEASE_MATRIX}")
    expected = dict(line.split("  ", 1)[::-1] for line in (SDK / "SHA256SUMS").read_text().splitlines())
    with tarfile.open(sdist) as archive:
        prefix = sdist.name[:-7] + "/"
        check_metadata(archive.extractfile(prefix + "PKG-INFO").read(), version)
        for license_file in LICENSE_FILES:
            check_license_file(license_file, archive.extractfile(prefix + license_file).read())
        for rel, digest in expected.items():
            with archive.extractfile(prefix + "vendor/ctp/6.7.13/" + rel) as asset:
                if hashlib.sha256(asset.read()).hexdigest() != digest:
                    raise ValueError("Source distribution contains a modified vendor library")
    print(f"Verified {len(wheels)} wheels and the source distribution for {version}")


if __name__ == "__main__":
    check(Path(sys.argv[1]), *sys.argv[2:])
