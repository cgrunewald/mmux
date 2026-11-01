# Remote-view dev server for the e2e hosts (R-PORTFWD proof): static files (http.server) + a websocket
# echo at /ws (RFC 6455, stdlib only). Binds 127.0.0.1:5173 only, so a client reaches it only through
# the mmux PORTFWD forwarder.   python3 dev.py <dir>
import base64, hashlib, http.server, os, socketserver, struct, sys
os.chdir(sys.argv[1])
class H(http.server.SimpleHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def do_GET(self):
        if self.path != "/ws": return super().do_GET()
        k = self.headers["Sec-WebSocket-Key"]
        acc = base64.b64encode(hashlib.sha1((k + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
        self.send_response(101); self.send_header("Upgrade", "websocket"); self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", acc); self.end_headers(); self.wfile.flush()
        r, w = self.rfile, self.wfile
        while True:
            h = r.read(2)
            if len(h) < 2: return
            op, n = h[0] & 15, h[1] & 127
            if n == 126: n = struct.unpack(">H", r.read(2))[0]
            elif n == 127: n = struct.unpack(">Q", r.read(8))[0]
            m = r.read(4); d = bytes(b ^ m[i % 4] for i, b in enumerate(r.read(n)))
            if op == 8: return
            hdr = bytes([0x80 | op]) + (bytes([n]) if n < 126 else bytes([126]) + struct.pack(">H", n))
            w.write(hdr + d); w.flush()
class S(socketserver.ThreadingMixIn, http.server.HTTPServer): daemon_threads = True; allow_reuse_address = True
S(("127.0.0.1", 5173), H).serve_forever()
