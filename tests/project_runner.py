"""Exercise saved project startup through CLI and the owner API."""
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "target/debug/appbox"
TOKEN = secrets.token_hex(24)


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def save_project(env, name, directory, port, argv=None):
    target = f"http://127.0.0.1:{port}/"
    if argv is None:
        argv = [
            os.environ.get("PYTHON", "python3"), "-c",
            "import subprocess,sys,time; "
            "subprocess.Popen([sys.executable,'-m','http.server',sys.argv[1],"
            "'--bind','127.0.0.1','--directory',sys.argv[2]]); time.sleep(3600)",
            str(port), str(directory),
        ]
    subprocess.run([
        CLI, "project", "save", name, target,
        "--run-dir", str(directory), "--run-json", json.dumps(argv),
    ], env=env, check=True)


def api(base, path, method="GET", body=None, token=TOKEN):
    data = json.dumps(body).encode() if body is not None else None
    request = Request(base + path, data, method=method, headers={
        "Authorization": "Bearer " + token,
        "Content-Type": "application/json",
    })
    with urlopen(request, timeout=40) as response:
        payload = response.read()
        return json.loads(payload) if response.headers.get_content_type() == "application/json" else payload


def assert_api_status(base, path, status, body=None, token=TOKEN, method="POST"):
    try:
        api(base, path, method, body, token)
    except HTTPError as error:
        assert error.code == status, error
    else:
        raise AssertionError(f"{path} unexpectedly succeeded")


def mcp_call(process, request_id, name, arguments=None):
    request = {
        "jsonrpc": "2.0", "id": request_id, "method": "tools/call",
        "params": {"name": name, "arguments": arguments or {}},
    }
    process.stdin.write(json.dumps(request) + "\n")
    process.stdin.flush()
    return json.loads(process.stdout.readline())


def wait_for_port(port, open_state):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.15):
                connected = True
        except OSError:
            connected = False
        if connected == open_state:
            return
        time.sleep(0.05)
    raise AssertionError(f"port {port} did not reach open={open_state}")


def worker_pid(project):
    expected = f"worker\0{project}\0".encode()
    for command_line in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            arguments = command_line.read_bytes()
        except OSError:
            continue
        if expected in arguments:
            return int(command_line.parent.name)
    raise AssertionError(f"AppBox worker for {project} was not found")


def process_id(predicate):
    for command_line in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            arguments = command_line.read_bytes().split(b"\0")
        except OSError:
            continue
        if predicate(arguments):
            return int(command_line.parent.name)
    raise AssertionError("expected project process was not found")


def process_ids(predicate):
    matches = []
    for command_line in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            arguments = command_line.read_bytes().split(b"\0")
        except OSError:
            continue
        if predicate(arguments):
            matches.append(int(command_line.parent.name))
    return matches


def wait_for_process(pid, alive):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        try:
            status = Path(f"/proc/{pid}/stat").read_text()
            state = status[status.rfind(")") + 2 :].split()[0]
            found = state != "Z"
        except FileNotFoundError:
            found = False
        if found == alive:
            return
        time.sleep(0.05)
    raise AssertionError(f"process {pid} did not reach alive={alive}")


