"""Inject ENOSPC on a separate recordings filesystem and verify recovery."""
import json
import os
from pathlib import Path
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "target/debug/appbox"
TOKEN = secrets.token_hex(24)
MOUNT = shutil.which("mount")
UMOUNT = shutil.which("umount")

if os.environ.get("APPBOX_ENOSPC_NAMESPACE") != "1":
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to isolate the ENOSPC mount test")
    namespace_env = dict(os.environ, APPBOX_ENOSPC_NAMESPACE="1")
    raise SystemExit(subprocess.run([
        unshare, "--user", "--map-root-user", "--mount", sys.executable, __file__,
    ], env=namespace_env).returncode)


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def request(base, path, body=None, method="GET"):
    payload = json.dumps(body).encode() if body is not None else None
    req = Request(base + "/api/" + path, payload, method=method, headers={
        "Authorization": "Bearer " + TOKEN,
        "Content-Type": "application/json",
    })
    try:
        with urlopen(req, timeout=40) as response:
            data = response.read()
            if response.headers.get_content_type() == "application/json":
                return json.loads(data)
            return data
    except HTTPError as error:
        raise AssertionError((path, error.code, error.read())) from error


def fill_recording_volume(directory):
    path = Path(directory) / ".disk-pressure"
    written = 0
    chunk = b"x" * (1024 * 1024)
    with path.open("wb", buffering=0) as output:
        while True:
            try:
                output.write(chunk)
                written += len(chunk)
            except OSError as error:
                if error.errno != 28:
                    raise
                output.flush()
                os.fsync(output.fileno())
                print(json.dumps({"injected_errno": error.errno, "bytes": written}), flush=True)
                return


if __name__ == "__main__" and len(os.sys.argv) == 3 and os.sys.argv[1] == "--fill":
    fill_recording_volume(os.sys.argv[2])
    raise SystemExit(0)

if not MOUNT or not UMOUNT:
    raise SystemExit("mount and umount are required")

