"""Build local wheels with maturin. Cross builds select headers for the target ABI."""
import argparse
import json
import os
from pathlib import Path
import platform
import subprocess
import sys


PLATFORMS = {
    "aarch64-apple-darwin": ("darwin", "v6.7.13_MacOS_20260529"),
    "x86_64-apple-darwin": ("darwin", "v6.7.13_MacOS_20260529"),
    "x86_64-unknown-linux-gnu": ("linux", "v6.7.13_20260225_api_traderapi_se_linux64"),
    "x86_64-pc-windows-msvc": ("win32", "v6.7.13_20260225_winApi"),
}


def main():
    root = Path(__file__).resolve().parents[1]
    env = os.environ.copy()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=PLATFORMS)
    args, extra = parser.parse_known_args()
    target = args.target
    if target is None and sys.platform == "darwin":
        target = {"arm64": "aarch64-apple-darwin", "x86_64": "x86_64-apple-darwin"}[platform.machine()]
    if target and PLATFORMS[target][0] != sys.platform:
        info = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version=1", "--locked"],
                                                  cwd=root))
        manifest = next(p["manifest_path"] for p in info["packages"] if p["name"] == "ctp2rs")
        env["CTP_API_INCLUDE_DIR"] = str(Path(manifest).parent / "api/ctp/v6.7.13" / PLATFORMS[target][1])
    # Rust diagnostics can otherwise retain absolute paths in stripped native libraries.
    flags = (env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
             if env.get("CARGO_ENCODED_RUSTFLAGS") else env.get("RUSTFLAGS", "").split())
    paths = [(Path.home(), "/build/home"),
             (Path(env.get("CARGO_HOME", Path.home() / ".cargo")).resolve(), "/build/cargo"),
             (root, "/build/src")]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(
        flags + [f"--remap-path-prefix={path}={name}" for path, name in paths])
    command = ["maturin", "build", "--release", "--locked", "--out", "dist"]
    if target:
        command.extend(["--target", target])
    subprocess.run(command + extra, cwd=root, env=env, check=True)


if __name__ == "__main__":
    main()
