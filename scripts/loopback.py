"""Real libcronet client against the test-only loopback peer on each platform.

    python3 scripts/loopback.py <libcronet> [directories of the programs]

For every system that kanade runs on; needs curl and openssl. Nothing gets
lost on this path. scripts/front.sh exercises the Linux backend with Envoy.
"""

import hashlib
import json
import http.server
import os
import pathlib
import re
import secrets
import shutil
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


def curl(*arguments, data=None):
    done = subprocess.run(
        ["curl", "-sS", "--fail", "--max-time", "60", *arguments], capture_output=True, input=data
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


def peer(work, port, password, cert="cert.pem", log="server"):
    """Start a server for the user alice."""
    # The test binary never ships. Cargo says in this manifest where it is.
    program = os.environ.get("KANADE_TEST_PEER")
    if not program:
        with open("peer.json", encoding="utf-8") as manifest:
            program, = [event["executable"] for event in map(json.loads, manifest)
                        if event.get("executable") and event["target"]["name"] == "kanade_server"
                        and event["profile"]["test"]]
    with open(work / f"{log}.log", "wb") as out:
        process = subprocess.Popen(
            [program, "--exact", "tests::interop_peer", "--ignored", "--nocapture"],
            cwd=work, stdout=out, stderr=out, env={**os.environ,
                "KANADE_TEST_PASSWORD": password, "KANADE_TEST_CERT": cert,
                "KANADE_TEST_PORT": str(port)})
    try:
        wait_for(log, 15, lambda: b"listening" in (work / f"{log}.log").read_bytes())
    except BaseException:
        process.kill()
        raise
    return process


def run(library, programs, work):
    certificates(work)
    # Exercise the documented bare filenames on every OS.
    shutil.copyfile(library, work / library.name)
    library = library.name
    (work / "data").write_bytes(DATA)
    target = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Target)
    threading.Thread(target=target.serve_forever, daemon=True).start()
    website = f"127.0.0.1:{target.server_port}"
    echo = udp.serve(0)
    port, password = free_port(socket.SOCK_DGRAM), secrets.token_hex(16)
    running = []

    def start_peer(endpoint, cert, log):
        running.append(peer(work, endpoint, password, cert, log))
        return running[-1]

    def start(program, config, log):
        (work / f"{log}.toml").write_text(config, "utf-8")
        out = open(work / f"{log}.log", "wb")
        path = next(
            p for d in programs for p in (d / program, d / f"{program}.exe") if p.is_file()
        )
        running.append(subprocess.Popen(
            [path, "--config", f"{log}.toml"], cwd=work, stdout=out, stderr=out,
            env={**os.environ, "RUST_LOG": "kanade_client=debug,kanade_server=debug"},
        ))
        return running[-1]

    try:
        start_peer(port, "cert.pem", "server")
        if sys.platform == "linux":
            # Use real TLS connections. A rejected certificate must never reach
            # the HTTP target, even with working credentials and a reachable IP.
            other = work / "other"
            other.mkdir()
            certificates(other)
            (work / "expired.cnf").write_text(
                "[ca]\ndefault_ca=issuer\n[issuer]\nprivate_key=ca.key\ncertificate=ca.pem\n"
                "database=index\nserial=serial\nnew_certs_dir=.\ndefault_md=sha256\n"
                "policy=policy\n[policy]\ncommonName=supplied\n"
            )
            (work / "index").touch()
            (work / "serial").write_text("01\n")
            subprocess.run(["openssl", "ca", "-batch", "-notext", "-config", "expired.cnf",
                            "-in", "leaf.csr", "-out", "expired.pem", "-extfile", "leaf.cnf",
                            "-extensions", "leaf", "-startdate", "200101000000Z",
                            "-enddate", "200102000000Z"], cwd=work, check=True, capture_output=True)
            expired = free_port(socket.SOCK_DGRAM)
            stale = start_peer(expired, "expired.pem", "stale")
            for label, name, ca, endpoint in [("wrong-root", NAME, "other/ca.pem", port),
                                            ("wrong-name", "wrong.example.org", "ca.pem", port),
                                            ("wrong-sni", f'{NAME}", sni = "wrong.example.org', "ca.pem", port),
                                            ("expired", NAME, "ca.pem", expired)]:
                forward = free_port(socket.SOCK_STREAM)
                client = start("kanade-client", f"""
min_version = "0.3.0"
server = {{ name = "{name}", port = {endpoint}, ip = "127.0.0.1", username = "alice", password = "{password}", ca = "{ca}" }}
cronet = {{ library = '{library}' }}
forward = [{{ listen = "127.0.0.1:{forward}", target = "{website}" }}]
""", label)
                wait_for(label, 15, lambda: listens(forward))
                with socket.create_connection(("127.0.0.1", forward), 5) as conn:
                    conn.sendall(b"GET / HTTP/1.0\r\n\r\n")
                    try:
                        assert conn.recv(1) == b"", label
                    except ConnectionResetError:
                        pass
                log = work / f"{label}.log"
                wait_for(label, 5, lambda: re.search(rb"Cronet -(200|201|202|358|356)\)", log.read_bytes()))
                assert client.poll() is None and stale.poll() is None
                client.kill()
                client.wait()
                print(f"{label}: rejected", flush=True)
        # The name in the certificate, then an address that only sni makes usable.
        direct = f'name = "{NAME}", ip = "127.0.0.1"'
        relayed = f'name = "127.0.0.1", sni = "{NAME}", ech = true'
        for label, loss, where in [(f"{loss}{suffix}", loss, where)
                                   for suffix, where in (("", direct), ("-sni", relayed))
                                   for loss in ("b2on", "b2on+recovery")]:
            socks, forward = free_port(socket.SOCK_STREAM), free_port(socket.SOCK_STREAM)
            client = start("kanade-client", f"""
min_version = "0.3.0"
server = {{ {where}, port = {port}, username = "alice", password = "{password}", ca = "ca.pem" }}
transport = {{ loss = "{loss}" }}
cronet = {{ library = '{library}' }}
socks5 = [{{ listen = "127.0.0.1:{socks}" }}]
forward = [{{ listen = "127.0.0.1:{forward}", target = "{website}" }}]
""", label)
            wait_for(f"{label}: the client", 30, lambda: listens(socks) or client.poll() is not None)
            log = work / f"{label}.log"
            assert curl(f"http://127.0.0.1:{forward}/") == DATA, f"{label}: forward"
            proxy = ("--proxy", f"socks5h://127.0.0.1:{socks}", f"http://{website}/")
            for _ in range(3):
                assert curl(*proxy) == DATA, f"{label}: download"
                digest = curl(*proxy, "--data-binary", f"@{work / 'data'}").decode()
                assert digest == hashlib.sha256(DATA).hexdigest(), f"{label}: upload"
            udp.check(socks, echo, 0.95)
            if loss == "b2on+recovery":
                # The channel closes 30 s after the last tunnel and logs its counters.
                wait_for("recovery channel", 60, lambda: b"recovery: Stats" in log.read_bytes())
                stats = re.search(r"recovery: (Stats.*)", log.read_text("utf-8", "replace"))[1]
                assert re.search(r"received: [1-9]", stats), stats
                print(stats)
            client.kill()
            client.wait()
            print(f"{label}: ok", flush=True)
    except BaseException:
        for log in sorted(work.glob("*.log")):
            print(f"== {log.name}\n" + "\n".join(log.read_text("utf-8", "replace").splitlines()[-40:]), file=sys.stderr)
        raise
    finally:
        for process in running:
            process.kill()
            process.wait()
        target.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
        run(
            pathlib.Path(sys.argv[1]).resolve(),
            [pathlib.Path(d).resolve() for d in sys.argv[2:] or ["target/debug"]],
            pathlib.Path(directory).resolve(),
        )
