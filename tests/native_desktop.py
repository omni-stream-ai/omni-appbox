"""Exercise a real native application, recording, and an independent experience."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import secrets
import signal
import struct
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

CLI = Path(__file__).resolve().parents[1] / "target/debug/appbox"
TOKEN = secrets.token_hex(24)


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def wait_for(probe):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if value := probe():
            return value
        time.sleep(.1)
    raise AssertionError("desktop condition did not become ready")


def api(path, body=None, token=TOKEN, status=200):
    request = Request(base + "/api/" + path,
                      data=None if body is None else json.dumps(body).encode(),
                      headers={"Authorization": "Bearer " + token,
                               "Content-Type": "application/json"})
    try:
        with urlopen(request, timeout=45) as response:
            assert response.status == status, (path, response.status, status)
            if response.headers.get_content_type() == "application/json":
                return json.load(response)
            return response.read()
    except HTTPError as error:
        assert error.code == status, (path, error.code, error.read())


def mcp_call(process, request_id, name, arguments=None):
    request = {"jsonrpc": "2.0", "id": request_id, "method": "tools/call",
               "params": {"name": "appbox_" + name, "arguments": arguments or {}}}
    process.stdin.write(json.dumps(request) + "\n")
    process.stdin.flush()
    response = json.loads(process.stdout.readline())
    assert response["id"] == request_id, response
    if "result" not in response:
        raise AssertionError(response)
    assert not response["result"].get("isError"), response
    return response["result"]


def process_stopped(pid):
    try:
        stat = (Path("/proc") / str(pid) / "stat").read_text()
    except FileNotFoundError:
        return True
    return stat.rsplit(")", 1)[1].split()[0] == "Z"


def worker_pid(project):
    for cmdline in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            args = cmdline.read_bytes().split(b"\0")
        except OSError:
            continue
        if args[1:3] == [b"worker", project.encode()]:
            return int(cmdline.parent.name)
    raise AssertionError(f"AppBox worker for {project} was not found")


with tempfile.TemporaryDirectory() as tmp, ExitStack() as cleanup:
    temporary = Path(tmp)
    # A separate authenticated X display stands in for the user's desktop.
    host_number = next(number for number in range(380, 500)
                       if not Path(f"/tmp/.X11-unix/X{number}").exists()
                       and not Path(f"/tmp/.X{number}-lock").exists())
    host_display = f":{host_number}"
    host_auth = temporary / "host-xauthority"
    host_auth.touch(mode=0o600)
    subprocess.run(["xauth", "-f", host_auth, "add", host_display, ".", secrets.token_hex(16)],
                   check=True)
    host = subprocess.Popen(["Xvfb", host_display, "-screen", "0", "640x480x24",
                             "-nolisten", "tcp", "-auth", host_auth],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    cleanup.callback(stop, host)
    wait_for(Path(f"/tmp/.X11-unix/X{host_number}").exists)
    host_env = dict(os.environ, DISPLAY=host_display, XAUTHORITY=str(host_auth))
    host_app = subprocess.Popen(["xterm", "-fa", "monospace", "-T", "AppBox Host Sentinel"], env=host_env)
    cleanup.callback(stop, host_app)

    def host_xdo(*args, check=True):
        return subprocess.run(["xdotool", *args], env=host_env, capture_output=True,
                              check=check, text=True)

    host_window = wait_for(lambda: host_xdo("search", "--onlyvisible", "--name",
                                          "AppBox Host Sentinel", check=False).stdout.strip())
    host_xdo("windowfocus", host_window)
    host_xdo("mousemove", "42", "73")
    host_pointer = host_xdo("getmouselocation", "--shell").stdout

    app = temporary / "app"
    app.mkdir()
    program = app / "input_fixture.py"
    program.write_text("""
import json
import os
from pathlib import Path
import sys

suffix = os.environ["DISPLAY"].removeprefix(":")
Path(f"app-{suffix}.json").write_text(json.dumps({"pid": os.getpid(), "home": os.environ["HOME"]}))
print("AppBox native terminal is ready", flush=True)
with Path(f"input-{suffix}.txt").open("w", buffering=1) as events:
    for line in sys.stdin:
        events.write(line)
        print("Received:", line.rstrip(), flush=True)
