"""Check the download package.ps1 built, in an isolated profile: the ZIP and its checksum, the window,
--quit, the MCP server and hangar-sync. Usage: check_bundle.py <dist folder>"""

import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import zipfile

EXES = ["Hangar.exe", "HangarMCP.exe", "hangar-sync.exe"]


def window_shown() -> bool:
    """Whether a visible Hangar window exists whose program runs from a bundle this script unpacked."""
    user32, kernel32 = ctypes.windll.user32, ctypes.windll.kernel32
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.QueryFullProcessImageNameW.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR,
                                                    ctypes.POINTER(wintypes.DWORD)]
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    found = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def look(hwnd, _):
        title = ctypes.create_unicode_buffer(64)
        user32.GetWindowTextW(hwnd, title, len(title))
        if title.value == "Hangar" and user32.IsWindowVisible(hwnd):
            pid = wintypes.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            process = kernel32.OpenProcess(0x1000, False, pid.value)  # PROCESS_QUERY_LIMITED_INFORMATION
            path, size = ctypes.create_unicode_buffer(1024), wintypes.DWORD(1024)
            if process and kernel32.QueryFullProcessImageNameW(process, 0, path, ctypes.byref(size)):
                found.append("hangar-bundle-check-" in path.value)
            kernel32.CloseHandle(process)
        return True

    user32.EnumWindows(look, 0)
    return any(found)


def check(dist: Path) -> None:
    [archive] = dist.glob("Hangar-*-windows-x64.zip")
    version = archive.name.split("-")[1]
    expected = f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}"
    assert (dist / "SHA256SUMS.txt").read_text().strip() == expected

    with tempfile.TemporaryDirectory(prefix="hangar-bundle-check-", ignore_cleanup_errors=True) as directory:
        app, data = Path(directory, "app"), Path(directory, "data")
        (data / "plugins").mkdir(parents=True)
        with zipfile.ZipFile(archive) as zipped:
            zipped.extractall(app)
        for name in EXES:
            assert b"VCRUNTIME140" not in (app / name).read_bytes().upper(), f"{name} needs the VC++ runtime"
        assert (app / "licenses" / "rust-crates.txt").stat().st_size > 10_000
        assert (app / "licenses" / "bridge" / "LICENSE").is_file()

        (data / "feed.json").write_text("[]")
        # Nothing reaches the user's own Hangar, Studio, GitHub or PostHog.
        env = os.environ | {
            "PATH": str(Path(os.environ["SystemRoot"], "System32")),
            "HANGAR_DATA_DIR": str(data), "HANGAR_PLUGINS_DIR": str(data / "plugins"),
            "HANGAR_BRIDGE_PORT": "34897", "HANGAR_UPDATE_FEED": str(data / "feed.json"),
            "HANGAR_POSTHOG_KEY": "fake", "HANGAR_POSTHOG_HOST": "http://127.0.0.1:9"}
        quiet = {"env": env, "cwd": data, "capture_output": True, "text": True, "timeout": 60,
                 "creationflags": subprocess.CREATE_NO_WINDOW}

        for name in EXES[1:]:
            answer = subprocess.run([app / name, "--version"], **quiet)
            assert answer.returncode == 0 and version in answer.stdout, (name, answer)

        host = subprocess.Popen([app / "Hangar.exe"], env=env, cwd=data)
        try:
            deadline = time.monotonic() + 30
            while not window_shown():
                assert host.poll() is None, f"Hangar exited with {host.returncode}"
                assert time.monotonic() < deadline, "Hangar did not show its window"
                time.sleep(.2)

            # The MCP server answers, with the app's tools: it found the host.
            calls = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                     {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}]
            mcp = subprocess.run([app / "HangarMCP.exe"], input="".join(json.dumps(c) + "\n" for c in calls), **quiet)
            assert mcp.returncode == 0, mcp
            replies = {reply["id"]: reply for reply in map(json.loads, mcp.stdout.splitlines()) if "id" in reply}
            assert replies[1]["result"]["serverInfo"] == {"name": "hangar", "version": version}, replies[1]
            assert {"task", "places", "run_luau"} <= {tool["name"] for tool in replies[2]["result"]["tools"]}

            assert subprocess.run([app / "Hangar.exe", "--quit"], **quiet).returncode == 0, "--quit failed"
            assert host.wait(10) == 0
        finally:
            if host.poll() is None:
                host.kill()
                host.wait()
    print(f"{archive.name} passed: {archive.stat().st_size / 1024**2:.1f} MB")


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
