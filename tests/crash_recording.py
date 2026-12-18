"""Kill a recording worker and verify startup recovery keeps published video."""
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen
from urllib.error import HTTPError

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "target/debug/appbox"
TOKEN = secrets.token_hex(24)


def api(base, path, method="GET", body=None):
    data = json.dumps(body).encode() if body is not None else None
    request = Request(base + "/api/" + path, data, method=method, headers={
        "Authorization": "Bearer " + TOKEN,
        "Content-Type": "application/json",
    })
    try:
        with urlopen(request, timeout=40) as response:
            payload = response.read()
            return json.loads(payload) if response.headers.get_content_type() == "application/json" else payload
    except HTTPError as error:
        raise AssertionError((path, error.code, error.read())) from error


def worker_pid(project):
    marker = f"worker\0{project}\0".encode()
    for command_line in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            args = command_line.read_bytes()
        except OSError:
            continue
        if marker in args:
            return int(command_line.parent.name)
    raise AssertionError("worker not found")


with tempfile.TemporaryDirectory(prefix="appbox-crash-recording-") as temporary:
    temporary = Path(temporary)
    state = temporary / "state"
    env = dict(os.environ, XDG_STATE_HOME=str(state), APPBOX_OWNER_TOKEN=TOKEN)
    server = subprocess.Popen([CLI, "serve", "127.0.0.1:0"], env=env, stdout=subprocess.PIPE, text=True)
    replacement = None
    try:
        line = server.stdout.readline()
        while line and not line.startswith("AppBox http://"):
            line = server.stdout.readline()
        base = line.split()[1].rstrip("/")
        session = api(base, "start", "POST", {
            "project": "crash-recording",
            "target": str(ROOT / "examples/counter"),
        })["id"]
        api(base, session + "/record", "POST", {})
        recording_dir = state / "appbox" / "recordings" / session
        deadline = time.monotonic() + 35
        while time.monotonic() < deadline and not list(recording_dir.glob("*.mp4")):
            time.sleep(0.2)
        published = list(recording_dir.glob("*.mp4"))
        assert published, list(recording_dir.iterdir())
        assert list(recording_dir.glob("*.part")), list(recording_dir.iterdir())
        assert (recording_dir / ".metadata-reserve").stat().st_blocks > 0

        os.kill(worker_pid("crash-recording"), signal.SIGKILL)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline and (state / "appbox" / session).exists():
            time.sleep(0.1)

        server.terminate()
        server.wait()
        replacement = subprocess.Popen(
            [CLI, "serve", "127.0.0.1:0"], env=env,
            stdout=subprocess.PIPE, text=True,
        )
        line = replacement.stdout.readline()
        while line and not line.startswith("AppBox http://"):
            line = replacement.stdout.readline()
        replacement_base = line.split()[1].rstrip("/")
        assert not list(recording_dir.glob("*.part")), list(recording_dir.iterdir())
        assert list(recording_dir.glob("*.mp4")), list(recording_dir.iterdir())
        assert not (recording_dir / ".metadata-reserve").exists()
        assert api(replacement_base, "health")["ok"] is True
        assert api(replacement_base, "clean") == []
        print("Killed recording worker and recovered published evidence on restart")
    finally:
        if server.poll() is None:
            server.terminate()
        server.wait()
        if replacement and replacement.poll() is None:
            replacement.terminate()
        if replacement:
            replacement.wait()
