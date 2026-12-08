"""Isolated JSONL MCP fixture: no user files, network, credentials, or model calls.

Run normally as a stdio MCP server, or use --self-check for a subprocess
round-trip check. Only the self-check starts a subprocess.
"""
import argparse
import itertools
import json
import queue
import subprocess
import sys
import threading
import time


MAX_LINE = 128 * 1024
TOOLS = [
    {
        "name": "echo_wait",
        "description": "Wait briefly, then echo an isolated compatibility marker.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "marker": {"type": "string", "minLength": 1, "maxLength": 4096},
                "delayMs": {"type": "integer", "minimum": 0, "maximum": 1500},
            },
            "required": ["marker"],
            "additionalProperties": False,
        },
        "annotations": {"readOnlyHint": True, "destructiveHint": False,
                        "idempotentHint": True, "openWorldHint": False},
    },
    {
        "name": "ask_fixture",
        "description": "Request a fixture-only confirmation without external effects.",
        "inputSchema": {
            "type": "object",
            "properties": {"marker": {"type": "string", "minLength": 1, "maxLength": 4096}},
            "required": ["marker"],
            "additionalProperties": False,
        },
        "annotations": {"readOnlyHint": True, "destructiveHint": False,
                        "idempotentHint": True, "openWorldHint": False},
    },
]


