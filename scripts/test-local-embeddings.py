#!/usr/bin/env python3
"""Test the Ollama API integration in a network namespace with synthetic vectors."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
from threading import Thread

REPO = Path(__file__).resolve().parents[1]
MODELS = {"embeddinggemma:latest": "a", "bge-m3:latest": "b"}


class Fixture(BaseHTTPRequestHandler):
    def answer(self, value):
        data = json.dumps(value).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path != "/api/tags":
            self.send_error(404)
            return
        self.answer({"models": [
            {"name": name, "digest": bit * 64, "details": {"format": "gguf"}}
            for name, bit in MODELS.items()
        ]})

    def do_POST(self):
        if self.path != "/api/embed":
            self.send_error(404)
            return
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if data["model"] not in MODELS or data["keep_alive"] != 0 or not data["input"]:
            self.send_error(400)
            return
        vector = [1, 2, 0] if data["model"] == "embeddinggemma:latest" else [3, 4, 2, 1]
        self.answer({"embeddings": [vector for _ in data["input"]]})

    def log_message(self, *_args):
        # The fixture never logs document fragments.
        pass


def main():
    namespace = os.readlink("/proc/self/ns/net")
    if len(sys.argv) == 1:
        subprocess.run(["unshare", "--user", "--map-root-user", "--net",
                        sys.executable, __file__, namespace], check=True)
        return
    if len(sys.argv) != 2 or sys.argv[1] == namespace or {
        name for _, name in socket.if_nameindex()
    } != {"lo"}:
        raise RuntimeError("Se necesita un espacio privado con loopback como única interfaz")
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True)
    with ThreadingHTTPServer(("127.0.0.1", 11434), Fixture) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            subprocess.run(["cargo", "test", "--lib", "--locked", "--offline",
                            "--manifest-path", REPO / "crates/explorer-core/Cargo.toml",
                            "intelligence::tests::semantic_models_never_share_vectors_and_removal_erases_processed_data",
                            "--", "--ignored", "--exact"],
                           cwd=REPO, env=dict(os.environ, TANATL_TEST_PRIVATE_EMBEDDINGS="1"),
                           check=True, timeout=150)
        finally:
            server.shutdown()


if __name__ == "__main__":
    main()
