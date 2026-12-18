"""Verify browser downloads land in the per-project exchange area."""
from functools import partial
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread
import os
import subprocess
import tempfile
import time

CLI = Path(__file__).resolve().parents[1] / "target/debug/appbox"
PAYLOAD = b"downloaded-through-appbox\n"


class DownloadSite(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/file.bin":
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Disposition", "attachment; filename=report.bin")
            self.send_header("Content-Length", str(len(PAYLOAD)))
            self.end_headers()
            self.wfile.write(PAYLOAD)
            return
        page = b"""<!doctype html><body style="margin:0">
<a href="/file.bin" download style="position:fixed;left:30px;top:30px;width:240px;height:80px;
display:block;background:#0af">Download</a></body>"""
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(page)))
        self.end_headers()
        self.wfile.write(page)

    def log_message(self, *args):
        pass


with ThreadingHTTPServer(("127.0.0.1", 0), DownloadSite) as site:
    thread = Thread(target=site.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{site.server_port}/"
    with tempfile.TemporaryDirectory(prefix="appbox-exchange-download-") as temporary:
        state = Path(temporary)
        env = dict(os.environ, XDG_STATE_HOME=str(state))
        subprocess.run([CLI, "project", "save", "dl", url], env=env, check=True)
        session = subprocess.check_output(
            [CLI, "start", "dl", url, "personal"], env=env, text=True
        ).strip()
        try:
            time.sleep(1)
            subprocess.run([CLI, "click", session, "120", "60"], env=env, check=True)
            target = state / "appbox" / "exchange" / "dl" / "report.bin"
            for _ in range(100):
                if target.is_file() and target.read_bytes() == PAYLOAD:
                    break
                time.sleep(0.2)
            else:
                raise AssertionError(f"download did not reach {target}")
            listing = subprocess.check_output(
                [CLI, "exchange", "list", "dl"], env=env, text=True
            )
            assert "report.bin" in listing, listing
        finally:
            subprocess.run([CLI, "stop", session], env=env, check=True)
        site.shutdown()
print("Project download exchange passed")
