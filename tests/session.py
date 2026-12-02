#!/usr/bin/env python3
"""Exercise AED in a POSIX terminal against credential-free host fixtures."""

import contextlib
import errno
import faulthandler
import json
import os
from pathlib import Path
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import warnings

if os.name != "nt":
    import fcntl
    import pty
    import termios


BIN = Path(os.getenv("AED_TEST_BIN", "target/debug/aed")).resolve()
ANSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")


# Pane and parent-agent identity that a managed host must not inherit.
INHERITED_IDENTITY = (
    "HERDR_PANE_ID", "HERDR_TAB_ID", "HERDR_WORKSPACE_ID", "HERDR_SOCKET_PATH", "CODEX_THREAD_ID",
    "CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR", "CLAUDE_CODE_SESSION_ATTENDED", "CLAUDE_PID", "CLAUDE_EFFORT",
    "AI_AGENT", "TRACEPARENT", "CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_CODE_MESSAGING_TOKEN",
    "PI_SESSION_ID", "PI_SESSION_FILE", "PI_PROVIDER", "PI_MODEL", "PI_REASONING_LEVEL",
)


def report_child_environment():
    if not (path := os.getenv("AED_TEST_CHILD_ENV")):
        return
    names = (*INHERITED_IDENTITY, "HERDR_ENV", "HERDR_BIN_PATH", "TERM", "PATH", "HTTPS_PROXY",
             "CLAUDE_CONFIG_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR", "ANTHROPIC_BASE_URL",
             "OPENAI_BASE_URL")
    Path(path).write_text(json.dumps({name: os.getenv(name) for name in names}))


def fixture():
    """A strict stdio fixture invoked in place of Codex by the terminal client."""
    report_child_environment()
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
    if stall := os.getenv("AED_TEST_STALL"):
        Path(stall).touch()
        assert not sys.stdin.read()
        return
    result(init)
    next_request("initialized")
    account = next_request("account/read")
    assert account["params"] == {"refreshToken": False}
    if os.getenv("AED_TEST_NO_AUTH"):
        result(account, requiresOpenaiAuth=True, account=None)
        assert not sys.stdin.read()
        return
    details = os.getenv("AED_TEST_CODEX_DETAILS")
    if details:
        result(account, requiresOpenaiAuth=True, account={
            "type": "chatgpt", "planType": "fixture-plan", "email": "private-fixture-account"})
    else:
        result(account, requiresOpenaiAuth=False, account=None)
    config = next_request("config/read")
    preferred = bool(os.getenv("AED_TEST_CODEX_PREFERRED"))
    result(config, config={"model": "model-b" if preferred else "model-a",
                           "developer_instructions": "Fixture native instruction."})
    catalog = next_request("model/list")
    model_a = {
        "id": "model-a", "model": "model-a", "displayName": "Model A",
        "isDefault": True, "supportedReasoningEfforts": [{"reasoningEffort": "plain"}],
    }
    model_b = {
        "id": "model-b", "model": "model-b", "displayName": "Model B",
        "supportedReasoningEfforts": [{"reasoningEffort": "extra"}],
    }
    result(catalog, data=[model_a], nextCursor="page-2")
    catalog = next_request("model/list")
    assert catalog["params"]["cursor"] == "page-2"
    result(catalog, data=[model_b], nextCursor=None)

    if os.getenv("AED_TEST_CODEX_RESUME"):
        resume = next_request("thread/resume")
        assert resume["params"]["threadId"] == "thread-1", resume
        assert (resume["params"]["model"], resume["params"]["config"]) == (
            "model-b", {"model_reasoning_effort": "extra"}), resume
        result(resume, thread={"id": "thread-1"}, model="model-b", reasoningEffort="extra",
               approvalPolicy="never", sandbox={"type": "readOnly"})
        flags = next_request("experimentalFeature/list")
        result(flags, data=[{"name": "multi_agent", "enabled": False},
                            {"name": "multi_agent_v2", "enabled": False}])
        assert not sys.stdin.read()
        return
    start = next_request("thread/start")
    assert start["params"]["ephemeral"] is False
    assert start["params"]["developerInstructions"].startswith("Fixture native instruction.\n\n")
    assert {"sandbox", "approvalPolicy", "approvalsReviewer", "permissions"}.isdisjoint(start["params"])
    tools = start["params"]["dynamicTools"]
    assert {tool["name"] for tool in tools} == {"aed_status", "aed_request_resources"}
    model = model_b if preferred else model_a
    assert start["params"]["model"] == model["model"]
    result(start, thread={"id": "thread-1"}, model=model["model"],
           reasoningEffort=model["supportedReasoningEfforts"][0]["reasoningEffort"],
           approvalPolicy="never", sandbox={"type": "readOnly"})

    flags = next_request("experimentalFeature/list")
    assert flags["params"]["threadId"] == "thread-1"
    result(flags, data=[
        {"name": "multi_agent", "enabled": bool(os.getenv("AED_TEST_DELEGATION"))},
        {"name": "multi_agent_v2", "enabled": False},
    ])
    if os.getenv("AED_TEST_CODEX_SHORT_TURN"):
        turn = next_request("turn/start")
        assert (turn["params"]["model"], turn["params"]["effort"]) == ("model-b", "extra")
        assert turn["params"]["input"][0]["text"] == "fixture prompt"
        result(turn, turn={"id": "turn-1"})
        note("item/agentMessage/delta", turnId="turn-1", itemId="message-1",
             delta="native fixture reply")
        note("turn/completed", turn={"id": "turn-1", "status": "completed"})
        assert not sys.stdin.read()
        return
    if os.getenv("AED_TEST_DELEGATION") or preferred:
        assert not sys.stdin.read()
        return

    if mode := os.getenv("AED_TEST_PIPE"):
        marker = Path(os.environ["AED_TEST_PIPE_MARKER"])
        if mode == "burst":
            assert not sys.stdin.read()
            for _ in range(300):
                message(method="fixture/noise", params={"padding": "x" * 8192})
            marker.touch()
            return
        if mode == "stalled":
            marker.write_text(str(os.getpid()))
            while True:
                time.sleep(60)
        if os.name == "nt":
            child = subprocess.Popen(
                [sys.executable, "-c", "import time; time.sleep(60)"],
                stdin=sys.stdin, stdout=sys.stdout, stderr=sys.stderr)
            marker.write_text(str(child.pid))
            if mode == "owner-crash":
                sys.stdin.read()
            os._exit(0)
        # The leader exits while a same-group descendant owns both pipes.
        # The descendant ignores TERM so the fixture exercises final group cleanup.
        pid = os.fork()
        if pid == 0:
            if mode == "detached":
                os.setsid()
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
            partial = marker.with_suffix(".partial")
            partial.write_text(str(os.getpid()))
            partial.replace(marker)
            while True:
                time.sleep(60)
        deadline = time.monotonic() + 3
        while not marker.exists():
            assert time.monotonic() < deadline
            time.sleep(0.01)
        os._exit(0)

    if details:
        req = next_request("account/rateLimits/read")
        primary = {"limitId": "codex", "limitName": "Codex", "primary":
                   {"usedPercent": 24, "windowDurationMins": 300}}
        other = {"limitId": "extra", "limitName": "Separate", "secondary":
                 {"usedPercent": 55, "windowDurationMins": 10_080}}
        message(method="account/rateLimits/updated", params={
            "rateLimits": {**primary, "primary": {"usedPercent": 73, "windowDurationMins": 300}}})
        result(req, rateLimits=primary, rateLimitsByLimitId={"codex": primary, "extra": other},
               ordinaryUsageAllowed=True, accountId="private-fixture-id")
        for stage, mode in (("lost", None), ("restored", "chatgpt"), ("changed", "apikey")):
            deadline = time.monotonic() + 10
            while not Path(details, stage).exists():
                assert time.monotonic() < deadline
                time.sleep(0.01)
            message(method="account/updated", params={"authMode": mode, "planType": None})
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
    assert status["active"] and status["host"]["turn_settings"]["model"] == "model-a"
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
    note("turn/completed", turn={"id": "turn-2", "status": "failed", "error": {
        "message": "limit", "codexErrorInfo": "usageLimitExceeded", "additionalDetails": None}})
    assert not sys.stdin.read()


