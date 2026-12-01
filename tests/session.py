#!/usr/bin/env python3
"""Exercise the Linux terminal and App Server contracts without credentials."""

import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest


BIN = Path(os.getenv("AED_TEST_BIN", "target/debug/aed")).resolve()
ANSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")


def fixture():
    """A strict stdio fixture invoked in place of Codex by the terminal client."""
    source = iter(sys.stdin)

    def message(**fields):
        print(json.dumps(fields), flush=True)

    def next_request(method):
        obj = json.loads(next(source))
        assert obj["method"] == method, obj
        return obj

    def result(req, **body):
        message(id=req["id"], result=body)

    def note(method, **body):
        message(method=method, params={"threadId": "thread-1", **body})

    init = next_request("initialize")
    assert init["params"]["capabilities"]["experimentalApi"]
    result(init)
    next_request("initialized")
    model_a = {
        "id": "model-a", "model": "model-a", "displayName": "Model A",
        "isDefault": True, "supportedReasoningEfforts": [{"reasoningEffort": "plain"}],
    }
    model_b = {
        "id": "model-b", "model": "model-b", "displayName": "Model B",
        "supportedReasoningEfforts": [{"reasoningEffort": "extra"}],
    }
    catalog = next_request("model/list")
    result(catalog, data=[model_a], nextCursor="page-2")
    catalog = next_request("model/list")
    assert catalog["params"]["cursor"] == "page-2"
    result(catalog, data=[model_b], nextCursor=None)

    start = next_request("thread/start")
    assert start["params"]["ephemeral"]
    assert start["params"]["sandbox"] == "workspace-write"
    assert start["params"]["approvalsReviewer"] == "user"
    tools = start["params"]["dynamicTools"]
    assert {tool["name"] for tool in tools} == {"aed_status", "aed_request_resources"}
    result(start, thread={"id": "thread-1"}, model="model-a", reasoningEffort="plain",
           approvalPolicy="on-request", sandbox={"type": "workspaceWrite"})

    flags = next_request("experimentalFeature/list")
    assert flags["params"]["threadId"] == "thread-1"
    result(flags, data=[
        {"name": "multi_agent", "enabled": bool(os.getenv("AED_TEST_DELEGATION"))},
        {"name": "multi_agent_v2", "enabled": False},
    ])
    if os.getenv("AED_TEST_DELEGATION"):
        assert not sys.stdin.read()
        return

    turn = next_request("turn/start")
    assert turn["params"]["threadId"] == "thread-1"
    assert (turn["params"]["model"], turn["params"]["effort"]) == ("model-a", "plain")
    if turn["params"]["input"][0]["text"] == "disconnect fixture":
        return
    result(turn, turn={"id": "turn-1"})

    def tool(request_id, name, arguments, thread="thread-1"):
        message(id=request_id, method="item/tool/call", params={
            "threadId": thread, "turnId": "turn-1", "tool": name,
            "arguments": arguments, "namespace": None,
        })
        reply = json.loads(next(source))
        assert reply["id"] == request_id
        return reply

    assert "error" in tool("wrong-thread", "aed_status", {}, "foreign")
    status = tool("status", "aed_status", {})["result"]
    assert status["success"]
    status = json.loads(status["contentItems"][0]["text"])
    assert status["active"] and status["codex"]["turn_settings"]["model"] == "model-a"
    assert not tool("invalid", "aed_request_resources", {"reason": "malformed"})["result"]["success"]
    assert not tool("mutation", "aed_charge", {})["result"]["success"]
    assert tool("ask", "aed_request_resources", {
        "capability": "extra effort", "reason": "fixture private reason",
    })["result"]["success"]

    message(id="approval-1", method="item/commandExecution/requestApproval", params={
        "threadId": "thread-1", "turnId": "turn-1", "itemId": "command-1",
        "kind": "command", "command": "printf fixture-only", "cwd": "/test",
        "availableDecisions": ["accept", "decline"],
    })
    approval = json.loads(next(source))
    assert approval == {"id": "approval-1", "result": {"decision": "decline"}}
    note("turn/completed", turn={"id": "turn-1", "status": "completed"})

    update = next_request("thread/settings/update")
    assert update["params"] == {"model": "model-b", "effort": "extra", "threadId": "thread-1"}
    message(id=update["id"], error={"code": -32602, "message": "fixture rejection"})
    retry = next_request("thread/settings/update")
    assert retry["params"] == update["params"]
    note("thread/settings/updated", threadSettings={"model": "model-b", "effort": "extra"})
    result(retry)
    turn = next_request("turn/start")
    assert turn["params"]["input"][0]["text"] == "second confidential prompt"
    assert (turn["params"]["model"], turn["params"]["effort"]) == ("model-b", "extra")
    result(turn, turn={"id": "turn-2"})
    note("model/rerouted", turnId="turn-2", toModel="reported-substitute")
    note("item/completed", turnId="turn-2", item={"type": "agentMessage", "text": "fixture second result"})
    note("turn/completed", turn={"id": "turn-2", "status": "completed"})
    assert not sys.stdin.read()


