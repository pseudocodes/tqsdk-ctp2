from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
from subprocess import CompletedProcess
from unittest.mock import patch
import pytest


spec = spec_from_file_location("recover_release", Path(__file__).resolve().parents[1] / "scripts/recover_release.py")
r = module_from_spec(spec)
spec.loader.exec_module(r)


def fixture_file(tmp_path):
    file = tmp_path / "tqsdk_ctp2-0.1.1.tar.gz"
    file.write_bytes(b"original")
    digest = r.sha256(file)
    release = {"tag_name": "v0.1.1", "published_at": "2026-12-11", "draft": False,
               "assets": [{"name": file.name, "size": 8, "state": "uploaded", "digest": "sha256:" + digest}]}
    return file, digest, release


def test_plan_requires_exact_assets(tmp_path):
    file, digest, release = fixture_file(tmp_path)
    assert r.release_plan(tmp_path, "v0.1.1", release) == [{"name": file.name, "sha256": digest}]
    with pytest.raises(ValueError):
        r.release_plan(tmp_path, "v0.1.2", release)
    release["assets"] *= 2
    with pytest.raises(ValueError):
        r.release_plan(tmp_path, "v0.1.1", release)
    release["assets"].pop()
    file.write_bytes(b"modified")
    with pytest.raises(ValueError):
        r.release_plan(tmp_path, "v0.1.1", release)


def test_transient_signing_retries_single_file(tmp_path):
    file, digest, _ = fixture_file(tmp_path)
    def success(args, **kwargs):
        assert args[-1] == str(file)
        Path(str(file) + ".publish.attestation").write_text("{}")
        return CompletedProcess(args, 0, "", "")
    call = 0
    def run(args, **kwargs):
        nonlocal call
        call += 1
        if call == 1:
            return CompletedProcess(args, 1, "", "Rekor: 500 Server Error")
        return success(args, **kwargs)
    with patch.object(r.subprocess, "run", side_effect=run), patch.object(r.time, "sleep"):
        r.sign(file, digest)
    assert call == 2


def test_signing_rejects_invalid_digest_and_permanent_failure(tmp_path):
    file, digest, _ = fixture_file(tmp_path)
    with patch.object(r.subprocess, "run", return_value=CompletedProcess([], 1, "", "invalid identity")) as run:
        with pytest.raises(ValueError):
            r.sign(file, "0"*64)
        run.assert_not_called()
        with pytest.raises(RuntimeError, match="non-transient"):
            r.sign(file, digest)
        assert run.call_count == 1


def test_partial_pypi_release_requires_matching_hashes():
    assert r.pending_files({"a": "1", "b": "2"}, {"b": "2"}) == ["a"]
    for remote in ({"a": "3"}, {"extra": "2"}):
        with pytest.raises(ValueError):
            r.pending_files({"a": "1"}, remote)


def test_upload_blocks_missing_attestation(tmp_path):
    file, digest, _ = fixture_file(tmp_path)
    with patch.object(r.subprocess, "run") as run:
        with pytest.raises(ValueError):
            r.upload(tmp_path, "v0.1.1", [{"name": file.name, "sha256": digest}])
        run.assert_not_called()


def test_upload_only_missing_and_validate_public_hashes(tmp_path):
    file, digest, _ = fixture_file(tmp_path)
    signature = Path(str(file)+".publish.attestation")
    signature.write_text("{}")
    plan = [{"name": file.name, "sha256": digest}]
    with patch.object(r, "remote_files", side_effect=[{}, {file.name: digest}]), patch.object(r.subprocess, "run") as run:
        r.upload(tmp_path, "v0.1.1", plan)
        args = run.call_args.args[0]
        assert "--attestations" in args and args[-2:] == [str(file), str(signature)]
    with patch.object(r, "remote_files", return_value={file.name: digest}), patch.object(r.subprocess, "run") as run:
        r.upload(tmp_path, "v0.1.1", plan)
        run.assert_not_called()
