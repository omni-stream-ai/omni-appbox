"""Run after cargo build with ffmpeg and ffprobe on PATH."""
import json
import os
from pathlib import Path
import secrets
import struct
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen
from urllib.error import HTTPError

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "target/debug/appbox"
owner = secrets.token_hex(24)

def api(path, body=None, token=owner, status=200, headers=None, response_headers=False, method=None):
    data = json.dumps(body).encode() if body is not None else None
    request = Request(url + "/api/" + path, data, method=method, headers={
        "Authorization": "Bearer " + token, "Content-Type": "application/json", **(headers or {})})
    try:
        with urlopen(request, timeout=40) as response:
            assert status == response.status
            result = json.load(response) if response.headers.get_content_type() == "application/json" else response.read()
            return (result, response.headers) if response_headers else result
    except HTTPError as error:
        assert error.code == status, (path, error.code, error.read())
        if status == 304:
            assert error.read() == b""
            return error.headers

with tempfile.TemporaryDirectory() as temp:
    env = dict(os.environ, APPBOX_OWNER_TOKEN=owner, XDG_STATE_HOME=temp)
    server = subprocess.Popen([CLI,"serve","127.0.0.1:0"],env=env,stdout=subprocess.PIPE,text=True)
    try:
        line = server.stdout.readline()
        while line and not line.startswith("AppBox http://"):
            line = server.stdout.readline()
        url = line.split()[1].rstrip("/")
        for path, media_type, marker in (
            ("/", "text/html", 'src="/app.js"'),
            ("/app.js", "text/javascript", "function initialize()"),
            ("/style.css", "text/css", "--ink:"),
        ):
            with urlopen(url + path, timeout=20) as response:
                assert response.headers.get_content_type() == media_type
                assert marker.encode() in response.read()
        api("me",token="invalid",status=401)
        assert "headless-automation" in api("me")["capabilities"]
        assert "viewport-presets" in api("me")["capabilities"]
        assert "session-presence" in api("me")["capabilities"]
        assert "download-exchange" in api("me")["capabilities"]
        api("invalid/presence", status=400)
        stale = Path(temp) / "appbox" / "local-0000000000000000"
        stale.mkdir()
        assert api(stale.name + "/presence") == {"present": True}
        stale.rmdir()
        stale.symlink_to(Path(temp), target_is_directory=True)
        assert api(stale.name + "/presence") == {"present": False}
        stale.unlink()
        subprocess.run([CLI, "project", "save", "demo", ROOT / "examples/counter",
                        "--profile", "saved"], env=env, check=True)
        assert api("projects/demo/acceptance")["configured"]
        assert not api("projects/missing/acceptance")["configured"]
        payload = b"exchange\x00payload"
        upload = Request(url + "/api/projects/demo/exchange/report%20one.bin", payload,
                         method="PUT", headers={"Authorization": "Bearer " + owner,
                                                "Content-Type": "application/octet-stream"})
        with urlopen(upload, timeout=20) as response:
            assert response.status == 200
            assert json.load(response)["name"] == "report one.bin"
        assert [item["name"] for item in api("projects/demo/exchange")["files"]] == ["report one.bin"]
        assert api("projects/demo/exchange/report%20one.bin") == payload
        assert api("projects/demo/storage")["exchange"] >= len(payload)
        api("projects/demo/exchange/..%2Fsecret", status=400)
        api("projects/demo/exchange/missing.bin", status=404)
        assert api("projects/demo/exchange/report%20one.bin", method="DELETE") == {
            "removed": "report one.bin"}
        api("projects/demo/exchange/report%20one.bin", method="DELETE", status=404)
        assert api("projects/demo/exchange")["files"] == []
        with urlopen(upload, timeout=20) as response:
            assert response.status == 200
        assert api("projects/demo/exchange", method="DELETE") == {"project": "demo", "files": []}
        assert api("projects/demo/exchange")["files"] == []
        api("projects/demo/exchange", token="invalid", status=401)
        api("start", {"project": "demo", "mode": "invalid"}, status=400)
        direct = api("start", {"project": "demo", "mode": "desktop", "viewport": "laptop"})["id"]
        try:
            [info] = api("sessions")
            assert info["id"] == direct and info["mode"] == "desktop"
            assert info["profile"] == "temporary" and info["display"]
            assert api(direct + "/frame").startswith(b"\x89PNG")
            controller = api(direct + "/share", {"role": "controller"})["token"]
            api(direct + "/claim", {}, controller)
            api(direct + "/click", {"x": .1, "y": .1}, controller)
            api(direct + "/release", {}, controller)
            assert api(direct + "/wait", {"text": "Clicks: 1", "timeout_ms": 2000})["found"]
            report = json.loads(subprocess.check_output([CLI, "report", direct], env=env))
            assert report["checks"][-1]["found"] and report["checks"][-1]["expected_text"] == "Clicks: 1"
        finally:
            api(direct + "/stop", {})
        assert api(direct + "/presence") == {"present": False}
        api(direct + "/stop", {})
        assert api("sessions") == []
        realtime = api("start", {"project": "demo", "mode": "realtime"})["id"]
        try:
            [info] = api("sessions")
            assert info["id"] == realtime and info["mode"] == "realtime"
            request = Request(url + "/api/" + realtime + "/realtime", headers={
                "Authorization": "Bearer " + owner,
            })
            with urlopen(request, timeout=20) as response:
                assert response.status == 200
                assert response.headers.get_content_type() == "multipart/x-mixed-replace"
                assert "boundary=appbox-frame" in response.headers["Content-Type"]
                first_part = response.read1(1024 * 1024)
                assert b"--appbox-frame\r\n" in first_part
                assert b"Content-Type: image/png\r\n" in first_part
                assert b"\x89PNG\r\n\x1a\n" in first_part
        finally:
            api(realtime + "/stop", {})
        headless = api("start", {"project": "demo", "mode": "headless"})["id"]
        try:
            api(headless + "/realtime", status=409)
        finally:
            api(headless + "/stop", {})
        assert api("sessions") == []
        viewport_fixture = Path(temp) / "viewport"
        viewport_fixture.mkdir()
        (viewport_fixture / "index.html").write_text("""<!doctype html>
<output id="size"></output>
<button style="position:fixed;left:calc(75vw - 30px);top:calc(75vh - 15px);width:60px;height:30px"
  onclick="this.textContent='Clicked'">Click</button>
<script>document.getElementById('size').textContent = innerWidth + 'x' + innerHeight</script>
""")
        subprocess.run([CLI, "project", "save", "viewport", viewport_fixture], env=env, check=True)
        api("start", {"project": "viewport", "viewport": "unknown"}, status=400)
        for viewport, size in (("mobile", (390, 844)), ("tablet", (834, 1112)),
                               ("laptop", (1366, 768)), ("pc", (1440, 900))):
            # Exercise both explicit and saved startup targets.
            payload = {"project": "viewport", "viewport": viewport, "temporary_profile": True}
            if viewport == "mobile":
                payload["managed_lease_seconds"] = 60
            if viewport != "mobile":
                payload["target"] = str(viewport_fixture)
            browser = api("start", payload)["id"]
            shown_size = "x".join(map(str, size))
            assert api(browser + "/check", {"text": shown_size})["found"], viewport
            assert struct.unpack(">II", api(browser + "/frame")[16:24]) == size, viewport
            api(browser + "/automation", {"action": "click", "x": .75, "y": .75})
            assert api(browser + "/check", {"text": "Clicked"})["found"], viewport
            experience = api(browser + "/takeover", {})["id"]
            if viewport == "mobile":
                sessions = {item["id"]: item for item in api("sessions")}
                assert sessions[browser]["managed_lease_seconds"] == 60
                assert sessions[experience]["managed_lease_seconds"] == 60
            assert api(experience + "/check", {"text": shown_size})["found"], viewport
            assert struct.unpack(">II", api(experience + "/frame")[16:24]) == size, viewport
            controller = api(experience + "/share", {"role": "controller"})["token"]
            api(experience + "/claim", {}, controller)
            api(experience + "/click", {"x": .75, "y": .75}, controller)
            api(experience + "/release", {}, controller)
            assert api(experience + "/check", {"text": "Clicked"})["found"], viewport
            api(experience + "/stop", {})
            api(browser + "/stop", {})
        session = api("start", {"project":"demo", "temporary_profile":True})["id"]
        assert api(session + "/presence") == {"present": True}
        api(session + "/presence", token="invalid", status=401)
        assert api("sessions")[0]["profile"] == "temporary"
        api(session+"/record",{})
        desktop = api(session+"/takeover",{})["id"]
        assert api("storage")["concurrency"] == 2
        user = subprocess.check_output([CLI, "team", "add", "alex", "demo", "viewer"],env=env,text=True).strip()
        assert len(api("sessions",token=user)) == 2
        api(desktop+"/claim",{},user,403)
        operator = subprocess.check_output([CLI,"team","add","operator","demo","operator"],env=env,text=True).strip()
        assert len(api("sessions",token=operator)) == 2
        waited = api(session+"/wait",{"text":"Clicks: 0","timeout_ms":100},owner,status=200)
        assert waited["found"] is True
        report = api(session+"/report", token=owner)
        assert any(item["expected_text"] == "Clicks: 0" for item in report["checks"])
        timed_out = api(desktop+"/wait",{"text":"text that is absent","timeout_ms":0},owner)
        assert timed_out["found"] is False
        assert api(session+"/check",{"text":"Clicks: 0"},operator)["found"]
        click = {"action":"click", "x":0.08, "y":0.11}
        api(session + "/automation", click, token=operator, status=403)
        api(desktop + "/automation", click, status=400)
        api(session + "/automation", click)
        assert api(session + "/check", {"text":"Clicks: 1"})["found"]
        subprocess.run([CLI,"team","revoke","alex"],env=env,check=True)
        api("me",token=user,status=401)
        job = api("queue",{"project":"queued","target":str(ROOT / "examples/counter")})
        time.sleep(.25)
        assert api("queue")[0]["status"] in ("queued","starting")
        viewer = api(desktop+"/share",{"role":"viewer"})["token"]
        api(desktop + "/presence", token=viewer, status=403)
        controller = api(desktop+"/share",{"role":"controller"})["token"]
        assert [s["id"] for s in api("sessions",token=viewer)] == [desktop]
        api(session+"/frame",token=viewer,status=403)
        api(desktop+"/claim",{},viewer,403)
        api(desktop+"/claim",{},controller)
        api(desktop+"/claim",{},owner,400)
        before, frame_headers = api(desktop + "/frame", token=viewer, response_headers=True)
        conditional = {"If-None-Match": frame_headers["ETag"]}
        unchanged = api(desktop + "/frame", token=viewer, headers=conditional, status=304)
        assert unchanged["ETag"] == frame_headers["ETag"]
        assert unchanged["Cache-Control"] == "no-store"
        api(desktop + "/frame", token="invalid", headers=conditional, status=401)
        api(session + "/frame", token=viewer, headers=conditional, status=403)
        api(desktop+"/click",{"x":0.08,"y":0.11},controller)
        api(desktop+"/touch",{"x":0.08,"y":0.11,"phase":"touchStart"},controller)
        api(desktop+"/touch",{"x":0.12,"y":0.14,"phase":"touchMove"},controller)
        api(desktop+"/touch",{"x":0.12,"y":0.14,"phase":"touchEnd"},controller)
        accessibility = api(desktop+"/accessibility", token=owner)
        assert isinstance(accessibility.get("nodes"), list)
        after, new_headers = api(desktop + "/frame", token=viewer, headers=conditional, response_headers=True)
        assert before != after and new_headers["ETag"] != frame_headers["ETag"]
        touch = {"x": 0.08, "y": 0.11}
        api(desktop + "/touch", {**touch, "phase": "touchStart"}, controller)
        api(desktop+"/release",{},controller)
        api(desktop+"/claim",{},controller)
        api(desktop + "/touch", {**touch, "phase": "touchEnd"}, controller)
        assert api(desktop + "/frame", token=viewer) == after
        api(desktop+"/release",{},controller)
        api(desktop+"/revoke",{})
        api("me",token=viewer,status=401)
        api(desktop+"/snapshot",{})
        shared=api(desktop+"/share",{"role":"viewer"})["token"]
        shared_items=api("artifacts",token=shared)
        shot=next(item["name"] for item in shared_items if item["name"].endswith(".png"))
        assert api("artifacts/"+shot,token=shared).startswith(b"\x89PNG")
        desktop_evidence = api(desktop + "/share", {"scope": "evidence"})["token"]
        api(session+"/frame",token=shared,status=403)
        api(desktop+"/stop",{})
        api("sessions",token=shared,status=401)
        assert api("artifacts/" + shot, token=desktop_evidence).startswith(b"\x89PNG")
        for _ in range(50):
            pending=api("queue")[0]
            if pending["status"]=="started":
                api(pending["session_id"]+"/stop",{})
                break
            time.sleep(.2)
        else:
            raise AssertionError("queue failed")
        assert b"data:" in api(session+"/stream")
        time.sleep(10)
        api(session+"/finish",{})
        api(session+"/stop",{})
        assert api(session + "/presence") == {"present": False}
        items=api("artifacts")
        archive = api(f"project-evidence/demo/{session}")
        history = api("project-evidence/demo")
        assert any(row["id"] == session and row["ended"] for row in history)
        assert api("project-evidence/other") == []
        api("project-evidence/demo", token=operator, status=403)
        assert archive["report"]["ended"]
        assert archive["report"]["project"] == "demo"
        assert {"start", "stop"}.issubset(event["action"] for event in archive["events"])
        assert any(item["name"].endswith(".mp4") for item in archive["artifacts"])
        assert all(item["name"].startswith(session + "-") for item in archive["artifacts"])
        api(f"project-evidence/other/{session}", status=404)
        api(f"project-evidence/demo/{session}", token=operator, status=403)
        assert any(a["name"].endswith(".png") for a in items)
        assert sum(item["name"].endswith(".mp4") for item in items)>=2
        name = next(a["name"] for a in archive["artifacts"] if a["name"].endswith(".mp4"))
        artifact_path = f"project-evidence/demo/{session}/artifacts/{name}"
        api(f"project-evidence/other/{session}/artifacts/{name}", status=404)
        api(artifact_path, token=operator, status=403)
        api(f"project-evidence/demo/{session}/artifacts/{desktop}-foreign.png", status=404)
        video=Path(temp)/"clip.mp4"
        video.write_bytes(api(artifact_path))
        subprocess.run(["ffprobe","-v","error","-show_entries","stream=codec_name,duration",video],check=True)
        api(session + "/share", {"scope": "evidence"}, token=operator, status=403)
        evidence = api(session + "/share", {"scope": "evidence"})["token"]
        identity = api("me", token=evidence)
        assert identity["scope"] == "evidence" and identity["session"] == session
        shared_names = {item["name"] for item in api("artifacts", token=evidence)}
        assert shared_names == {item["name"] for item in archive["artifacts"]}
        assert api("artifacts/" + name, token=evidence) == video.read_bytes()
        report_name = next(name for name in shared_names if name.endswith(".json"))
        assert api("artifacts/" + report_name, token=evidence)["ended"]
        api("artifacts/" + shot, token=evidence, status=404)
        api("project-evidence/demo", token=evidence, status=403)
        api("sessions", token=evidence, status=403)
        api(session + "/claim", {}, token=evidence, status=403)
        api(session + "/revoke", {})
        api("me", token=evidence, status=401)
        assert not api("sessions")
        assert api("clean") == []
        archive_dir = Path(temp) / "appbox" / "recordings" / desktop
        (archive_dir / ".lock").touch()
        aged = time.time() - 48 * 3600
        for entry in archive_dir.iterdir():
            os.utime(entry, (aged, aged))
        os.utime(archive_dir, (aged, aged))
        api("clean", {})
        assert not archive_dir.exists()
        api("me", token=desktop_evidence, status=401)
        print("Viewer, grants, controls and evidence passed")
    finally:
        for line in subprocess.check_output([CLI,"list"],env=env,text=True).splitlines()[1:]:
            subprocess.run([CLI,"stop",line.split()[0]],env=env)
        server.terminate()
        server.wait()
