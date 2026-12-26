"""Check the real 0.3.0 binaries' configuration, link and socket boundaries."""

import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import tempfile
import time


def program(name):
    return next((Path(p) / name).resolve() for p in sys.argv[1:] if (Path(p) / name).is_file())


server = program("kanade-server")
client = program("kanade-client")


def run(*args, reject=False, stdin="", reason=None):
    result = subprocess.run(args, input=stdin, capture_output=True, timeout=10, text=True)
    assert (result.returncode != 0) == reject, (args[0], args[-1], result.returncode)
    if reject:
        assert not result.stdout, "rejected command printed output"
        assert result.returncode > 0 and result.stderr, "expected a configuration error"
        if reason:
            assert reason in result.stderr, f"expected rejection about {reason}"
    return result.stdout.strip()


with tempfile.TemporaryDirectory() as work:
    os.chdir(work)
    subprocess.run(["openssl", "req", "-x509", "-nodes", "-newkey", "ec",
                    "-pkeyopt", "ec_paramgen_curve:P-256", "-days", "1",
                    "-keyout", "key.pem", "-out", "cert.pem", "-subj", "/CN=proxy.example.org"],
                   check=True, capture_output=True)
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    path = Path(work) / "backend.sock"
    version = 'min_version = "0.3.0"'
    front = f'front = {{ port = 443, socket = "{path}" }}'
    config = f'''{version}
{front}
listen = "127.0.0.1:{port}"
tls = {{ certificate = "cert.pem", key = "key.pem" }}
users = [{{ name = "alice", password = "test" }}]
'''
    for bad in [config.replace(version, ""), config.replace("0.3.0", "0.2.0"),
                config.replace("0.3.0", "99.0.0"), config.replace(front, ""),
                config.replace(front, "front = { port = 443 }"), config + "[fallback]\n",
                config.replace("127.0.0.1", "0.0.0.0"), config.replace("127.0.0.1", "[::]"),
                config.replace("127.0.0.1", "192.0.2.1"), config.replace(f":{port}", ":443")]:
        Path("server.toml").write_text(bad)
        for args in [(), ("--check",), ("--link", "proxy.example.org"),
                     ("--render-envoy", "proxy.example.org")]:
            run(server, *args, reject=True)
            assert not path.exists()
    Path("server.toml").write_text(config)
    run(server, "--check")
    assert str(path) in run(server, "--render-envoy", "proxy.example.org")
    issue = (server, "--link", "proxy.example.org", "--loss")
    run(*issue, "recovery", reject=True)
    read = (client, "--from-uri", "--print-config")
    for mode in ("b2on", "b2on+recovery"):
        link = run(*issue, mode)
        assert link.endswith("?min_version=0.3.0&loss=" + mode.replace("+", "%2B"))
        fragment = run(*read, stdin=link)
        assert fragment.startswith(version) and f'loss = "{mode}"' in fragment
    # An address needs the name in the certificate, and a reserved ech is no error.
    run(server, "--link", "192.0.2.1:8443", "--loss", "b2on+recovery", reject=True)
    run(server, "--sni", "proxy.example.org", reject=True)
    run(server, "--link", "192.0.2.1:8443", "--sni", "192.0.2.1", reject=True)
    relayed = run(server, "--link", "192.0.2.1:8443", "--sni", "Proxy.example.org",
                  "--loss", "b2on+recovery")
    assert relayed.endswith("@192.0.2.1:8443?min_version=0.3.0&loss=b2on%2Brecovery&sni=proxy.example.org")
    fragment = run(*read, stdin=relayed + "&ech=1")
    assert 'sni = "proxy.example.org"\nech = true\n' in fragment
    for query in ["loss=recovery", "loss=b2on", "min_version=0.3.0&loss=recovery",
                  "min_version=0.2.0&loss=b2on", "min_version=1.0.0&loss=b2on"]:
        run(*read, stdin="kanade://alice:test@proxy.example.org?" + query, reject=True)
    # An imported link cannot mask an invalid local version or obsolete loss mode.
    local = f"""{version}
cronet = {{ library = "missing.so" }}
socks5 = [{{ listen = "127.0.0.1:1080" }}]
"""
    for bad, reason in [(local.replace(version, ""), "min_version"),
                        (local.replace("0.3.0", "0.2.0"), "min_version"),
                        (local.replace("0.3.0", "9.0.0"), "min_version"),
                        (local + '[transport]\nloss = "recovery"\n', "recovery")]:
        Path("client.toml").write_text(bad)
        run(client, "--from-uri", stdin=link, reject=True, reason=reason)
        Path("client.toml").write_text(bad + '\n[server]\nname = "proxy.example.org"\n'
                                        'username = "alice"\npassword = "test"\n')
        run(client, reject=True, reason=reason)
    backend = subprocess.Popen([server], stdout=subprocess.DEVNULL)
    try:
        for _ in range(100):
            assert backend.poll() is None
            if path.exists() and stat.S_IMODE(path.stat().st_mode) == 0o660:
                break
            time.sleep(0.05)
        else:
            raise AssertionError("private HTTP/2 socket did not start")
        with socket.socket(socket.AF_UNIX) as control:
            control.connect(str(path))
        with socket.socket() as vacant:
            vacant.bind(("127.0.0.1", port))
    finally:
        backend.terminate()
        assert backend.wait(timeout=10) == 0
    assert not path.exists()
    print("Front-only startup, version enforcement, link roundtrips and private socket OK")
