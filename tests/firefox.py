"""Run the core AppBox browser flow against Firefox WebDriver BiDi."""
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "target/debug/appbox"

with tempfile.TemporaryDirectory(prefix="appbox-firefox-") as temporary:
    root = Path(temporary)
    site = root / "site"
    site.mkdir()
    (site / "index.html").write_text(
        '''<!doctype html><style>button{position:fixed;left:10px;top:10px;width:120px;height:30px}input{position:fixed;left:10px;top:100px;width:200px}</style><button id="button">Clicks: 0</button>
        <input id="input" autofocus><output id="output"></output>
        <script>
        button.onclick = () => button.textContent = "Clicks: " + (+(button.textContent.split(": ")[1]) + 1);
        input.oninput = () => output.textContent = input.value;
        </script>''',
        encoding="utf-8",
    )
    env = dict(os.environ, APPBOX_BROWSER="firefox", XDG_STATE_HOME=str(root / "state"))
    subprocess.run([CLI, "project", "save", "firefox", str(site)], env=env, check=True)
    session = subprocess.check_output(
        [CLI, "project", "start", "firefox", "--mode", "headless"], env=env, text=True
    ).strip()
    def expect(text):
        result = subprocess.check_output([CLI, "check", session, text], env=env, text=True)
        assert '"found":true' in result, result

    def wait_for(text):
        result = subprocess.check_output([CLI, "wait", session, text, "3000"], env=env, text=True)
        assert '"found":true' in result, result

    try:
        expect("Clicks: 0")
        subprocess.run([CLI, "click", session, "20", "10"], env=env, check=True)
        wait_for("Clicks: 1")
        subprocess.run([CLI, "click", session, "100", "110"], env=env, check=True)
        subprocess.run([CLI, "type", session, "bi-di"], env=env, check=True)
        wait_for("bi-di")
        screenshot = root / "firefox.png"
        subprocess.run([CLI, "screenshot", session, str(screenshot)], env=env, check=True)
        assert screenshot.read_bytes().startswith(b"\x89PNG\r\n\x1a\n")
    finally:
        subprocess.run([CLI, "stop", session], env=env, check=True)

print("Firefox WebDriver BiDi flow passed")