with tempfile.TemporaryDirectory(prefix="appbox-enospc-") as temporary:
    mount_root = Path(temporary) / "state"
    mount_root.mkdir()
    subprocess.run([MOUNT, "-t", "tmpfs", "-o", "size=2g", "tmpfs", str(mount_root)], check=True)
    recordings = mount_root / "appbox" / "recordings"
    recordings.mkdir(parents=True)
    subprocess.run([MOUNT, "-t", "tmpfs", "-o", "size=64m", "tmpfs", str(recordings)], check=True)

    server = None
    filler = None
    env = dict(os.environ, XDG_STATE_HOME=str(mount_root), APPBOX_OWNER_TOKEN=TOKEN)
    real_chrome = shutil.which("google-chrome")
    if not real_chrome:
        raise SystemExit("google-chrome is required")
    wrapper_dir = Path(temporary) / "bin"
    wrapper_dir.mkdir()
    chrome_wrapper = wrapper_dir / "google-chrome"
    chrome_wrapper.write_text(
        "#!/bin/sh\nexec " + shlex.quote(str(Path(real_chrome).resolve())) + " --no-sandbox \"$@\"\n"
    )
    chrome_wrapper.chmod(0o700)
    env["PATH"] = str(wrapper_dir) + os.pathsep + env.get("PATH", "")
    try:
        stale = recordings / "expired-fixture"
        stale.mkdir()
        (stale / ".lock").touch()
        stale_payload = stale / "old.mp4"
        stale_payload.write_bytes(b"stale recording")
        old_time = time.time() - 3 * 24 * 60 * 60
        os.utime(stale_payload, (old_time, old_time))
        os.utime(stale, (old_time, old_time))
        cleanup = subprocess.run([CLI, "clean", "--apply"], env=env, capture_output=True, text=True, check=True)
        assert not stale.exists(), cleanup.stdout
        assert "Removed" in cleanup.stdout, cleanup.stdout

        (recordings / "mount-accounting.bin").write_bytes(b"m" * (1024 * 1024))
        summary = subprocess.check_output([CLI, "storage"], env=env, text=True)
        recording_line = next(line for line in summary.splitlines() if line.startswith("Recordings:"))
        recording_bytes = int(recording_line.split()[1])
        assert recording_bytes >= 1024 * 1024, summary
        (recordings / "mount-accounting.bin").unlink()

        stale_under_pressure = recordings / "expired-under-pressure"
        stale_under_pressure.mkdir()
        (stale_under_pressure / ".lock").touch()
        (stale_under_pressure / "old.mp4").write_bytes(b"stale")
        os.utime(stale_under_pressure / "old.mp4", (old_time, old_time))
        os.utime(stale_under_pressure, (old_time, old_time))

        server = subprocess.Popen(
            [CLI, "serve", "127.0.0.1:0"], env=env,
            stdout=subprocess.PIPE, text=True,
        )
        line = server.stdout.readline()
        while line and not line.startswith("AppBox http://"):
            line = server.stdout.readline()
        base = line.split()[1].rstrip("/")
        # Space pressure can develop between periodic cleanup runs.
        stale_admission = recordings / "expired-before-admission"
        stale_admission.mkdir()
        (stale_admission / ".lock").touch()
        with (stale_admission / "old.mp4").open("wb") as video:
            os.posix_fallocate(video.fileno(), 0, 60 * 1024 * 1024)
        os.utime(stale_admission / "old.mp4", (old_time, old_time))
        os.utime(stale_admission / ".lock", (old_time, old_time))
        os.utime(stale_admission, (old_time, old_time))
        session = request(base, "start", {
            "project": "disk-full",
            "target": str(ROOT / "examples/counter"),
        }, "POST")["id"]
        assert not stale_admission.exists()
        request(base, session + "/record", {}, "POST")

        # Wait until the encoder has published a complete segment, then
        # exhaust the independent recordings mount during the next segment.
        session_recording_dir = recordings / session
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and not list(session_recording_dir.glob("*.mp4")):
            time.sleep(0.1)
        assert list(session_recording_dir.glob("*.mp4")), list(session_recording_dir.iterdir())
        filler = subprocess.Popen(
            [os.environ.get("PYTHON", "python3"), __file__, "--fill", str(recordings)],
            env=env, stdout=subprocess.PIPE, text=True,
        )
        fill_result = json.loads(filler.stdout.readline())
        assert fill_result["injected_errno"] == 28, fill_result
        filler.wait(timeout=5)
        full_storage = request(base, "storage")
        assert full_storage["recordings_total"] == 64 * 1024 * 1024, full_storage
        assert full_storage["recordings_available"] < full_storage["recordings_total"] // 10, full_storage
        request(base, "clean", {}, "POST")
        assert not stale_under_pressure.exists()
        assert request(base, "clean") == []
        assert request(base, "health")["ok"] is True

        deadline = time.monotonic() + 20
        current = None
        while time.monotonic() < deadline:
            current = next(item for item in request(base, "sessions") if item["id"] == session)
            if current["recording_error"]:
                break
            time.sleep(0.2)
        assert current and current["recording_error"], current
        assert "recordings filesystem free-space floor reached" in current["recording_error"], current

        request(base, session + "/stop", {}, "POST")
        artifacts = request(base, "artifacts")
        report_name = next(item["name"] for item in artifacts if item["name"] == session + "-report.json")
        report = request(base, "artifacts/" + quote(report_name))
        assert report["ended"], report
        assert report["recording_error"] == current["recording_error"], report
        videos = [item for item in artifacts if item["name"].endswith(".mp4") and item["name"].startswith(session)]
        assert videos, artifacts
        ffprobe = shutil.which("ffprobe")
        assert ffprobe, "ffprobe must be on PATH"
        for index, video in enumerate(videos):
            path = Path(temporary) / f"segment-{index}.mp4"
            path.write_bytes(request(base, "artifacts/" + quote(video["name"])))
            subprocess.run([ffprobe, "-v", "error", str(path)], check=True)

        pressure_file = recordings / ".disk-pressure"
        pressure_file.unlink(missing_ok=True)
        assert request(base, "sessions") == []
        final_storage = subprocess.check_output([CLI, "storage"], env=env, text=True)
        assert "Sessions: 0 bytes" in final_storage, final_storage
        assert not list(recordings.rglob("*.part")), list(recordings.rglob("*.part"))
        print("Separate recordings tmpfs reached ENOSPC; complete segment and report survived")
    finally:
        if filler and filler.poll() is None:
            filler.kill()
            filler.wait()
        if server:
            if server.poll() is None:
                server.terminate()
            server.wait()
        for line in subprocess.check_output([CLI, "list"], env=env, text=True).splitlines()[1:]:
            subprocess.run([CLI, "stop", line.split()[0]], env=env, check=False)
        subprocess.run([UMOUNT, str(recordings)], check=False)
        subprocess.run([UMOUNT, str(mount_root)], check=False)

