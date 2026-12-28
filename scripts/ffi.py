"""Programs that embed kanade, against the test-only loopback peer.

    python3 scripts/ffi.py [--host <address>] <command>...

Every command is one argument and gets the server from the variables that the
examples in ffi/ read. An example prints where its SOCKS5 proxy is; this uses
the proxy, ends the example with Enter and sees that nothing is left. Any other
program only has to succeed; it finds something to download in
KANADE_TEST_URL, of which KANADE_TEST_SHA256 is the digest, and an echo of UDP
packets at KANADE_TEST_UDP. `--host` is where the programs reach this computer.
"""

import contextlib
import hashlib
import http.server
import os
import pathlib
import re
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import threading

import loopback
import udp


@contextlib.contextmanager
def peers(host, echo, work):
    """The variables with which a program finds a server and a website."""
    loopback.certificates(work)
    target = http.server.ThreadingHTTPServer(("127.0.0.1", 0), loopback.Target)
    threading.Thread(target=target.serve_forever, daemon=True).start()
    port, password = loopback.free_port(socket.SOCK_DGRAM), secrets.token_hex(16)
    server = loopback.peer(work, port, password)
    try:
        yield {
            "KANADE_SERVER": loopback.NAME,
            "KANADE_PORT": str(port),
            "KANADE_USERNAME": "alice",
            "KANADE_PASSWORD": password,
            "KANADE_IP": host,
            "KANADE_CA": str(work / "ca.pem"),
            "KANADE_TEST_URL": f"http://127.0.0.1:{target.server_port}/",
            "KANADE_TEST_UDP": f"127.0.0.1:{echo}",
            "KANADE_TEST_SHA256": hashlib.sha256(loopback.DATA).hexdigest(),
        }
    except BaseException:
        print((work / "server.log").read_text("utf-8", "replace")[-4000:], file=sys.stderr)
        raise
    finally:
        server.kill()
        server.wait()
        target.shutdown()


def use(socks, website, echo):
    proxy = ("--proxy", f"socks5h://127.0.0.1:{socks}", website)
    for _ in range(3):
        assert loopback.curl(*proxy) == loopback.DATA
    digest = loopback.curl(*proxy, "--data-binary", "@-", data=loopback.DATA).decode()
    assert digest == hashlib.sha256(loopback.DATA).hexdigest()
    udp.check(socks, echo, 0.95)


def run(command, variables, echo):
    command = shlex.split(command)
    built = [pathlib.Path(command[0] + suffix) for suffix in ("", ".exe")]
    command[0] = next((str(p.resolve()) for p in built if p.is_file()), shutil.which(command[0]) or command[0])
    process = subprocess.Popen(
        command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        env={**os.environ, **variables}, encoding="utf-8", errors="replace",
    )
    timer = threading.Timer(600, process.kill)
    timer.start()
    try:
        used = None
        for line in process.stdout:
            print(f"  {line.rstrip()}", flush=True)
            if place := re.match(r"SOCKS5 on 127\.0\.0\.1:(\d+)$", line.rstrip()):
                used = int(place[1])
                use(used, variables["KANADE_TEST_URL"], echo)
                # A connection that is still open must not keep it.
                with socket.create_connection(("127.0.0.1", used), 5) as connection:
                    connection.sendall(b"\x05\x01\x00")
                    assert connection.recv(2) == b"\x05\x00"
                    process.stdin.write("\n")
                    process.stdin.flush()
                    assert process.stdout.readline().strip() == "stopped"
                    assert not loopback.listens(used)
        assert process.wait() == 0, f"{command}: exit code {process.returncode}"
        return used
    finally:
        timer.cancel()
        process.kill()
        process.wait()


def main(host, commands):
    echo = udp.serve(0)
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as work, \
            peers(host, echo, pathlib.Path(work).resolve()) as variables:
        for command in commands:
            print(command, flush=True)
            used = run(command, variables, echo)
            print("  ok, used its proxy" if used else "  ok", flush=True)


if __name__ == "__main__":
    arguments = sys.argv[1:]
    host = "127.0.0.1"
    if arguments[:1] == ["--host"]:
        host, arguments = arguments[1], arguments[2:]
    if not arguments:
        sys.exit(__doc__)
    main(host, arguments)
