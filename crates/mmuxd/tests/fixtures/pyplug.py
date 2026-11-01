# Minimal JSON-RPC plugin for mmuxd review-2 tests (stdlib only).
# Commands (prefix = $MMUX_PLUGIN_NAME): .events -> topics seen, .output ->
# pane.output text, .call {method, params} -> host reply, .hang -> blocks forever.
import json, os, sys, time

inp, out = sys.stdin.buffer, sys.stdout.buffer
events, output, nid = [], bytearray(), [0]


def send(m):
    m["jsonrpc"] = "2.0"
    b = json.dumps(m).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
    out.flush()


def read():
    n = None
    while True:
        line = inp.readline()
        if not line:
            sys.exit(0)
        line = line.strip()
        if not line:
            break
        k, v = line.split(b":", 1)
        if k.strip().lower() == b"content-length":
            n = int(v)
    return json.loads(inp.read(n))


def host_call(method, params):
    nid[0] += 1
    i = 100000 + nid[0]
    send({"id": i, "method": method, "params": params})
    while True:
        m = read()
        if m.get("id") == i and "method" not in m:
            return m
        handle(m)


def handle(m):
    meth = m.get("method")
    if meth == "initialize":
        send({"id": m["id"], "result": {"subscriptions": ["*"]}})
    elif meth == "event":
        t = m["params"]["topic"]
        events.append(t)
        if t == "pane.output":
            output.extend(bytes(m["params"]["data"].get("bytes") or []))
    elif meth == "command":
        cid = m["params"]["id"].split(".", 1)[1]
        args = m["params"].get("args") or {}
        res = None
        if cid == "events":
            res = events
        elif cid == "output":
            res = output.decode("utf-8", "replace")
        elif cid == "call":
            res = host_call(args["method"], args.get("params") or {})
        elif cid == "hang":
            time.sleep(3600)
        send({"id": m["id"], "result": res})
    elif meth == "shutdown":
        send({"id": m["id"], "result": None})
        sys.exit(0)
    elif "id" in m and meth:
        send({"id": m["id"], "result": None})


while True:
    handle(read())
