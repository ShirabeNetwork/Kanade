#!/usr/bin/env python3
"""Verify the two Envoy front services or the side-by-side deployment.

Checks (strictly against the operator's explicit config and domain; never scans):
  1. server.toml syntax, file permissions, and fallback address policy
     (loopback by default; private RFC1918/ULA/CGNAT only with fallback.allow_private = true;
      public IPs and hostnames are always rejected).
  2. Optional `kanade-server --config ... --check` validation when the binary is available.
  3. Front mode checks the backend bind address and front.port. Only side-by-side
     mode checks the plain HTTP/1.1 endpoint on fallback.upstream.
  4. Public TCP 443 TLS validity (CA trust chain, hostname SAN match, expiry, leaf cert parity
     with server.toml `[tls] certificate`), `Alt-Svc` h3 advertisement, and status/header parity
     against `fallback.upstream`.
  5. Check HTTP/2 and HTTP/3 when supported by curl. --require-all makes both mandatory.

Stdlib only (Python 3.8+). Never prints passwords or private keys.
"""

from __future__ import annotations

import argparse
import datetime
import email.utils
import http.client
import ipaddress
import json
import math
import os
import re
import shutil
import socket
import ssl
import stat
import subprocess
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

# What kanade-server accepts with fallback.allow_private = true.
PRIVATE_NETS = [
    ipaddress.ip_network(net)
    for net in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "fc00::/7")
]


def parse_toml_minimal(text: str) -> Dict[str, Any]:
    """Use stdlib tomllib on Python 3.11+, with a minimal fallback for server.toml on 3.8-3.10."""
    try:
        import tomllib  # type: ignore[attr-defined]

        return tomllib.loads(text)
    except ImportError:
        pass

    data: Dict[str, Any] = {}
    section: Dict[str, Any] = data
    for raw_line in text.splitlines():
        line = raw_line.split("#", 1)[0].strip()
        if not line:
            continue
        if line.startswith("[[") and line.endswith("]]"):
            # Skip array-of-tables (e.g. [[users]]) cleanly without storing secrets.
            section = {}
            continue
        if line.startswith("[") and line.endswith("]"):
            name = line[1:-1].strip()
            section = data
            for part in name.split("."):
                part = part.strip().strip('"').strip("'")
                section = section.setdefault(part, {})
            continue
        if "=" in line:
            key, val = line.split("=", 1)
            key = key.strip().strip('"').strip("'")
            val = val.strip()
            # The simple inline tables used by the examples and interop tests.
            parsed: Any
            if section is data and key in ("front", "tls", "fallback") and val.startswith("{"):
                item = r"""[a-z_]+\s*=\s*(?:"[^"\\]*"|'[^']*'|[0-9]+|true|false)"""
                if not re.fullmatch(rf"\{{\s*(?:{item}(?:\s*,\s*{item})*)?\s*\}}", val):
                    raise ValueError(f"use a [{key}] table or Python 3.11+")
                parsed = parse_toml_minimal("\n".join(re.findall(item, val)))
            elif val.lower() == "true":
                parsed = True
            elif val.lower() == "false":
                parsed = False
            elif (val.startswith('"') and val.endswith('"')) or (
                val.startswith("'") and val.endswith("'")
            ):
                parsed = val[1:-1]
            else:
                try:
                    parsed = int(val)
                except ValueError:
                    parsed = val
            section[key] = parsed
    return data


def split_host_port(addr: str) -> Tuple[str, int]:
    addr = addr.strip()
    if addr.startswith("["):
        m = re.match(r"^\[([^\]]+)\]:(\d+)$", addr)
        if not m:
            raise ValueError(f"invalid IPv6 socket address: {addr!r}")
        host, port_s = m.group(1), m.group(2)
    else:
        if addr.count(":") != 1:
            raise ValueError(f"expected ip:port socket address, got {addr!r}")
        host, port_s = addr.rsplit(":", 1)
    port = int(port_s)
    if not (1 <= port <= 65535):
        raise ValueError(f"port out of range: {port}")
    return host, port


