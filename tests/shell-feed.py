"""Isolated TLS origin for the signed shell feed tests (Linux CI)."""
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import ssl
import subprocess


class Feed(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        with open("requests", "a") as log:
            print(self.path, file=log)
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
        data = path.read_bytes()
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data[:10] if Path("interrupt").exists() and self.path.endswith(".tar.gz") else data)


subprocess.run([
    "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
    "-addext", "basicConstraints=critical,CA:FALSE", "-keyout", "key.pem",
    "-out", "cert.pem",
], check=True, stderr=subprocess.PIPE)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("cert.pem", "key.pem")
with HTTPServer(("127.0.0.1", 0), Feed) as server:
    server.socket = context.wrap_socket(server.socket, server_side=True)
    print(f"https://127.0.0.1:{server.server_port}", flush=True)
    server.serve_forever()