class Terminal:
    def __init__(self, args, env=None, rows=30, columns=105):
        self.pid, self.fd = pty.fork()
        if not self.pid:
            self.resize(rows, columns, 0)
            os.environ.update({"TERM": "xterm-256color", **(env or {})})
            os.execv(BIN, [str(BIN), *args])
        self.raw = bytearray()
        self.checked = 0

    def resize(self, rows, columns, fd=None):
        fcntl.ioctl(self.fd if fd is None else fd, termios.TIOCSWINSZ,
                    struct.pack("HHHH", rows, columns, 0, 0))

    def send(self, data):
        os.write(self.fd, data)

    def _read(self, timeout):
        if not select.select([self.fd], [], [], timeout)[0]:
            return
        try:
            self.raw.extend(os.read(self.fd, 65536))
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            return False
        return True

    def expect(self, needle):
        needle = needle.encode()
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            plain = ANSI.sub(b"", self.raw[self.checked:])
            if needle in plain:
                return
            if self._read(0.05) is False:
                break
        raise AssertionError(f"Missing {needle!r} in {ANSI.sub(b'', self.raw[-1200:])!r}")

    def prompt(self, text):
        self.checked = len(self.raw)
        self.send(b"\r")
        self.expect("Enter Send")
        self.send(b"\x1b[200~" + text.encode() + b"\x1b[201~\r")

    def finish(self, code, restored=True):
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            self._read(0.025)
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.pid = None
                assert os.waitstatus_to_exitcode(status) == code, self.raw[-500:]
                if restored:
                    assert b"\x1b[?1049l" in self.raw
                    assert b"\x1b[?25h" in self.raw
                    flags = termios.tcgetattr(self.fd)[3]
                    assert flags & termios.ICANON and flags & termios.ECHO
                return
        raise AssertionError("AED did not exit")

    def close(self):
        if self.pid:
            os.kill(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)
        os.close(self.fd)


class SessionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = self.enterContext(tempfile.TemporaryDirectory())
        fixture_path = Path(self.tmp, "codex")
        fixture_path.symlink_to(Path(__file__).resolve())
        env_path = str(Path(self.tmp)) + ":" + os.environ["PATH"]
        self.env = {"PATH": env_path}
        self.event_path = Path(self.tmp, "events.jsonl")

    def open(self, *args, **kwargs):
        terminal = Terminal(args, **kwargs)
        self.addCleanup(terminal.close)
        return terminal

    def read_events(self):
        return [json.loads(row) for row in self.event_path.read_text().splitlines()]

    def test_headless_and_terminal_restore(self):
        output = subprocess.check_output([BIN, "demo", "--initial", "0", "--json"])
        self.assertEqual(json.loads(output)["resources"]["condition"]["phase"], "critical")
        terminal = self.open("demo", "--initial", "50", "--cycle", "3600", "--events",
                             str(self.event_path), rows=22, columns=44)
        terminal.expect("50%")
        terminal.send(b"\x1b[200~  \x1b[201~")  # A paste is not a series of strokes.
        terminal.send(b" ")
        terminal.expect("56%")
        # At 44×22 the control sits on row 20, after a 12-row gauge.
        terminal.send(b"\x1b[<0;5;20M")
        terminal.expect("62%")
        terminal.resize(9, 42)
        terminal.expect("━")
        terminal.resize(5, 17)
        terminal.expect("Space Pump")
        os.kill(terminal.pid, signal.SIGTERM)
        terminal.finish(128 + signal.SIGTERM)
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 2)

    def test_managed_boundary_and_rejected_transition(self):
        terminal = self.open("run", "codex", "--tiers", "model-a,model-b", "--initial",
                             "0", "--grace", "1.5", "--cycle", "30", "--events",
                             str(self.event_path), env=self.env)
        terminal.expect("LIVE")
        terminal.prompt("first confidential prompt")
        terminal.expect("CODEX APPROVAL")
        # Leave the approval outstanding while the model target changes.
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            rows = self.read_events()
            if any(row["state"]["codex"]["state"]["pending"] for row in rows):
                break
            time.sleep(0.025)
        else:
            self.fail("expected a pending target change during approval")
        terminal.send(b"n")
        terminal.expect("Turn complete.")
        terminal.prompt("second confidential prompt")
        terminal.expect("fixture rejection")
        terminal.send(b"\r")  # Retry with the restored prompt.
        terminal.expect("fixture second result")
        terminal.send(b"q")
        terminal.finish(0)
        events = self.read_events()
        phases = [row["state"]["codex"] for row in events]
        self.assertTrue(any(row["state"]["transition_rejected"] for row in phases))
        self.assertEqual(phases[-1]["state"]["turn_settings"], {"model": "model-b", "effort": "extra"})
        self.assertEqual(phases[-1]["state"]["reported_reroute"], "reported-substitute")
        self.assertEqual(phases[-1]["resource_request_count"], 1)
        self.assertEqual(phases[-1]["status_read_count"], 1)
        self.assertEqual(events[-1]["state"]["strokes"], 0)
        self.assertNotIn("confidential", self.event_path.read_text())
        self.assertNotIn("fixture private reason", self.event_path.read_text())

    def test_host_delegation_refusal_blocks_startup(self):
        terminal = self.open("run", "codex", env={**self.env, "AED_TEST_DELEGATION": "1"})
        terminal.expect("Codex left multi_agent enabled")
        terminal.finish(1, restored=False)
        self.assertNotIn(b"\x1b[?1049h", terminal.raw)

    def test_disconnect_restores_terminal(self):
        terminal = self.open("run", "codex", env=self.env)
        terminal.expect("LIVE")
        terminal.prompt("disconnect fixture")
        terminal.expect("Codex closed its protocol stream")
        terminal.finish(1)


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "codex":
        fixture()
    else:
        unittest.main()
