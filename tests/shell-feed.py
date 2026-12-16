"""Isolated TLS origin for signed feeds and the loopback fleet fixture (Linux CI)."""
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import ssl
import subprocess


class Feed(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if self.path != "/api/v1/pairing/claim" or not Path("claim").exists():
            return self.send_error(404)
        self.reply(Path("claim").read_bytes())

    def do_GET(self):
        with open("requests", "a") as log:
            print(self.path, file=log)
        if self.path.startswith("/api/v1/peer/"):
            paired = self.headers.get("X-Orqella-Peer-Token")
            if paired:
                if self.headers["Host"].split(":")[0] != Path("expected-host").read_text():
                    Path("wrong-host").touch()
                    return self.send_error(403)
                if paired != "test-only":
                    return self.send_error(401)
            elif self.headers.get("X-Orqella") != "1":
                return self.send_error(403)
            if Path("deny").exists():
                return self.send_error(403)
        root = Path("public").resolve()
        path = (root / self.path.lstrip("/")).resolve()
        if not path.is_relative_to(root) or not path.is_file():
            return self.send_error(404)
        if self.path == "/redirect/index.json":
            self.send_response(302)
            self.send_header("Location", "/main/index.json")
            self.end_headers()
            return
        if self.path == "/limited/index.json":
            return self.send_error(429)
        self.reply(path.read_bytes())

    def reply(self, data):
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data[:10] if Path("interrupt").exists() and self.path.endswith(".tar.gz") else data)


subprocess.run([
    "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1,DNS:localhost",
    "-addext", "basicConstraints=critical,CA:FALSE", "-keyout", "key.pem",
    "-out", "cert.pem",
], check=True, stderr=subprocess.PIPE)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("cert.pem", "key.pem")
with HTTPServer(("127.0.0.1", 0), Feed) as server:
    server.socket = context.wrap_socket(server.socket, server_side=True)
    print(f"https://127.0.0.1:{server.server_port}", flush=True)
    server.serve_forever()
