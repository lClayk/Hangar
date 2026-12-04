"""Check the download package-macos.sh built, in an isolated profile: the ZIP and its checksum, the
universal signed app, the window, --quit, the MCP server and hangar-sync. Usage: check_bundle_macos.py <dist folder>"""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

EXES = ["Hangar", "HangarMCP", "hangar-sync"]

# Lists on-screen windows by owning pid; window titles would need screen recording permission.
WINDOWS = """
import CoreGraphics
let windows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String: Any]] ?? []
for window in windows {
    let bounds = window[kCGWindowBounds as String] as? [String: Any] ?? [:]
    print(window[kCGWindowOwnerPID as String] ?? 0, bounds["Width"] ?? 0, bounds["Height"] ?? 0)
}
"""


def window_shown(host: int) -> bool:
    """Whether a child of the host (its window process) owns a large on-screen window."""
    children = subprocess.run(["pgrep", "-P", str(host)], capture_output=True, text=True).stdout.split()
    listed = subprocess.run(["swift", "-e", WINDOWS], capture_output=True, text=True, timeout=120).stdout
    for line in listed.splitlines():
        pid, width, height = (int(float(part)) for part in line.split())
        if str(pid) in children and width >= 400 and height >= 300:
            return True
    return False


def check(dist: Path) -> None:
    [archive] = dist.glob("Hangar-*-macos.zip")
    version = archive.name.split("-")[1]
    expected = f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}"
    assert (dist / "SHA256SUMS.txt").read_text().strip() == expected

    with tempfile.TemporaryDirectory(prefix="hangar-bundle-check-") as directory:
        unpacked, data = Path(directory, "unpacked"), Path(directory, "data")
        (data / "plugins").mkdir(parents=True)
        # ditto keeps the executables' modes, which zipfile would drop.
        subprocess.run(["ditto", "-x", "-k", archive, unpacked], check=True)
        app = unpacked / "Hangar.app"
        macos, resources = app / "Contents" / "MacOS", app / "Contents" / "Resources"
        subprocess.run(["codesign", "--verify", "--strict", app], check=True)
        for name in EXES:
            archs = subprocess.run(["lipo", "-archs", macos / name], capture_output=True, text=True, check=True)
            assert set(archs.stdout.split()) == {"arm64", "x86_64"}, (name, archs.stdout)
        assert (resources / "AppIcon.icns").is_file()
        assert (resources / "licenses" / "rust-crates.txt").stat().st_size > 10_000
        assert (resources / "licenses" / "bridge" / "LICENSE").is_file()

        (data / "feed.json").write_text("[]")
        # Nothing reaches the user's own Hangar, Studio, GitHub or PostHog.
        env = os.environ | {
            "PATH": "/usr/bin:/bin",
            "HANGAR_DATA_DIR": str(data), "HANGAR_PLUGINS_DIR": str(data / "plugins"),
            "HANGAR_BRIDGE_PORT": "34897", "HANGAR_UPDATE_FEED": str(data / "feed.json"),
            "HANGAR_POSTHOG_KEY": "fake", "HANGAR_POSTHOG_HOST": "http://127.0.0.1:9"}
        quiet = {"env": env, "cwd": data, "capture_output": True, "text": True, "timeout": 60}

        for name in EXES[1:]:
            answer = subprocess.run([macos / name, "--version"], **quiet)
            assert answer.returncode == 0 and version in answer.stdout, (name, answer)

        host = subprocess.Popen([macos / "Hangar"], env=env, cwd=data)
        try:
            deadline = time.monotonic() + 90
            while not window_shown(host.pid):
                assert host.poll() is None, f"Hangar exited with {host.returncode}"
                assert time.monotonic() < deadline, "Hangar did not show its window"
                time.sleep(.5)

            # The MCP server answers, with the app's tools: it found the host.
            calls = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                     {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}]
            mcp = subprocess.run([macos / "HangarMCP"], input="".join(json.dumps(c) + "\n" for c in calls), **quiet)
            assert mcp.returncode == 0, mcp
            replies = {reply["id"]: reply for reply in map(json.loads, mcp.stdout.splitlines()) if "id" in reply}
            assert replies[1]["result"]["serverInfo"] == {"name": "hangar", "version": version}, replies[1]
            assert {"task", "places", "run_luau"} <= {tool["name"] for tool in replies[2]["result"]["tools"]}

            assert subprocess.run([macos / "Hangar", "--quit"], **quiet).returncode == 0, "--quit failed"
            assert host.wait(10) == 0
        finally:
            if host.poll() is None:
                host.kill()
                host.wait()
    print(f"{archive.name} passed: {archive.stat().st_size / 1024**2:.1f} MB")


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