with tempfile.TemporaryDirectory() as temporary:
    temporary = Path(temporary)
    site = temporary / "site"
    site.mkdir()
    (site / "index.html").write_text("<main>Saved project runner</main><script>console.error('runner diagnostic')</script>")
    state = temporary / "state"
    env = dict(os.environ, XDG_STATE_HOME=str(state))

    cli_port = free_port()
    save_project(env, "cli-runner", site, cli_port)
    session = subprocess.check_output(
        [CLI, "project", "start", "cli-runner"], env=env, text=True,
    ).strip()
    duplicate = subprocess.run(
        [CLI, "project", "start", "cli-runner"], env=env,
        capture_output=True, text=True,
    )
    assert duplicate.returncode != 0
    assert duplicate.returncode != 0, duplicate.stderr
    subprocess.run([CLI, "check", session, "Saved project runner"], env=env, check=True)
    logs = subprocess.check_output([CLI, "logs", session], env=env, text=True)
    assert "GET /" in logs
    subprocess.run([CLI, "stop", session], env=env, check=True)
    wait_for_port(cli_port, False)

    failed_port = free_port()
    save_project(env, "failed-runner", site, failed_port, [
        os.environ.get("PYTHON", "python3"), "-c",
        "import sys; print('startup diagnostic', flush=True); sys.exit(7)",
    ])
    failed = subprocess.run(
        [CLI, "project", "start", "failed-runner"], env=env,
        capture_output=True, text=True,
    )
    assert failed.returncode != 0
    assert "startup diagnostic" in failed.stderr + failed.stdout, failed.stderr + failed.stdout

    crash_port = free_port()
    save_project(env, "crash-runner", site, crash_port)
    session = subprocess.check_output(
        [CLI, "project", "start", "crash-runner"], env=env, text=True,
    ).strip()
    browser_pids = process_ids(
        lambda args: any(
            argument.startswith(b"--user-data-dir=")
            and session.encode() in argument
            for argument in args
        )
    )
    assert browser_pids, "AppBox browser process was not found"
    project_pid = process_id(
        lambda args: len(args) > 2
        and args[1:3] == [b"-m", b"http.server"]
        and str(crash_port).encode() in args
    )
    os.kill(worker_pid("crash-runner"), signal.SIGKILL)
    wait_for_port(crash_port, False)
    wait_for_process(project_pid, False)
    for browser_pid in browser_pids:
        wait_for_process(browser_pid, False)
    # Restarting the AppBox service performs an immediate orphan sweep.
    restarted = subprocess.Popen(
        [CLI, "serve", "127.0.0.1:0"], env=env,
        stdout=subprocess.PIPE, text=True,
    )
    try:
        restarted.stdout.readline()
        assert not (state / "appbox" / session).exists()
    finally:
        restarted.terminate()
        restarted.wait()

    short_lived_port = free_port()
    stop_project = temporary / "stop-project"
    save_project(env, "short-lived-runner", site, short_lived_port, [
        os.environ.get("PYTHON", "python3"), "-c",
        "import pathlib,subprocess,sys,time; "
        "subprocess.Popen([sys.executable,'-m','http.server',sys.argv[1],"
        "'--bind','127.0.0.1','--directory',sys.argv[2]]); "
        "stop=pathlib.Path(sys.argv[3]); "
        "exec('while not stop.exists(): time.sleep(0.05)')",
        str(short_lived_port), str(site), str(stop_project),
    ])
    session = subprocess.check_output(
        [CLI, "project", "start", "short-lived-runner"], env=env, text=True,
    ).strip()
    stop_project.touch()
    short_lived_pid = process_id(
        lambda args: len(args) > 2
        and args[1:3] == [b"-m", b"http.server"]
        and str(short_lived_port).encode() in args
    )
    wait_for_process(short_lived_pid, False)
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline and (state / "appbox" / session / "ipc").exists():
        time.sleep(0.05)
    assert not (state / "appbox" / session / "ipc").exists()
    report = json.loads((state / "appbox" / "recordings" / session / f"{session}-report.json").read_text())
    assert report["application_error"] == "exit status: 0"

    api_port = free_port()
    save_project(env, "api-runner", site, api_port)
    subprocess.run([
        CLI, "profile", "create", "template", "french",
    ], env=env, check=True)
    template_directory = state / "appbox" / "profile-templates" / "french"
    template_settings = template_directory / "profile.json"
    template_settings.write_text(json.dumps({
        "language": "fr-CA", "theme": "dark",
        "bookmarks": [{"name": "Example", "url": "https://example.test/"}],
    }))
    template_contents = template_settings.read_bytes()
    unused_browser = template_directory / "browser" / "Default"
    unused_browser.mkdir(parents=True)
    (unused_browser / "Login Data").write_text("unrelated profile state")
    language_site = temporary / "language"
    language_site.mkdir()
    (language_site / "index.html").write_text(
        "<main></main><script>document.querySelector('main').textContent = "
        "'Initial language: ' + navigator.language;</script>"
    )
    subprocess.run([
        CLI, "project", "save", "language", language_site, "--profile", "persistent",
    ], env=env, check=True)

    def assert_template_session(session_id):
        browser = state / "appbox" / session_id / "temporary" / "browser" / "Default"
        preferences = json.loads((browser / "Preferences").read_text())
        assert preferences["browser"]["theme"]["color_scheme2"] == 2
        bookmarks = json.loads((browser / "Bookmarks").read_text())
        assert bookmarks["roots"]["bookmark_bar"]["children"][0]["url"] == "https://example.test/"
        assert not (browser / "Login Data").exists() or (
            browser / "Login Data"
        ).read_bytes() != b"unrelated profile state"
        subprocess.run([CLI, "check", session_id, "Initial language: fr-CA"], env=env, check=True)

    with_template = subprocess.check_output([
        CLI, "project", "start", "language", "--profile-template", "french",
    ], env=env, text=True).strip()
    try:
        assert_template_session(with_template)
        assert not (state / "appbox" / "profiles" / "language").exists()
    finally:
        subprocess.run([CLI, "stop", with_template], env=env, check=True)
    assert not (state / "appbox" / with_template).exists()
    for extra_flags in (["--profile", "persistent"], ["--profile-template", "french"]):
        failed = subprocess.run([
            CLI, "project", "start", "language", "--profile-template", "french", *extra_flags,
        ], env=env, capture_output=True)
        assert failed.returncode != 0
    subprocess.run([CLI, "profile", "create", "template", "invalid"], env=env, check=True)
    invalid_settings = state / "appbox" / "profile-templates" / "invalid" / "profile.json"
    invalid_settings.write_text(json.dumps({"credentials": "disallowed"}))
    server_env = dict(env, APPBOX_OWNER_TOKEN=TOKEN)
    server = subprocess.Popen(
        [CLI, "serve", "127.0.0.1:0"], env=server_env,
        stdout=subprocess.PIPE, text=True,
    )
    try:
        line = server.stdout.readline()
        while line and not line.startswith("AppBox http://"):
            line = server.stdout.readline()
        base = line.split()[1].rstrip("/")
        assert "profile-template-sessions" in api(base, "/api/me")["capabilities"]
        assert api(base, "/api/profile-templates") == {"templates": ["french"]}
        for body in ({"profile_template": "missing"}, {"profile_template": "invalid"},
                     {"profile_template": True}, {"profile_template": "french", "profile": ""},
                     {"profile_template": "french", "profile": "persistent"}):
            assert_api_status(base, "/api/start", 400, {"project": "language", **body})
        for body in ({}, {"target": str(language_site), "temporary_profile": True}):
            session = api(base, "/api/start", "POST", {
                "project": "language", "profile_template": "french", **body,
            })["id"]
            try:
                assert_template_session(session)
                current = next(item for item in api(base, "/api/sessions") if item["id"] == session)
                assert current["profile"] == "temporary"
            finally:
                api(base, f"/api/{session}/stop", "POST", {})
            assert not (state / "appbox" / session).exists()
        assert template_settings.read_bytes() == template_contents
        assert not (state / "appbox" / "profiles" / "language").exists()
        assert "managed-session-lease" in api(base, "/api/me")["capabilities"]
        session = api(base, "/api/start", "POST", {"project": "api-runner"})["id"]
        current = next(item for item in api(base, "/api/sessions") if item["id"] == session)
        assert current["application"] is True
        assert "managed_lease_seconds" not in current
        assert_api_status(base, f"/api/{session}/lease", 409)
        console = api(base, f"/api/{session}/console")
        assert any(entry["message"] == "runner diagnostic" for entry in console)
        assert "GET /" in api(base, f"/api/{session}/logs")
        api(base, f"/api/{session}/stop", "POST", {})
        wait_for_port(api_port, False)
        job = api(base, "/api/queue", "POST", {"project": "api-runner"})
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            jobs = api(base, "/api/queue")
            status = next(item for item in jobs if item["id"] == job["id"])
            if status["status"] == "started":
                break
            if status["status"] == "failed":
                raise AssertionError("saved project failed to start from the queue")
            time.sleep(0.1)
        else:
            raise AssertionError("saved project queue job did not start")
        api(base, f"/api/{status['session_id']}/stop", "POST", {})
        wait_for_port(api_port, False)
        for invalid in (0, 601, True, None, "5", 5.0):
            assert_api_status(base, "/api/start", 400, {
                "project": "api-runner", "managed_lease_seconds": invalid,
            })
        session = api(base, "/api/start", "POST", {
            "project": "api-runner", "managed_lease_seconds": 5,
        })["id"]
        started = time.monotonic()
        current = next(item for item in api(base, "/api/sessions") if item["id"] == session)
        assert current["managed_lease_seconds"] == 5
        managed_worker_pid = worker_pid("api-runner")
        managed_project_pid = process_id(
            lambda args: len(args) > 2
            and args[1:3] == [b"-m", b"http.server"]
            and str(api_port).encode() in args
        )
        viewer = api(base, f"/api/{session}/share", "POST", {"role": "viewer"})["token"]
        assert_api_status(base, "/api/profile-templates", 403, token=viewer, method="GET")
        assert_api_status(base, "/api/start", 403, {"project": "language", "profile_template": "french"}, token=viewer)
        assert_api_status(base, f"/api/{session}/lease", 403, token=viewer)
        api(base, f"/api/{session}/record", "POST")
        time.sleep(max(0, started + 2.5 - time.monotonic()))
        assert api(base, f"/api/{session}/lease", "POST") == b""
        time.sleep(max(0, started + 5.5 - time.monotonic()))
        assert api(base, f"/api/{session}/frame", token=viewer).startswith(b"\x89PNG")
        assert_api_status(base, f"/api/{session}/lease", 403, token=viewer)
        wait_for_port(api_port, False)
        wait_for_process(managed_project_pid, False)
        wait_for_process(managed_worker_pid, False)
        report = api(base, f"/api/{session}/report")
        assert report["ended"]
        assert report["recording_error"] is None, report
        assert report["stop_reason"] == "managed_lease_expired"
        assert any(
            artifact.stat().st_size > 0
            for artifact in (state / "appbox" / "recordings" / session).glob("*.mp4")
        )
        assert api(base, "/api/sessions") == []
    finally:
        server.terminate()
        server.wait()

    mcp_port = free_port()
    save_project(env, "mcp-runner", site, mcp_port)
    mcp_env = dict(env, APPBOX_MCP_PROJECT="mcp-runner")
    mcp_env.pop("APPBOX_MCP_TARGET", None)
    mcp = subprocess.Popen(
        [CLI, "mcp"], env=mcp_env, stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, text=True,
    )
    try:
        mcp.stdin.write(json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-11-25"},
        }) + "\n")
        mcp.stdin.flush()
        assert json.loads(mcp.stdout.readline())["id"] == 1
        started = mcp_call(mcp, 2, "appbox_start")
        session = json.loads(started["result"]["content"][0]["text"])["session_id"]
        log_result = mcp_call(mcp, 3, "appbox_logs", {"session_id": session})
        assert "GET /" in json.loads(log_result["result"]["content"][0]["text"])
        stopped = mcp_call(mcp, 4, "appbox_stop", {"session_id": session})
        assert json.loads(stopped["result"]["content"][0]["text"]) == {"ok": True}
        wait_for_port(mcp_port, False)
    finally:
        mcp.stdin.close()
        mcp.wait(timeout=10)

print("Saved app commands started through CLI, API and MCP and stopped cleanly")
