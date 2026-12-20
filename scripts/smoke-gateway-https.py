"""Verify that GStreamer's gateway HTTP source loads TLS and rejects an untrusted peer."""

import http.server
import os
from pathlib import Path
import ssl
import subprocess
import sys
import tempfile
import threading


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", "5")
        self.end_headers()
        self.wfile.write(b"ready")


def main(gst_launch, openssl="openssl"):
    with tempfile.TemporaryDirectory() as tmp:
        cert = Path(tmp) / "cert.pem"
        key = Path(tmp) / "key.pem"
        conf = Path(tmp) / "openssl.cnf"
        conf.write_text(
            "[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=ext\n"
            "[dn]\nCN=127.0.0.1\n[ext]\nsubjectAltName=IP:127.0.0.1\n"
            "basicConstraints=critical,CA:TRUE\n",
            encoding="ascii",
        )
        subprocess.run(
            [openssl, "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
             "-config", conf, "-keyout", key, "-out", cert],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
        )
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        with http.server.HTTPServer(("127.0.0.1", 0), Handler) as server:
            server.socket = context.wrap_socket(server.socket, server_side=True)
            worker = threading.Thread(target=server.serve_forever)
            worker.start()
            try:
                result = subprocess.run(
                    [gst_launch, "-q", "souphttpsrc",
                     f"location=https://127.0.0.1:{server.server_port}", "!", "fakesink"],
                    env={**os.environ, "no_proxy": "127.0.0.1", "LC_ALL": "C",
                         "GST_DEBUG": "souphttpsrc:6", "GST_DEBUG_NO_COLOR": "1"},
                    capture_output=True, text=True, timeout=20,
                )
                if result.returncode == 0 or "Unacceptable TLS certificate" not in result.stderr:
                    raise SystemExit(result.stderr or "GStreamer unexpectedly accepted an untrusted CA")
                print("GStreamer loaded TLS and rejected the untrusted certificate.")
            finally:
                server.shutdown()
                worker.join()


if __name__ == "__main__":
    main(*sys.argv[1:])
