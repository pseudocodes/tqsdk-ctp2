"""Compare each wheel's vendor files against the checksums of its target platform."""
import hashlib
from pathlib import Path
import sys
from zipfile import ZipFile


ROOT = Path(__file__).resolve().parents[1]
SDK = ROOT / "vendor" / "ctp" / "6.7.13"
PREFIX = "tqsdk_ctp2/_vendor/6.7.13/"


def verify(wheel):
    tag = wheel.stem.rsplit("-", 1)[1]
    if tag.startswith("macosx_") and tag.endswith(("_x86_64", "_arm64", "_universal2")):
        platform = "macos-universal"
    elif tag == "win_amd64":
        platform = "windows-x86_64"
    elif tag.startswith(("linux_", "manylinux")) and tag.endswith("_x86_64"):
        platform = "linux-x86_64"
    else:
        raise ValueError(f"Unexpected platform tag {tag}")
    expected = {}
    for line in (SDK / "SHA256SUMS").read_text().splitlines():
        digest, path = line.split("  ", 1)
        folder, relative = path.split("/", 1)
        if folder == platform:
            expected[PREFIX + relative] = digest
    with ZipFile(wheel) as archive:
        names = archive.namelist()
        if len(set(names)) != len(names):
            raise ValueError("Duplicate wheel entries")
        actual = {name: hashlib.sha256(archive.read(name)).hexdigest()
                  for name in names if name.startswith("tqsdk_ctp2/_vendor/") and not name.endswith("/")}
        if not expected or actual != expected:
            raise ValueError(f"{wheel.name} has missing, extra or modified CTP files")
        private = [str(p).encode() for p in (ROOT, Path.home()) if p.parent != p]
        for name in names:
            data = archive.read(name)
            if any(s in data for s in private):
                raise ValueError(f"Build machine path in {name}")
    print(f"{wheel.name}: verified {len(expected)} vendor files")


if __name__ == "__main__":
    files = [Path(p) for p in sys.argv[1:]] or sorted((ROOT / "dist").glob("*.whl"))
    if not files:
        raise SystemExit("No wheels to check")
    for wheel in files:
        verify(wheel)
