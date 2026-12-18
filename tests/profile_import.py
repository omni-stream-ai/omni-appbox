"""Verify Chrome bookmarks and Preferences import only supported fields."""
import fcntl
import json
import os
from pathlib import Path
import subprocess
import tempfile

CLI = Path(__file__).resolve().parents[1] / "target/debug/appbox"

with tempfile.TemporaryDirectory(prefix="appbox-profile-import-") as temporary:
    root = Path(temporary)
    env = dict(os.environ, XDG_STATE_HOME=str(root / "state"))
    subprocess.run([CLI, "profile", "create", "personal", "demo", "chrome"], env=env, check=True)
    source = root / "Bookmarks"
    source.write_text(json.dumps({
        "roots": {
            "bookmark_bar": {"children": [
                {"name": "Example", "url": "https://example.test/"},
                {"name": "Nested", "type": "folder", "children": [
                    {"name": "Second", "url": "https://second.example/"},
                ]},
                {"name": "Credential", "url": "https://user:pass@example.test/"},
            ]},
        },
    }))
    subprocess.run([
        CLI, "profile", "import-bookmarks", "personal", "demo", "chrome", str(source),
    ], env=env, check=True)
    exported = root / "profile.json"
    def export_settings():
        subprocess.run([
            CLI, "profile", "export", "personal", "demo", "chrome", str(exported),
        ], env=env, check=True)
        return json.loads(exported.read_text())

    bookmarks = [
        {"name": "Example", "url": "https://example.test/"},
        {"name": "Second", "url": "https://second.example/"},
    ]
    assert export_settings()["bookmarks"] == bookmarks

    preferences = root / "Preferences"
    preferences.write_text(json.dumps({
        "intl": {"accept_languages": "en-US,fr-CA,fr", "selected_languages": "fr-CA,fr"},
        "browser": {"theme": {"color_scheme2": 2, "color_scheme": 1, "id": "extension"}},
        "profile": {"content_settings": {"exceptions": {"notifications": {"example": {}}}}},
        "extensions": {"settings": {"extension": {"state": 1}}},
        "credentials_enable_service": True,
        "download": {"default_directory": "/private/downloads"},
    }))
    import_preferences = [
        CLI, "profile", "import-preferences", "personal", "demo", "chrome", str(preferences),
    ]
    subprocess.run(import_preferences, env=env, check=True)
    assert export_settings() == {"language": "fr-CA", "theme": "dark", "bookmarks": bookmarks}

    preferences.write_text(json.dumps({"intl": {"accept_languages": "?, de-DE,de"}}))
    lock = root / "state" / "appbox" / "profiles" / "demo" / "chrome" / "lock"
    with lock.open() as locked:
        fcntl.flock(locked, fcntl.LOCK_EX | fcntl.LOCK_NB)
        blocked = subprocess.run(import_preferences, env=env, capture_output=True, text=True)
        assert blocked.returncode != 0 and "Profile in use" in blocked.stderr
        assert export_settings()["language"] == "fr-CA"
    subprocess.run(import_preferences, env=env, check=True)
    assert export_settings() == {"language": "de-DE", "theme": "dark", "bookmarks": bookmarks}

    preferences.write_text(json.dumps({"browser": {"theme": {"color_scheme": 0}}}))
    subprocess.run(import_preferences, env=env, check=True)
    assert export_settings() == {"language": "de-DE", "theme": "system", "bookmarks": bookmarks}

    preferences.write_text(json.dumps({
        "intl": {"selected_languages": "../fr"},
        "browser": {"theme": {"color_scheme2": 42}},
        "profile": {"name": "Private"},
    }))
    unsupported = subprocess.run(import_preferences, env=env, capture_output=True, text=True)
    assert unsupported.returncode != 0 and "no supported" in unsupported.stderr
    assert export_settings() == {"language": "de-DE", "theme": "system", "bookmarks": bookmarks}

    blocked = subprocess.run(
        [CLI, "mcp"],
        env=dict(env, APPBOX_MCP_PROJECT="demo", APPBOX_MCP_PROFILE="chrome"),
        input="",
        text=True,
        capture_output=True,
    )
    assert blocked.returncode != 0
    assert "personal" in blocked.stderr
    print("Chrome bookmark and Preferences imports passed")
