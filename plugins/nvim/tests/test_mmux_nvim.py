#!/usr/bin/env python3
"""mmux.nvim (N4) test: a tiny fake mmux broker (stdlib-only msgpack-rpc client)
drives `nvim --headless --clean --listen <sock>` with the plugin on runtimepath and
asserts the mmux_buffer / mmux_cursor / mmux_diagnostics notifications.
Starts and kills only its own nvim processes."""
import os, socket, struct, subprocess, sys, tempfile, time, shutil

PLUGIN = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))

# ---------------------------------------------------------------- msgpack
def pack(o):
    if o is None: return b"\xc0"
    if o is True: return b"\xc3"
    if o is False: return b"\xc2"
    if isinstance(o, int):
        if 0 <= o < 128: return bytes([o])
        if -32 <= o < 0: return struct.pack("b", o)
        if 0 <= o < 2**32: return b"\xce" + struct.pack(">I", o)
        return b"\xd3" + struct.pack(">q", o)
    if isinstance(o, float): return b"\xcb" + struct.pack(">d", o)
    if isinstance(o, str):
        b = o.encode()
        if len(b) < 32: return bytes([0xa0 | len(b)]) + b
        return b"\xdb" + struct.pack(">I", len(b)) + b
    if isinstance(o, (list, tuple)):
        h = bytes([0x90 | len(o)]) if len(o) < 16 else b"\xdd" + struct.pack(">I", len(o))
        return h + b"".join(pack(x) for x in o)
    if isinstance(o, dict):
        h = bytes([0x80 | len(o)]) if len(o) < 16 else b"\xdf" + struct.pack(">I", len(o))
        return h + b"".join(pack(k) + pack(v) for k, v in o.items())
    raise TypeError(o)

class Short(Exception): pass

def unpack(b, i=0):
    def need(n):
        if i + n > len(b): raise Short()
    need(1); t = b[i]; i += 1
    def rd(fmt):
        nonlocal i
        n = struct.calcsize(fmt); need(n)
        v = struct.unpack(fmt, b[i:i+n])[0]; i += n; return v
    def raw(n):
        nonlocal i
        need(n); v = b[i:i+n]; i += n; return v
    def arr(n):
        nonlocal i
        out = []
        for _ in range(n):
            v, i = unpack(b, i); out.append(v)
        return out
    def mp(n):
        nonlocal i
        out = {}
        for _ in range(n):
            k, i = unpack(b, i); v, i = unpack(b, i); out[k] = v
        return out
    if t < 0x80: return t, i
    if t >= 0xe0: return t - 256, i
    if 0x80 <= t <= 0x8f: return mp(t & 0xf), i
    if 0x90 <= t <= 0x9f: return arr(t & 0xf), i
    if 0xa0 <= t <= 0xbf: return raw(t & 0x1f).decode(), i
    if t == 0xc0: return None, i
    if t == 0xc2: return False, i
    if t == 0xc3: return True, i
    if t in (0xc4, 0xd9): return (raw(rd(">B")) if t == 0xc4 else raw(rd(">B")).decode()), i
    if t in (0xc5, 0xda): n = rd(">H"); v = raw(n); return (v if t == 0xc5 else v.decode()), i
    if t in (0xc6, 0xdb): n = rd(">I"); v = raw(n); return (v if t == 0xc6 else v.decode()), i
    if t == 0xca: return rd(">f"), i
    if t == 0xcb: return rd(">d"), i
    if t == 0xcc: return rd(">B"), i
    if t == 0xcd: return rd(">H"), i
    if t == 0xce: return rd(">I"), i
    if t == 0xcf: return rd(">Q"), i
    if t == 0xd0: return rd(">b"), i
    if t == 0xd1: return rd(">h"), i
    if t == 0xd2: return rd(">i"), i
    if t == 0xd3: return rd(">q"), i
    if t == 0xdc: return arr(rd(">H")), i
    if t == 0xdd: return arr(rd(">I")), i
    if t == 0xde: return mp(rd(">H")), i
    if t == 0xdf: return mp(rd(">I")), i
    if t in (0xd4, 0xd5, 0xd6, 0xd7, 0xd8):  # fixext (nvim Buffer/Window/Tabpage handles)
        n = {0xd4: 1, 0xd5: 2, 0xd6: 4, 0xd7: 8, 0xd8: 16}[t]; raw(1); return raw(n), i
    if t in (0xc7, 0xc8, 0xc9):
        n = rd({0xc7: ">B", 0xc8: ">H", 0xc9: ">I"}[t]); raw(1); return raw(n), i
    raise ValueError(hex(t))