""")
    state = temporary / "state"
    env = dict(host_env, APPBOX_OWNER_TOKEN=TOKEN, XDG_STATE_HOME=str(state))
    argv = ["xterm", "-fa", "monospace", "-fs", "10", "-geometry", "38x12+15+15", "-T", "AppBox Native",
            "-e", sys.executable, str(program)]
    subprocess.run([CLI, "project", "save-native", "native-fixture",
                    "--run-dir", app, "--run-json", json.dumps(argv)], env=env, check=True)
    mcp_env = dict(env, APPBOX_MCP_PROJECT="native-fixture", APPBOX_MCP_RUNTIME="native")
    mcp = subprocess.Popen([CLI, "mcp"], env=mcp_env, stdin=subprocess.PIPE,
                           stdout=subprocess.PIPE, text=True)
    cleanup.callback(stop, mcp)
    mcp.stdin.write(json.dumps({
        "jsonrpc": "2.0", "id": 0, "method": "tools/list", "params": {},
    }) + "\n")
    mcp.stdin.flush()
    native_tools = json.loads(mcp.stdout.readline())["result"]["tools"]
    tool_names = {tool["name"] for tool in native_tools}
    assert not tool_names.intersection({
        "appbox_check", "appbox_wait_text",
        "appbox_console", "appbox_accessibility",
    })
    start_schema = next(tool for tool in native_tools if tool["name"] == "appbox_start")
    assert start_schema["inputSchema"]["properties"]["mode"]["default"] == "desktop"
    mcp_started = mcp_call(mcp, 1, "start")
    mcp_id = json.loads(mcp_started["content"][0]["text"])["session_id"]
    mcp_info = json.loads(mcp_call(mcp, 2, "info", {"session_id": mcp_id})["content"][0]["text"])
    assert mcp_info["runtime"] == "native"
    assert mcp_call(mcp, 3, "screenshot", {"session_id": mcp_id})["content"][0]["mimeType"] == "image/png"
    mcp_call(mcp, 4, "click", {"session_id": mcp_id, "x": 80, "y": 80})
    assert "appbox_drag" in tool_names
    mcp_call(mcp, 44, "drag", {
        "session_id": mcp_id, "x": 30, "y": 40, "to_x": 80, "to_y": 40,
    })
    mcp_call(mcp, 41, "touch", {"session_id": mcp_id, "x": .2, "y": .2, "phase": "touchStart"})
    mcp_call(mcp, 42, "touch", {"session_id": mcp_id, "x": .25, "y": .25, "phase": "touchMove"})
    mcp_call(mcp, 43, "touch", {"session_id": mcp_id, "x": .25, "y": .25, "phase": "touchEnd"})
    mcp_call(mcp, 5, "type", {"session_id": mcp_id, "text": "MCP native input"})
    mcp_call(mcp, 6, "key", {"session_id": mcp_id, "key": "Enter"})
    mcp_input = app / f"input-{mcp_info['display'].removeprefix(':')}.txt"
    try:
        wait_for(lambda: mcp_input.exists() and "MCP native input" in mcp_input.read_text())
    except AssertionError as error:
        logs = mcp_call(mcp, 8, "logs", {"session_id": mcp_id})
        raise AssertionError(
            f"{error}; info={mcp_info}; marker={mcp_input.exists() and mcp_input.read_text()}; logs={logs}"
        ) from error
    mcp_call(mcp, 7, "stop", {"session_id": mcp_id})
    assert not (state / "appbox" / mcp_id).exists()
    mcp.stdin.close()
    mcp.wait(timeout=5)
    server = subprocess.Popen([CLI, "serve", "127.0.0.1:0"], env=env,
                              stdout=subprocess.PIPE, text=True)
    cleanup.callback(stop, server)
    line = next(line for line in server.stdout if line.startswith("AppBox http://"))
    base = line.split()[1].rstrip("/")
    assert "native-desktop" in api("me")["capabilities"]
    assert api("projects/native-fixture/acceptance")["native"] is True
    assert not api("projects/missing/acceptance").get("native")
    payload = {"project": "native-fixture", "runtime": "native", "viewport": "mobile",
               "managed_lease_seconds": 60}
    api("start", {**payload, "target": "https://example.test"}, status=400)
    session = api("start", payload)["id"]
    session_ids = [session]

    def session_info(session_id):
        return next(item for item in api("sessions") if item["id"] == session_id)

    def inspect_app(session_id):
        wait_for(lambda: api(session_id + "/health").get("ready"))
        info = session_info(session_id)
        assert info["mode"] == "desktop" and info["runtime"] == "native"
        assert info["managed_lease_seconds"] == 60
        display = info["display"]
        assert display != host_display
        suffix = display.removeprefix(":")
        marker = app / f"app-{suffix}.json"
        wait_for(marker.exists)
        return json.loads(marker.read_text()), app / f"input-{suffix}.txt"

    try:
        source, source_input = inspect_app(session)
        before = api(session + "/frame")
        assert before.startswith(b"\x89PNG")
        assert struct.unpack(">II", before[16:24]) == (390, 844)
        api(session + "/record", {})
        api(session + "/automation", {"action": "click", "x": .38, "y": .12})
        api(session + "/automation", {"action": "type", "text": "native automation"})
        api(session + "/automation", {"action": "key", "key": "Enter"})
        wait_for(lambda: source_input.exists() and "native automation" in source_input.read_text())
        assert api(session + "/frame") != before
        api(session + "/snapshot", {})

        experience = api(session + "/takeover", {})["id"]
        session_ids.append(experience)
        separate, separate_input = inspect_app(experience)
        assert separate["home"] != source["home"]
        assert session_info(experience)["display"] != session_info(session)["display"]
        viewer = api(experience + "/share", {"role": "viewer"})["token"]
        api(experience + "/claim", {}, viewer, status=403)
        controller = api(experience + "/share", {"role": "controller"})["token"]
        api(experience + "/claim", {}, controller)
        api(experience + "/touch", {"phase": "touchStart", "x": .38, "y": .12}, controller)
        api(experience + "/release", {}, controller)
        api(experience + "/touch", {"phase": "touchEnd", "x": .38, "y": .12}, controller, status=400)
        api(experience + "/claim", {}, controller)
        api(experience + "/touch", {"phase": "touchEnd", "x": .38, "y": .12}, controller)
        api(experience + "/click", {"x": .38, "y": .12}, controller)
        api(experience + "/type", {"text": "remote native input"}, controller)
        api(experience + "/key", {"key": "Enter"}, controller)
        wait_for(lambda: separate_input.exists() and "remote native input" in separate_input.read_text())
        assert source_input.read_text().strip() == "native automation"
        assert host_xdo("getwindowfocus").stdout.strip() == host_window
        assert host_xdo("getmouselocation", "--shell").stdout == host_pointer
    finally:
        for session_id in reversed(session_ids):
            api(session_id + "/stop", {})
            assert api(session_id + "/presence") == {"present": False}

    assert api("sessions") == []
    assert not Path(source["home"]).exists()
    assert not Path(separate["home"]).exists()
    for process in (source, separate):
        assert process_stopped(process["pid"])
    evidence = api(f"project-evidence/native-fixture/{session}")
    assert evidence["report"]["ended"]
    assert any(item["name"].endswith(".png") for item in evidence["artifacts"])
    video = next(item["name"] for item in evidence["artifacts"] if item["name"].endswith(".mp4"))
    recording = temporary / "capture.mp4"
    recording.write_bytes(api(f"project-evidence/native-fixture/{session}/artifacts/{video}"))
    subprocess.run([os.environ.get("APPBOX_FFMPEG", "ffmpeg"), "-v", "error", "-xerror",
                    "-i", recording, "-frames:v", "1", "-f", "null", "-"], check=True)

    crashed = api("start", payload)["id"]
    crashed_app, _ = inspect_app(crashed)
    display_number = session_info(crashed)["display"].removeprefix(":")
    display_socket = Path("/tmp/.X11-unix") / f"X{display_number}"
    crashed_dir = state / "appbox" / crashed
    crashed_evidence = state / "appbox" / "recordings" / crashed
    assert display_socket.exists()
    assert (crashed_evidence / ".metadata-reserve").exists()
    os.kill(worker_pid("native-fixture"), signal.SIGKILL)
    wait_for(lambda: process_stopped(crashed_app["pid"]) and not display_socket.exists())
    stop(server)
    replacement = subprocess.Popen([CLI, "serve", "127.0.0.1:0"], env=env,
                                   stdout=subprocess.PIPE, text=True)
    cleanup.callback(stop, replacement)
    line = next(line for line in replacement.stdout if line.startswith("AppBox http://"))
    base = line.split()[1].rstrip("/")
    assert api("sessions") == []
    assert not crashed_dir.exists()
    assert not Path(crashed_app["home"]).exists()
    assert not (crashed_evidence / ".metadata-reserve").exists()

print("Native application, separate remote experience, recording, and crash cleanup passed")
