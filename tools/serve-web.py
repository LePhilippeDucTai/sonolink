#!/usr/bin/env python3
"""Serve the browser receiver (web/) over HTTPS on the local network.

Browsers only give microphone access to HTTPS pages, so this script creates a
self-signed certificate on first use. The phone shows a certificate warning
once: accept it to open the page.

Usage: tools/serve-web.py [--bind ADDRESS] [--port 8443]
       tools/serve-web.py --http --bind 127.0.0.1 --port 8771

With --http the script serves plain HTTP, for use behind a proxy that already
provides HTTPS with a trusted certificate (for example `tailscale serve`).
"""
import argparse
import functools
import http.server
import os
import socket
import ssl
import subprocess
import sys

ROOT = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "web")
CACHE = os.path.join(os.environ.get("XDG_CACHE_HOME", os.path.expanduser("~/.cache")), "sonolink")


def lan_address():
    """Address of the interface that routes to the local network."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect(("192.0.2.1", 9))  # no packet is sent
        return s.getsockname()[0]


def certificate(address):
    os.makedirs(CACHE, mode=0o700, exist_ok=True)
    cert = os.path.join(CACHE, f"web-{address}.crt")
    key = os.path.join(CACHE, f"web-{address}.key")
    if not (os.path.exists(cert) and os.path.exists(key)):
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
             "-nodes", "-days", "365", "-subj", "/CN=sonolink",
             "-addext", f"subjectAltName=IP:{address}", "-keyout", key, "-out", cert],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        os.chmod(key, 0o600)
    return cert, key


class Handler(http.server.SimpleHTTPRequestHandler):
    extensions_map = {**http.server.SimpleHTTPRequestHandler.extensions_map,
                      ".wasm": "application/wasm", ".js": "text/javascript"}

    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

    def log_message(self, fmt, *args):
        print(f"{self.address_string()} {fmt % args}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--bind", help="address to listen on (default: the local network address)")
    parser.add_argument("--port", type=int, default=8443)
    parser.add_argument("--http", action="store_true",
                        help="plain HTTP, behind a proxy that provides HTTPS")
    args = parser.parse_args()
    if not os.path.exists(os.path.join(ROOT, "pkg", "sonolink_web_bg.wasm")):
        sys.exit("web/pkg is missing: run tools/build-web.sh first")
    address = args.bind or lan_address()
    server = http.server.ThreadingHTTPServer(
        (address, args.port), functools.partial(Handler, directory=ROOT))
    if args.http:
        print(f"Sonolink web receiver (plain HTTP): http://{address}:{args.port}/", flush=True)
    else:
        cert, key = certificate(address)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        print(f"Sonolink web receiver: https://{address}:{args.port}/", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