# ---------------------------------------------------------------- rpc client
class Rpc:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX); self.s.connect(path); self.s.settimeout(0.05)
        self.buf = b""; self.next = 1; self.notes = []; self.replies = {}
    def _pump(self, timeout):
        end = time.time() + timeout
        while True:
            try:
                d = self.s.recv(65536)
                if not d: raise EOFError("nvim closed")
                self.buf += d
            except socket.timeout:
                pass
            while self.buf:
                try: msg, n = unpack(self.buf)
                except Short: break
                self.buf = self.buf[n:]
                if msg[0] == 1: self.replies[msg[1]] = (msg[2], msg[3])
                elif msg[0] == 2: self.notes.append((msg[1], msg[2][0] if msg[2] else None))
                elif msg[0] == 0: self.s.sendall(pack([1, msg[1], "unsupported", None]))
            if time.time() >= end: return
    def call(self, method, *args):
        rid = self.next; self.next += 1
        self.s.sendall(pack([0, rid, method, list(args)]))
        end = time.time() + 5
        while rid not in self.replies:
            if time.time() > end: raise TimeoutError(method)
            self._pump(0.02)
        err, res = self.replies.pop(rid)
        if err: raise RuntimeError(f"{method}: {err}")
        return res
    def lua(self, code, *args): return self.call("nvim_exec_lua", code, list(args))
    def wait(self, method, pred=lambda p: True, timeout=3.0):
        end = time.time() + timeout
        while time.time() < end:
            for k, (m, p) in enumerate(self.notes):
                if m == method and pred(p):
                    del self.notes[: k + 1]; return p
            self._pump(0.02)
        raise AssertionError(f"no {method} notification; got {self.notes}")
    def drain(self, t=0.3): self._pump(t); n = self.notes; self.notes = []; return n
    def close(self): self.s.close()

# ---------------------------------------------------------------- harness
class Nvim:
    def __init__(self, tmp):
        self.sock = os.path.join(tmp, "n.sock")
        rc = os.path.join(tmp, "init.lua")
        with open(rc, "w") as f:
            f.write(f"vim.opt.rtp:prepend({PLUGIN!r})\nvim.cmd('runtime plugin/mmux.lua')\nvim.o.updatetime = 100\n")
        self.p = subprocess.Popen(["nvim", "--headless", "--clean", "-u", rc, "--listen", self.sock],
                                  stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, cwd=tmp)
        end = time.time() + 10
        while not os.path.exists(self.sock):
            if time.time() > end or self.p.poll() is not None: raise RuntimeError("nvim socket never appeared")
            time.sleep(0.02)
    def stop(self):
        if self.p.poll() is None:
            self.p.kill()
        self.p.wait()

def broker(path, name="mmux"):
    r = Rpc(path)
    if name: r.call("nvim_set_client_info", name, {}, "remote", {}, {})
    return r

TESTS = []
def test(f): TESTS.append(f); return f

@test
def no_broker_is_noop(nv, tmp):
    r = broker(nv.sock, name=None)  # plain client, not mmux
    r.call("nvim_command", "edit " + os.path.join(tmp, "a.txt"))
    assert r.lua("return #require('mmux').channels()") == 0
    notes = r.drain()
    assert not [n for n in notes if n[0].startswith("mmux_")], notes
    r.close()

@test
def attach_sends_snapshot(nv, tmp):
    p = os.path.join(tmp, "snap.lua"); open(p, "w").write("local x = 1\n")
    pre = broker(nv.sock, name=None); pre.call("nvim_command", "edit " + p); pre.close()
    r = broker(nv.sock)
    b = r.wait("mmux_buffer", lambda x: x["event"] == "enter")
    assert b["path"].endswith("snap.lua") and b["filetype"] == "lua" and b["modified"] is False, b
    c = r.wait("mmux_cursor"); assert c["line"] == 1 and c["col"] == 1, c
    d = r.wait("mmux_diagnostics"); assert d["counts"] == {"error": 0, "warn": 0, "info": 0, "hint": 0}, d
    r.close()

