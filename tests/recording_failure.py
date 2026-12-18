"""Verify a failed encoder is reported without preventing browser cleanup."""
import json
import os
from pathlib import Path
import secrets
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


def request(base, path, body=None, expected=200):
    data = json.dumps(body).encode() if body is not None else None
    req = Request(base + "/api/" + path, data, headers={
        "Authorization": "Bearer " + TOKEN,
        "Content-Type": "application/json",
    })
    try:
        with urlopen(req, timeout=40) as response:
            assert response.status == expected, (path, response.status)
            content_type = response.headers.get_content_type()
            payload = response.read()
            return json.loads(payload) if content_type == "application/json" else payload
    except HTTPError as error:
        payload = error.read()
        assert error.code == expected, (path, error.code, payload)
        return json.loads(payload) if error.headers.get_content_type() == "application/json" else payload


with tempfile.TemporaryDirectory() as temporary:
    temporary = Path(temporary)
    encoder_delay = temporary / "encoder-delay"
    encoder_delay.write_text("2")
    encoder = temporary / "encoder-fails"
    encoder.write_text(
        f"#!{sys.executable}\n"
        "import select, sys, time\n"
        f"deadline = time.monotonic() + float(open({str(encoder_delay)!r}).read())\n"
        "while time.monotonic() < deadline:\n"
        "    ready, _, _ = select.select([sys.stdin.buffer], [], [], 0.05)\n"
        "    if ready:\n"
        "        sys.stdin.buffer.read1(65536)\n"
        "print('simulated encoder failure', file=sys.stderr)\n"
        "sys.exit(1)\n"
    )
    encoder.chmod(0o700)
    env = dict(os.environ, APPBOX_OWNER_TOKEN=TOKEN,
               APPBOX_FFMPEG=str(encoder), XDG_STATE_HOME=str(temporary / "state"))
    server = subprocess.Popen(
        [CLI, "serve", "127.0.0.1:0"], env=env,
        stdout=subprocess.PIPE, text=True,
    )
    try:
        line = server.stdout.readline()
        while line and not line.startswith("AppBox http://"):
            line = server.stdout.readline()
        base = line.split()[1].rstrip("/")
        for project, delay, record_status in [
            ("encoder-during-run", "2", 200),
            ("encoder-at-start", "0", 400),
        ]:
            encoder_delay.write_text(delay)
            session = request(base, "start", {
                "project": project,
                "target": str(ROOT / "examples/counter"),
            })["id"]
            request(base, session + "/record", {}, expected=record_status)
            for _ in range(40):
                current = next(item for item in request(base, "sessions") if item["id"] == session)
                if current["recording_error"]:
                    break
                time.sleep(0.2)
            assert not current["recording"]
            assert "simulated encoder failure" in current["recording_error"]

            request(base, session + "/stop", {})
            artifacts = request(base, "artifacts")
            report_name = next(item["name"] for item in artifacts
                               if item["name"] == session + "-report.json")
            report = request(base, "artifacts/" + quote(report_name))
            assert report["ended"]
            assert "simulated encoder failure" in report["recording_error"]
        assert not request(base, "sessions")
        print("Encoder failures at startup and during recording were reported and closed")
    finally:
        for line in subprocess.check_output([CLI, "list"], env=env, text=True).splitlines()[1:]:
            subprocess.run([CLI, "stop", line.split()[0]], env=env, check=False)
        server.terminate()
        server.wait()