def claude_fixture():
    """A strict stream-json fixture invoked in place of Claude Code."""
    report_child_environment()
    args = sys.argv[1:]
    assert args[args.index("--disallowedTools") + 1] == "Agent,Task,Workflow", args
    assert "stdio" in args
    source = iter(sys.stdin)
    counter = iter(range(1, 100))

    def emit(**fields):
        print(json.dumps(fields), flush=True)

    def read():
        return json.loads(next(source))

    def control(subtype):
        obj = read()
        assert obj["type"] == "control_request" and obj["request"]["subtype"] == subtype, obj
        return obj

    def ok(req, **response):
        emit(type="control_response", response={
            "subtype": "success", "request_id": req["request_id"], "response": response})

    def ask(**request):
        request_id = f"cli-{next(counter)}"
        emit(type="control_request", request_id=request_id, request=request)
        reply = read()
        assert reply["type"] == "control_response", reply
        assert reply["response"]["request_id"] == request_id, reply
        return reply["response"].get("response", {})

    def switch(to_model, source_kind):
        return ask(subtype="hook_callback", callback_id="aed_model_switch", input={
            "hook_event_name": "PreModelSwitch", "from_model": "", "to_model": to_model,
            "requested_model": to_model, "source": source_kind,
        })["hookSpecificOutput"]["permissionDecision"]

    def settings(model, effort):
        ok(control("get_settings"), applied={"model": model, "effort": effort, "ultracode": False})

    init = control("initialize")
    assert init["request"]["sdkMcpServers"] == ["aed"]
    assert {"PreModelSwitch", "PostToolUse"} <= set(init["request"]["hooks"])
    ok(init, hooks_applied=True, hook_on_failure_supported=True,
       account={"apiProvider": os.getenv("AED_TEST_PROVIDER", "fixture-host"),
                "subscriptionType": "fixture-subscription" if os.getenv("AED_TEST_CLAUDE_DETAILS") else None,
                "email": "private-fixture-account"}, models=[
        {"value": "big", "resolvedModel": "m-big", "supportedEffortLevels": ["low", "high"]},
        {"value": "small", "resolvedModel": "m-small", "supportedEffortLevels": ["low"]},
        {"value": "plain", "resolvedModel": "m-plain"},
    ])
    if "--no-session-persistence" in args:
        assert not sys.stdin.read()
        return
    if "--resume" in args:
        if os.getenv("AED_TEST_PROVIDER"):
            assert not sys.stdin.read()
            return
        # The recorded deck stands at m-big / low; AED applies it on resume.
        assert args[args.index("--resume") + 1] == os.environ["AED_TEST_SESSION"]
        req = control("apply_flag_settings")
        assert req["request"]["settings"] == {
            "model": "m-big", "effortLevel": "low", "ultracode": False}, req
        assert switch("m-big", "sdk") == "allow"
        ok(req)
        settings("m-big", "low")
        assert not sys.stdin.read()
        return
    if expected_home := os.getenv("AED_TEST_CLAUDE_DEFAULT"):
        assert os.environ["CLAUDE_CONFIG_DIR"] == expected_home
        settings("m-big", "low")
    session_id = args[args.index("--session-id") + 1]
    Path(os.environ["AED_TEST_SESSION_FILE"]).write_text(session_id)
    # Model and effort arrive in one request.
    req = control("apply_flag_settings")
    assert req["request"]["settings"] == {
        "model": "m-big", "effortLevel": "high", "ultracode": False}, req
    assert switch("m-big", "sdk") == "allow"
    ok(req)
    settings("m-big", "high")

    if os.getenv("AED_TEST_CLAUDE_DETAILS"):
        usage = control("get_usage")
        assert usage["request"]["skip_behaviors"] is True
        ok(usage, rate_limits_available=True, rate_limits={"five_hour": {
            "utilization": 25.5, "resets_at": "2027-01-01T00:00:00Z"}})
        emit(type="rate_limit_event", rate_limit_info={"status": "allowed_warning",
             "rateLimitType": "five_hour", "overageStatus": "rejected"})
        assert not sys.stdin.read()
        return

    turn = read()
    assert turn["type"] == "user" and turn["message"]["content"] == "first confidential prompt"
    emit(type="system", subtype="init", model="m-big", claude_code_version="9.9.9-fixture",
         tools=["Bash", "mcp__aed__aed_status"])
    assert switch("m-other", "command") == "deny"
    listed = ask(subtype="mcp_message", server_name="aed",
                 message={"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
    assert {tool["name"] for tool in listed["mcp_response"]["result"]["tools"]} == {
        "aed_status", "aed_request_resources"}
    called = ask(subtype="mcp_message", server_name="aed", message={
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "aed_status", "arguments": {}}})
    status = json.loads(called["mcp_response"]["result"]["content"][0]["text"])
    assert status["host"]["applies_at"] == "next_model_call", status
    assert status["host"]["blocked_switches"] == 1, status
    allowed = ask(subtype="can_use_tool", tool_name="mcp__aed__aed_request_resources", input={})
    assert allowed["behavior"] == "allow"
    decision = ask(subtype="can_use_tool", tool_name="Bash", input={"command": "printf fixture-only"})
    assert decision["behavior"] == "deny", decision
    # No tier change or critical period yet, so the tool result gets no note.
    note = ask(subtype="hook_callback", callback_id="aed_transition",
               input={"hook_event_name": "PostToolUse"})
    assert "hookSpecificOutput" not in note, note
    # The host retries a rate-limited call, then a switch from a fallback.
    emit(type="system", subtype="api_retry", attempt=1, max_retries=3, retry_delay_ms=500,
         error_status=429, error="rate_limit")
    ask(subtype="hook_callback", callback_id="aed_model_switched", input={
        "hook_event_name": "PostModelSwitch", "from_model": "m-big", "to_model": "m-served",
        "source": "auto"})
    emit(type="assistant", parent_tool_use_id=None, message={
        "id": "msg-1", "model": "m-served",
        "usage": {"input_tokens": 2, "cache_read_input_tokens": 900,
                  "cache_creation_input_tokens": 40, "output_tokens": 7},
        "content": [{"type": "text", "text": "fixture first result"}]})
    emit(type="result", subtype="success", is_error=False,
         usage={"input_tokens": 3, "output_tokens": 4})
    # After the turn AED re-reads the host and restores drifted settings.
    settings("m-big", "low")
    req = control("apply_flag_settings")
    assert req["request"]["settings"] == {"effortLevel": "high", "ultracode": False}, req
    ok(req)
    settings("m-big", "high")
    assert not sys.stdin.read()


# Pi's catalog: two models with the levels Pi reports for them, and one it
# lists but refuses to select.
PI_LEVELS = {"fixture/big": ["off", "low", "high"], "fixture/small": ["off"]}


def pi_model(reference):
    provider, model_id = reference.split("/")
    return {"id": model_id, "name": f"Fixture {model_id.title()}", "api": "openai-completions",
            "provider": provider, "baseUrl": "http://fixture.invalid", "reasoning": model_id == "big",
            "input": ["text"], "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 1000, "maxTokens": 100}


def pi_fixture():
    """A strict `pi --mode rpc` fixture in the shapes Pi 1.7.0 produced."""
    report_child_environment()
    args = sys.argv[1:]
    assert args[:3] == ["--mode", "rpc", "-ne"], args
    source = iter(sys.stdin)
    scenario = os.getenv("AED_TEST_PI", "default")

    def emit(**fields):
        print(json.dumps(fields), flush=True)

    def read(kind):
        obj = json.loads(next(source))
        assert obj.get("type") == kind, (kind, obj)
        return obj

    def respond(cmd, data=None, error=None):
        body = {"id": cmd["id"], "type": "response", "command": cmd["type"],
                "success": error is None}
        if error:
            body["error"] = error
        elif data is not None:
            body["data"] = data
        emit(**body)

    if "--no-session" in args:
        assert "-e" not in args, args
        listed = read("get_available_models")
        respond(listed, {"models": [pi_model(ref) for ref in (*PI_LEVELS, "fixture/gated")]})
        for reference, levels in PI_LEVELS.items():
            chosen = read("set_model")
            assert f"{chosen['provider']}/{chosen['modelId']}" == reference, chosen
            respond(chosen, pi_model(reference))
            respond(read("get_available_thinking_levels"), {"levels": levels})
        respond(read("set_model"), error="No API key for fixture/gated")
        assert not sys.stdin.read()
        return

    extension = Path(args[args.index("-e") + 1])
    assert extension.stat().st_mode & 0o777 == 0o600
    assert extension.parent.stat().st_mode & 0o777 == 0o700
    text = extension.read_text()
    assert "aed:approve" in text and "aed_request_resources" in text and "__AED_" not in text
    if record := os.getenv("AED_TEST_PI_EXTENSION"):
        Path(record).write_text(str(extension))
    # AED's instructions travel in its extension, leaving Pi's own
    # --append-system-prompt and APPEND_SYSTEM.md to the user.
    assert "--append-system-prompt" not in args, args
    assert "This session runs under Agent Effort Deck" in text
    assert "before_agent_start" in text
    # Reads outside the working directory need the operator.
    assert 'new Set(["read", "ls"])' in text and "inWorkingDirectory" in text
    if scenario == "resume":
        session_id = args[args.index("--session") + 1]
        assert session_id == os.environ["AED_TEST_SESSION"], args
    else:
        session_id = args[args.index("--session-id") + 1]
        Path(os.environ["AED_TEST_SESSION_FILE"]).write_text(session_id)
    state = {"model": "fixture/small" if scenario in ("main", "resume") else "fixture/big",
             "level": "off" if scenario in ("main", "resume") else "low"}

    def ui(method, **fields):
        request_id = f"ui-{method}-{fields.get('title', '')}-{time.monotonic_ns()}"
        emit(type="extension_ui_request", id=request_id, method=method, **fields)
        return request_id

    if scenario != "noext":
        ui("setStatus", statusKey="aed", statusText=json.dumps({
            "protocol": 2, "event": "ready", "version": "1.7.0-fixture", "sessionId": session_id,
            "tools": ["read", "bash", "edit", "write", "aed_status", "aed_request_resources"]}))
    ui("notify", message="fire and forget", notifyType="info")

    def get_state():
        respond(read("get_state"), {
            "model": pi_model(state["model"]), "thinkingLevel": state["level"],
            "isStreaming": False, "isCompacting": False, "sessionId": session_id,
            "messageCount": 0, "pendingMessageCount": 0})

    def set_model(reference):
        cmd = read("set_model")
        assert f"{cmd['provider']}/{cmd['modelId']}" == reference, cmd
        state["model"] = reference
        if state["level"] not in PI_LEVELS[reference]:
            state["level"] = "off"
            emit(type="thinking_level_changed", level="off")
        respond(cmd, pi_model(reference))

    def set_level(level, applied=None):
        cmd = read("set_thinking_level")
        assert cmd["level"] == level, cmd
        applied = applied or level  # Pi clamps without an error.
        if applied != state["level"]:
            state["level"] = applied
            emit(type="thinking_level_changed", level=applied)
        respond(cmd)

    get_state()
    if scenario == "noext":
        assert not sys.stdin.read()
        return
    if scenario in ("default", "identity"):
        set_level("high")
        get_state()
        assert not sys.stdin.read()
        return
    if scenario == "clamp":
        set_level("high", applied="low")
        get_state()
        assert not sys.stdin.read()
        return
    if scenario == "resume":
        assert not sys.stdin.read()
        return

    assert scenario == "main", scenario
    set_model("fixture/big")
    set_level("off")
    get_state()
    prompt = read("prompt")
    assert prompt["message"] == "first confidential prompt", prompt
    respond(prompt, {"disposition": "started"})
    emit(type="agent_start")
    emit(type="turn_start")

    def turn():
        """The extension asks before a model request starts."""
        return ui("input", title="aed:turn", placeholder=json.dumps({"protocol": 2}),
                  timeout=45000)

    # Nothing is changing, so AED lets the request go at once.
    first = turn()
    answer = read("extension_ui_response")
    assert (answer["id"], answer["value"]) == (first, "go"), answer

    def reply(content, stop, served):
        provider, model = state["model"].split("/")
        message = {"role": "assistant", "content": content, "api": "openai-completions",
                   "provider": provider, "model": model,
                   "usage": {"input": 10, "output": 2, "cacheRead": 5, "cacheWrite": 0,
                             "reasoning": 0, "totalTokens": 17,
                             "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0,
                                      "total": 0}},
                   "stopReason": stop, "timestamp": 1, "responseId": "resp",
                   "responseModel": served, "thinkingLevel": state["level"]}
        emit(type="message_end", message=message)

    def ask(tool, arguments=None):
        payload = {"protocol": 2, "toolCallId": "call-0"}
        if arguments is not None:
            payload["arguments"] = arguments
        request_id = ui("input", title=f"aed:{tool}", placeholder=json.dumps(payload),
                        timeout=30000)
        answer = read("extension_ui_response")
        assert answer["id"] == request_id, answer
        return answer

    reply([{"type": "toolCall", "id": "call-0", "name": "aed_status", "arguments": {}}],
          "toolUse", "served-big")
    status = json.loads(ask("aed_status")["value"])
    assert status["ok"], status
    status = json.loads(status["text"])
    assert status["host"]["host"] == "pi" and status["host"]["applies_at"] == "next_model_call"
    assert status["host"]["confirmed"] == {"model": "fixture/big", "effort": "off"}, status
    assert status["host"]["host_version"] == "1.7.0-fixture"
    assert not json.loads(ask("aed_request_resources", {"reason": "malformed"})["value"])["ok"]
    assert json.loads(ask("aed_request_resources", {
        "capability": "extra effort", "reason": "fixture private reason"})["value"])["ok"]
    # No AED tool adds charge, and dialogs from elsewhere are cancelled.
    assert ask("aed_charge", {})["cancelled"] is True
    foreign = ui("select", title="Pick one", options=["a", "b"])
    assert read("extension_ui_response") == {
        "type": "extension_ui_response", "id": foreign, "cancelled": True}
    emit(type="auto_retry_start", attempt=1, maxAttempts=3, delayMs=10,
         errorMessage="529 overloaded")

    def approval(command):
        request_id = ui("confirm", title="aed:approve", message=json.dumps({
            "protocol": 2, "toolCallId": "call-1", "toolName": "bash",
            "input": {"command": command}}))
        answer = read("extension_ui_response")
        assert answer["id"] == request_id, answer
        return answer

    assert approval("printf fixture-only")["confirmed"] is True
    # The deck runs out of grace while the run works. A model request that
    # starts while the change is half applied is held until AED has the
    # whole target confirmed: AED must send the level and read the state
    # before it answers.
    cmd = read("set_model")
    assert f"{cmd['provider']}/{cmd['modelId']}" == "fixture/small", cmd
    state["model"] = "fixture/small"
    respond(cmd, pi_model("fixture/small"))
    held = turn()
    set_level("off")
    get_state()
    answer = read("extension_ui_response")
    assert (answer["id"], answer["value"]) == (held, "go"), answer
    emit(type="message_update", assistantMessageEvent={
        "type": "text_delta", "contentIndex": 0, "delta": "fixture first"})
    reply([{"type": "text", "text": "fixture first result"},
           {"type": "toolCall", "id": "call-2", "name": "bash", "arguments": {}}],
          "toolUse", "served-small")
    request_id = ui("confirm", title="aed:approve", message=json.dumps({
        "protocol": 2, "toolCallId": "call-2", "toolName": "bash",
        "input": {"command": "sleep 60"}}))
    abort = read("abort")
    emit(type="tool_execution_end", toolCallId="call-2", toolName="bash", isError=True,
         result={"content": [{"type": "text", "text": "Operation aborted"}], "details": {}})
    emit(type="agent_settled", aborted=True)
    respond(abort)
    respond(read("get_session_stats"), {
        "sessionId": session_id, "tokens": {"input": 20, "output": 4, "cacheRead": 5,
                                            "cacheWrite": 0, "total": 29}, "cost": 0})
    get_state()
    # The abort settled the pending approval; a late answer is not expected.
    assert not sys.stdin.read(), request_id


# Each terminal's reader thread runs while the next one is forked. The child
# only sets its size and environment before exec, so it takes no lock a
# reader could hold.
warnings.filterwarnings("ignore", r".*use of forkpty\(\) may lead to deadlocks",
                        DeprecationWarning)

# Seconds the pump's chamber takes to refill, with a margin: a stroke
# after this delivers in full.
PUMP_REFILL = 0.5


def process_exited(pid):
    if sys.platform.startswith("linux"):
        try:
            # PID 1 may have yet to reap an orphaned zombie.
            state = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
        except FileNotFoundError:
            return True
    else:
        state = subprocess.run(["ps", "-p", str(pid), "-o", "stat="],
                               text=True, capture_output=True).stdout.strip()
    return not state or state.startswith("Z")


class Terminal:
    def __init__(self, args, env=None, rows=30, columns=105, kitty=False):
        self.kitty = kitty
        self.pid, self.fd = pty.fork()
        if not self.pid:
            self.resize(rows, columns, 0)
            os.environ.update({"TERM": "xterm-256color", **(env or {})})
            os.execv(BIN, [str(BIN), *args])
        self.raw = bytearray()
        self.checked = 0
        self.closed = False
        self.closing = False
        self.arrived = threading.Condition()
        # Read continuously, as a terminal emulator does. A pane left unread
        # fills its pseudo-terminal's output buffer, which is small on
        # macOS, and AED then waits in a write instead of working.
        self.reader = threading.Thread(target=self._pump, daemon=True)
        self.reader.start()

    def resize(self, rows, columns, fd=None):
        fcntl.ioctl(self.fd if fd is None else fd, termios.TIOCSWINSZ,
                    struct.pack("HHHH", rows, columns, 0, 0))

    def send(self, data):
        os.write(self.fd, data)

    def _pump(self):
        while not self.closing:
            # Wait briefly, so a terminal closed from this side is never
            # still being read: an unfinished read would keep it open.
            if not select.select([self.fd], [], [], 0.05)[0]:
                continue
            try:
                data = os.read(self.fd, 65536)
            except OSError:  # Linux reports a closed terminal as EIO.
                data = b""
            with self.arrived:
                if not data:  # macOS reports it as EOF.
                    self.closed = True
                    self.arrived.notify_all()
                    return
                self.raw.extend(data)
                self.arrived.notify_all()
            # Answer the keyboard protocol query as a terminal would.
            if b"\x1b[c" in data:
                # "full" grants key event types (3); "partial", like some
                # multiplexers, grants only disambiguation (1).
                flags = {"full": b"\x1b[?3u", "partial": b"\x1b[?1u"}.get(self.kitty, b"")
                with contextlib.suppress(OSError):
                    os.write(self.fd, flags + b"\x1b[?62c")

    def _read(self, timeout):
        """True when output arrives within the timeout, False once the terminal closed."""
        with self.arrived:
            size = len(self.raw)
            self.arrived.wait_for(lambda: self.closed or len(self.raw) > size, timeout)
            if len(self.raw) > size:
                return True
            return False if self.closed else None

    def threads(self):
        """What each thread of the AED process is doing, for a failure report."""
        threads = []
        for thread in Path(f"/proc/{self.pid}/task").glob("*"):
            try:
                name = (thread / "comm").read_text().strip()
                wait = (thread / "wchan").read_text().strip()
                state = (thread / "stat").read_text().rsplit(")", 1)[1].split()[0]
            except FileNotFoundError:
                continue
            threads.append(f"{name} {state} {wait}")
        return threads

    def expect(self, needle):
        needle = needle.encode()
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            plain = ANSI.sub(b"", self.raw[self.checked:])
            if needle in plain:
                return
            if self._read(0.05) is False:
                break
        # A closed terminal and blocked threads tell a stall from a lost input.
        raise AssertionError(f"Missing {needle!r} after {len(self.raw) - self.checked} new bytes "
                             f"(closed: {self.closed}); threads {self.threads()!r}; "
                             f"tail {ANSI.sub(b'', self.raw[-1200:])!r}")

    def prompt(self, text):
        self.checked = len(self.raw)
        self.send(b"\r")
        self.expect("Enter Send")
        # Press Enter once the paste is in the draft, as a person would; a
        # paste the kernel splits must not take the Enter with it.
        self.checked = len(self.raw)
        self.send(b"\x1b[200~" + text.encode() + b"\x1b[201~")
        self.expect(text[:12])
        self.send(b"\r")

    def finish(self, code, restored=True):
        # AED may spend up to ten seconds writing its record and log at
        # exit when the disk is slow; that is by design, not a hang.
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            self._read(0.025)
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.pid = None
                # The child can exit before its last output is read; drain it
                # before checking that the terminal was restored.
                while self._read(0.05):
                    pass
                assert os.waitstatus_to_exitcode(status) == code, self.raw[-500:]
                if restored:
                    assert b"\x1b[?1049l" in self.raw
                    assert b"\x1b[?25h" in self.raw
                    flags = termios.tcgetattr(self.fd)[3]
                    assert flags & termios.ICANON and flags & termios.ECHO
                return
        raise AssertionError(f"AED did not exit. Threads: {self.threads()!r}")

    def hang_up(self):
        """Closes the terminal from this side, as a closed pane or window does."""
        self.closing = True
        self.reader.join()
        os.close(self.fd)

    def close(self):
        if self.pid:
            # Ask first, as a closing terminal would, so AED stops its own
            # host. A killed AED leaves its host holding this terminal.
            os.kill(self.pid, signal.SIGTERM)
            deadline = time.monotonic() + 5
            while self.pid and time.monotonic() < deadline:
                with contextlib.suppress(OSError):
                    self._read(0.05)
                if os.waitpid(self.pid, os.WNOHANG)[0]:
                    self.pid = None
            if self.pid:
                os.kill(self.pid, signal.SIGKILL)
                os.waitpid(self.pid, 0)
                self.pid = None
        if self.closing:
            return
        # The reader ends when the terminal closes. It stops before the
        # descriptor is released, so it never reads a reused number.
        self.reader.join(2)
        self.closing = True
        self.reader.join()
        # macOS blocks closing a terminal another process still holds.
        closing = threading.Thread(target=os.close, args=(self.fd,), daemon=True)
        closing.start()
        closing.join(5)
        if closing.is_alive():
            raise AssertionError("another process still holds the closed terminal")


class SessionTests(unittest.TestCase):
    def setUp(self):
        # A stalled test reports where it stalled instead of holding CI.
        # A signal cannot do this: macOS blocked uninterruptibly closing a
        # pseudo-terminal.
        faulthandler.dump_traceback_later(120, exit=True)
        self.addCleanup(faulthandler.cancel_dump_traceback_later)
        # macOS's per-user temporary directory is too long for the socket
        # paths these tests expect beside the session records.
        base = os.path.realpath("/tmp") if sys.platform == "darwin" else None
        self.tmp = self.enterContext(tempfile.TemporaryDirectory(dir=base))
        for host in ("codex", "claude", "pi"):
            Path(self.tmp, host).symlink_to(Path(__file__).resolve())
        env_path = str(Path(self.tmp)) + ":" + os.environ["PATH"]
        self.session_file = Path(self.tmp, "session-id")
        self.config_file = Path(self.tmp, "config", "aed", "config.toml")
        Path(self.tmp, "run").mkdir(mode=0o700)
        self.env = {"PATH": env_path, "XDG_STATE_HOME": str(Path(self.tmp, "state")),
                    "XDG_RUNTIME_DIR": str(Path(self.tmp, "run")),
                    "XDG_CONFIG_HOME": str(self.config_file.parents[1]), "NO_COLOR": "",
                    "AED_TEST_SESSION_FILE": str(self.session_file)}
        self.event_path = Path(self.tmp, "events.jsonl")

    def open(self, *args, **kwargs):
        terminal = Terminal(args, **kwargs)
        self.addCleanup(terminal.close)
        return terminal

    def wait_for(self, condition, seconds=6):
        deadline = time.monotonic() + seconds
        while not condition():
            self.assertLess(time.monotonic(), deadline, "condition not reached")
            time.sleep(0.02)

    def read_events(self):
        """State lines of the event log, without its header."""
        # The last line may still be being written.
        rows = [json.loads(row) for row in self.event_path.read_text().splitlines(True)
                if row.endswith("\n")]
        return [row for row in rows if row.get("event") != "run"]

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
        time.sleep(PUMP_REFILL)
        terminal.send(b"\x1b[<0;5;20M")
        terminal.expect("62%")
        terminal.resize(9, 42)
        terminal.expect("━")
        terminal.resize(5, 17)
        terminal.expect("Space Pump")
        os.kill(terminal.pid, signal.SIGTERM)
        terminal.finish(128 + signal.SIGTERM)
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 2)
        # The log opens with a header and scripts/trace.py reads it.
        header = json.loads(self.event_path.read_text().splitlines()[0])
        self.assertEqual((header["event"], header["schema"], header["mode"]), ("run", 1, "simulation"))
        summary = json.loads(subprocess.check_output(
            [sys.executable, str(Path(__file__).parent.parent / "scripts" / "trace.py"),
             str(self.event_path), "--json"]))
        self.assertEqual(summary["operator_actions"], 2)
        self.assertEqual(summary["operator_actions_by_activity"], {"simulation": 2})

    def test_held_key_is_one_stroke(self):
        terminal = self.open("demo", "--initial", "50", "--cycle", "3600", "--events",
                             str(self.event_path))
        terminal.expect("50%")
        terminal.send(b" " * 12)  # Autorepeat from a held Space.
        terminal.expect("56%")
        # Each tap waits for the previous one to show, as a person's would;
        # otherwise a stalled test machine delivers both at once.
        for shown in ("62%", "68%"):
            time.sleep(PUMP_REFILL)
            terminal.send(b" ")
            terminal.expect(shown)
        terminal.send(b"q")
        terminal.finish(0)
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 3)

    def test_kitty_keyboard_reports_repeats_exactly(self):
        terminal = self.open("demo", "--initial", "50", "--cycle", "3600", "--events",
                             str(self.event_path), kitty="full")
        terminal.expect("50%")
        terminal.send(b"\x1b[32u")  # Press
        terminal.expect("56%")
        terminal.send(b"\x1b[32;1:2u" * 5 + b"\x1b[32;1:3u")  # Repeats and release
        time.sleep(PUMP_REFILL)
        terminal.send(b"\x1b[32u")  # A second press after the release counts.
        terminal.expect("62%")
        terminal.send(b"q")
        terminal.finish(0)
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 2)

    def test_clockwork_winds_while_held(self):
        terminal = self.open("demo", "--instrument", "clockwork", "--initial", "50",
                             "--cycle", "3600", "--events", str(self.event_path))
        terminal.expect("WIND")
        started = time.monotonic()
        for _ in range(25):  # A held key repeating at about 25 Hz for a second.
            terminal.send(b" ")
            time.sleep(0.04)
        held = time.monotonic() - started
        terminal.expect("runs")
        terminal.send(b"q")
        terminal.finish(0)
        turns = self.read_events()[-1]["state"]["strokes"]
        # One ratchet turn per 90 ms at most, over however long the hold
        # actually took to send, and the hold keeps winding.
        self.assertTrue(3 <= turns <= held / 0.09 + 1, (turns, held))

    def test_clockwork_drag_cancels_when_focus_leaves(self):
        # The clicks below aim at the control row of the one-line mechanism.
        terminal = self.open("demo", "--instrument", "clockwork", "--gauge", "horizontal",
                             "--mechanism", "text",
                             "--events", str(self.event_path), rows=12, columns=40, env=self.env)
        terminal.expect("WIND")
        terminal.send(b"\x1b[<0;4;6M")  # Wind on mouse down.
        terminal.expect("runs")
        time.sleep(0.10)  # A fresh drag would now advance the ratchet.
        terminal.send(b"\x1b[O\x1b[<32;8;6M")  # Focus loss followed by a stale drag.
        terminal.send(b"q")
        terminal.finish(0)
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 1)

    def test_f5_switches_instruments_without_creating_charge(self):
        terminal = self.open("demo", "--initial", "50", "--cycle", "3600", "--events",
                             str(self.event_path), rows=22, columns=42)
        terminal.expect("PUMP")
        terminal.send(b"\x1b[15~")  # A pump stores nothing, so it switches at once.
        terminal.expect("ADD LOG")
        terminal.send(b" ")
        self.wait_for(lambda: self.read_events()[-1]["state"]["instrument_load"] > 0)
        terminal.send(b"\x1b[15~")
        terminal.expect("F5 AGAIN → CLOCKWORK")
        self.assertEqual(self.read_events()[-1]["state"]["instrument"], "STOVE")
        terminal.send(b"\x1b[15~")
        terminal.expect("WIND")
        terminal.send(b"q")
        terminal.finish(0)
        final = self.read_events()[-1]["state"]
        self.assertEqual((final["instrument"], final["instrument_load"], final["strokes"]),
                         ("CLOCKWORK", 0.0, 1))
        # The log never caught, so the charge only fell.
        self.assertLessEqual(self.read_events()[-1]["charge_percent"], 50.0)

    def test_looks_lay_over_preferences_and_flags_win(self):
        self.config_file.parent.mkdir(parents=True)
        self.config_file.write_text(
            '[appearance]\nmechanism = "text"\n'
            '[looks.night]\nabout = "for late work"\ngauge = "horizontal"\n'
            'mechanism = "drawn"\n')
        listed = subprocess.check_output([BIN, "looks"], env={**os.environ, **self.env}, text=True)
        self.assertIn("night", listed)
        self.assertIn("for late work", listed)
        self.assertIn("workshop", listed)
        # The look's horizontal gauge and drawn mechanism replace the file's
        # text mechanism; an explicit flag beats the look in either order.
        for args in (["--look", "night"], ["--gauge", "vertical", "--look", "night"]):
            terminal = self.open("demo", "--instrument", "stove", *args, rows=22, columns=42,
                                 env=self.env)
            terminal.expect("empty")
            terminal.send(b"q")
            terminal.finish(0)
            vertical = "┌" in ANSI.sub(b"", terminal.raw).decode()
            self.assertEqual(vertical, "--gauge" in args, args)
        unknown = subprocess.run([BIN, "demo", "--json", "--look", "noon"],
                                 env={**os.environ, **self.env}, capture_output=True, text=True)
        self.assertIn('unknown look "noon"', unknown.stderr)

    def test_f7_tries_each_look_in_turn(self):
        terminal = self.open("demo", "--instrument", "stove", rows=22, columns=42, env=self.env)
        terminal.expect("F7 Look")
        terminal.send(b"\x1b[18~")
        terminal.expect("LOOK  workshop")
        terminal.send(b"\x1b[18~")
        terminal.expect("LOOK  compact")
        # The compact look draws a one-line gauge and describes the stove.
        terminal.expect("FIREBOX [")
        terminal.send(b"q")
        terminal.finish(0)

    def test_key_bindings_follow_the_configuration(self):
        self.config_file.parent.mkdir(parents=True)
        self.config_file.write_text(
            '[controls.keys]\noperate = ["j", "f2"]\nstove = ["2"]\nquit = ["x"]\n')
        terminal = self.open("demo", "--initial", "50", "--cycle", "3600", "--events",
                             str(self.event_path), rows=22, columns=42, env=self.env)
        terminal.expect("[ J ↑ ]   PUMP")
        terminal.expect("F7 Look   X Quit")
        terminal.send(b" q")  # Unbound now: neither strokes nor quits.
        terminal.send(b"j")
        self.wait_for(lambda: self.read_events()[-1]["state"]["strokes"] == 1)
        terminal.send(b"2")  # A direct choice; the pump stores nothing to lose.
        terminal.expect("[ J ▽ ] ADD LOG")
        terminal.send(b"x")
        terminal.finish(0)
        self.assertEqual(self.read_events()[-1]["state"]["instrument"], "STOVE")

        self.config_file.write_text('[controls.keys]\nsecondary = ["q"]\n')
        clash = subprocess.run([BIN, "demo", "--json"], env={**os.environ, **self.env},
                               capture_output=True, text=True)
        self.assertIn("Q is bound to both secondary and quit", clash.stderr)
        self.assertIn("[controls.keys]", clash.stderr)

    def test_mechanisms_are_drawn_where_there_is_room(self):
        for args, shown in (([], "empty"), (["--mechanism", "text"], "FIREBOX [")):
            terminal = self.open("demo", "--instrument", "stove", *args, rows=22, columns=42,
                                 env=self.env)
            terminal.expect(shown)
            terminal.send(b"q")
            terminal.finish(0)
        # A short pane keeps its vertical gauge and describes the stove in a line.
        terminal = self.open("demo", "--instrument", "stove", rows=16, columns=40, env=self.env)
        terminal.expect("FIREBOX [")
        terminal.send(b"q")
        terminal.finish(0)

    def test_flywheel_drag_has_direction_and_no_held_supply(self):
        terminal = self.open("demo", "--instrument", "flywheel", "--compact",
                             "--gauge-fill", "segments", "--cycle", "90", "--initial", "50",
                             "--mechanism", "text",
                             "--events", str(self.event_path), rows=12, columns=40, env=self.env)
        terminal.expect("SPIN")
        terminal.send(b"\x1b[<0;2;6M\x1b[<32;25;6M")
        terminal.expect("GENERATING")
        self.wait_for(lambda: self.read_events()[-1]["state"]["instrument_load"] > 0.6)
        terminal.send(b"\x1b[<32;12;6M\x1b[O\x1b[<32;25;6M")
        self.wait_for(lambda: self.read_events()[-1]["state"]["instrument_load"] < 0.55)
        terminal.send(b"q")
        terminal.finish(0)
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 1)

    def test_the_log_follows_the_charge_between_changes_of_state(self):
        # A ten-second cycle drains ten points a second.
        terminal = self.open("demo", "--initial", "90", "--cycle", "10", "--events",
                             str(self.event_path))
        terminal.expect("PUMP")
        time.sleep(2)
        terminal.send(b"q")
        terminal.finish(0)
        rows = self.read_events()
        samples = [row for row in rows if row["event"] == "charge"]
        self.assertGreater(len(samples), 10)
        # Consecutive lines are never more than about a point apart.
        steps = [abs(a["charge_percent"] - b["charge_percent"])
                 for a, b in zip(rows, rows[1:]) if b["event"] == "charge"]
        self.assertLess(max(steps), 2.5)

    def test_accumulator_holds_charge_until_its_valve_opens(self):
        terminal = self.open("demo", "--instrument", "accumulator", "--initial", "50",
                             "--cycle", "3600", "--events", str(self.event_path))
        terminal.expect("VALVE SHUT")
        for count in (1, 2, 3):
            time.sleep(0.15)  # Apart, as a person's taps, not autorepeat.
            terminal.send(b" ")
            self.wait_for(lambda: self.read_events()[-1]["state"]["strokes"] == count)
        terminal.expect("30 held")
        # Shut, the tank supplies nothing; open, the charge reaches the deck.
        self.assertLess(self.read_events()[-1]["charge_percent"], 50.01)
        terminal.send(b"d")
        terminal.expect("VALVE OPEN")
        terminal.expect("DISCHARGING")
        terminal.expect("out ")
        time.sleep(3)
        terminal.send(b"q")
        terminal.finish(0)
        # At this slow cycle the drain is small and the open tank outpaces it.
        self.assertGreater(self.read_events()[-1]["charge_percent"], 50.05)
        operations = self.read_events()[-1]["state"]["operations"]["local"]
        self.assertEqual(operations, {"charge": 3, "valve": 1})

    def test_pendulum_swings_from_a_push_and_shows_the_next_one(self):
        terminal = self.open("demo", "--instrument", "pendulum", "--initial", "50",
                             "--cycle", "3600", "--events", str(self.event_path),
                             rows=16, columns=40)
        terminal.expect("PUSH")
        terminal.send(b" ")
        terminal.expect("SWING")
        # Within one swing a push now both helps and hurts, by turns.
        terminal.expect("push +")
        terminal.expect("push −")
        terminal.send(b"q")
        terminal.finish(0)
        final = self.read_events()[-1]["state"]
        self.assertEqual(final["operations"]["local"], {"push": 1})
        self.assertGreater(final["instrument_load"], 0)

    def test_stove_burns_logs_over_time(self):
        terminal = self.open("demo", "--instrument", "stove", "--initial", "50",
                             "--events", str(self.event_path))
        terminal.expect("ADD LOG")
        terminal.send(b" ")
        terminal.expect("catching")
        for count in (2, 3):
            time.sleep(0.15)
            terminal.send(b" ")
            self.wait_for(lambda: self.read_events()[-1]["state"]["strokes"] == count)
        time.sleep(0.15)
        terminal.send(b" ")
        terminal.expect("FIREBOX FULL")
        terminal.send(b"d")
        terminal.expect("DAMPER OPEN")
        deadline = time.monotonic() + 8
        while self.read_events()[-1]["charge_percent"] < 52:
            self.assertLess(time.monotonic(), deadline, "the stove never released charge")
            time.sleep(0.1)
        terminal.send(b"q")
        terminal.finish(0)
        events = self.read_events()
        self.assertEqual(events[-1]["state"]["strokes"], 3)
        self.assertEqual(events[-1]["state"]["instrument"], "STOVE")

    def test_partial_keyboard_support_keeps_the_repeat_filter(self):
        # A terminal that answers the query but grants no key event types
        # sends autorepeat as plain presses; a hold must stay one stroke.
        terminal = self.open("demo", "--initial", "50", "--cycle", "3600", "--events",
                             str(self.event_path), kitty="partial")
        terminal.expect("50%")
        terminal.send(b" " * 12)
        terminal.expect("56%")
        time.sleep(0.3)
        terminal.send(b"q")
        terminal.finish(0)
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 1)

    def test_managed_boundary_and_rejected_transition(self):
        terminal = self.open("run", "codex", "--tiers", "model-a,model-b", "--initial",
                             "0", "--grace", "1.5", "--cycle", "30", "--idle-drain", "100",
                             "--events",
                             str(self.event_path), env=self.env)
        terminal.expect("LIVE")
        terminal.prompt("first confidential prompt")
        terminal.expect("CODEX APPROVAL")
        # Leave the approval outstanding while the model target changes.
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            rows = self.read_events()
            if any(row["state"]["agent"]["state"]["pending"] for row in rows):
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
        terminal.expect("Usage limit reached")
        terminal.send(b"\x03")
        terminal.finish(130)
        events = self.read_events()
        phases = [row["state"]["agent"] for row in events]
        self.assertTrue(any(row["state"]["transition_rejected"] for row in phases))
        self.assertEqual(phases[-1]["state"]["turn_settings"], {"model": "model-b", "effort": "extra"})
        self.assertEqual(phases[-1]["state"]["observed_model"], "reported-substitute")
        self.assertEqual(phases[-1]["state"]["host_issue"],
                         {"kind": "usage_limit", "native": "usageLimitExceeded", "retrying": False})
        self.assertEqual(phases[-1]["resource_request_count"], 1)
        self.assertEqual(phases[-1]["status_read_count"], 1)
        self.assertEqual(events[-1]["state"]["strokes"], 0)
        self.assertNotIn("confidential", self.event_path.read_text())
        self.assertNotIn("fixture private reason", self.event_path.read_text())
        # The thread was saved after its first turn; resuming restores its deck.
        terminal = self.open("run", "codex", "--resume", "thread-1",
                             env={**self.env, "AED_TEST_CODEX_RESUME": "1"})
        terminal.expect("LIVE · CODEX")
        terminal.send(b"\x03")
        terminal.finish(130)

    def test_host_delegation_refusal_blocks_startup(self):
        terminal = self.open("run", "codex", env={**self.env, "AED_TEST_DELEGATION": "1"})
        terminal.expect("Codex left multi_agent enabled")
        terminal.finish(1, restored=False)
        self.assertNotIn(b"\x1b[?1049h", terminal.raw)

    def test_claude_guard_tools_approval_and_drift(self):
        native_home = Path(self.tmp, "native-home")
        native_home.mkdir()
        native_env = {**self.env, "CLAUDE_CONFIG_DIR": str(native_home)}
        self.config_file.parent.mkdir(parents=True)
        # A flag sets this run's pace over a preset's, and a preset's over [deck].
        self.config_file.write_text('[deck]\ncycle = 1200\ngrace = 20\nidle_drain = 10\n'
                                    '[presets.work]\nhost = "claude"\ntiers = ["big", "small"]\n'
                                    'grace = 30\n')
        terminal = self.open("run", "claude", "--preset", "work", "--cycle", "3600",
                             "--instrument-only", "--events", str(self.event_path), env=native_env)
        terminal.expect("LIVE · CLAUDE CODE")
        terminal.prompt("first confidential prompt")
        terminal.expect("CLAUDE CODE APPROVAL")
        terminal.expect("printf fixture-only")
        terminal.send(b"n")
        terminal.send(b"\t")  # Conversation remains available from instrument focus.
        terminal.expect("fixture first result")
        terminal.expect("drifted")
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            host = self.read_events()[-1]["state"]["agent"]["state"]
            if host["confirmed"] == {"model": "m-big", "effort": "high"} and not host["pending"]:
                break
            time.sleep(0.05)
        terminal.send(b"q")
        terminal.finish(0)
        events = self.read_events()
        host = events[-1]["state"]["agent"]["state"]
        self.assertEqual(host["confirmed"], {"model": "m-big", "effort": "high"})
        self.assertEqual(host["observed_model"], "m-served")
        self.assertEqual(host["blocked_switches"], 1)
        header = json.loads(self.event_path.read_text().splitlines()[0])
        self.assertEqual((header["tuning"]["cycle_seconds"], header["tuning"]["grace_seconds"],
                          header["idle_drain"]), (3600, 30, 0.1))
        self.assertEqual(host["host_version"], "9.9.9-fixture")
        self.assertEqual(host["unguarded_switches"], 1)
        # The rate-limit retry passed once a response arrived.
        self.assertIsNone(host["host_issue"])
        self.assertTrue(any((row["state"]["agent"]["state"]["host_issue"] or {}).get("native")
                            == "rate_limit" for row in events))
        self.assertEqual(host["last_switch"]["to_model"], "m-big")
        # Usage keeps the host's own field names and where it reported them.
        self.assertEqual(events[-1]["state"]["agent"]["usage_latest"], {
            "source": "message.usage", "input_tokens": 2, "cache_read_input_tokens": 900,
            "cache_creation_input_tokens": 40, "output_tokens": 7})
        self.assertEqual(events[-1]["state"]["agent"]["usage_total"], {
            "source": "result.usage", "input_tokens": 3, "output_tokens": 4})
        drains = {row["state"]["drain"] for row in events}
        self.assertEqual(drains, {0.0, 0.1, 1.0})  # idle_drain = 10 in [deck]
        self.assertNotIn("confidential", self.event_path.read_text())
        session_id = self.session_file.read_text()
        listed = json.loads(subprocess.check_output([BIN, "sessions", "--json"], env={
            **os.environ, **self.env}))
        self.assertEqual([row["native_id"] for row in listed], [session_id])

        # Change the recorded deck and resume: AED restores it, never a fresh one.
        record_path = Path(self.tmp, "state", "aed", "sessions", f"claude-{session_id}.json")
        record = json.loads(record_path.read_text())
        record["deck"].update(charge_percent=40.0, effort=0)
        record_path.write_text(json.dumps(record))
        wrong_home = self.open("run", "claude", "--resume", session_id, env=self.env)
        wrong_home.expect("uses a different native home")
        wrong_home.finish(1, restored=False)
        changed_provider = self.open(
            "run", "claude", "--resume", session_id,
            env={**native_env, "AED_TEST_PROVIDER": "changed-provider"})
        changed_provider.expect("the native provider changed")
        changed_provider.finish(1, restored=False)
        # Explicitly changing the saved policy preserves the current model and charge.
        resume_events = Path(self.tmp, "resume.jsonl")
        terminal = self.open("run", "claude", "--resume", "--tiers", "big",
                             "--events", str(resume_events),
                             env={**native_env, "AED_TEST_SESSION": session_id})
        terminal.expect("LIVE · CLAUDE CODE")
        # A watcher sees the open session and its deck, read-only.
        watcher = subprocess.Popen([BIN, "watch", f"claude:{session_id}", "--json", "--once"], stdout=subprocess.PIPE,
                                   env={**os.environ, **self.env}, text=True)
        try:
            seen = json.loads(watcher.stdout.readline())
        finally:
            self.assertEqual(watcher.wait(timeout=5), 0)
            watcher.stdout.close()
        self.assertEqual(seen["native_id"], session_id)
        self.assertEqual(seen["open_in_process"], terminal.pid)
        self.assertEqual(seen["target"], {"model": "m-big", "effort": "low"})
        alias = record_path.with_name(f"codex-{session_id}.json")
        alias.write_text(json.dumps({**record, "host": "codex"}))
        ambiguous = subprocess.run([BIN, "watch", session_id, "--once"],
                                   env={**os.environ, **native_env}, capture_output=True, text=True)
        self.assertIn("session ID is ambiguous", ambiguous.stderr)
        alias.unlink()
        # A second AED may not drive the same session.
        second = subprocess.run([BIN, "run", "claude", "--resume", session_id],
                                env={**os.environ, **native_env}, capture_output=True, text=True)
        self.assertIn("already open in another AED", second.stderr)
        terminal.send(b"\x03")
        terminal.finish(130)
        first = json.loads(resume_events.read_text().splitlines()[1])
        self.assertEqual(first["state"]["target"], {"model": "m-big", "effort": "low"})
        self.assertLessEqual(first["charge_percent"], 40.0)

    def test_claude_default_model_and_multiline_draft(self):
        home = Path(self.tmp, "native-profile")
        home.mkdir()
        terminal = self.open("run", "claude", "--host-home", str(home), "--compact",
                             "--monochrome", rows=16, columns=40,
                             env={**self.env, "AED_TEST_CLAUDE_DEFAULT": str(home)})
        terminal.expect("m-big")
        terminal.expect("LIVE · CLAUDE CODE")
        terminal.send(b"\r")
        terminal.expect("Enter Send")
        terminal.send(b"/effort max\x1b[F\x1b\rsecond")
        terminal.expect("/effort max")
        terminal.expect("second")
        terminal.send(b"\r")
        terminal.expect("deck governs model and effort")
        terminal.send(b"\x03")
        terminal.finish(130)
        self.assertNotIn(b"\x1b[38;", terminal.raw)

    def test_codex_uses_configured_model_instead_of_catalog_default(self):
        terminal = self.open("run", "codex", env={**self.env, "AED_TEST_CODEX_PREFERRED": "1"})
        terminal.expect("model-b")
        terminal.send(b"q")
        terminal.finish(0)

    def test_codex_sign_in_required(self):
        terminal = self.open("run", "codex", env={**self.env, "AED_TEST_NO_AUTH": "1"})
        terminal.expect("requires sign-in in the selected native environment")
        terminal.finish(1, restored=False)

    def test_claude_capability_commands_stay_with_the_deck(self):
        terminal = self.open("run", "claude", "--tiers", "big", env=self.env)
        terminal.expect("LIVE · CLAUDE CODE")
        terminal.prompt("/effort max")
        terminal.expect("deck governs model and effort")
        terminal.send(b"\x03")
        terminal.finish(130)

    def test_choose_saves_the_explicit_tier_order(self):
        self.config_file.parent.mkdir(parents=True)
        self.config_file.write_text("# my preferences\n[appearance]\nview = 'instrument'\n")
        terminal = self.open("choose", "claude", "--save", "evening", "--instrument", "stove",
                             env=self.env)
        terminal.expect("Tier numbers in order")
        terminal.send(b"3 1\r")
        terminal.expect("Choose distinct numbered models")
        terminal.send(b"2 1\r")
        terminal.expect("aed run claude --preset evening")
        terminal.finish(0, restored=False)
        self.assertTrue(self.config_file.read_text().startswith("# my preferences"))
        presets = subprocess.check_output([BIN, "presets", "--json"], env={**os.environ, **self.env})
        self.assertEqual(json.loads(presets)["evening"],
                         {"host": "claude", "tiers": ["small", "big"], "instrument": "stove"})
        # A new session starts on a preset's instrument.
        with self.config_file.open("a") as config:
            config.write('[presets.fire]\nhost = "claude"\ntiers = ["big"]\ninstrument = "stove"\n')
        terminal = self.open("run", "claude", "--preset", "fire", env=self.env)
        terminal.expect("ADD LOG")
        terminal.send(b"\x03")
        terminal.finish(130)

    def test_preferences_and_preset_listing(self):
        self.config_file.parent.mkdir(parents=True)
        self.config_file.write_text(
            '[appearance]\ngauge = "horizontal"\nmotion = "reduced"\n'
            '[appearance.colors]\ncharge = "#558899"\n'
            '[controls]\nmouse = false\n'
            '[presets.work]\nhost = "claude"\ntiers = ["big", "small"]\n')
        env = {**self.env, "COLORTERM": "truecolor"}
        presets = subprocess.check_output([BIN, "presets", "--json"], env={**os.environ, **env})
        self.assertEqual(json.loads(presets)["work"], {"host": "claude", "tiers": ["big", "small"]})
        terminal = self.open("demo", "--gauge", "vertical", "--mouse", "--initial", "50",
                             rows=21, columns=42, env=env)
        terminal.expect("┌")
        terminal.expect("50%")
        terminal.send(b"q")
        terminal.finish(0)
        self.assertIn(b"\x1b[38;2;85;136;153m", terminal.raw)
        self.assertIn(b"\x1b[?1000h", terminal.raw)
        invalid = subprocess.run([BIN, "run", "codex", "--preset", "work"],
                                 env={**os.environ, **env}, capture_output=True, text=True)
        self.assertIn("preset work is for claude", invalid.stderr)

    def test_codex_account_details_and_recovery(self):
        terminal = self.open("run", "codex", "--instrument-only",
                             env={**self.env, "AED_TEST_CODEX_DETAILS": self.tmp})
        terminal.expect("LIVE · CODEX")
        terminal.send(b"\x1bOR")
        terminal.expect("Provider details")
        terminal.expect("73% used")
        terminal.expect("55% used")
        self.assertNotIn(b"private-fixture", terminal.raw)
        for stage, expected in (("lost", "Sign-in or authorization failed"),
                                ("restored", "Authentication  chatgpt"),
                                ("changed", "Authentication changed.")):
            Path(self.tmp, stage).touch()
            terminal.checked = len(terminal.raw)
            terminal.expect(expected)
        terminal.send(b"\x1bOR")
        terminal.expect("Blocked")
        terminal.send(b"\x03")
        terminal.finish(130)

    def test_claude_provider_details(self):
        terminal = self.open("run", "claude", "--tiers", "big",
                             env={**self.env, "AED_TEST_CLAUDE_DETAILS": "1"})
        terminal.expect("LIVE · CLAUDE CODE")
        terminal.send(b"\x1bOR")
        terminal.expect("Provider details")
        terminal.expect("fixture-subscription")
        terminal.expect("25.5% used")
        terminal.expect("allowed_warning")
        terminal.send(b"\x03")
        terminal.finish(130)
        self.assertNotIn(b"private-fixture", terminal.raw)

    def test_sigterm_cancels_stalled_startup(self):
        stall = Path(self.tmp, "startup-stalled")
        terminal = self.open("run", "codex", env={**self.env, "AED_TEST_STALL": str(stall)})
        self.wait_for(stall.exists)
        os.kill(terminal.pid, signal.SIGTERM)
        terminal.finish(128 + signal.SIGTERM, restored=False)
        self.assertNotIn(b"\x1b[?1049h", terminal.raw)

    def test_managed_hosts_do_not_inherit_pane_identity(self):
        inherited = {
            **{name: f"parent-{name.lower()}" for name in INHERITED_IDENTITY},
            "HERDR_ENV": "1", "HERDR_BIN_PATH": "/fixture/herdr",
            "HTTPS_PROXY": "http://fixture.invalid:9",
            "ANTHROPIC_BASE_URL": "https://claude.fixture.invalid",
            "OPENAI_BASE_URL": "https://codex.fixture.invalid",
        }
        homes = {"claude": "CLAUDE_CONFIG_DIR", "codex": "CODEX_HOME", "pi": "PI_CODING_AGENT_DIR"}
        for host, variable in homes.items():
            with self.subTest(host=host):
                path = Path(self.tmp, f"{host}-environment")
                home = Path(self.tmp, f"{host}-home")
                home.mkdir()
                terminal = self.open(
                    "run", host, "--host-home", str(home),
                    *(["--tiers", "big"] if host == "claude" else []),
                    env={**self.env, **inherited, "AED_TEST_CHILD_ENV": str(path)})
                terminal.expect("LIVE")
                child = json.loads(path.read_text())
                for key in INHERITED_IDENTITY:
                    self.assertIsNone(child[key], key)
                for key in ("HERDR_ENV", "HERDR_BIN_PATH", "HTTPS_PROXY", "ANTHROPIC_BASE_URL",
                            "OPENAI_BASE_URL"):
                    self.assertEqual(child[key], inherited[key])
                self.assertEqual(child["PATH"], self.env["PATH"])
                self.assertEqual(child["TERM"], "xterm-256color")
                self.assertEqual(child[variable], str(home))
                terminal.send(b"q")
                terminal.finish(0)

    def test_pi_catalog_lists_reported_levels_and_chooses_tiers(self):
        env = {**os.environ, **self.env}
        listed = subprocess.check_output([BIN, "models", "pi"], env=env, text=True)
        self.assertEqual(listed.splitlines(), [
            "fixture/big (Fixture Big)  off  low  high",
            "fixture/small (Fixture Small)  off (fixed)",
            "fixture/gated (Fixture Gated)  effort unreported",
        ])
        catalog = json.loads(subprocess.check_output([BIN, "models", "pi", "--json"], env=env))
        self.assertEqual([(row["provider"], row["id"], row["thinkingLevels"]) for row in catalog], [
            ("fixture", "big", ["off", "low", "high"]), ("fixture", "small", ["off"]),
            ("fixture", "gated", [])])
        terminal = self.open("choose", "pi", env=self.env)
        terminal.expect("Tier numbers in order")
        terminal.send(b"3\r")  # Pi refused to select it, so it has no levels.
        terminal.expect("Choose distinct numbered models")
        terminal.send(b"1 2\r")
        terminal.expect("aed run pi --tiers 'fixture/big,fixture/small'")
        terminal.finish(0, restored=False)

    def test_pi_governs_tools_approvals_and_abort(self):
        record = Path(self.tmp, "pi-extension")
        terminal = self.open("run", "pi", "--tiers", "fixture/big,small", "--initial", "0",
                             "--grace", "1.5", "--cycle", "30", "--idle-drain", "0",
                             "--events", str(self.event_path),
                             env={**self.env, "AED_TEST_PI": "main",
                                  "AED_TEST_PI_EXTENSION": str(record)})
        terminal.expect("LIVE · PI")
        terminal.prompt("first confidential prompt")
        terminal.expect("PI APPROVAL")
        terminal.expect("printf fixture-only")
        terminal.send(b"y")
        terminal.expect("sleep 60")  # The second approval arrives after the change.
        terminal.send(b"\x1b")
        terminal.expect("Run interrupted.")
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline:
            host = self.read_events()[-1]["state"]["agent"]["state"]
            if host["phase"] == "idle" and not host["pending"]:
                break
            time.sleep(0.05)
        terminal.send(b"q")
        terminal.finish(0)
        events = self.read_events()
        agents = [row["state"]["agent"] for row in events]
        final = agents[-1]
        host = final["state"]
        self.assertEqual(host["confirmed"], {"model": "fixture/small", "effort": "off"})
        self.assertEqual(host["observed_model"], "fixture/small")
        self.assertEqual(host["applies_at"], "next_model_call")
        self.assertEqual(host["host_version"], "1.7.0-fixture")
        self.assertFalse(host["observed_mismatch"])
        self.assertIsNone(host["host_issue"])
        self.assertEqual(final["turn_result"], "interrupted")
        # Pi confirmed the new tier while the run was still working.
        self.assertTrue(any(agent["state"]["phase"] in ("running", "approval")
                            and agent["state"]["confirmed"]["model"] == "fixture/small"
                            for agent in agents))
        self.assertTrue(any(agent["state"]["phase"] == "approval" for agent in agents))
        self.assertTrue(any((agent["state"]["host_issue"] or {}).get("native") == "auto_retry_start"
                            for agent in agents))
        # Usage keeps Pi's own field names and where it reported them.
        self.assertEqual(final["usage_latest"], {
            "source": "message.usage", "input": 10, "output": 2, "cacheRead": 5, "cacheWrite": 0,
            "reasoning": 0, "totalTokens": 17})
        self.assertEqual(final["usage_total"], {
            "source": "get_session_stats.tokens", "input": 20, "output": 4, "cacheRead": 5,
            "cacheWrite": 0, "total": 29})
        self.assertEqual((final["resource_request_count"], final["status_read_count"]), (1, 1))
        self.assertEqual(events[-1]["state"]["strokes"], 0)
        log = self.event_path.read_text()
        self.assertNotIn("confidential", log)
        self.assertNotIn("fixture private reason", log)
        # The extension lived only as long as the session.
        extension = Path(record.read_text())
        self.assertFalse(extension.exists() or extension.parent.exists())

        session_id = self.session_file.read_text()
        listed = json.loads(subprocess.check_output([BIN, "sessions", "--json"], env={
            **os.environ, **self.env}))
        self.assertEqual([(row["host"], row["native_id"]) for row in listed], [("pi", session_id)])
        terminal = self.open("run", "pi", "--resume",
                             env={**self.env, "AED_TEST_PI": "resume", "AED_TEST_SESSION": session_id})
        terminal.expect("LIVE · PI")
        terminal.send(b"\x03")
        terminal.finish(130)

    def test_pi_clamped_level_is_never_reported_as_applied(self):
        terminal = self.open("run", "pi", "--initial", "62", "--cycle", "3600",
                             "--events", str(self.event_path), env={**self.env, "AED_TEST_PI": "clamp"})
        terminal.expect("LIVE · PI")
        for shown in ("68%", "74%"):
            time.sleep(PUMP_REFILL)
            terminal.send(b" ")
            terminal.expect(shown)
        terminal.expect("Pi applied fixture/big / low")
        terminal.send(b"q")
        terminal.finish(0)
        hosts = [row["state"]["agent"]["state"] for row in self.read_events()]
        self.assertTrue(all(host["confirmed"] == {"model": "fixture/big", "effort": "low"}
                            for host in hosts))
        self.assertEqual(hosts[-1]["requested"], {"model": "fixture/big", "effort": "high"})
        self.assertTrue(hosts[-1]["transition_rejected"] and hosts[-1]["pending"])

    def test_pi_requires_its_extension(self):
        terminal = self.open("run", "pi", env={**self.env, "AED_TEST_PI": "noext"})
        terminal.expect("Pi did not load AED's extension")
        terminal.finish(1, restored=False)

    def test_exited_host_with_inherited_stdout_is_detected_and_reaped(self):
        marker = Path(self.tmp, "descendant")
        terminal = self.open("run", "codex", "--events", str(self.event_path),
                             env={**self.env, "AED_TEST_PIPE": "descendant",
                                  "AED_TEST_PIPE_MARKER": str(marker)})
        terminal.expect("exited while its protocol stream was still open")
        terminal.finish(1)
        final = self.read_events()[-1]
        self.assertEqual((final["event"], final["exit_code"]), ("session_end", 1))
        pid = int(marker.read_text())
        self.wait_for(lambda: process_exited(pid))

    def test_detached_descriptor_holder_does_not_strand_aed(self):
        marker = Path(self.tmp, "detached")

        def kill_holder():
            # The test owns this deliberately detached child, even when an
            # earlier step fails before reading its PID.
            if marker.exists():
                with contextlib.suppress(ProcessLookupError):
                    os.kill(int(marker.read_text()), signal.SIGKILL)
        self.addCleanup(kill_holder)
        terminal = self.open("run", "codex",
                             env={**self.env, "AED_TEST_PIPE": "detached",
                                  "AED_TEST_PIPE_MARKER": str(marker)})
        self.wait_for(marker.exists)
        pid = int(marker.read_text())
        terminal.expect("exited while its protocol stream was still open")
        terminal.finish(1)
        os.kill(pid, 0)
        self.assertEqual(os.getpgid(pid), pid)

    def test_shutdown_drains_final_host_protocol_burst(self):
        marker = Path(self.tmp, "flushed")
        terminal = self.open("run", "codex",
                             env={**self.env, "AED_TEST_PIPE": "burst",
                                  "AED_TEST_PIPE_MARKER": str(marker)})
        terminal.expect("LIVE")
        terminal.send(b"q")
        terminal.finish(0)
        self.assertTrue(marker.exists())

    def test_sigterm_cancels_a_blocked_protocol_write(self):
        marker = Path(self.tmp, "unread")
        terminal = self.open("run", "codex",
                             env={**self.env, "AED_TEST_PIPE": "stalled",
                                  "AED_TEST_PIPE_MARKER": str(marker)})
        terminal.expect("LIVE")
        terminal.prompt("x" * 30_000)  # More than a Linux pipe can hold unread.
        terminal.expect("Starting turn")
        self.wait_for(marker.exists)
        os.kill(terminal.pid, signal.SIGTERM)
        terminal.finish(128 + signal.SIGTERM)

    def pairing(self, owner):
        """Returns a function giving each new code the owning pane shows."""
        seen = set()

        def shown_code():
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline:
                codes = re.findall(rb"Pairing code (\d{6})", ANSI.sub(b"", owner.raw))
                if codes and codes[-1] not in seen:
                    seen.add(codes[-1])
                    return codes[-1]
                owner._read(0.05)
            self.fail("no new pairing code in the owning pane")
        return shown_code

    def test_another_pane_operates_the_instrument_after_pairing(self):
        owner = self.open("run", "codex", "--events", str(self.event_path), env=self.env)
        owner.expect("LIVE")
        sessions = Path(self.tmp, "state", "aed", "sessions")
        sockets = Path(self.tmp, "run", "aed")
        # The instance can be operated before its native thread is resumable.
        self.wait_for(lambda: any(sockets.glob("codex-*.control")))
        self.assertFalse(any(sessions.glob("*.json")))
        shown_code = self.pairing(owner)

        guess = self.open("control", env=self.env, rows=16, columns=44)
        guess.expect("Enter the code shown")
        code = shown_code()
        guess.send(b"111111" if code == b"000000" else b"000000")
        guess.expect("does not match")
        shown_code()  # The pane reconnects for another try.
        guess.send(b"\x1b")
        guess.finish(0)

        controller = self.open("control", env=self.env, rows=16, columns=44)
        controller.expect("Enter the code shown")
        controller.send(shown_code())
        controller.expect("Q Detach")
        # With the instrument in its own pane, this one follows the conversation.
        owner.expect("Tab Gauge")
        owner.prompt("first confidential prompt")
        owner.expect("CODEX APPROVAL")
        controller.expect("APPROVAL  waiting in the AED pane")
        controller.send(b"y")  # Approvals are decided in the owning pane only.
        controller.send(b" ")
        self.wait_for(lambda: self.read_events()[-1]["state"]["remote_strokes"] == 1)
        owner.send(b"n")
        owner.expect("Turn complete.")
        controller.send(b"q")
        controller.finish(0)
        owner.checked = len(owner.raw)
        owner.expect("Tab Response")
        owner.send(b"q")
        owner.finish(0)
        final = self.read_events()[-1]["state"]
        self.assertEqual((final["strokes"], final["remote_strokes"]), (1, 1))
        self.assertFalse(any(sockets.iterdir()))

    def test_a_controller_pairs_without_a_runtime_directory(self):
        # No runtime directory, and a session directory made world-readable
        # before AED created its directories privately.
        env = {**self.env, "XDG_RUNTIME_DIR": ""}
        sessions = Path(self.tmp, "state", "aed", "sessions")
        sessions.mkdir(parents=True, mode=0o755)
        owner = self.open("run", "codex", env=env)
        owner.expect("LIVE")
        control = Path(self.tmp, "state", "aed", "control")
        self.wait_for(lambda: any(control.glob("codex-*.control")))
        self.assertEqual(oct(control.stat().st_mode & 0o777), "0o700")
        controller = self.open("control", env=env, rows=16, columns=44)
        controller.expect("Enter the code shown")
        controller.send(self.pairing(owner)())
        controller.expect("Q Detach")
        controller.send(b"q")
        controller.finish(0)
        owner.send(b"\x03")
        owner.finish(130)

    def test_controller_finds_open_sessions_and_waits_for_a_reopened_one(self):
        sessions = Path(self.tmp, "state", "aed", "sessions")
        sockets = Path(self.tmp, "run", "aed")
        claude = self.open("run", "claude", "--tiers", "big", env=self.env)
        claude.expect("LIVE")
        codex = self.open("run", "codex", env=self.env)
        codex.expect("LIVE")
        self.wait_for(lambda: len(list(sockets.glob("*.control"))) == 2)
        ambiguous = subprocess.run([BIN, "control"], env={**os.environ, **self.env},
                                   capture_output=True, text=True)
        self.assertIn("more than one AED session is open here", ambiguous.stderr)
        self.assertIn("codex:thread-1", ambiguous.stderr)
        self.assertIn("not started", ambiguous.stderr)
        # Neither has a record yet, but both are listed as open.
        listed = subprocess.check_output([BIN, "sessions"], env={**os.environ, **self.env},
                                         text=True)
        self.assertEqual(listed.count("aed control can pair with it"), 2, listed)

        controller = self.open("control", "codex:thread-1", env=self.env, rows=16, columns=44)
        controller.expect("Enter the code shown")
        controller.send(self.pairing(codex)())
        controller.expect("Q Detach")
        codex.send(b"\x03")
        codex.finish(130)
        # The owner left without a turn: nothing remains to resume or reach.
        self.assertEqual([path.name for path in sessions.glob("codex-*")], [])
        controller.expect("The session closed in AED. Waiting for it to reopen.")
        controller.send(b"\x1b")
        controller.finish(0)
        claude.send(b"\x03")
        claude.finish(130)
        self.assertEqual(list(sessions.iterdir()), [])
        self.assertEqual(list(sockets.iterdir()), [])
        self.assertEqual(oct(sockets.stat().st_mode & 0o777), "0o700")

    def test_a_paste_split_after_its_escape_is_still_a_paste(self):
        terminal = self.open("run", "codex", "--events", str(self.event_path), env=self.env)
        terminal.expect("LIVE")
        terminal.send(b"\r")
        terminal.expect("Enter Send")
        # The kernel can deliver one write in two reads; here the first ends
        # just after the escape that starts the paste.
        terminal.send(b"\x1b")
        time.sleep(0.01)
        terminal.send(b"[200~first confidential prompt\x1b[201~")
        terminal.expect("first confidential prompt")
        # Its text was not typed as commands: no stroke, still composing.
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 0)
        terminal.send(b"\r")
        terminal.expect("CODEX APPROVAL")
        terminal.send(b"\x03")
        terminal.finish(130)

    def test_a_paste_split_at_both_markers_then_enter_submits(self):
        # Both markers split just after their escape bytes; the Enter that
        # follows the paste is a real key press. A terminal delivers such a
        # split within microseconds. A busy machine can stretch the pause
        # past AED's 50 ms window, which is a different input, so try again.
        for attempt in range(3):
            self.event_path.unlink(missing_ok=True)
            terminal = self.open("run", "codex", "--events", str(self.event_path), env=self.env)
            terminal.expect("LIVE")
            terminal.send(b"\r")
            terminal.expect("Enter Send")
            gaps = []
            for part in (b"\x1b", b"[200~first confidential prompt\x1b", b"[201~\r"):
                # A short spin: macOS stretches a 10 ms sleep past the window.
                while gaps and time.monotonic() - gaps[-1] < 0.005:
                    pass
                gaps.append(time.monotonic())
                terminal.send(part)
            widest = max(b - a for a, b in zip(gaps, gaps[1:]))
            if widest < 0.04 or attempt == 2:
                break
            terminal.close()
        if widest >= 0.04:
            self.skipTest(f"the runner stretched a 5 ms pause to {widest:.3f} s")
        terminal.expect("CODEX APPROVAL")
        self.assertEqual(self.read_events()[-1]["state"]["strokes"], 0, f"widest gap {widest:.3f} s")
        terminal.send(b"\x03")
        terminal.finish(130)

    def test_a_terminal_that_goes_away_ends_the_session(self):
        # A closed pane leaves AED's terminal hung up. AED must notice and
        # end the session, stopping its host, rather than read it forever;
        # a signal sent then must still end it.
        for then in (None, signal.SIGTERM):
            terminal = self.open("run", "claude", "--tiers", "big,small", env=self.env)
            terminal.expect("LIVE")
            terminal.hang_up()
            if then:
                os.kill(terminal.pid, then)
            deadline = time.monotonic() + 5
            while not (ended := os.waitpid(terminal.pid, os.WNOHANG))[0]:
                self.assertLess(time.monotonic(), deadline,
                                "AED kept running after its terminal went away")
                time.sleep(0.05)
            terminal.pid = None
            self.assertIn(os.waitstatus_to_exitcode(ended[1]), (129, 143))
            self.wait_for(lambda: subprocess.run(["pgrep", "-f", self.tmp],
                                                 capture_output=True).returncode == 1)

    def test_saving_recovers_and_a_failed_final_save_is_reported(self):
        terminal = self.open("run", "codex", env=self.env)
        terminal.expect("LIVE")
        terminal.prompt("first confidential prompt")  # The session is recorded from its first turn.
        terminal.expect("CODEX APPROVAL")
        terminal.send(b"n")
        terminal.expect("Turn complete.")
        sessions = Path(self.tmp, "state", "aed", "sessions")
        self.wait_for(lambda: any(sessions.glob("codex-*.json")))
        sessions.chmod(0o500)
        try:
            terminal.expect("Could not save the session deck; AED keeps trying")
            sessions.chmod(0o700)
            terminal.expect("The session deck is being saved again")
            sessions.chmod(0o500)
            terminal.send(b"q")
            terminal.finish(0)
        finally:
            sessions.chmod(0o700)
        self.assertIn(b"could not save the final session state", terminal.raw)

    def test_disconnect_restores_terminal(self):
        terminal = self.open("run", "codex", env=self.env)
        terminal.expect("LIVE")
        terminal.prompt("disconnect fixture")
        terminal.expect("Codex closed its protocol stream")
        terminal.finish(1)


if __name__ == "__main__":
    host = Path(sys.argv[0]).name
    if os.name == "nt" and len(sys.argv) > 1:
        host = sys.argv.pop(1)
    if host == "codex":
        fixture()
    elif host == "claude":
        claude_fixture()
    elif host == "pi":
        pi_fixture()
    else:
        unittest.main()