@test
def buffer_enter_write_delete(nv, tmp):
    r = broker(nv.sock); r.drain()
    p = os.path.join(tmp, "b.rs")
    r.call("nvim_command", "edit " + p)
    b = r.wait("mmux_buffer", lambda x: x["event"] == "enter" and x["path"].endswith("b.rs"))
    assert b["filetype"] == "rust", b
    r.call("nvim_buf_set_lines", 0, 0, -1, False, ["fn main() {}"])
    assert r.call("nvim_get_option_value", "modified", {}) is True
    r.call("nvim_command", "write")
    w = r.wait("mmux_buffer", lambda x: x["event"] == "write")
    assert w["path"].endswith("b.rs") and w["modified"] is False, w
    r.call("nvim_command", "enew | bdelete " + p.replace(" ", "\\ "))
    r.wait("mmux_buffer", lambda x: x["event"] == "delete" and x["path"].endswith("b.rs"))
    r.close()

@test
def cursor_is_debounced(nv, tmp):
    r = broker(nv.sock)
    p = os.path.join(tmp, "c.txt"); open(p, "w").write("".join(f"line {i}\n" for i in range(50)))
    r.call("nvim_command", "edit " + p); r.drain(0.4)
    for ln in range(2, 22):  # 20 quick moves → one notification for the last position
        r.lua("vim.api.nvim_win_set_cursor(0, {...}); vim.api.nvim_exec_autocmds('CursorMoved', {})", ln, 3)
    notes = [n for n in r.drain(0.6) if n[0] == "mmux_cursor"]
    assert len(notes) == 1, notes
    assert notes[0][1]["line"] == 21 and notes[0][1]["col"] == 4 and notes[0][1]["path"].endswith("c.txt"), notes
    r.close()

@test
def diagnostics_counts_and_items(nv, tmp):
    r = broker(nv.sock)
    p = os.path.join(tmp, "d.py"); open(p, "w").write("a\nb\nc\n")
    r.call("nvim_command", "edit " + p); r.drain()
    r.lua("""
      local ns = vim.api.nvim_create_namespace('t')
      local E, W, H = vim.diagnostic.severity.ERROR, vim.diagnostic.severity.WARN, vim.diagnostic.severity.HINT
      vim.diagnostic.set(ns, 0, {
        {lnum=2, col=0, severity=W, message='unused', source='lint'},
        {lnum=0, col=1, severity=E, message='syntax error', source='py'},
        {lnum=1, col=0, severity=H, message='hint'},
        {lnum=0, col=0, severity=E, message='first'},
      })""")
    d = r.wait("mmux_diagnostics", lambda x: x["counts"]["error"] == 2)
    assert d["counts"] == {"error": 2, "warn": 1, "info": 0, "hint": 1}, d
    assert d["path"].endswith("d.py")
    assert [i["message"] for i in d["items"]] == ["first", "syntax error", "unused", "hint"], d["items"]
    assert d["items"][1] == {"line": 1, "col": 2, "severity": "error", "message": "syntax error", "source": "py"}, d["items"][1]
    r.lua("require('mmux').setup{max_diagnostics = 1}; vim.diagnostic.reset()")
    d = r.wait("mmux_diagnostics", lambda x: x["counts"]["error"] == 0)
    assert d["items"] == [], d
    r.close()

@test
def explicit_attach_and_dead_channel(nv, tmp):
    a = broker(nv.sock, name=None)
    assert a.lua("return require('mmux').attach(...)", a.call("nvim_get_api_info")[0]) is True
    a.wait("mmux_buffer", lambda x: x["event"] == "enter")
    m = broker(nv.sock); m.drain()
    assert len(a.lua("return require('mmux').channels()")) == 2
    m.close()  # broker goes away; the next notify must not error
    time.sleep(0.2)
    a.call("nvim_command", "edit " + os.path.join(tmp, "e.txt"))
    a.wait("mmux_buffer", lambda x: x["event"] == "enter" and (x["path"] or "").endswith("e.txt"))
    assert len(a.lua("return require('mmux').channels()")) == 1
    a.close()

def main():
    if not shutil.which("nvim"): print("nvim not found"); return 1
    passed = failed = 0
    for t in TESTS:
        tmp = tempfile.mkdtemp(prefix="mmuxnv")
        nv = Nvim(tmp)
        try:
            t(nv, tmp); print(f"test {t.__name__} ... ok"); passed += 1
        except Exception as e:
            print(f"test {t.__name__} ... FAILED: {type(e).__name__}: {e}"); failed += 1
        finally:
            nv.stop(); shutil.rmtree(tmp, ignore_errors=True)
    print(f"test result: {'ok' if not failed else 'FAILED'}. {passed} passed; {failed} failed")
    return 1 if failed else 0

if __name__ == "__main__":
    sys.exit(main())
