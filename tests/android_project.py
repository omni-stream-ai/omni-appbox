"""Exercise configured Android acceptance with a real AVD and a signed APK."""
import argparse
import base64
import json
import os
from pathlib import Path
import secrets
import select
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
APPBOX = ROOT / "target/debug/appbox"
PACKAGE_PROJECT = "android-acceptance"


def rpc(agent, method, **params):
    request = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    print(json.dumps(request), file=agent.stdin, flush=True)
    readable, _, _ = select.select([agent.stdout], [], [], 300)
    assert readable, f"MCP timed out on {method}"
    response = json.loads(agent.stdout.readline())
    assert response.get("id") == 1, response
    return response


def tool(agent, name, **arguments):
    result = rpc(agent, "tools/call", name=f"appbox_{name}", arguments=arguments)["result"]
    assert not result.get("isError"), result
    return result["content"][0]


def android_session(state):
    platform_root = Path(state) / "appbox" / "platform"
    for path in platform_root.glob("android-*/session.json"):
        session = json.loads(path.read_text())
        if session["project"] == PACKAGE_PROJECT:
            return path.parent, session
    raise AssertionError(f"No Android session found for {PACKAGE_PROJECT}")


def assert_foreground(session, package):
    assert session["project"] == PACKAGE_PROJECT, session
    adb = [session["adb"], "-H", "127.0.0.1", "-P", str(session["adb_port"]),
           "-s", session["serial"]]
    activities = subprocess.check_output(
        [*adb, "shell", "dumpsys", "activity", "activities"], text=True, timeout=10,
    )
    assert any(
        "ResumedActivity" in line and f"{package}/" in line
        for line in activities.splitlines()
    ), activities


def run(avd, apk, package):
    with tempfile.TemporaryDirectory(prefix="appbox-android-project-") as state:
        env = dict(os.environ, XDG_STATE_HOME=state, APPBOX_MCP_RUNTIME="android",
                   APPBOX_MCP_PROJECT=PACKAGE_PROJECT)
        subprocess.run(
            [APPBOX, "project", "save-android", PACKAGE_PROJECT, "--avd", avd,
             "--apk", apk, "--package", package],
            env=env, check=True,
        )
        agent = subprocess.Popen(
            [APPBOX, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env,
        )
        try:
            specs = {
                spec["name"]: spec["inputSchema"]
                for spec in rpc(agent, "tools/list")["result"]["tools"]
            }
            assert specs["appbox_start"]["properties"] == {}
            assert "appbox_android_install" not in specs
            assert {"appbox_drag", "appbox_key", "appbox_type"} <= specs.keys()
            assert "appbox_touch" not in specs
            assert rpc(
                agent, "tools/call", name="appbox_start", arguments={"avd": avd},
            )["result"]["isError"]
            session = json.loads(tool(agent, "start")["text"])["session_id"]
            managed = Path(state) / "appbox"
            local_session_path = managed / session
            platform_session_path, platform_session = android_session(state)
            assert_foreground(platform_session, package)
            image = tool(agent, "screenshot", session_id=session)
            assert image["mimeType"] == "image/png", image["mimeType"]
            assert base64.b64decode(image["data"]).startswith(b"\x89PNG\r\n\x1a\n")
            tool(agent, "record", session_id=session)
            tool(agent, "click", session_id=session, x=120, y=300)
            tool(agent, "drag", session_id=session, x=120, y=300, to_x=120, to_y=260)
            tool(agent, "type", session_id=session, text="appbox")
            tool(agent, "key", session_id=session, key="Enter")
            time.sleep(2)
            tool(agent, "finish", session_id=session)
            recordings = list((managed / "recordings" / session).glob("*.mp4"))
            assert len(recordings) == 1, recordings
            path = recordings[0]
            subprocess.run(
                [os.environ.get("APPBOX_FFMPEG", "ffmpeg"), "-v", "error", "-xerror",
                 "-i", path, "-map", "0:v:0", "-f", "null", "-"],
                check=True, timeout=30,
            )
            tool(agent, "stop", session_id=session)
            assert not local_session_path.exists(), local_session_path
            assert not platform_session_path.exists(), platform_session_path
            assert path.is_file(), path
        finally:
            agent.stdin.close()
            try:
                assert agent.wait(timeout=70) == 0
            except subprocess.TimeoutExpired:
                agent.kill()
                agent.wait()
                raise


def run_viewer(avd, apk, package):
    with tempfile.TemporaryDirectory(prefix="appbox-android-viewer-") as state:
        project = "android-viewer"
        env = dict(
            os.environ,
            XDG_STATE_HOME=state,
            APPBOX_OWNER_TOKEN=secrets.token_hex(24),
        )
        subprocess.run(
            [APPBOX, "project", "save-android", project, "--avd", avd,
             "--apk", str(apk), "--package", package],
            env=env,
            check=True,
        )
        server = subprocess.Popen(
            [APPBOX, "serve", "127.0.0.1:0"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )
        session = None

        def api(origin, route, body=None):
            headers = {"Authorization": f"Bearer {env['APPBOX_OWNER_TOKEN']}"}
            data = None
            if body is not None:
                headers["Content-Type"] = "application/json"
                data = json.dumps(body).encode()
            request = urllib.request.Request(
                f"{origin}/api/{route}",
                data=data,
                headers=headers,
                method="POST" if body is not None else "GET",
            )
            try:
                with urllib.request.urlopen(request, timeout=360) as response:
                    return response.read(), response.headers
            except urllib.error.HTTPError as error:
                detail = error.read().decode(errors="replace")
                raise AssertionError(f"Viewer API {route} returned {error.code}: {detail}")

        try:
            readable, _, _ = select.select([server.stdout], [], [], 15)
            assert readable, "AppBox Viewer did not start"
            line = server.stdout.readline().strip()
            assert line.startswith("AppBox http://"), line
            origin = line.removeprefix("AppBox ").rstrip("/")
            configured, _ = api(origin, f"projects/{project}/acceptance")
            assert json.loads(configured)["android"] is True

            started, _ = api(origin, "start", {"project": project, "runtime": "android"})
            session = json.loads(started)["id"]
            sessions, _ = api(origin, "sessions")
            info = next(item for item in json.loads(sessions) if item["id"] == session)
            assert info["runtime"] == "android" and info["mode"] == "desktop", info
            assert info["control_available"] is True, info

            frame, headers = api(origin, f"{session}/frame")
            assert headers.get_content_type() == "image/png", headers
            assert frame.startswith(b"\x89PNG\r\n\x1a\n"), "Viewer frame is not a PNG"
            api(origin, f"{session}/claim", {})
            api(origin, f"{session}/click", {"x": 0.5, "y": 0.5})
            api(origin, f"{session}/release", {})
            api(origin, f"{session}/stop", {})
            session_path = Path(state) / "appbox" / session
            deadline = time.monotonic() + 20
            while session_path.exists() and time.monotonic() < deadline:
                time.sleep(0.1)
            assert not session_path.exists(), f"Android session remains at {session_path}"
        finally:
            if session and (Path(state) / "appbox" / session).exists():
                subprocess.run(
                    [APPBOX, "stop", session],
                    env=env,
                    check=False,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("avd")
    parser.add_argument("apk", type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument("package")
    args = parser.parse_args()
    run(args.avd, args.apk, args.package)
    run_viewer(args.avd, args.apk.resolve(), args.package)
    print("Configured Android MCP and Viewer input, playable recording, and cleanup passed")
