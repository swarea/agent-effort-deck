"""Native Windows ConPTY and process-lifecycle tests without credentials."""

import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import sys
import tempfile
import time
import unittest

from winpty import Backend, PtyProcess

from session import ANSI

BIN = Path(os.getenv("AED_TEST_BIN", "target/debug/aed.exe")).resolve()
FIXTURE = Path(__file__).with_name("session.py").resolve()


def wait_for(read, message, seconds=8):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if value := read():
            return value
        time.sleep(0.025)
    raise AssertionError(message)


def process_exited(pid):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    handle = kernel.OpenProcess(0x00100000, False, pid)  # SYNCHRONIZE
    if not handle:
        if ctypes.get_last_error() == 87:  # no process has this ID
            return True
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        return kernel.WaitForSingleObject(handle, 0) == 0
    finally:
        kernel.CloseHandle(handle)


class Terminal:
    def __init__(self, args, env, cwd, size):
        self.pty = PtyProcess.spawn([str(BIN), *args], cwd=str(cwd), env=env,
                                    dimensions=size, backend=str(int(Backend.ConPTY)))
        self.raw = bytearray()

    def read(self, timeout=0.05):
        if not select.select([self.pty], [], [], timeout)[0]:
            return False
        try:
            data = self.pty.read(65536).encode()
            self.raw.extend(data)
            if b"\x1b[c" in data:
                self.pty.write("\x1b[?62c")
        except EOFError:
            return False
        return True

    def expect(self, text):
        def find():
            self.read()
            return text.encode() in ANSI.sub(b"", self.raw)
        try:
            wait_for(find, text)
        except AssertionError as error:
            raise AssertionError(f"Missing {text!r}. Terminal tail: {bytes(self.raw[-1400:])!r}") from error

    def send(self, data):
        self.pty.write(data)

    def finish(self, expected):
        def done():
            self.read()
            return not self.pty.pty.isalive()
        wait_for(done, "AED did not exit", 15)
        while self.read():
            pass
        assert self.pty.exitstatus == expected, bytes(self.raw[-1400:])

    def close(self):
        try:
            self.pty.close(force=True)
        except PermissionError:
            if not process_exited(self.pty.pid):
                raise


class WindowsTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="aed windows ")))
        self.home = self.root / "profile"
        self.home.mkdir()
        self.cwd = self.root / "pane é"
        self.cwd.mkdir()
        wrappers = self.root / "npm shims"
        wrappers.mkdir()
        (wrappers / "codex.cmd").write_text(
            f'@echo off\n"{sys.executable}" "{FIXTURE}" codex %*\n', encoding="utf-8")
        self.env = os.environ.copy()
        for key in ("HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "CODEX_HOME"):
            self.env.pop(key, None)
        self.env.update(PATH=f"{wrappers}{os.pathsep}{self.env['PATH']}",
                        APPDATA=str(self.home / "Roaming"), LOCALAPPDATA=str(self.home / "Local"),
                        USERPROFILE=str(self.home), PYTHONUTF8="1", NO_COLOR="")
        native_home = self.home / ".codex"
        native_home.mkdir()
        (native_home / "AGENTS.md").write_text("Fixture native instruction.\n", encoding="utf-8")
        self.events = self.root / "events.jsonl"

    def open(self, *args, size=(30, 100), cwd=None, **env):
        terminal = Terminal(args, {**self.env, **env}, cwd or self.cwd, size)
        self.addCleanup(terminal.close)
        return terminal

    def cli(self, *args):
        return subprocess.run([BIN, *args], env=self.env, cwd=self.cwd,
                              encoding="utf-8", capture_output=True, check=True, timeout=15).stdout

    def test_demo_accepts_keyboard_and_returns_to_console(self):
        demo = self.open("demo", "--events", str(self.events), size=(16, 44))
        demo.expect("PUMP")
        demo.send(" ")
        wait_for(lambda: '"strokes":1' in self.events.read_text(encoding="utf-8"),
                 "keyboard stroke did not reach the deck")
        demo.send("q")
        demo.finish(0)
        rows = [json.loads(line) for line in self.events.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(rows[-1]["exit_code"], 0)
        self.assertEqual(rows[-1]["state"]["operations"]["local"], {"stroke": 1})

    def test_controller_discovers_pairs_operates_and_reconnects(self):
        owner = self.open("run", "codex", "--events", str(self.events))
        owner.expect("LIVE")
        sessions = self.home / "Local" / "aed" / "sessions"
        lock = sessions / "codex-thread-1.lock"
        wait_for(lock.exists, "Windows session lock never appeared")
        seen = set()

        def new_code():
            owner.read()
            for code in re.findall(rb"Pairing code (\d{6})", ANSI.sub(b"", owner.raw)):
                if code not in seen:
                    seen.add(code)
                    return code.decode()

        # Exercise discovery before there is a resumable record, then the
        # explicit selector after the first controller detaches.
        wait_for(lambda: "codex:thread-1" in self.cli("sessions"),
                 "open thread was missing from the session listing")
        for selector in ((), ("codex:thread-1",)):
            panel = self.open("control", *selector, size=(18, 55))
            panel.expect("Enter the code shown")
            panel.send(wait_for(new_code, "owner did not render the pairing code"))
            panel.expect("Q Detach")
            panel.send(" ")
            expected = len(seen)
            def stroking():
                return f'"remote_strokes":{expected}' in self.events.read_text(encoding="utf-8")
            wait_for(stroking, "remote stroke did not reach the owner")
            panel.send("q")
            panel.finish(0)
            time.sleep(0.5)  # Pump refill between the two physical strokes.
        owner.send("q")
        owner.finish(0)
        self.assertFalse(lock.exists())
        self.assertFalse(list(sessions.glob("*.json")))

    def test_descendant_is_reaped_after_host_exit(self):
        marker = self.root / "descendant"
        owner = self.open("run", "codex", AED_TEST_PIPE="descendant",
                          AED_TEST_PIPE_MARKER=str(marker))
        owner.expect("exited while its protocol stream was still open")
        owner.finish(1)
        child = int(marker.read_text())
        wait_for(lambda: process_exited(child), "job did not reap the descendant")

    def test_record_resumes_from_the_same_windows_directory(self):
        owner = self.open("run", "codex", "--instrument", "accumulator",
                          AED_TEST_CODEX_PREFERRED="1", AED_TEST_CODEX_SHORT_TURN="1")
        owner.expect("LIVE")
        owner.send("\r")
        owner.expect("Enter Send")
        owner.send("fixture prompt")
        owner.expect("fixture prompt")
        owner.send("\r")
        owner.expect("native fixture reply")
        owner.send(" ")
        owner.expect("PRESSURISING")
        owner.send("q")
        owner.finish(0)
        record_file = self.home / "Local" / "aed" / "sessions" / "codex-thread-1.json"
        record = json.loads(record_file.read_text(encoding="utf-8"))
        self.assertEqual(record["instrument"], "accumulator")
        self.assertGreater(record["instrument_state"]["stored_percent"], 0)
        resumed = self.open("run", "codex", "--resume", "thread-1",
                            cwd=self.cwd.with_name(self.cwd.name.upper()),
                            AED_TEST_CODEX_PREFERRED="1", AED_TEST_CODEX_RESUME="1")
        resumed.expect("VALVE SHUT")
        resumed.send("q")
        resumed.finish(0)

    def test_crash_releases_the_lock_and_kills_the_job(self):
        marker = self.root / "descendant"
        owner = self.open("run", "codex", AED_TEST_PIPE="owner-crash",
                          AED_TEST_PIPE_MARKER=str(marker))
        owner.expect("LIVE")
        wait_for(marker.exists, "fixture did not launch its descendant")
        child = int(marker.read_text())
        lock = self.home / "Local" / "aed" / "sessions" / "codex-thread-1.lock"
        wait_for(lock.exists, "session lock never appeared")

        competitor = self.open("run", "codex")
        competitor.expect("already open in another AED")
        competitor.finish(1)
        os.kill(owner.pty.pid, signal.SIGTERM)
        wait_for(lambda: process_exited(child), "crashed owner left a running descendant")
        self.assertTrue(lock.exists())
        reopened = self.open("run", "codex")
        reopened.expect("LIVE")
        reopened.send("q")
        reopened.finish(0)


if __name__ == "__main__":
    unittest.main()
