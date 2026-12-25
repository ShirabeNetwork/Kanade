"""Would a stranger notice that this is not Envoy? kanade-server next to the real thing.

    python3 scripts/envoy.py <kanade-server> [directory for results]

For Linux; needs openssl and aioquic, and downloads Envoy.
Both servers are asked everything in scripts/probe.py, in front of a website, in front of
one that is down, and with nothing behind them. For the websites kanade-server is asked
twice: with the website as the fallback, and with examples/envoy.yaml in between, as the
manual wants it. Prints the differences and fails if there is one that is not in KNOWN.
"""

import hashlib
import json
import pathlib
import platform
import secrets
import socket
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request

from loopback import NAME, certificates, free_port

VERSION = "1.40.2"
ENVOY = {
    "x86_64": "1d64506e25c1844f146162ddb2ece7010fa4e784faddb40a079021491f1f03cc",
    "aarch64": "b9d6d1e06dd5838a3506de9f4deebad3de9a2ce6cadb87cd76222ca286213baf",
}
ROOT = pathlib.Path(__file__).resolve().parent.parent
EXAMPLE = ROOT / "examples/envoy.yaml"
VERIFY = ROOT / "skills/kanade/scripts/verify-deployment.py"
BETWEEN = ", Envoy in between"
KNOWN = {
    # Envoy sends an acknowledgement on its own first.
    ("handshake", "datagrams"),
    # The connection ID that a client gets in reserve is a hash of the first.
    ("handshake", "the server's other IDs"),
    # The text has another line number of the TLS library than with a wrong protocol.
    ("TLS", "no protocols"),
    # Envoy sends what it would have said if it had closed the connection, not a reset.
    ("packets after an end by the clock", "after 5 s"),
    # Closed by HTTP/3 and not by QUIC, with the same number and text.
    ("on a request stream", "GET, trailers with a pseudo-header"),
}


class Site(socketserver.StreamRequestHandler):
    """A website that says what it was asked, and has some strange pages."""

    def head(self, status, *headers):
        # Otherwise Envoy sometimes uses a connection that is just closing.
        if "connection" not in dict(headers):
            headers = (*headers, ("connection", "close"))
        lines = [f"HTTP/1.1 {status}", *(f"{k}: {v}" for k, v in headers), "", ""]
        self.wfile.write("\r\n".join(lines).encode())

    def body(self, headers):
        if headers.get("transfer-encoding") == "chunked":
            body = b""
            while size := int(self.rfile.readline(), 16):
                body += self.rfile.read(size)
                self.rfile.readline()
            self.rfile.readline()
            return body
        return self.rfile.read(int(headers.get("content-length", 0)))

    def handle(self):
        line = self.rfile.readline().decode("latin1").split(" ")
        if len(line) != 3:
            return
        method, path = line[0], urllib.parse.unquote(line[1], "latin1")
        headers = {}
        while (field := self.rfile.readline().decode("latin1").strip()) != "":
            name, value = field.split(":", 1)
            headers[name.lower()] = value.strip()
        if path == "/close":
            return
        if path == "/garbage":
            self.wfile.write(b"This is not HTTP.\r\n\r\n")
        elif path == "/half":
            self.head("200 OK", ("content-length", "9"))
            self.wfile.write(b"half")
        elif path == "/early":
            self.head("403 Forbidden", ("content-length", "0"))
        elif path in ("/204", "/304"):
            self.head(f"{path[1:]} Nothing", ("etag", '"1"'))
        elif path == "/chunked":
            self.head("200 OK", ("transfer-encoding", "chunked"), ("keep-alive", "timeout=5"),
                      ("connection", "keep-alive"), ("content-type", "text/plain"))
            if method != "HEAD":
                self.wfile.write(b"5\r\nhello\r\n0\r\n\r\n")
            self.handle()
        else:
            if path == "/hints":
                self.head("103 Early Hints", ("link", "</a.css>; rel=preload"))
            # Whoever only gets something need not have finished asking.
            body = b"" if method == "GET" else self.body(headers)
            text = f"{method} {path} at {headers['host']} with {len(body)} bytes\n".encode()
            if path == "/big":
                text = bytes(400_000)
            self.head("200 OK", ("server", "site"), ("vary", "accept-encoding"),
                      ("cache-control", "max-age=604800"), ("x-powered-by", "sockets"),
                      ("date", "Fri, 25 Dec 2026 12:00:00 GMT"), ("location", "/"),
                      ("content-type", "text/html; charset=utf-8"),
                      ("content-length", str(len(text))), ("etag", '"1"'),
                      ("strict-transport-security", "max-age=31536000"))
            if method != "HEAD":
                self.wfile.write(text)


