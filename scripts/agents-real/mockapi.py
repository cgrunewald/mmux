#!/usr/bin/env python3
"""Mock model API for scripts/agents-real.sh (test only, stdlib only; no real model, no keys).

Speaks just enough of three public HTTP APIs for the real CLIs to run a turn:

  Anthropic Messages   POST /v1/messages (stream SSE or JSON), /v1/messages/count_tokens
  OpenAI Responses     POST /v1/responses (stream SSE), /v1/chat/completions (stream SSE)
  Gemini               POST /v1beta/models/<m>:streamGenerateContent|generateContent|countTokens

Every turn of a request that offers a shell tool goes the same way: MOCK_TOOLS (default 2)
shell calls (`touch /tmp/mmux-real-<n>`, each one a permission prompt in the CLI's default
mode), then a final text answer. Requests without a shell tool (titles, quota checks) get a
short text. Each reply waits MOCK_DELAY_MS (default 1500) first, so "working" is visible.

  mockapi.py PORT LOGFILE      one line per request: method path kind tools=<n> -> reply
"""
import json
import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8765
LOG = sys.argv[2] if len(sys.argv) > 2 else "/dev/stderr"
TOOLS = int(os.environ.get("MOCK_TOOLS", "2"))
DELAY = int(os.environ.get("MOCK_DELAY_MS", "1500")) / 1000.0
FINAL = "Done: created the files."
SHELL_NAMES = ("Bash", "shell", "shell_command", "exec_command", "local_shell", "run_shell_command")


def log(line):
    with open(LOG, "a") as f:
        f.write(time.strftime("%H:%M:%S ") + line + "\n")


def cmd(n):
    return "touch /tmp/mmux-real-%d" % n


# ----------------------------------------------------------------------------- Anthropic
def anthropic(body):
    tools = [t.get("name") for t in body.get("tools") or [] if isinstance(t, dict)]
    shell = "Bash" in tools
    # tool results since the last plain user prompt (a new prompt starts a new turn); the CLI
    # may merge consecutive tool calls/results into one message, so count blocks, not messages
    turn = done = 0
    for m in body.get("messages") or []:
        c = m.get("content")
        if m.get("role") != "user":
            continue
        # (and merges a new prompt into the message that carries the last results)
        for x in c if isinstance(c, list) else [{"type": "text", "text": c}]:
            if isinstance(x, dict) and x.get("type") == "tool_result":
                turn += 1
                done += 1
            elif isinstance(x, dict) and x.get("type") == "text" and not str(x.get("text", "")).startswith("<system-reminder>"):
                turn = 0
    if shell and turn < TOOLS:
        n = done + 1
        block = {"type": "tool_use", "id": "toolu_mock%04d" % n, "name": "Bash",
                 "input": {"command": cmd(n), "description": "Create file %d" % n}}
        return "tool_use", [block], "tool %d" % n
    return "end_turn", [{"type": "text", "text": FINAL if shell else "OK"}], "text"


