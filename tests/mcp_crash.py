"""Verify an MCP-owned browser finalizes recording and exits after MCP SIGKILL."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "target/debug/appbox"


def send(process, request_id, name, **arguments):
    request = {
        "jsonrpc": "2.0",
        "id": request_id,
        "method": "tools/call",
        "params": {"name": "appbox_" + name, "arguments": arguments},
    }
    print(json.dumps(request), file=process.stdin, flush=True)


def call(process, request_id, name, **arguments):
    send(process, request_id, name, **arguments)
    response = json.loads(process.stdout.readline())
    assert response["id"] == request_id, response
    assert not response["result"].get("isError"), response
    return json.loads(response["result"]["content"][0]["text"])


def wait_until(predicate):
    deadline = time.monotonic() + 20
    while not predicate():
        assert time.monotonic() < deadline, "timed out waiting for MCP session cleanup"
        time.sleep(0.1)


with tempfile.TemporaryDirectory(prefix="appbox-mcp-crash-") as temporary:
    state = Path(temporary) / "appbox"
    env = dict(
        os.environ,
        XDG_STATE_HOME=temporary,
        APPBOX_MCP_PROJECT="crash-fixture",
        APPBOX_MCP_TARGET=str(ROOT / "examples/counter"),
    )
    with subprocess.Popen(
        [CLI, "mcp"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as agent:
        session = None
        try:
            session = call(agent, 1, "start")["session_id"]
            call(agent, 2, "record", session_id=session)
            call(agent, 3, "click", session_id=session, x=100, y=80)
            assert call(agent, 4, "check", session_id=session, text="Clicks: 1")["found"]

            agent.kill()
            agent.wait(timeout=5)
            wait_until(lambda: not (state / session).exists())

            evidence = state / "recordings" / session
            report = json.loads((evidence / (session + "-report.json")).read_text())
            assert report["ended"] >= report["started"], report
            assert report["stop_reason"] == "mcp_owner_exited", report
            assert not report["recording_error"], report
            assert report["checks"][0]["found"], report
            assert not list(evidence.glob("*.part"))
            assert not (evidence / ".metadata-reserve").exists()
            [recording] = evidence.glob("*.mp4")
            subprocess.run(
                [os.environ.get("APPBOX_FFMPEG", "ffmpeg"), "-v", "error", "-xerror",
                 "-i", recording, "-frames:v", "1", "-f", "null", "-"],
                check=True,
                timeout=10,
            )
        finally:
            if session is not None and (state / session / "ipc").exists():
                subprocess.run([CLI, "stop", session], env=env, check=False, timeout=20)
            if agent.poll() is None:
                agent.stdin.close()
                agent.wait(timeout=20)

    # Kill MCP while the configured command is alive but the web service is unready.
    marker = Path(temporary) / "pid"
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    command = [
        sys.executable, "-c",
        "import os, pathlib, sys, time;"
        "pathlib.Path(sys.argv[1]).write_text(str(os.getpid()));"
        "time.sleep(90)",
        str(marker),
    ]
    subprocess.run(
        [CLI, "project", "save", "crash-fixture", f"http://127.0.0.1:{port}/",
         "--run-dir", temporary, "--run-json", json.dumps(command)],
        env=env, check=True,
    )
    del env["APPBOX_MCP_TARGET"]
    with subprocess.Popen([CLI, "mcp"], env=env, stdin=subprocess.PIPE, text=True) as agent:
        try:
            send(agent, 1, "start")
            wait_until(lambda: marker.exists() and marker.stat().st_size > 0)
            [starting_worker] = state.glob("local-*")
            pid = int(marker.read_text())
            agent.kill()
            agent.wait(timeout=5)
            wait_until(lambda: not starting_worker.exists())
            try:
                status = Path(f"/proc/{pid}/stat").read_text()
            except FileNotFoundError:
                pass
            else:
                assert status.rsplit(") ", 1)[1].startswith("Z "), pid
        finally:
            if agent.poll() is None:
                agent.kill()
                agent.wait(timeout=5)

print("MCP SIGKILL reclaimed both recording and starting project workers")