def classify_fallback_ip(ip: ipaddress._BaseAddress) -> str:
    """Return 'loopback', 'private_mesh', or 'public'."""
    if isinstance(ip, ipaddress.IPv6Address) and ip.ipv4_mapped is not None:
        ip = ip.ipv4_mapped
    if ip.is_loopback:
        return "loopback"
    if any(ip in net for net in PRIVATE_NETS):
        return "private_mesh"
    return "public"


def load_first_cert_der(pem_path: Path) -> bytes:
    pem = pem_path.read_text(encoding="utf-8")
    m = re.search(
        r"-----BEGIN CERTIFICATE-----\s+.*?-----END CERTIFICATE-----",
        pem,
        re.DOTALL,
    )
    if not m:
        raise ValueError(f"no CERTIFICATE PEM block found in {pem_path}")
    return ssl.PEM_cert_to_DER_cert(m.group(0))


def http1_get(
    host: str, port: int, domain: str, path: str, timeout: float
) -> Tuple[int, Dict[str, str], int]:
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        conn.request("GET", path, headers={"Host": domain, "User-Agent": "kanade-verify/1"})
        resp = conn.getresponse()
        body = resp.read(65536)
        headers = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, headers, len(body)
    finally:
        conn.close()


def https_check(
    connect_host: str,
    port: int,
    domain: str,
    path: str,
    timeout: float,
    ca_file: Optional[str],
) -> Tuple[int, Dict[str, str], int, bytes, Dict[str, Any]]:
    ctx = ssl.create_default_context(cafile=ca_file)
    ctx.set_alpn_protocols(["http/1.1"])
    ctx.check_hostname = True
    ctx.verify_mode = ssl.CERT_REQUIRED
    authority = domain if port == 443 else f"{domain}:{port}"
    raw_sock = socket.create_connection((connect_host, port), timeout=timeout)
    try:
        with ctx.wrap_socket(raw_sock, server_hostname=domain) as ssock:
            cert_der = ssock.getpeercert(binary_form=True)
            cert_info = ssock.getpeercert(binary_form=False) or {}
            req = (
                f"GET {path} HTTP/1.1\r\n"
                f"Host: {authority}\r\n"
                f"User-Agent: kanade-verify/1\r\n"
                f"Connection: close\r\n\r\n"
            ).encode("ascii")
            ssock.sendall(req)
            chunks: List[bytes] = []
            total = 0
            while total < 131072:
                chunk = ssock.recv(8192)
                if not chunk:
                    break
                chunks.append(chunk)
                total += len(chunk)
    except Exception:
        raw_sock.close()
        raise

    raw = b"".join(chunks)
    while True:
        head, sep, body = raw.partition(b"\r\n\r\n")
        lines = head.decode("iso-8859-1").split("\r\n")
        if not sep or not lines[0].startswith("HTTP/1.1 "):
            raise ValueError("missing final HTTP response over TLS")
        status = int(lines[0].split(" ", 2)[1])
        if status >= 200 or status == 101:
            break
        raw = body
    headers: Dict[str, str] = {}
    for line in lines[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            k_l = k.strip().lower()
            v_s = v.strip()
            headers[k_l] = f"{headers[k_l]}, {v_s}" if k_l in headers else v_s
    return status, headers, len(body), cert_der, cert_info


def curl_features(curl_bin: str) -> List[str]:
    try:
        out = subprocess.check_output([curl_bin, "-q", "--version"], text=True, timeout=5)
        return next((line.split()[1:] for line in out.splitlines() if line.startswith("Features:")), [])
    except (OSError, subprocess.SubprocessError):
        return []


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Verify kanade-server + Envoy deployment (fallback policy, reachability, TLS/SSL, Alt-Svc, optional H3)."
    )
    parser.add_argument("--config", required=True, help="Path to kanade server.toml")
    parser.add_argument("--domain", required=True, help="Public domain name in TLS certificate (SNI / Host)")
    parser.add_argument("--connect-ip", help="Override target IP for TCP 443 / UDP H3 checks (keeps SNI = --domain)")
    parser.add_argument("--tcp-port", type=int, default=443, help="Public Envoy TCP HTTPS port (default: 443)")
    parser.add_argument("--udp-port", type=int, help="Override public HTTP/3 port (defaults to front.port, otherwise listen)")
    parser.add_argument("--path", default="/", help="HTTP path to probe (default: /)")
    parser.add_argument("--expect-status", type=int, help="Require a specific final website status, e.g. 200")
    parser.add_argument("--timeout", type=float, default=6.0, help="Per-probe timeout in seconds (default: 6.0)")
    parser.add_argument("--ca-file", help="Custom CA PEM file for TLS verification (testing only)")
    parser.add_argument("--kanade-bin", help="Path to kanade-server binary for `--check`")
    protocols = parser.add_mutually_exclusive_group()
    protocols.add_argument("--skip-h3", action="store_true", help="Skip optional curl --http3-only check")
    protocols.add_argument("--require-all", action="store_true", help="Require HTTP/2 and HTTP/3 and matching final status codes")
    parser.add_argument("--json", action="store_true", help="Emit JSON summary to stdout")
    args = parser.parse_args()
    if args.expect_status is not None and not 200 <= args.expect_status < 500:
        parser.error("--expect-status must be in 200..499")
    if any(p is not None and not 1 <= p <= 65535 for p in (args.tcp_port, args.udp_port)):
        parser.error("public ports must be in 1..65535")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("timeout must be positive and finite")
    if args.connect_ip:
        try:
            ipaddress.ip_address(args.connect_ip)
        except ValueError:
            parser.error("--connect-ip requires an IP literal")
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9.-]*", args.domain):
        parser.error("use a DNS name without a port for --domain")
    if not args.path.startswith("/") or any(not 33 <= ord(ch) <= 126 or ch == "#" for ch in args.path):
        parser.error("use an absolute, URL-encoded request path without a fragment")

    results: List[Dict[str, str]] = []

    def record(status: str, check: str, detail: str) -> None:
        results.append({"status": status, "check": check, "detail": detail})

    cfg_path = Path(args.config).expanduser().resolve()
    if not cfg_path.is_file():
        record("FAIL", "config.exists", f"Config file not found: {cfg_path}")
        return emit_and_exit(results, args.json)

    # 1. File permissions (server.toml contains user passwords).
    try:
        mode = stat.S_IMODE(cfg_path.stat().st_mode)
        if mode & 0o077:
            record(
                "WARN",
                "config.permissions",
                f"{cfg_path} mode is {oct(mode)}; tighten to 0600 (chmod 600) so passwords are not readable by other users",
            )
        else:
            record("PASS", "config.permissions", f"{cfg_path} mode {oct(mode)} is private")
    except OSError as e:
        record("WARN", "config.permissions", f"Could not inspect mode: {e}")

    # 2. Parse server.toml.
    try:
        cfg = parse_toml_minimal(cfg_path.read_text(encoding="utf-8"))
        record("PASS", "config.parse", f"Parsed {cfg_path}")
    except Exception as e:
        record("FAIL", "config.parse", f"Failed to parse {cfg_path}: {e}")
        return emit_and_exit(results, args.json)

    listen_raw = str(cfg.get("listen", "[::]:443"))
    try:
        listen_host, listen_port = split_host_port(listen_raw)
        listen_ip = ipaddress.ip_address(listen_host)
    except ValueError as e:
        record("FAIL", "config.listen", str(e))
        return emit_and_exit(results, args.json)
    front = cfg.get("front")
    advertised = listen_port
    if front is not None:
        port = front.get("port") if isinstance(front, dict) else None
        if type(port) is not int or not 1 <= port <= 65535 or not listen_ip.is_loopback:
            record("FAIL", "front.config", "Use a loopback listen address and a front.port in 1..65535")
            return emit_and_exit(results, args.json)
        if "fallback" in cfg or port == listen_port:
            record("FAIL", "front.config", "Remove [fallback] and use a separate loopback backend port")
            return emit_and_exit(results, args.json)
        advertised = port
        backend = front.get("socket")
        if backend is not None:
            try:
                path = Path(backend)
                if not path.is_absolute():
                    raise ValueError("front.socket must be absolute")
                meta = path.lstat()
                directory = path.parent.lstat()
                if not stat.S_ISSOCK(meta.st_mode) or stat.S_IMODE(meta.st_mode) != 0o660:
                    raise ValueError("expected an active Unix socket with mode 0660")
                if not stat.S_ISDIR(directory.st_mode) or directory.st_mode & 0o027 or directory.st_uid != meta.st_uid:
                    raise ValueError("expected a private directory owned by the backend service")
            except (OSError, ValueError, TypeError) as e:
                record("FAIL", "front.socket", str(e))
                return emit_and_exit(results, args.json)
        record("PASS", "front.config", f"Envoy UDP {port}, Kanade UDP {listen_raw}, H2 {backend or listen_raw}")
    udp_port = args.udp_port or advertised

    if bool(cfg.get("allow_private_targets", False)):
        record(
            "WARN",
            "config.allow_private_targets",
            "allow_private_targets = true exposes loopback/private/host networks to authenticated users; keep false in production",
        )
    else:
        record("PASS", "config.allow_private_targets", "allow_private_targets = false")

    # 3. Validate fallback.upstream policy (loopback default; private mesh with allow_private=true; never public).
    fb = cfg.get("fallback", {})
    if not isinstance(fb, dict):
        record("FAIL", "fallback.policy", "Expected a [fallback] table")
        return emit_and_exit(results, args.json)
    fb_upstream = fb.get("upstream")
    fb_allow_private = bool(fb.get("allow_private", False))
    fb_host: Optional[str] = None
    fb_port: Optional[int] = None

    if front is not None:
        record("SKIP", "fallback.policy", "Front mode routes website requests directly in Envoy")
    elif not fb_upstream:
        record(
            "FAIL",
            "fallback.policy",
            "fallback.upstream is not configured; pair with a local Envoy (e.g. 127.0.0.1:8080) for active-probing consistency",
        )
    else:
        try:
            host_s, port_i = split_host_port(str(fb_upstream))
            ip_obj = ipaddress.ip_address(host_s)
            scope = classify_fallback_ip(ip_obj)
            if scope == "loopback":
                fb_host, fb_port = host_s, port_i
                record("PASS", "fallback.policy", f"Loopback fallback allowed: {fb_upstream}")
            elif scope == "private_mesh":
                if fb_allow_private:
                    fb_host, fb_port = host_s, port_i
                    record(
                        "PASS",
                        "fallback.policy",
                        f"Private/mesh fallback allowed with fallback.allow_private = true: {fb_upstream} (ensure encrypted VPC/WireGuard/Tailscale link)",
                    )
                else:
                    record(
                        "FAIL",
                        "fallback.policy",
                        f"Private IP {fb_upstream} requires fallback.allow_private = true (and a private mesh/VPC link); default allows loopback only",
                    )
            else:
                record(
                    "FAIL",
                    "fallback.policy",
                    f"External/public fallback {fb_upstream} is forbidden; deploy Envoy on loopback or a private mesh network",
                )
        except ValueError:
            record(
                "FAIL",
                "fallback.policy",
                f"fallback.upstream ({fb_upstream!r}) must be a literal loopback/private ip:port (hostnames and external sites are forbidden)",
            )

    # 4. Run `kanade-server --config ... --check` if available.
    kanade_bin = args.kanade_bin or shutil.which("kanade-server")
    if kanade_bin:
        proc = subprocess.run(
            [kanade_bin, "--config", str(cfg_path), "--check"],
            capture_output=True,
            text=True,
        )
        if proc.returncode == 0:
            record("PASS", "kanade.check", f"`{kanade_bin} --check` passed")
        else:
            record("FAIL", "kanade.check", f"`{kanade_bin} --check` exited {proc.returncode}")
    else:
        record("SKIP", "kanade.check", "kanade-server not in PATH (pass --kanade-bin to verify)")

    # 5. Probe fallback.upstream over plain HTTP/1.1.
    fb_status: Optional[int] = None
    fb_server: str = ""
    if fb_host and fb_port:
        try:
            fb_status, fb_headers, fb_bytes = http1_get(
                fb_host, fb_port, args.domain, args.path, args.timeout
            )
            fb_server = fb_headers.get("server", "")
            if fb_status >= 500:
                record(
                    "FAIL",
                    "fallback.reachability",
                    f"fallback {fb_upstream} returned HTTP {fb_status} ({fb_bytes} B, server={fb_server!r})",
                )
            else:
                record(
                    "PASS",
                    "fallback.reachability",
                    f"fallback {fb_upstream} reachable: HTTP {fb_status} ({fb_bytes} B, server={fb_server!r})",
                )
        except Exception as e:
            record("FAIL", "fallback.reachability", f"Cannot reach fallback {fb_upstream}: {e}")

    # 6. Verify public TCP 443 TLS chain, hostname, expiry, cert parity, Alt-Svc, and site parity.
    connect_target = args.connect_ip or args.domain
    tls_cfg = cfg.get("tls", {})
    if not isinstance(tls_cfg, dict):
        record("FAIL", "tls.config", "Use a [tls] table, or Python 3.11+ for inline TOML tables")
        return emit_and_exit(results, args.json)
    cert_file_raw = tls_cfg.get("certificate")
    cert_path = (cfg_path.parent / cert_file_raw).resolve() if cert_file_raw else None

    tcp_status: Optional[int] = None
    tcp_server: str = ""
    try:
        tcp_status, tcp_headers, tcp_bytes, live_der, cert_info = https_check(
            connect_target, args.tcp_port, args.domain, args.path, args.timeout, args.ca_file
        )
        not_after_s = cert_info.get("notAfter")
        if not_after_s:
            exp = email.utils.parsedate_to_datetime(not_after_s)
            if exp.tzinfo is None:
                exp = exp.replace(tzinfo=datetime.timezone.utc)
            now = datetime.datetime.now(datetime.timezone.utc)
            days_left = (exp - now).total_seconds() / 86400.0
            if days_left <= 0:
                record("FAIL", "tls.expiry", f"Certificate expired ({not_after_s})")
            elif days_left < 14:
                record("WARN", "tls.expiry", f"Certificate expires soon: {days_left:.1f} days left ({not_after_s})")
            else:
                record("PASS", "tls.expiry", f"Valid TLS cert for {args.domain} ({days_left:.1f} days left, until {not_after_s})")
        else:
            record("PASS", "tls.valid", f"Valid TLS handshake and hostname match for {args.domain}")

        # Leaf certificate DER parity with server.toml `[tls] certificate`.
        if cert_path and cert_path.is_file():
            try:
                file_der = load_first_cert_der(cert_path)
                if file_der == live_der:
                    record("PASS", "tls.cert_parity", f"TCP {args.tcp_port} leaf cert matches {cert_path}")
                else:
                    record(
                        "FAIL",
                        "tls.cert_parity",
                        f"TCP {args.tcp_port} serves a DIFFERENT leaf certificate than {cert_path}; align Envoy and kanade-server certs (remember SIGHUP after renewal)",
                    )
            except Exception as e:
                record("WARN", "tls.cert_parity", f"Could not read {cert_path}: {e}")
        else:
            record("WARN", "tls.cert_parity", f"Could not inspect [tls].certificate ({cert_path})")

        tcp_server = tcp_headers.get("server", "")
        if not 200 <= tcp_status < 500 or (args.expect_status is not None and tcp_status != args.expect_status):
            record("FAIL", "tcp443.http", f"HTTPS TCP {args.tcp_port} returned HTTP {tcp_status} ({tcp_bytes} B)")
        else:
            record(
                "PASS",
                "tcp443.http",
                f"HTTPS TCP {args.tcp_port} reachable: HTTP {tcp_status} ({tcp_bytes} B, server={tcp_server!r})",
            )

        alt_svc = tcp_headers.get("alt-svc", "")
        expected_h3 = f'h3=":{udp_port}"'
        if expected_h3 in alt_svc:
            record("PASS", "tcp443.alt_svc", f"Alt-Svc advertises {expected_h3}: {alt_svc!r}")
        elif "h3=" in alt_svc:
            record(
                "FAIL" if args.require_all else "WARN",
                "tcp443.alt_svc",
                f"Alt-Svc ({alt_svc!r}) advertises HTTP/3, but does not match public port {expected_h3}",
            )
        else:
            record(
                "FAIL",
                "tcp443.alt_svc",
                f"Missing `Alt-Svc: {expected_h3}; ma=86400` header on TCP {args.tcp_port} Envoy response",
            )

        if fb_status is not None:
            if fb_status != tcp_status or fb_server.lower() != tcp_server.lower():
                record(
                    "WARN",
                    "consistency.tcp_vs_fallback",
                    f"TCP {args.tcp_port} (HTTP {tcp_status}, server={tcp_server!r}) differs from fallback {fb_upstream} (HTTP {fb_status}, server={fb_server!r})",
                )
            else:
                record(
                    "PASS",
                    "consistency.tcp_vs_fallback",
                    f"TCP {args.tcp_port} and fallback {fb_upstream} match (HTTP {tcp_status}, server={tcp_server!r})",
                )
    except Exception as e:
        record("FAIL", "tls.tcp443", f"HTTPS/TLS check failed on {connect_target}:{args.tcp_port} (SNI={args.domain}): {e}")

    # A curl --http2 request can silently fall back to HTTP/1.1.
    curl = shutil.which("curl")
    features = curl_features(curl) if curl else []
    optional = "FAIL" if args.require_all else "SKIP"
    for version, port, option, key in (
        ("2", args.tcp_port, "--http2", "tcp.http2"),
        ("3", udp_port, "--http3-only", "udp.http3"),
    ):
        if version == "3" and args.skip_h3:
            record("SKIP", key, "Skipped by --skip-h3")
            continue
        if not curl or "HTTP" + version not in features:
            record(optional, key, f"curl lacks HTTP/{version} support")
            continue
        authority = args.domain if port == 443 else f"{args.domain}:{port}"
        cmd = [
            curl, "-q", "--globoff", "--noproxy", "*", option, "-sS", "-o", os.devnull,
            "-w", "%{http_version} %{http_code}", "--max-time", str(args.timeout),
            "-A", "kanade-verify/1",
        ]
        if args.ca_file:
            cmd += ["--cacert", args.ca_file]
        if args.connect_ip:
            ip = f"[{args.connect_ip}]" if ":" in args.connect_ip else args.connect_ip
            cmd += ["--resolve", f"{args.domain}:{port}:{ip}"]
        cmd.append(f"https://{authority}{args.path}")
        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=args.timeout + 2)
            if proc.returncode:
                raise ValueError(f"curl exited {proc.returncode}")
            protocol, status = proc.stdout.strip().split()
            if (protocol != version or not 200 <= int(status) < 500
                    or (args.expect_status is not None and int(status) != args.expect_status)):
                raise ValueError(f"got HTTP/{protocol} status {status}")
        except (OSError, ValueError, subprocess.SubprocessError) as e:
            record("FAIL", key, f"HTTP/{version} on port {port} failed: {e}")
            continue
        if tcp_status is not None and int(status) != tcp_status:
            record("FAIL" if args.require_all else "WARN", key,
                   f"HTTP/{version} returned {status}, HTTP/1.1 returned {tcp_status}")
        else:
            record("PASS", key, f"HTTP/{version} on port {port} returned {status}")

    return emit_and_exit(results, args.json)


def emit_and_exit(results: List[Dict[str, str]], as_json: bool) -> int:
    fails = sum(1 for r in results if r["status"] == "FAIL")
    warns = sum(1 for r in results if r["status"] == "WARN")
    passes = sum(1 for r in results if r["status"] == "PASS")
    if as_json:
        print(
            json.dumps(
                {
                    "ok": fails == 0,
                    "summary": {"pass": passes, "warn": warns, "fail": fails},
                    "checks": results,
                },
                indent=2,
            )
        )
    else:
        for r in results:
            print(f"[{r['status']:4s}] {r['check']}: {r['detail']}")
        print(f"\nSummary: {passes} PASS, {warns} WARN, {fails} FAIL")
    return 0 if fails == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