class Listener(socketserver.ThreadingTCPServer):
    daemon_threads = True
    request_queue_size = 256

    def handle_error(self, *_):
        """Whoever asked has gone away."""


def envoy(work):
    digest = ENVOY[platform.machine()]
    url = (f"https://github.com/envoyproxy/envoy/releases/download/v{VERSION}/"
           f"envoy-{VERSION}-linux-{platform.machine().replace('aarch64', 'aarch_64')}")
    with urllib.request.urlopen(url) as response:
        program = response.read()
    if hashlib.sha256(program).hexdigest() != digest:
        sys.exit(f"{url} is not what it was")
    path = work / "envoy"
    path.write_bytes(program)
    path.chmod(0o755)
    return path


def address(port, **more):
    return {"socket_address": {"address": "127.0.0.1", "port_value": port, **more}}


def example(website):
    """examples/envoy.yaml with other ports, and the ports: the public and the inner one."""
    text = EXAMPLE.read_text()
    ports = free_port(socket.SOCK_STREAM), free_port(socket.SOCK_STREAM)
    for theirs, ours in zip((443, 8080, 8081), (*ports, website)):
        theirs = f"port_value: {theirs}"
        assert text.count(theirs) == 1, theirs
        text = text.replace(theirs, f"port_value: {ours}")
    return text, *ports


def same_page(public, inner):
    """TCP 443 has to say the same as the fallback."""
    anybody = ssl._create_unverified_context()
    answers = []
    for url in (f"https://127.0.0.1:{public}/", f"http://127.0.0.1:{inner}/"):
        request = urllib.request.Request(url, headers={"Host": "kanade.test"})
        with urllib.request.urlopen(request, context=anybody) as response:
            answers.append((response.status, response.getheaders(), response.read()))
    assert ("alt-svc", 'h3=":443"; ma=86400') in answers[0][1], answers
    answers[0][1].remove(("alt-svc", 'h3=":443"; ma=86400'))
    assert answers[0] == answers[1], answers


def configuration(sites, ports):
    """Envoy as docs/manual.md describes it, once for each site."""
    extensions = "type.googleapis.com/envoy.extensions."
    clusters, listeners = [], []
    for name, port in ports.items():
        routes = []
        if name in sites:
            endpoint = {"endpoint": {"address": address(sites[name])}}
            clusters.append({"name": name, "load_assignment": {
                "cluster_name": name, "endpoints": [{"lb_endpoints": [endpoint]}]}})
            routes = [{"match": {"prefix": "/"}, "route": {"cluster": name, "timeout": "0s"}}]
        router = {"@type": extensions + "filters.http.router.v3.Router",
                  "suppress_envoy_headers": True}
        manager = {
            "@type": extensions + "filters.network.http_connection_manager.v3."
                                  "HttpConnectionManager",
            "codec_type": "HTTP3", "stat_prefix": name,
            "server_header_transformation": "PASS_THROUGH",
            "http3_protocol_options": {"allow_extended_connect": True, "disable_qpack": True},
            "http_filters": [{"name": "envoy.filters.http.router", "typed_config": router}],
            "route_config": {"virtual_hosts": [{"name": name, "domains": ["*"],
                                                "routes": routes}]},
        }
        certificate = {"certificate_chain": {"filename": "cert.pem"},
                       "private_key": {"filename": "key.pem"}}
        tls = {
            "@type": extensions + "transport_sockets.quic.v3.QuicDownstreamTransport",
            "enable_early_data": False,
            "downstream_tls_context": {
                "common_tls_context": {"tls_certificates": [certificate]}},
        }
        quic = {"quic_protocol_options": {"max_concurrent_streams": 512}}
        listeners.append({
            "name": name, "address": address(port, protocol="UDP"),
            "udp_listener_config": {"quic_options": quic},
            "filter_chains": [{
                "transport_socket": {"name": "envoy.transport_sockets.quic",
                                     "typed_config": tls},
                "filters": [{"name": "envoy.filters.network.http_connection_manager",
                             "typed_config": manager}],
            }],
        })
    return {"static_resources": {"clusters": clusters, "listeners": listeners}}


def differences(path, theirs, ours):
    if isinstance(theirs, dict) and isinstance(ours, dict):
        for key in {**theirs, **ours}:
            yield from differences((*path, key), theirs.get(key), ours.get(key))
    elif theirs != ours:
        yield path, theirs, ours


