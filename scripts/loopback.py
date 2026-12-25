"""The two programs against each other with a real libcronet, on one machine.

    python3 scripts/loopback.py <libcronet> [directory of the programs]

For every system that kanade runs on; needs curl and openssl. Nothing gets
lost on this path: scripts/interop.sh, for Linux, covers loss.
"""

import hashlib
import http.server
import os
import pathlib
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time

import udp

NAME = "proxy.example.org"
DATA = secrets.token_bytes(4_000_000)


class Target(http.server.BaseHTTPRequestHandler):
    """GET returns the data, POST the digest of what it got."""

    def reply(self, body):
        self.send_response(200)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.reply(DATA)

    def do_POST(self):
        body = self.rfile.read(int(self.headers["content-length"]))
        self.reply(hashlib.sha256(body).hexdigest().encode())

    def log_message(self, *_):
        pass


def free_port(kind):
    with socket.socket(socket.AF_INET, kind) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def certificates(work):
    def openssl(*arguments):
        subprocess.run(["openssl", *arguments], cwd=work, check=True, capture_output=True)

    new_key = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"]
    (work / "ca.cnf").write_text(
        "[req]\ndistinguished_name=dn\nx509_extensions=ca\nprompt=no\n"
        "[dn]\nCN=kanade loopback root\n[ca]\nbasicConstraints=critical,CA:TRUE\n"
        "keyUsage=critical,keyCertSign\nsubjectKeyIdentifier=hash\n"
    )
    (work / "leaf.cnf").write_text(
        f"[req]\ndistinguished_name=dn\nprompt=no\n[dn]\nCN={NAME}\n"
        f"[leaf]\nsubjectAltName=DNS:{NAME}\nextendedKeyUsage=serverAuth\n"
    )
    openssl("req", "-x509", *new_key, "-days", "2", "-config", "ca.cnf",
            "-keyout", "ca.key", "-out", "ca.pem")
    openssl("req", *new_key, "-config", "leaf.cnf", "-keyout", "key.pem", "-out", "leaf.csr")
    openssl("x509", "-req", "-in", "leaf.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-days", "2", "-extfile", "leaf.cnf", "-extensions", "leaf",
            "-out", "cert.pem")


def curl(*arguments):
    done = subprocess.run(
        ["curl", "-sS", "--fail", "--max-time", "60", *arguments], capture_output=True
    )
    if done.returncode != 0:
        raise RuntimeError(f"curl {arguments}: {done.stderr.decode(errors='replace')}")
    return done.stdout


def wait_for(what, seconds, ready):
    end = time.monotonic() + seconds
    while not ready():
        if time.monotonic() > end:
            raise RuntimeError(f"{what}: nothing after {seconds} s")
        time.sleep(0.5)


def listens(port):
    try:
        socket.create_connection(("127.0.0.1", port), 1).close()
        return True
    except OSError:
        return False


def run(library, programs, work):
    certificates(work)
    (work / "data").write_bytes(DATA)
    target = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Target)
    threading.Thread(target=target.serve_forever, daemon=True).start()
    website = f"127.0.0.1:{target.server_port}"
    echo = udp.serve(0)
    has_udp = b"bidirectional_stream_send_datagrams" in library.read_bytes()
    port, password = free_port(socket.SOCK_DGRAM), secrets.token_hex(16)
    running = []

    def start(program, config, log):
        (work / f"{log}.toml").write_text(config, "utf-8")
        out = open(work / f"{log}.log", "wb")
        path = next(p for p in (programs / program, programs / f"{program}.exe") if p.is_file())
        running.append(subprocess.Popen(
            [path, "--config", f"{log}.toml"], cwd=work, stdout=out, stderr=out,
            env={**os.environ, "RUST_LOG": "kanade_client=debug,kanade_server=debug"},
        ))
        return running[-1]

    try:
        start("kanade-server", f"""
listen = "127.0.0.1:{port}"
allow_private_targets = true
tls = {{ certificate = "cert.pem", key = "key.pem" }}
users = [{{ name = "alice", password = "{password}" }}]
fallback = {{ upstream = "{website}" }}
""", "server")
        for loss in ("b2on", "recovery"):
            socks, forward = free_port(socket.SOCK_STREAM), free_port(socket.SOCK_STREAM)
            client = start("kanade-client", f"""
server = {{ name = "{NAME}", port = {port}, ip = "127.0.0.1", username = "alice", password = "{password}", ca = "ca.pem" }}
transport = {{ loss = "{loss}" }}
cronet = {{ library = '{library}' }}
socks5 = [{{ listen = "127.0.0.1:{socks}" }}]
forward = [{{ listen = "127.0.0.1:{forward}", target = "{website}" }}]
""", loss)
            wait_for(f"{loss}: the client", 30, lambda: listens(socks) or client.poll() is not None)
            log = work / f"{loss}.log"
            assert curl(f"http://127.0.0.1:{forward}/") == DATA, f"{loss}: forward"
            proxy = ("--proxy", f"socks5h://127.0.0.1:{socks}", f"http://{website}/")
            for _ in range(3):
                assert curl(*proxy) == DATA, f"{loss}: download"
                digest = curl(*proxy, "--data-binary", f"@{work / 'data'}").decode()
                assert digest == hashlib.sha256(DATA).hexdigest(), f"{loss}: upload"
            if has_udp:
                udp.check(socks, echo, 0.95)
            else:
                print("no datagrams in this libcronet: UDP not tested")
            if loss == "recovery":
                # The channel closes 30 s after the last tunnel and logs its counters.
                wait_for("recovery channel", 60, lambda: b"recovery: Stats" in log.read_bytes())
                stats = re.search(r"recovery: (Stats.*)", log.read_text("utf-8", "replace"))[1]
                assert re.search(r"received: [1-9]", stats), stats
                print(stats)
            client.kill()
            client.wait()
            print(f"{loss}: ok", flush=True)
    except BaseException:
        for log in sorted(work.glob("*.log")):
            print(f"== {log.name}\n" + "\n".join(log.read_text("utf-8", "replace").splitlines()[-40:]), file=sys.stderr)
        raise
    finally:
        for process in running:
            process.kill()
            process.wait()
        target.shutdown()


with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
    run(
        pathlib.Path(sys.argv[1]).resolve(),
        pathlib.Path(sys.argv[2] if len(sys.argv) > 2 else "target/debug").resolve(),
        pathlib.Path(directory).resolve(),
    )
