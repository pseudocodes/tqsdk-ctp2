"""Check the original release files before signing and publishing a recovery."""
import argparse
import hashlib
import json
import re
import subprocess
import sys
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import urlopen


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def release_plan(directory, tag, release):
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError("Expected a stable version tag")
    if release["tag_name"] != tag or release["draft"] or not release["published_at"]:
        raise ValueError("Expected the original published GitHub Release")
    files = {p.name: p for p in directory.iterdir()}
    assets = release["assets"]
    if len(assets) != len(files) or {a["name"] for a in assets} != files.keys() or not files:
        raise ValueError("Release assets differ from the verified CI artifact")
    result = []
    for asset in sorted(assets, key=lambda a: a["name"]):
        name = asset["name"]
        if not re.fullmatch(r"tqsdk_ctp2-[0-9A-Za-z_.-]+(?:\.whl|\.tar\.gz)", name):
            raise ValueError("Unexpected distribution filename")
        path = files[name]
        digest = sha256(path)
        if asset["digest"] != "sha256:" + digest or asset["state"] != "uploaded" or asset["size"] != path.stat().st_size:
            raise ValueError(f"Release asset does not match CI: {name}")
        result.append({"name": name, "sha256": digest})
    return result


def sign(path, digest, attempts=8):
    if sha256(path) != digest:
        raise ValueError(f"Hash mismatch before signing {path.name}")
    attestation = path.with_name(path.name + ".publish.attestation")
    for attempt in range(1, attempts + 1):
        run = subprocess.run([sys.executable, "-m", "pypi_attestations", "sign", str(path)],
                             capture_output=True, text=True)
        if run.returncode == 0:
            if not attestation.is_file() or sha256(path) != digest:
                raise ValueError("Signed distribution or attestation missing or changed")
            return
        # Do not print a third-party traceback from a job that holds an OIDC identity.
        log = run.stdout + run.stderr
        transient = re.search(r"\b(429|500|502|503|504)\b|timed?\s*out|connection reset", log, re.I)
        if not transient or attempt == attempts:
            raise RuntimeError(f"Signing {path.name} failed (attempt {attempt}, "
                               f"{transient.group(0) if transient else 'non-transient error'})")
        print(f"Signing {path.name} failed temporarily on attempt {attempt}, retrying", flush=True)
        time.sleep(min(10 * attempt, 60))


def remote_files(tag):
    try:
        with urlopen(f"https://pypi.org/pypi/tqsdk-ctp2/{tag[1:]}/json", timeout=30) as response:
            return {u["filename"]: u["digests"]["sha256"] for u in json.load(response)["urls"]}
    except HTTPError as err:
        if err.code == 404:
            return {}
        raise


def pending_files(expected, remote):
    if any(expected.get(name) != digest for name, digest in remote.items()):
        raise ValueError("Existing PyPI files conflict with the release manifest")
    return sorted(expected.keys() - remote.keys())


def upload(directory, tag, plan):
    expected = {item["name"]: item["sha256"] for item in plan}
    if not expected or len(expected) != len(plan):
        raise ValueError("Empty or duplicate release manifest")
    # Check every distribution and attestation before publishing the first file.
    attestations = {n: directory / (n + ".publish.attestation") for n in expected}
    if {p.name for p in directory.iterdir()} != set(expected) | {p.name for p in attestations.values()}:
        raise ValueError("Distributions and attestations must match the complete manifest")
    for name, digest in expected.items():
        if sha256(directory / name) != digest:
            raise ValueError(f"Hash mismatch before upload: {name}")
    pending = pending_files(expected, remote_files(tag))
    if pending:
        args = [str(path) for n in pending for path in (directory / n, attestations[n])]
        subprocess.run([sys.executable, "-m", "twine", "upload", "--non-interactive", "--attestations",
                        "--repository-url", "https://upload.pypi.org/legacy/", *args], check=True)
    for _ in range(12):
        if not pending_files(expected, remote_files(tag)):
            print(f"Verified all {len(plan)} SHA-256 digests on PyPI", flush=True)
            return
        time.sleep(5)
    raise RuntimeError("PyPI does not yet list the complete release")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    p = commands.add_parser("plan")
    p.add_argument("directory", type=Path)
    p.add_argument("tag")
    p = commands.add_parser("sign")
    p.add_argument("path", type=Path)
    p.add_argument("digest")
    p = commands.add_parser("upload")
    p.add_argument("directory", type=Path)
    p.add_argument("tag")
    args = parser.parse_args()
    if args.mode == "plan":
        print(json.dumps(release_plan(args.directory, args.tag, json.load(sys.stdin)), separators=(",", ":")))
    elif args.mode == "sign":
        sign(args.path, args.digest)
    else:
        upload(args.directory, args.tag, json.load(sys.stdin))