def run(program, work, results):
    certificates(work)
    site = Listener(("127.0.0.1", 0), Site)
    threading.Thread(target=site.serve_forever, daemon=True).start()
    sites = {"site": site.server_address[1], "no answer": free_port(socket.SOCK_STREAM)}
    fallbacks, public = dict(sites), {}
    ports = {(who, name): free_port(socket.SOCK_DGRAM)
             for who, more in (("envoy", ()), ("kanade", [name + BETWEEN for name in sites]))
             for name in (*sites, "no site", *more)}
    running = []

    def start(name, *command):
        log = open(work / f"{name}.log", "wb")
        running.append(subprocess.Popen(command, cwd=work, stdout=log, stderr=log))

    config = configuration(sites, {n: p for (who, n), p in ports.items() if who == "envoy"})
    (work / "envoy.json").write_text(json.dumps(config))
    theirs = envoy(work)
    # The example for users has the names of its files.
    for name, file in (("fullchain.pem", "cert.pem"), ("privkey.pem", "key.pem")):
        (work / name).symlink_to(file)
    options = "--concurrency", "1", "--disable-hot-restart"
    for name, port in sites.items():
        name += BETWEEN
        text, public[name], fallbacks[name] = example(port)
        (work / f"{name}.yaml").write_text(text)
        start(name, theirs, "-c", f"{name}.yaml", *options)
    start("envoy", theirs, "-c", "envoy.json", *options)
    for (who, name), port in ports.items():
        if who == "kanade":
            fallback = f'upstream = "127.0.0.1:{fallbacks[name]}"' if name in fallbacks else ""
            (work / f"{name}.toml").write_text(f"""
listen = "127.0.0.1:{port}"
tls = {{ certificate = "cert.pem", key = "key.pem" }}
users = [{{ name = "alice", password = "{secrets.token_hex(16)}" }}]
fallback = {{ {fallback} }}
""")
            start(f"kanade, {name}", program, "--config", f"{name}.toml")
    try:
        time.sleep(3)
        for process in running:
            assert process.poll() is None, process.args
        name = "site" + BETWEEN
        same_page(public[name], fallbacks[name])
        # What the agent skill tells people to run, next to the running server.
        subprocess.run([sys.executable, VERIFY, "--config", f"{name}.toml",
                        "--kanade-bin", program, "--domain", NAME, "--connect-ip", "127.0.0.1",
                        "--tcp-port", str(public[name]), "--ca-file", "ca.pem", "--skip-h3"],
                       cwd=work, check=True)
        prober = pathlib.Path(__file__).with_name("probe.py")
        # The servers go first. When kanade-server has to wait for a processor,
        # what it says at the end of a stream can come in another order.
        probes = {key: subprocess.Popen(["nice", "-n", "19", sys.executable, prober, str(port)],
                                        stdout=open(work / f"{key[0]}, {key[1]}.json", "wb"))
                  for key, port in ports.items()}
        for key, probe in probes.items():
            assert probe.wait(180) == 0, key
    except BaseException:
        for log in sorted(work.glob("*.log")):
            print(f"== {log.name}\n{log.read_text('utf-8', 'replace')[-3000:]}", file=sys.stderr)
        raise
    finally:
        for process in running:
            process.kill()
            process.wait()
    unknown = 0
    answers = {}
    for who, name in ports:
        answers[who, name] = text = (work / f"{who}, {name}.json").read_text()
        if results:
            (results / f"{who}, {name}.json").write_text(text)
    for who, name in ports:
        if who == "envoy":
            continue
        reference = json.loads(answers["envoy", name.removesuffix(BETWEEN)])
        for path, theirs, ours in differences((), reference, json.loads(answers[who, name])):
            unknown += path not in KNOWN
            mark = "known" if path in KNOWN else "DIFFERENT"
            print(f"{mark}: {name}: {' / '.join(path)}")
            print(f"    Envoy:  {json.dumps(theirs)[:600]}\n    kanade: {json.dumps(ours)[:600]}")
        questions = sum(len(v) if isinstance(v, dict) else 1 for v in reference.values())
        print(f"{name}: {questions} questions")
    sys.exit(f"{unknown} unknown differences" if unknown else 0)


with tempfile.TemporaryDirectory() as directory:
    results = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else None
    if results:
        results.mkdir(parents=True, exist_ok=True)
    run(pathlib.Path(sys.argv[1]).resolve(), pathlib.Path(directory).resolve(), results)