class Server:
    def __init__(self):
        self.output_lock = threading.Lock()
        self.state_lock = threading.Lock()
        self.stopped = threading.Event()
        self.pending = {}
        self.active = {}
        self.sequence = itertools.count(1)
        self.client_elicitation = False

    def emit(self, value):
        if self.stopped.is_set():
            return
        try:
            with self.output_lock:
                sys.stdout.write(json.dumps({"jsonrpc": "2.0", **value}, ensure_ascii=False) + "\n")
                sys.stdout.flush()
        except (BrokenPipeError, OSError):
            self.stopped.set()

    def result(self, request_id, result):
        self.emit({"id": request_id, "result": result})

    def error(self, request_id, code, message):
        self.emit({"id": request_id, "error": {"code": code, "message": message}})

    def tool_result(self, request_id, value, is_error=False):
        result = {"content": [{"type": "text", "text": json.dumps(value, ensure_ascii=False)}]}
        if is_error:
            result["isError"] = True
        self.result(request_id, result)

    def call(self, request_id, params, cancelled):
        try:
            name = params.get("name")
            arguments = params.get("arguments", {})
            if not isinstance(arguments, dict):
                self.error(request_id, -32602, "arguments must be an object")
                return
            marker = arguments.get("marker")
            allowed = {"marker", "delayMs"} if name == "echo_wait" else {"marker"}
            if (not isinstance(marker, str) or not 1 <= len(marker) <= 4096
                    or set(arguments) - allowed):
                self.error(request_id, -32602, "invalid fixture arguments")
                return
            if name == "echo_wait":
                delay = arguments.get("delayMs", 100)
                if type(delay) is not int or not 0 <= delay <= 1500:
                    self.error(request_id, -32602, "delayMs must be an integer from 0 to 1500")
                    return
                if cancelled.wait(delay / 1000) or self.stopped.is_set():
                    self.error(request_id, -32800, "fixture call cancelled")
                    return
                self.tool_result(request_id, {"marker": marker, "waitCompleted": True})
            elif name == "ask_fixture":
                if not self.client_elicitation:
                    self.tool_result(request_id, {"error": "client_elicitation_not_advertised"}, True)
                    return
                elicitation_id = "fixture-elicitation-" + str(next(self.sequence))
                mailbox = queue.Queue(maxsize=1)
                with self.state_lock:
                    self.pending[elicitation_id] = mailbox
                try:
                    self.emit({"id": elicitation_id, "method": "elicitation/create", "params": {
                        "mode": "form",
                        "message": "Confirm this isolated compatibility fixture only.",
                        "requestedSchema": {
                            "type": "object",
                            "properties": {"confirmation": {"type": "string", "enum": ["accept", "decline"]}},
                            "required": ["confirmation"],
                        },
                    }})
                    deadline = time.monotonic() + 10
                    while not self.stopped.is_set() and not cancelled.is_set():
                        remaining = deadline - time.monotonic()
                        if remaining <= 0:
                            self.tool_result(request_id, {"error": "elicitation_timeout"}, True)
                            return
                        try:
                            response = mailbox.get(timeout=min(0.1, remaining))
                            break
                        except queue.Empty:
                            continue
                    else:
                        self.error(request_id, -32800, "fixture call cancelled")
                        return
                    if "error" in response:
                        self.tool_result(request_id, {"error": "elicitation_rejected"}, True)
                        return
                    result = response.get("result", {})
                    self.tool_result(request_id, {
                        "marker": marker, "action": result.get("action"),
                        "confirmation": (result.get("content") or {}).get("confirmation"),
                    })
                finally:
                    with self.state_lock:
                        self.pending.pop(elicitation_id, None)
            else:
                self.error(request_id, -32602, "unknown fixture tool")
        finally:
            with self.state_lock:
                self.active.pop(request_id, None)

    def handle(self, message):
        if not isinstance(message, dict):
            self.error(None, -32600, "request must be an object")
            return
        request_id = message.get("id")
        method = message.get("method")
        if method is None:
            with self.state_lock:
                mailbox = self.pending.get(request_id)
            if mailbox is not None:
                try:
                    mailbox.put_nowait(message)
                except queue.Full:
                    pass
            return
        params = message.get("params") or {}
        if not isinstance(params, dict):
            self.error(request_id, -32602, "params must be an object")
            return
        if method == "notifications/cancelled":
            with self.state_lock:
                cancelled = self.active.get(params.get("requestId"))
            if cancelled is not None:
                cancelled.set()
            return
        if "id" not in message:
            return
        if method == "initialize":
            self.client_elicitation = "elicitation" in (params.get("capabilities") or {})
            self.result(request_id, {
                "protocolVersion": params.get("protocolVersion", "2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "linger-silent-compat-fixture", "version": "1.0.0"},
            })
        elif method == "ping":
            self.result(request_id, {})
        elif method == "tools/list":
            self.result(request_id, {"tools": TOOLS})
        elif method == "tools/call":
            cancelled = threading.Event()
            with self.state_lock:
                duplicate = request_id in self.active
                if not duplicate:
                    self.active[request_id] = cancelled
            if duplicate:
                self.error(request_id, -32600, "duplicate active request id")
                return
            threading.Thread(target=self.call, args=(request_id, params, cancelled), daemon=True).start()
        else:
            self.error(request_id, -32601, "method not found")

    def run(self):
        try:
            while not self.stopped.is_set():
                line = sys.stdin.readline(MAX_LINE + 1)
                if not line:
                    return
                if len(line) > MAX_LINE:
                    self.error(None, -32700, "protocol line too large")
                    return
                try:
                    self.handle(json.loads(line))
                except (ValueError, TypeError):
                    self.error(None, -32700, "invalid JSON request")
        finally:
            self.stopped.set()
            with self.state_lock:
                for event in self.active.values():
                    event.set()


def self_check():
    flags = subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else 0
    process = subprocess.Popen([sys.executable, "-u", __file__], stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                               encoding="utf-8", creationflags=flags)
    inbox = queue.Queue()

    def read():
        for line in process.stdout:
            inbox.put(json.loads(line))

    threading.Thread(target=read, daemon=True).start()

    def send(value):
        process.stdin.write(json.dumps({"jsonrpc": "2.0", **value}) + "\n")
        process.stdin.flush()

    def receive():
        return inbox.get(timeout=4)

    checks = []
    try:
        send({"id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {"elicitation": {"form": {}}},
            "clientInfo": {"name": "fixture-self-check", "version": "1"}}})
        assert receive()["result"]["protocolVersion"] == "2025-06-18"
        checks.append("initialize_protocol_echo")
        send({"method": "notifications/initialized"})
        send({"id": 2, "method": "tools/list"})
        assert {item["name"] for item in receive()["result"]["tools"]} == {"echo_wait", "ask_fixture"}
        checks.append("tools_discovery")
        send({"id": 3, "method": "tools/call", "params": {
            "name": "echo_wait", "arguments": {"marker": "fixture-test", "delayMs": 500}}})
        send({"id": 4, "method": "ping"})
        assert receive()["id"] == 4
        response = receive()
        assert response["id"] == 3
        assert json.loads(response["result"]["content"][0]["text"]) == {"marker": "fixture-test", "waitCompleted": True}
        checks.append("wait_does_not_block_reader")
        send({"id": 5, "method": "tools/call", "params": {
            "name": "echo_wait", "arguments": {"marker": "x", "delayMs": 1501}}})
        assert receive()["error"]["code"] == -32602
        checks.append("delay_bound")
        send({"id": 6, "method": "tools/call", "params": {
            "name": "ask_fixture", "arguments": {"marker": "ask-test"}}})
        request = receive()
        assert request["method"] == "elicitation/create"
        send({"id": request["id"], "result": {"action": "accept", "content": {"confirmation": "accept"}}})
        response = receive()
        assert response["id"] == 6
        assert json.loads(response["result"]["content"][0]["text"]) == {
            "marker": "ask-test", "action": "accept", "confirmation": "accept"}
        checks.append("elicitation_round_trip")
        send({"id": 7, "method": "tools/call", "params": {
            "name": "echo_wait", "arguments": {"marker": "cancel", "delayMs": 1500}}})
        send({"method": "notifications/cancelled", "params": {"requestId": 7}})
        assert receive()["error"]["code"] == -32800
        checks.append("cancellation")
        process.stdin.close()
        assert process.wait(timeout=4) == 0
        assert process.stderr.read() == ""
        checks.append("clean_eof")
        print(json.dumps({"passed": True, "checks": checks, "modelTurnsStarted": 0}))
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=4)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-check", action="store_true")
    if parser.parse_args().self_check:
        self_check()
    else:
        Server().run()
