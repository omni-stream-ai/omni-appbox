"""Verify Chromium HTTP cache is temporary even when site storage is personal."""
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
from threading import Thread
import time

CLI = Path(__file__).resolve().parents[1] / "target/debug/appbox"


class CacheableAssets(SimpleHTTPRequestHandler):
    def end_headers(self):
        if self.path == "/asset.txt":
            self.send_header("Cache-Control", "public, max-age=3600")
        super().end_headers()

    def log_message(self, *args):
        pass


with tempfile.TemporaryDirectory(prefix="appbox-profile-cache-") as temporary:
    root = Path(temporary)
    state = root / "appbox"
    env = dict(os.environ, XDG_STATE_HOME=str(root))
    site = root / "site"
    site.mkdir()
    (site / "asset.txt").write_text("test payload\n" * 1000)
    (site / "index.html").write_text("""<!doctype html>
<body><script>
const previous = Number(localStorage.getItem('visits') || '0');
localStorage.setItem('visits', previous + 1);
fetch('/asset.txt').then(response => response.text()).then(asset => {
    document.body.textContent = `Previous visits: ${previous}; asset bytes: ${asset.length}`;
});
</script></body>
""")

    def cli(*args):
        return subprocess.check_output([CLI, *args], env=env, text=True, timeout=45).strip()

    with ThreadingHTTPServer(("127.0.0.1", 0), partial(CacheableAssets, directory=site)) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            url = f"http://127.0.0.1:{server.server_port}/"
            profile = state / "profiles" / "cache-test" / "personal" / "browser"
            for previous in (0, 1):
                session = cli("start", "cache-test", url, "personal")
                worker = state / session
                try:
                    result = json.loads(cli("wait", session, f"Previous visits: {previous}; asset bytes: 13000"))
                    assert result["found"], result
                    cache = worker / "http-cache"
                    deadline = time.monotonic() + 5
                    cache_files = [path for path in cache.rglob("*") if path.is_file()]
                    while not cache_files and time.monotonic() < deadline:
                        time.sleep(0.05)
                        cache_files = [path for path in cache.rglob("*") if path.is_file()]
                    assert cache_files, list(cache.rglob("*"))
                    assert not list(profile.rglob("Cache_Data")), list(profile.rglob("Cache_Data"))
                finally:
                    cli("stop", session)
                assert not worker.exists(), worker
                assert (profile / "Default" / "Local Storage").is_dir(), profile
        finally:
            server.shutdown()
            thread.join()

print("Personal site state survived restart and worker HTTP caches were removed")