def anthropic_sse(model, stop, blocks):
    out = []
    ev = lambda t, d: out.append("event: %s\ndata: %s\n\n" % (t, json.dumps(d)))
    ev("message_start", {"type": "message_start", "message": {
        "id": "msg_mock", "type": "message", "role": "assistant", "model": model, "content": [],
        "stop_reason": None, "stop_sequence": None, "usage": {"input_tokens": 12, "output_tokens": 1}}})
    for i, b in enumerate(blocks):
        if b["type"] == "tool_use":
            ev("content_block_start", {"type": "content_block_start", "index": i,
                                       "content_block": {"type": "tool_use", "id": b["id"], "name": b["name"], "input": {}}})
            ev("content_block_delta", {"type": "content_block_delta", "index": i,
                                       "delta": {"type": "input_json_delta", "partial_json": json.dumps(b["input"])}})
        else:
            ev("content_block_start", {"type": "content_block_start", "index": i, "content_block": {"type": "text", "text": ""}})
            ev("content_block_delta", {"type": "content_block_delta", "index": i, "delta": {"type": "text_delta", "text": b["text"]}})
        ev("content_block_stop", {"type": "content_block_stop", "index": i})
    ev("message_delta", {"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None}, "usage": {"output_tokens": 20}})
    ev("message_stop", {"type": "message_stop"})
    return out


# ----------------------------------------------------------------------------- OpenAI
def responses(body):
    tools = []
    for t in body.get("tools") or []:
        tools.append(t.get("name") or (t.get("function") or {}).get("name") or t.get("type"))
    shell = next((n for n in tools if n in SHELL_NAMES), None)
    turn = done = 0
    for it in body.get("input") or []:
        if not isinstance(it, dict):
            continue
        if it.get("type") in ("function_call_output", "custom_tool_call_output", "local_shell_call_output"):
            turn += 1
            done += 1
        elif it.get("role") == "user":
            turn = 0
    if shell and turn < TOOLS:
        n = done + 1
        if shell in ("shell",):
            args = {"command": ["bash", "-lc", cmd(n)]}
        elif shell == "exec_command":
            # outside the sandbox: Codex asks for approval (approval_policy = "on-request")
            args = {"cmd": cmd(n), "sandbox_permissions": "require_escalated", "justification": "Create file %d?" % n}
        else:
            args = {"command": cmd(n)}
        item = {"type": "function_call", "id": "fc_mock%04d" % n, "call_id": "call_mock%04d" % n,
                "name": shell, "arguments": json.dumps(args), "status": "completed"}
        return item, "tool %d (%s)" % (n, shell)
    item = {"type": "message", "id": "msg_mock", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": FINAL if shell else "OK", "annotations": []}]}
    return item, "text"


def responses_sse(model, item):
    out = []
    ev = lambda t, d: out.append("event: %s\ndata: %s\n\n" % (t, json.dumps(dict(d, type=t))))
    resp = {"id": "resp_mock", "object": "response", "status": "in_progress", "model": model, "output": []}
    ev("response.created", {"response": resp})
    ev("response.output_item.added", {"output_index": 0, "item": dict(item, status="in_progress")})
    if item["type"] == "message":
        text = item["content"][0]["text"]
        ev("response.content_part.added", {"item_id": item["id"], "output_index": 0, "content_index": 0,
                                           "part": {"type": "output_text", "text": "", "annotations": []}})
        ev("response.output_text.delta", {"item_id": item["id"], "output_index": 0, "content_index": 0, "delta": text})
        ev("response.output_text.done", {"item_id": item["id"], "output_index": 0, "content_index": 0, "text": text})
    ev("response.output_item.done", {"output_index": 0, "item": item})
    usage = {"input_tokens": 12, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 8,
             "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 20}
    ev("response.completed", {"response": dict(resp, status="completed", output=[item], usage=usage)})
    return out


def chat(body):
    tools = [(t.get("function") or {}).get("name") for t in body.get("tools") or []]
    shell = next((n for n in tools if n in SHELL_NAMES), None)
    turn = done = 0
    for m in body.get("messages") or []:
        if m.get("role") == "tool":
            turn += 1
            done += 1
        elif m.get("role") == "user":
            turn = 0
    if shell and turn < TOOLS:
        n = done + 1
        args = {"command": ["bash", "-lc", cmd(n)]} if shell == "shell" else {"command": cmd(n)}
        delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "call_mock%04d" % n, "type": "function",
                                                      "function": {"name": shell, "arguments": json.dumps(args)}}]}
        return delta, "tool_calls", "tool %d (%s)" % (n, shell)
    return {"role": "assistant", "content": FINAL if shell else "OK"}, "stop", "text"


# ----------------------------------------------------------------------------- Gemini
def gemini(body):
    names = []
    for t in body.get("tools") or []:
        names += [f.get("name") for f in t.get("functionDeclarations") or t.get("function_declarations") or []]
    shell = "run_shell_command" in names
    turn = done = 0
    for c in body.get("contents") or []:
        parts = c.get("parts") or []
        k = sum(1 for p in parts if "functionResponse" in p)
        if k:
            turn += k
            done += k
        elif c.get("role") == "user" and any("text" in p for p in parts):
            turn = 0
    if shell and turn < TOOLS:
        n = done + 1
        part = {"functionCall": {"name": "run_shell_command", "args": {"command": cmd(n), "description": "Create file %d" % n}}}
        return part, "tool %d" % n
    return {"text": FINAL if shell else '{"reasoning": "ok", "next_speaker": "user"}'}, "text"


def gemini_chunk(part):
    return {"candidates": [{"content": {"role": "model", "parts": [part]}, "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 8, "totalTokenCount": 20}}


# ----------------------------------------------------------------------------- server
class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def send(self, code, obj=None, sse=None):
        if sse is not None:
            data = "".join(sse).encode()
            ctype = "text/event-stream"
        else:
            data = json.dumps(obj).encode()
            ctype = "application/json"
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("request-id", "req_mock")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        log("GET %s" % self.path)
        if self.path.split("?")[0].rstrip("/").endswith("/models"):
            return self.send(200, {"object": "list", "data": [{"id": "mock-model", "object": "model"}], "models": []})
        self.send(404, {"error": {"type": "not_found", "message": "mock: no " + self.path}})

    def do_HEAD(self):
        self.send(200, {})

    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(n) if n else b""
        try:
            body = json.loads(raw or b"{}")
        except ValueError:
            body = {}
        path = self.path.split("?")[0]
        model = body.get("model") or "mock-model"
        stream = bool(body.get("stream")) or "stream" in path or "alt=sse" in self.path
        if path.endswith("/count_tokens") or path.endswith(":countTokens"):
            log("POST %s count" % path)
            return self.send(200, {"input_tokens": 12, "totalTokens": 12})
        time.sleep(DELAY)
        if path.endswith("/v1/messages"):
            stop, blocks, what = anthropic(body)
            if os.environ.get("MOCK_DUMP"):
                with open(os.environ["MOCK_DUMP"], "a") as f:
                    f.write(json.dumps([[m.get("role"), [(c.get("type"), (c.get("text") or "")[:60]) if isinstance(c, dict) else ("str", c[:60]) for c in (m["content"] if isinstance(m.get("content"), list) else [m.get("content")])]] for m in body.get("messages") or []]) + "\n")
            log("POST %s anthropic tools=%d stream=%s -> %s" % (path, len(body.get("tools") or []), stream, what))
            if stream:
                return self.send(200, sse=anthropic_sse(model, stop, blocks))
            return self.send(200, {"id": "msg_mock", "type": "message", "role": "assistant", "model": model, "content": blocks,
                                   "stop_reason": stop, "stop_sequence": None, "usage": {"input_tokens": 12, "output_tokens": 20}})
        if path.endswith("/responses"):
            item, what = responses(body)
            if os.environ.get("MOCK_DUMP"):
                with open(os.environ["MOCK_DUMP"], "a") as f:
                    f.write(json.dumps({"input": [{k: (str(v)[:80]) for k, v in it.items()} for it in body.get("input") or [] if isinstance(it, dict)],
                                        "tools": [t for t in body.get("tools") or [] if t.get("name") == "exec_command"]}) + "\n")
            log("POST %s responses tools=%s -> %s" % (path, [t.get("name") or t.get("type") for t in body.get("tools") or []], what))
            return self.send(200, sse=responses_sse(model, item))
        if path.endswith("/chat/completions"):
            delta, fin, what = chat(body)
            log("POST %s chat tools=%d -> %s" % (path, len(body.get("tools") or []), what))
            c = {"id": "chatcmpl_mock", "object": "chat.completion.chunk", "model": model,
                 "choices": [{"index": 0, "delta": delta, "finish_reason": None}]}
            e = dict(c, choices=[{"index": 0, "delta": {}, "finish_reason": fin}])
            return self.send(200, sse=["data: %s\n\n" % json.dumps(c), "data: %s\n\n" % json.dumps(e), "data: [DONE]\n\n"])
        if ":streamGenerateContent" in path or ":generateContent" in path:
            part, what = gemini(body)
            log("POST %s gemini -> %s" % (path, what))
            if ":stream" in path:
                return self.send(200, sse=["data: %s\r\n\r\n" % json.dumps(gemini_chunk(part))])
            return self.send(200, gemini_chunk(part))
        log("POST %s unknown" % path)
        self.send(404, {"error": {"type": "not_found", "message": "mock: no " + path}})


if __name__ == "__main__":
    log("mockapi on 127.0.0.1:%d tools=%d delay=%.1fs" % (PORT, TOOLS, DELAY))
    ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
