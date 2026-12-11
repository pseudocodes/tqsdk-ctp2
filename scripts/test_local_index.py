"""Upload dist to a disposable loopback index and reinstall in the specified test venvs."""
import argparse
import hashlib
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import URLError
from urllib.request import urlopen


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", action="append", required=True, metavar="TEST_VENV_PYTHON")
    interpreters = [Path(p).absolute() for p in parser.parse_args().python]
    root = Path(__file__).resolve().parents[1]
    artifacts = sorted((root / "dist").glob("tqsdk_ctp2-*.whl"))
    if not artifacts:
        parser.error("build a wheel in dist first")
    artifacts.extend(sorted((root / "dist").glob("tqsdk_ctp2-*.tar.gz")))
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PIP_", "TWINE_"))}
    env.update(PIP_CONFIG_FILE=os.devnull, PIP_DISABLE_PIP_VERSION_CHECK="1",
               NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")
    for py in interpreters:
        subprocess.run([py, "-I", "-c",
                        "import sys; sys.exit(0 if sys.prefix != sys.base_prefix else 'test venv required')"],
                       check=True)
    with tempfile.TemporaryDirectory() as temp:
        directory = Path(temp)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{port}"
        process = subprocess.Popen([sys.executable, "-m", "pypiserver", "run", "-i", "127.0.0.1",
                                    "-p", str(port), "-a", ".", "-P", ".", "--disable-fallback",
                                    "--health-endpoint", "/health", str(directory)], env=env)
        try:
            for _ in range(100):
                if process.poll() is not None:
                    raise RuntimeError("local index stopped during startup")
                try:
                    with urlopen(url + "/health", timeout=1):
                        break
                except URLError:
                    time.sleep(0.1)
            else:
                raise RuntimeError("local index failed to start")
            subprocess.run([sys.executable, "-m", "twine", "upload", "--repository-url", url,
                            "--config-file", os.devnull, "-u", "local", "-p", "local",
                            "--non-interactive", "--disable-progress-bar", *artifacts], env=env, check=True)
            for src in artifacts:
                copy = directory / src.name
                if hashlib.sha256(src.read_bytes()).digest() != hashlib.sha256(copy.read_bytes()).digest():
                    raise RuntimeError(f"Uploaded file differs: {src.name}")
            for py in interpreters:
                subprocess.run([sys.executable, "-m", "pip", "--python", py, "install", "--no-deps",
                                "--force-reinstall", "--no-cache-dir", "--only-binary=:all:", "--pre",
                                "--index-url", url + "/simple/", "tqsdk-ctp2"], cwd=temp, env=env, check=True)
                subprocess.run([py, "-I", root / "scripts/check_wheel.py"], cwd=temp, env=env, check=True)
        finally:
            process.terminate()
            process.wait(timeout=10)


if __name__ == "__main__":
    main()
