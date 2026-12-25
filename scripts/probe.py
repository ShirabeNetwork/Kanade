"""What a stranger learns from an HTTP/3 server: ordinary requests and malformed ones.

    python3 scripts/probe.py <port on 127.0.0.1>      needs aioquic 1.x

Prints one JSON object; scripts/envoy.py compares two of them. The site behind the server
is the one in that script.
"""

import asyncio
import json
import os
import socket
import ssl
import struct
import sys
import time

from aioquic.asyncio import client as quic_client
from aioquic.asyncio.client import connect
from aioquic.asyncio.protocol import QuicConnectionProtocol
from aioquic.buffer import Buffer, encode_uint_var
from aioquic.h3.connection import H3Connection
from aioquic.h3.events import DataReceived, HeadersReceived
from aioquic.quic import connection as quic_connection
from aioquic.quic.configuration import QuicConfiguration
from aioquic.quic.events import (
    ConnectionTerminated,
    StopSendingReceived,
    StreamDataReceived,
    StreamReset,
)
from aioquic.quic.logger import QuicLogger

HOST = b"proxy.example.org"
PARAMETERS = {
    0x00: "original_destination_connection_id", 0x01: "max_idle_timeout",
    0x02: "stateless_reset_token", 0x03: "max_udp_payload_size", 0x04: "initial_max_data",
    0x05: "initial_max_stream_data_bidi_local", 0x06: "initial_max_stream_data_bidi_remote",
    0x07: "initial_max_stream_data_uni", 0x08: "initial_max_streams_bidi",
    0x09: "initial_max_streams_uni", 0x0A: "ack_delay_exponent", 0x0B: "max_ack_delay",
    0x0C: "disable_active_migration", 0x0D: "preferred_address",
    0x0E: "active_connection_id_limit", 0x0F: "initial_source_connection_id",
    0x10: "retry_source_connection_id", 0x11: "version_information",
    0x20: "max_datagram_frame_size", 0x2AB2: "grease_quic_bit", 0xFF04DE1B: "min_ack_delay",
}
RANDOM = {"original_destination_connection_id", "stateless_reset_token",
          "initial_source_connection_id", "GREASE"}
SETTINGS = {0x01: "QPACK_MAX_TABLE_CAPACITY", 0x06: "MAX_FIELD_SECTION_SIZE",
            0x07: "QPACK_BLOCKED_STREAMS", 0x08: "ENABLE_CONNECT_PROTOCOL", 0x33: "H3_DATAGRAM"}
STREAMS = {0: "control", 1: "push", 2: "QPACK encoder", 3: "QPACK decoder"}
# Reserved versions are 0x?a?a?a?a.
GREASE_VERSION = 0x0A0A0A0A

handshakes = {}
# It does not know that answers to HEAD have no body.
H3Connection._check_content_length = lambda self, stream: None


def parameters(raw):
    b, out = Buffer(data=raw), []
    while not b.eof():
        key, length = b.pull_uint_var(), b.pull_uint_var()
        value = b.pull_bytes(length)
        name = "GREASE" if key % 31 == 27 else PARAMETERS.get(key, hex(key))
        if name == "version_information":
            versions = struct.unpack(f"!{length // 4}I", value)
            value = ["GREASE" if v & 0x0F0F0F0F == GREASE_VERSION else hex(v) for v in versions]
            value = [value[0], *sorted(value[1:])]
        elif name in RANDOM:
            value = "random" if name == "GREASE" else f"{length} random bytes"
        else:
            value = Buffer(data=value).pull_uint_var() if length else ""
        out.append([name, value])
    return out


parse_parameters = quic_connection.QuicConnection._parse_transport_parameters


def spy(self, extensions, from_session_ticket=False):
    extensions = list(extensions)
    raw = next(bytes(e[1]) for e in extensions if e[0] == 0x39)
    handshakes[self] = {"order of TLS extensions": [e[0] for e in extensions],
                        "transport parameters": parameters(raw)}
    return parse_parameters(self, extensions, from_session_ticket)


quic_connection.QuicConnection._parse_transport_parameters = spy


class Late:
    """Sends the second datagram later than the first."""

    def __init__(self, transport):
        self.transport, self.count = transport, 0

    def __getattr__(self, name):
        return getattr(self.transport, name)

    def sendto(self, *what):
        self.count += 1
        delay = 0.05 if self.count == 2 else 0
        asyncio.get_running_loop().call_later(delay, self.transport.sendto, *what)


class Client(QuicConnectionProtocol):
    """Notes everything the server does. `raw`: opens no streams by itself."""

    raw = False

    def __init__(self, *arguments, **named):
        super().__init__(*arguments, **named)
        self.http, self.seen, self.ended, self.end = None, {}, {}, None
        self.streams, self.closed, self.sizes = {}, asyncio.Event(), []

    def connection_made(self, transport):
        super().connection_made(Late(transport) if self.late else transport)

    def datagram_received(self, data, address):
        self.sizes.append(len(data))
        super().datagram_received(data, address)
        # aioquic itself waits before it says so.
        if (end := self._quic._close_event) and self.end is None:
            self.quic_event_received(end)

    def note(self, stream, *what):
        self.seen.setdefault(stream, []).append(list(what))

    def quic_event_received(self, event):
        stream = getattr(event, "stream_id", None)
        if isinstance(event, ConnectionTerminated):
            self.end = ["closed", hex(event.error_code), event.reason_phrase]
            if event.frame_type is not None:
                self.end[0] = "closed by QUIC"
            self.closed.set()
            for ended in self.ended.values():
                ended.set()
        if isinstance(event, StreamReset):
            self.note(stream, "reset", hex(event.error_code))
            self.ended.setdefault(stream, asyncio.Event()).set()
        if isinstance(event, StopSendingReceived):
            self.note(stream, "stop sending", hex(event.error_code))
        if isinstance(event, StreamDataReceived) and stream % 4 == 3:
            self.streams[stream] = self.streams.get(stream, b"") + event.data
        if self.raw:
            if isinstance(event, StreamDataReceived) and stream % 4 == 0:
                if stream not in self.streams:
                    self.note(stream, "answer")
                self.streams[stream] = self.streams.get(stream, b"") + event.data
                if event.end_stream:
                    self.note(stream, "end")
                    self.ended.setdefault(stream, asyncio.Event()).set()
            return
        if self.http is None:
            self.http = H3Connection(self._quic)
        for e in self.http.handle_event(event):
            if isinstance(e, HeadersReceived):
                headers = [[k.decode(), v.decode()] for k, v in e.headers]
                headers = [[k, "a date" if k == "date" else v] for k, v in headers]
                self.note(stream, "headers", headers)
            if isinstance(e, DataReceived) and e.data:
                self.note(stream, "data", e.data.decode("latin1"))
            if getattr(e, "stream_ended", False):
                self.note(stream, "end")
                self.ended.setdefault(stream, asyncio.Event()).set()

    async def wait(self, stream, seconds):
        try:
            await asyncio.wait_for(self.ended.setdefault(stream, asyncio.Event()).wait(), seconds)
        except asyncio.TimeoutError:
            pass

    def result(self, stream):
        seen = []
        for what, *more in self.seen.get(stream, []):
            if what == "data" and seen and seen[-1][0] == "data":
                seen[-1][1] += more[0]
            else:
                seen.append([what, *more])
        for event in seen:
            if event[0] == "data" and len(event[1]) >= 400:
                event[1] = f"{len(event[1])} bytes"
        return seen + ([self.end] if self.end else [])

    async def ask(self, headers, body=None, end=True, seconds=3):
        if self.http is None:
            self.http = H3Connection(self._quic)
        stream = self._quic.get_next_available_stream_id()
        self.http.send_headers(stream, headers, end_stream=end and body is None)
        if body is not None:
            self.http.send_data(stream, body, end)
        self.transmit()
        await self.wait(stream, seconds)
        if self.end is None:
            await asyncio.sleep(0.2)
        return self.result(stream) or ["nothing"]

    async def write(self, *streams, seconds=1.2):
        """Each of `streams`: (kind, bytes, whether the stream ends)."""
        ids = []
        for kind, data, end in streams:
            if kind in ("reset", "stop"):
                await asyncio.sleep(0.1)
                act = self._quic.reset_stream if kind == "reset" else self._quic.stop_stream
                act(ids[data], end)
                self.transmit()
                continue
            uni = kind == "uni"
            stream = self._quic.get_next_available_stream_id(is_unidirectional=uni)
            self._quic.send_stream_data(stream, data, end)
            self.transmit()
            ids.append(stream)
        try:
            await asyncio.wait_for(self.closed.wait(), seconds)
        except asyncio.TimeoutError:
            pass
        found = [self.result(stream) for stream in ids]
        return found[-1] or ["nothing"]


def configuration(alpn=("h3",), name=HOST.decode()):
    c = QuicConfiguration(is_client=True, alpn_protocols=alpn and list(alpn), server_name=name,
                          max_datagram_frame_size=65535)
    c.verify_mode = ssl.CERT_NONE
    c.quic_logger = QuicLogger()
    return c


class Connection(quic_connection.QuicConnection):
    """Chooses the server's first connection ID, of 8 bytes unless changed."""

    length = 8

    def __init__(self, **named):
        super().__init__(**named)
        self._peer_cid.cid = os.urandom(self.length)
        self._original_destination_connection_id = self._peer_cid.cid


quic_client.QuicConnection = Connection


async def ids(client):
    quic = client._quic
    return origin(quic._peer_cid.cid, quic.original_destination_connection_id)


async def start(client):
    answer = await client.ask(request())
    await asyncio.sleep(0.3)
    return [answer, len(client.streams)]


async def with_client(port, work, config=None, raw=False, late=False):
    protocol = type("Client", (Client,), {"raw": raw, "late": late})
    issued, tokens = [], []
    try:
        async with asyncio.timeout(10):
            async with connect("127.0.0.1", port, configuration=config or configuration(),
                               create_protocol=protocol, wait_connected=False,
                               session_ticket_handler=issued.append,
                               token_handler=tokens.append) as client:
                client.tickets, client.tokens = issued, tokens
                client.transmit()
                try:
                    await asyncio.wait_for(client.wait_connected(), 4)
                except (ConnectionError, asyncio.TimeoutError):
                    return client.end or ["no connection"]
                return await work(client)
    except Exception as e:  # The comparison shows it.
        return ["failed", repr(e)]


def request(method="GET", path=b"/", *more, scheme=b"https", authority=HOST):
    fields = [(b":method", method.encode()), (b":scheme", scheme), (b":authority", authority),
              (b":path", path)]
    return [f for f in fields if f[1] is not None] + [(b"user-agent", b"Mozilla/5.0"), *more]


def extended(protocol, path, *more):
    return [(b":method", b"CONNECT"), (b":protocol", protocol), (b":scheme", b"https"),
            (b":authority", HOST), (b":path", path), *more]


def many(count):
    """A request with this many fields, pseudo-headers included."""
    return request("GET", b"/", *((b"x-%d" % i, b"1") for i in range(count - 5)))


def large(size):
    """A request whose names and values have this many bytes."""
    fields = [*request(), (b"x-big", b""), (b"x-big", b"")]
    missing = size - sum(len(k) + len(v) for k, v in fields)
    return [*fields[:-2], *((b"x-big", b"a" * n) for n in (missing // 2, missing - missing // 2))]


TARGET = (b":authority", b"example.com:443")
SIGNS = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~"
WRONG = (b"proxy-authorization", b"Basic YTpi")
MASQUE = b"/.well-known/masque/udp/192.0.2.1/53/"
REQUESTS = {
    "GET /": request(),
    "GET /none": request(path=b"/none"),
    "GET /big": request(path=b"/big"),
    "GET /chunked": request(path=b"/chunked"),
    "GET /204": request(path=b"/204"),
    "GET /304": request(path=b"/304"),
    "GET /hints": request(path=b"/hints"),
    "GET /close": request(path=b"/close"),
    "GET /garbage": request(path=b"/garbage"),
    "GET /half": request(path=b"/half"),
    "HEAD /chunked": request("HEAD", b"/chunked"),
    "HEAD /close": request("HEAD", b"/close"),
    "GET without an end": (request(), None, False),
    "POST without an end": (request("POST"), b"a=b", False),
    "POST /early without an end": (request("POST", b"/early"), b"a=b", False),
    "HEAD /": request("HEAD"),
    "POST /": (request("POST"), b"a=b"),
    "PUT /none": (request("PUT", b"/none"), b"a=b"),
    "OPTIONS /": request("OPTIONS"),
    "TRACE /": request("TRACE"),
    "FOO /": request("FOO"),
    "GET with a body": (request(), b"body"),
    "CONNECT": [(b":method", b"CONNECT"), TARGET],
    "CONNECT, wrong login": [(b":method", b"CONNECT"), TARGET, WRONG],
    "CONNECT that stays open": ([(b":method", b"CONNECT"), TARGET], b"\x16\x03\x01", False),
    "CONNECT with a path": [(b":method", b"CONNECT"), (b":scheme", b"https"), TARGET,
                            (b":path", b"/")],
    "CONNECT without a target": [(b":method", b"CONNECT")],
    "CONNECT with an empty target": [(b":method", b"CONNECT"), (b":authority", b"")],
    "CONNECT without a port": [(b":method", b"CONNECT"), (b":authority", b"example.com")],
    "CONNECT with a scheme": [(b":method", b"CONNECT"), (b":scheme", b"https"), TARGET],
    "CONNECT with host": [(b":method", b"CONNECT"), TARGET, (b"host", TARGET[1])],
    "connect-udp": extended(b"connect-udp", MASQUE, (b"capsule-protocol", b"?1")),
    "connect-udp, wrong login": extended(b"connect-udp", MASQUE, WRONG),
    "connect-udp to a page": extended(b"connect-udp", b"/"),
    "connect-ip": extended(b"connect-ip", b"/.well-known/masque/ip/*/*/"),
    "unknown protocol": extended(b"foo", b"/"),
    "websocket": extended(b"websocket", b"/"),
    "extended CONNECT, no path": extended(b"connect-udp", MASQUE)[:-1],
    "extended CONNECT, no scheme": [f for f in extended(b"connect-udp", MASQUE)
                                    if f[0] != b":scheme"],
    "extended CONNECT, empty protocol": extended(b"", b"/"),
    "connect-udp, another path": extended(b"connect-udp", b"/a/b/c"),
    "connect-udp, no port": extended(b"connect-udp", b"/.well-known/masque/udp/192.0.2.1/"),
    "connect-udp, port 0": extended(b"connect-udp", b"/.well-known/masque/udp/192.0.2.1/0/"),
    "connect-udp, no slash": extended(b"connect-udp", MASQUE[:-1]),
    ":protocol with GET": request("GET", b"/", (b":protocol", b"websocket")),
    "GET the masque path": request(path=MASQUE),
    "other host": request(authority=b"other.example.net"),
    "host header only": request("GET", b"/", (b"host", HOST), authority=None),
    "host and authority differ": request("GET", b"/", (b"host", b"other.example.net")),
    "no authority": request(authority=None),
    "empty authority": request(authority=b""),
    "authority with user": request(authority=b"a@" + HOST),
    "authority with port": request(authority=HOST + b":443"),
    "authority with space": request(authority=b"a b"),
    "authority in capitals": request(authority=HOST.upper()),
    "host and authority": request("GET", b"/", (b"host", HOST)),
    "host in capitals": request("GET", b"/", (b"host", HOST.upper())),
    "two hosts": request("GET", b"/", (b"host", HOST), (b"host", HOST)),
    "no path": request(path=None),
    "empty path": request(path=b""),
    "path without slash": request(path=b"foo"),
    "path *": request(path=b"*"),
    "OPTIONS *": request("OPTIONS", b"*"),
    "absolute path": request(path=b"https://" + HOST + b"/"),
    "path with fragment": request(path=b"/#a"),
    "path with space": request(path=b"/a b"),
    "path //": request(path=b"//none"),
    "path with ..": request(path=b"/a/../none"),
    "path with %00": request(path=b"/%00"),
    "path with bytes above 127": request(path=b"/\xc3\xa9"),
    "path with control character": request(path=b"/\x01"),
    "query with <": request(path=b"/?<a>"),
    "no scheme": request(scheme=None),
    "scheme http": request(scheme=b"http"),
    "scheme ftp": request(scheme=b"ftp"),
    "no method": request()[1:],
    "empty method": request(""),
    "method with space": request("GE T"),
    "method in small letters": request("get"),
    "two schemes": [*request()[:2], *request()[1:]],
    "two protocols": [*extended(b"foo", b"/")[:2], *extended(b"foo", b"/")[1:]],
    "two paths and a header": [*request()[:4], *request()[3:]],
    "two paths": [*request()[:4], (b":path", b"/")],
    "two authorities": [*request()[:3], *request()[2:]],
    "two methods": [(b":method", b"GET"), *request()],
    "unknown pseudo-header": [(b":foo", b"1"), *request()],
    "response pseudo-header": [(b":status", b"200"), *request()],
    "pseudo-header after others": [*request()[:3], (b"accept", b"*/*"), request()[3]],
    "upper-case name": request("GET", b"/", (b"X-Foo", b"1")),
    "name with space": request("GET", b"/", (b"a b", b"1")),
    "value with newline": request("GET", b"/", (b"x-foo", b"a\nb")),
    "value with NUL": request("GET", b"/", (b"x-foo", b"a\0b")),
    "value with bytes above 127": request("GET", b"/", (b"x-foo", b"\xff\xfe")),
    "value in UTF-8": request("GET", b"/", (b"x-foo", b"\xc3\xa9")),
    "value with 0x01": request("GET", b"/", (b"x-foo", b"a\x01b")),
    "value with 0x7f": request("GET", b"/", (b"x-foo", b"a\x7fb")),
    "value with tab": request("GET", b"/", (b"x-foo", b"a\tb")),
    "empty value": request("GET", b"/", (b"x-foo", b"")),
    "value with spaces around it": request("GET", b"/", (b"x-foo", b" a ")),
    "connection: close": request("GET", b"/", (b"connection", b"close")),
    "transfer-encoding: chunked": request("GET", b"/", (b"transfer-encoding", b"chunked")),
    "upgrade": request("GET", b"/", (b"upgrade", b"websocket")),
    "te: gzip": request("GET", b"/", (b"te", b"gzip")),
    "te: trailers": request("GET", b"/", (b"te", b"trailers")),
    "te: trailers, gzip": request("GET", b"/", (b"te", b"trailers, gzip")),
    "keep-alive": request("GET", b"/", (b"keep-alive", b"1")),
    "proxy-connection": request("GET", b"/", (b"proxy-connection", b"close")),
    "http2-settings": request("GET", b"/", (b"http2-settings", b"a")),
    "trailer": request("GET", b"/", (b"trailer", b"x-foo")),
    "content-length: a": request("GET", b"/", (b"content-length", b"a")),
    "content-length: 0": request("GET", b"/", (b"content-length", b"0")),
    "content-length: +0": request("GET", b"/", (b"content-length", b"+0")),
    "content-length: 0, 0": request("GET", b"/", (b"content-length", b"0, 0")),
    "content-length without a body": request("POST", b"/", (b"content-length", b"3")),
    "content-length that fits": (request("POST", b"/", (b"content-length", b"3")), b"a=b"),
    "the same content-length twice": (request("POST", b"/", (b"content-length", b"3"),
                                              (b"content-length", b"3")), b"a=b"),
    "content-length too large": (request("POST", b"/", (b"content-length", b"9")), b"a=b"),
    "content-length too small": (request("POST", b"/", (b"content-length", b"1")), b"a=b"),
    "two content-lengths": (request("POST", b"/", (b"content-length", b"3"),
                                    (b"content-length", b"4")), b"a=b"),
    "expect: 100-continue and no body": request("GET", b"/", (b"expect", b"100-continue")),
    "expect: something": request("GET", b"/", (b"expect", b"something")),
    "expect: 100-continue": (request("POST", b"/", (b"expect", b"100-continue")), b"a=b"),
    "headers of 40 kB": large(40_000),
    "headers of 60 KiB": large(60 << 10),
    "headers of 60 KiB and a byte": large((60 << 10) + 1),
    "headers of 90 kB": large(90_000),
    "101 fields and no end": (many(101), None, False),
    "headers of 90 kB and no end": (large(90_000), None, False),
    "headers of 90 kB and a body": (large(90_000), b"a=b"),
    "method with other signs": request("!#$%&'*+.^`|~-"),
    **{f"authority with {c}": request(authority=b"a" + c.encode()) for c in SIGNS},
    **{f"path with {c}": request(path=b"/a" + c.encode()) for c in SIGNS},
    **{f"name with {c}": request("GET", b"/", (b"x" + c.encode(), b"1")) for c in SIGNS},
    "100 headers": many(100),
    "101 headers": many(101),
    "120 headers": many(120),
}

# GET / in QPACK, from the static table and one literal.
GET = b"\0\0\xd1\xd7\xc1\x50" + bytes([len(HOST)]) + HOST
HEADERS = b"\x01" + encode_uint_var(len(GET)) + GET
POST = HEADERS.replace(b"\xd1", b"\xd4", 1)
TRAILERS = b"\1\x08\0\0\x23x-a\1b"
SETTINGS_FRAME = b"\0\4\0"
ON_REQUEST_STREAM = {
    "nothing, then the end": (b"", True),
    "DATA": (b"\0\3abc", False),
    "CANCEL_PUSH": (b"\3\1\0", False),
    "SETTINGS": (b"\4\0", False),
    "PUSH_PROMISE": (b"\5\1\0", False),
    "GOAWAY": (b"\7\1\0", False),
    "MAX_PUSH_ID": (b"\x0d\1\0", False),
    "PRIORITY_UPDATE": (b"\x80\x0f\x07\x00\1\0", False),
    "HTTP/2 PRIORITY": (b"\2\0", False),
    "HTTP/2 PING": (b"\6\0", False),
    "HTTP/2 WINDOW_UPDATE": (b"\x08\0", False),
    "HTTP/2 CONTINUATION": (b"\x09\0", False),
    "WebTransport stream": (b"\x40\x41\0", False),
    "unknown frame, then the end": (b"\x21\1a", True),
    "unknown frame, then GET": (b"\x21\1a" + HEADERS, True),
    "HEADERS that are garbage": (b"\1\4\xff\xff\xff\xff", False),
    "HEADERS that are empty": (b"\1\0", True),
    "HEADERS with an empty name": (b"\1" + encode_uint_var(len(GET) + 3) + GET + b"\x20\1a", True),
    "HEADERS that use the dynamic table": (b"\1\3\2\0\x80", True),
    "HEADERS that end early": (b"\1\x0a\0\0\xd1", True),
    "HEADERS of 1 GB": (b"\1" + encode_uint_var(1 << 30) + b"\0\0", False),
    "GET, then an unknown static entry": (b"\1\4\0\0\xff\x3f", False),
    "HEADERS that use a static name": (b"\1\x04\0\0\x5f\x7f", False),
    "HEADERS that use a dynamic entry": (b"\1\3\0\0\x80", False),
    "HEADERS that use a dynamic name": (b"\1\5\0\0\x40\1a", False),
    "HEADERS that use a post-base entry": (b"\1\3\0\0\x10", False),
    "HEADERS that use a post-base name": (b"\1\5\0\0\0\1a", False),
    "HEADERS that lack a value": (b"\1\4\0\0\x51\5", False),
    "HEADERS with bad Huffman code": (b"\1\5\0\0\x51\x81\0", False),
    "HEADERS with Huffman EOS": (b"\1\x08\0\0\x51\x84\xff\xff\xff\xff", False),
    "HEADERS with a huge number": (b"\1\x0d\0\0\xff" + b"\xff" * 10, False),
    "GET, trailers, end": (HEADERS + TRAILERS, True),
    "GET, trailers with a pseudo-header": (HEADERS + b"\1\3\0\0\xc1", True),
    "GET, trailers, trailers": (HEADERS + TRAILERS * 2, False),
    "GET, trailers, unknown frame": (HEADERS + TRAILERS + b"\x21\1a", True),
    "GET, half a frame header": (HEADERS + b"\0", True),
    "GET, empty DATA": (HEADERS + b"\0\0", True),
    "GET, then PUSH_PROMISE": (HEADERS + b"\5\1\0", False),
    "GET, then WebTransport stream": (HEADERS + b"\x40\x41\0", True),
    "GET, then SETTINGS": (HEADERS + b"\4\0", False),
    "GET, trailers, then DATA": (HEADERS + b"\1\2\0\0" + b"\0\1a", False),
    "GET, then DATA that ends early": (HEADERS + b"\0\5a", True),
}
ON_CONTROL_STREAM = {
    "GOAWAY before SETTINGS": (b"\0\7\1\0", False),
    "DATA before SETTINGS": (b"\0\0\0", False),
    "unknown frame before SETTINGS": (b"\0\x21\1a", False),
    "HTTP/2 PRIORITY before SETTINGS": (b"\0\2\0", False),
    "PRIORITY_UPDATE": (SETTINGS_FRAME + b"\x80\x0f\x07\x00\4\0u=1", False),
    "PRIORITY_UPDATE before SETTINGS": (b"\0\x80\x0f\x07\x00\4\0u=1", False),
    "PRIORITY_UPDATE that is empty": (SETTINGS_FRAME + b"\x80\x0f\x07\x00\0", False),
    "PRIORITY_UPDATE that is no priority": (SETTINGS_FRAME + b"\x80\x0f\x07\x00\4\0???",
                                            False),
    "GOAWAY that is empty": (SETTINGS_FRAME + b"\7\0", False),
    "GOAWAY that is too long": (SETTINGS_FRAME + b"\7\2\0\0", False),
    "GOAWAY of 1 GB": (SETTINGS_FRAME + b"\7" + encode_uint_var(1 << 30), False),
    "WebTransport stream": (SETTINGS_FRAME + b"\x40\x41\0", False),
    "SETTINGS with half an identifier": (b"\0\4\1\x40", False),
    "HTTP/2 setting 0": (b"\0\4\2\0\0", False),
    "HTTP/2 setting 5": (b"\0\4\2\5\0", False),
    "DATA": (SETTINGS_FRAME + b"\0\0", False),
    "HEADERS": (SETTINGS_FRAME + b"\1\0", False),
    "CANCEL_PUSH": (SETTINGS_FRAME + b"\3\1\0", False),
    "PUSH_PROMISE": (SETTINGS_FRAME + b"\5\1\0", False),
    "GOAWAY": (SETTINGS_FRAME + b"\7\1\0", False),
    "GOAWAY that grows": (SETTINGS_FRAME + b"\7\1\0\7\1\4", False),
    "MAX_PUSH_ID": (SETTINGS_FRAME + b"\x0d\1\5", False),
    "MAX_PUSH_ID that shrinks": (SETTINGS_FRAME + b"\x0d\1\5\x0d\1\4", False),
    "HTTP/2 PRIORITY": (SETTINGS_FRAME + b"\2\0", False),
    "unknown frame": (SETTINGS_FRAME + b"\x21\1a", False),
    "second SETTINGS": (SETTINGS_FRAME + b"\4\0", False),
    "HTTP/2 setting 2": (b"\0\4\2\2\0", False),
    "HTTP/2 setting 4": (b"\0\4\2\4\0", False),
    "the same setting twice": (b"\0\4\4\6\x10\6\x10", False),
    "SETTINGS that end early": (b"\0\4\1\6", False),
    "H3_DATAGRAM = 2": (b"\0\4\2\x33\2", False),
    "ENABLE_CONNECT_PROTOCOL = 2": (b"\0\4\2\x08\2", False),
    "the end": (SETTINGS_FRAME, True),
    "SETTINGS of 1 GB": (b"\0\4" + encode_uint_var(1 << 30) + b"\6\0", False),
}
CONTROL = ("uni", SETTINGS_FRAME, False)
UNIDIRECTIONAL = {
    "second control stream": [CONTROL, CONTROL],
    "push stream": [CONTROL, ("uni", b"\1\0", False)],
    "unknown stream": [CONTROL, ("uni", b"\x21abc", False)],
    "WebTransport stream": [CONTROL, ("uni", b"\x40\x54\0abc", False)],
    "two QPACK encoder streams": [CONTROL, ("uni", b"\2", False), ("uni", b"\2", False)],
    "two QPACK decoder streams": [CONTROL, ("uni", b"\3", False), ("uni", b"\3", False)],
    "QPACK encoder: capacity 0": [CONTROL, ("uni", b"\2\x20", False)],
    "QPACK encoder: capacity 100": [CONTROL, ("uni", b"\2\x3f\x45", False)],
    "QPACK encoder: insertion": [CONTROL, ("uni", b"\2\x43abc\0", False)],
    "QPACK encoder: static name": [CONTROL, ("uni", b"\2\xc0\1a", False)],
    "QPACK encoder: unknown static name": [CONTROL, ("uni", b"\2\xff\x7f\1a", False)],
    "QPACK encoder: dynamic name": [CONTROL, ("uni", b"\2\x80\1a", False)],
    "QPACK encoder: duplicate": [CONTROL, ("uni", b"\2\0", False)],
    "QPACK encoder: half an insertion": [CONTROL, ("uni", b"\2\x43ab", False)],
    "QPACK encoder: huge number": [CONTROL, ("uni", b"\2\x3f" + b"\xff" * 10, False)],
    "QPACK decoder: increment 0": [CONTROL, ("uni", b"\3\0", False)],
    "QPACK decoder: cancellation": [CONTROL, ("uni", b"\3\x44", False)],
    "QPACK decoder: huge number": [CONTROL, ("uni", b"\3" + b"\xff" * 11, False)],
    "unidirectional stream without a type": [CONTROL, ("uni", b"", True)],
    "control stream is reset": [CONTROL, ("reset", 0, 0x10C)],
    "QPACK encoder stream is reset": [CONTROL, ("uni", b"\2", False), ("reset", 1, 0x10C)],
    "request is reset": [CONTROL, ("bidi", HEADERS, False), ("reset", 1, 0x10C)],
    "half a request is reset": [CONTROL, ("bidi", HEADERS[:9], False), ("reset", 1, 0x10C)],
    "half a request, answer not wanted": [CONTROL, ("bidi", HEADERS[:9], False),
                                          ("stop", 1, 0x10C)],
    "POST is reset and its answer not wanted": [CONTROL, ("bidi", POST, False),
                                                ("reset", 1, 0x10C), ("stop", 1, 0x10C)],
    "POST is reset": [CONTROL, ("bidi", POST, False), ("reset", 1, 0x10C)],
    "answer to POST is not wanted": [CONTROL, ("bidi", POST, False), ("stop", 1, 0x10C)],
    "QPACK encoder: the end": [CONTROL, ("uni", b"\2", True)],
    "QPACK decoder: increment": [CONTROL, ("uni", b"\3\1", False)],
    "QPACK decoder: acknowledgement": [CONTROL, ("uni", b"\3\x84", False)],
    "QPACK decoder: the end": [CONTROL, ("uni", b"\3", True)],
}


async def basics(client):
    await client.ask(request())
    await asyncio.sleep(0.6)
    quic, found = client._quic, dict(handshakes[client._quic])
    found["cipher"] = quic.tls.key_schedule.cipher_suite.name
    found["connection ID"] = len(quic._peer_cid.cid)
    kinds = []
    for _, data in sorted(client.streams.items()):
        b = Buffer(data=data)
        kind = b.pull_uint_var()
        kinds.append("GREASE" if kind % 31 == 2 else STREAMS.get(kind, hex(kind)))
        if kind == 0:
            found["control stream"] = frames(b)
    found["unidirectional streams"] = kinds
    packets = [e["data"] for t in quic.configuration.quic_logger.to_dict()["traces"]
               for e in t["events"] if e["name"].endswith("packet_received")]
    sent = [(p["raw"]["length"], [f["frame_type"] for f in p["frames"]]) for p in packets
            if p["header"]["packet_type"] == "1RTT"]
    every = [f for _, frames_ in sent for f in frames_]
    found["datagrams"] = client.sizes[:6]
    found["tokens"] = [[len(t), t[0] == 0] for t in client.tokens]
    theirs = quic._peer_cid.cid
    found["the server's ID"] = origin(theirs, quic.original_destination_connection_id)
    found["the server's other IDs"] = [origin(c.cid, theirs) for c in quic._peer_cid_available]
    found["reset token is FNV-1a of the ID"] = (
        quic._peer_cid.stateless_reset_token == fnv1a_128(quic._peer_cid.cid))
    for kind in ("new_connection_id", "new_token", "handshake_done"):
        found[kind] = every.count(kind)
    found["probes for the packet size"] = [n for n, f in sent if set(f) <= {"ping", "padding"}]
    return found


def fnv1a_64(data):
    value = 0xCBF29CE484222325
    for byte in data:
        value = (value ^ byte) * 0x100000001B3 % (1 << 64)
    return value.to_bytes(8, "little")


def fnv1a_128(data):
    value = 0x6C62272E07BB014262B821756295C58D
    for byte in data:
        value = (value ^ byte) * 0x1000000000000000000013B % (1 << 128)
    return value.to_bytes(16, "little")


def origin(connection_id, other):
    if connection_id == other:
        return "the same"
    derived = other[:4] + fnv1a_64(other)[4:]
    return "derived" if connection_id == derived else "random"


def number(b, first, bits):
    """A prefix integer whose first byte is already read."""
    value = first & ((1 << bits) - 1)
    if value == (1 << bits) - 1:
        shift = 0
        while True:
            byte = b.pull_uint8()
            value += (byte & 127) << shift
            shift += 7
            if byte < 128:
                break
    return value


def fields(block):
    """How the fields of a header block are written, without their values."""
    b, out = Buffer(data=block), []
    b.seek(2)

    def value():
        first = b.pull_uint8()
        b.pull_bytes(number(b, first, 7))
        return "Huffman" if first & 128 else "plain"

    while not b.eof():
        first = b.pull_uint8()
        if first & 0xC0 == 0xC0:
            out.append(f"entry {number(b, first, 6)}")
        elif first & 0xC0 == 0x40:
            never = ", never indexed" if first & 0x20 else ""
            out.append(f"name {number(b, first, 4)}, {value()}{never}")
        elif first & 0xE0 == 0x20:
            huffman = "Huffman" if first & 8 else "plain"
            b.pull_bytes(number(b, first, 3))
            never = ", never indexed" if first & 0x10 else ""
            out.append(f"{huffman} name, {value()}{never}")
        else:
            return [*out, "dynamic"]
    return out


async def framing(client):
    """The frames of an answer."""
    await client.write(CONTROL, ("bidi", HEADERS, True))
    b, out = Buffer(data=client.streams.get(0, b"")), []
    while not b.eof():
        kind, length = b.pull_uint_var(), b.pull_uint_var()
        payload = b.pull_bytes(length)
        out.append(["HEADERS", fields(payload)] if kind == 1 else [hex(kind), length])
    return out


async def tickets(client):
    await client.ask(request())
    await asyncio.sleep(0.3)
    return [{"lifetime": round((t.not_valid_after - t.not_valid_before).total_seconds()),
             "early data": t.max_early_data_size, "length": len(t.ticket)}
            for t in client.tickets]


def frames(b):
    out = []
    while not b.eof():
        kind, length = b.pull_uint_var(), b.pull_uint_var()
        end, values = b.tell() + length, []
        if kind != 4:
            out.append("GREASE" if kind % 31 == 2 else hex(kind))
            b.seek(end)
            continue
        while b.tell() < end:
            key, value = b.pull_uint_var(), b.pull_uint_var()
            grease = key % 31 == 2
            values.append(["GREASE", "0" if value == 0 else "random"] if grease
                          else [SETTINGS.get(key, hex(key)), value])
        out.append(["SETTINGS", values])
    return out


async def packet_sizes(client):
    """The size of the packets that carry a large answer."""
    await client.ask(request(path=b"/big"), seconds=6)
    sizes = {}
    for trace in client._quic.configuration.quic_logger.to_dict()["traces"]:
        for e in trace["events"]:
            if e["name"].endswith("packet_received"):
                size = e["data"]["raw"]["length"]
                sizes[size] = sizes.get(size, 0) + 1
    return max(sizes, key=sizes.get)


def udp(port, data, seconds=0.6):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.settimeout(seconds)
        s.sendto(data, ("127.0.0.1", port))
        try:
            return s.recv(2048)
        except OSError:
            return None


def after_the_end(port, end):
    """Which packets for a connection that is over get an answer, and what."""
    quic = quic_client.QuicConnection(configuration=configuration())
    quic.connect(("127.0.0.1", port), time.monotonic())
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect(("127.0.0.1", port))

        def receive(seconds):
            s.settimeout(seconds)
            try:
                return s.recv(2048)
            except OSError:
                return None

        def talk(seconds, last=None):
            until = time.monotonic() + seconds
            while (now := time.monotonic()) < until:
                if (timer := quic.get_timer()) and timer <= now:
                    quic.handle_timer(now)
                for data, _ in quic.datagrams_to_send(now):
                    s.send(data)
                if data := receive(0.02):
                    last = data
                    quic.receive_datagram(data, ("127.0.0.1", port), time.monotonic())
            return last

        talk(1)
        if end == "by the client":
            quic.close(error_code=0x100)
        else:
            stream = quic.get_next_available_stream_id(is_unidirectional=True)
            quic.send_stream_data(stream, b"\0\0\0")
        last, out = talk(0.5), {}
        for n in range(1, 20):
            s.send(b"\x41" + quic._peer_cid.cid + os.urandom(51))
            if answer := receive(0.08):
                out[n] = "the last packet again" if answer == last else len(answer)
        return out


def idle(port):
    """Whether a connection lasts longer than the client has said, and what comes then."""
    quic = quic_client.QuicConnection(configuration=configuration())
    quic.configuration.idle_timeout = 1.0
    quic.connect(("127.0.0.1", port), 0.0)
    out = {}
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect(("127.0.0.1", port))
        s.settimeout(0.3)
        for _ in range(8):
            for data, _ in quic.datagrams_to_send(0.0):
                s.send(data)
            try:
                quic.receive_datagram(s.recv(2048), ("127.0.0.1", port), 0.0)
            except OSError:
                break
        start = time.monotonic()
        for seconds in (2, 6):
            time.sleep(start + seconds - time.monotonic())
            s.send(b"\x41" + quic._peer_cid.cid + os.urandom(51))
            try:
                out[f"after {seconds} s"] = len(s.recv(2048))
            except OSError:
                out[f"after {seconds} s"] = None
    return out


def many_resets(port):
    """How often packets of unknown connections get an answer."""
    sockets = [socket.socket(socket.AF_INET, socket.SOCK_DGRAM) for _ in range(30)]
    for s in sockets:
        s.connect(("127.0.0.1", port))
        s.send(b"\x40" + os.urandom(59))
    time.sleep(0.5)
    seconds, answered = [], 0
    for s in sockets:
        s.settimeout(0.01)
        try:
            answered += len(s.recv(2048)) > 0
        except OSError:
            pass
    start = time.monotonic()
    for _ in range(25):
        sockets[0].send(b"\x40" + os.urandom(59))
        sockets[0].settimeout(0.1)
        try:
            sockets[0].recv(2048)
            seconds.append(int(time.monotonic() - start + 0.5))
        except OSError:
            pass
        time.sleep(0.02)
    for s in sockets:
        s.close()
    return {"30 clients at once": answered, "25 packets in 3 s": seconds}


def stray(port):
    """Packets with long headers that belong to nothing."""
    out = {}
    for length in (0, 7, 8, 20):
        ids = bytes([length]) + os.urandom(length) + b"\x08" + os.urandom(8)
        for name, first in {"Initial": 0xC3, "0-RTT": 0xD3, "Handshake": 0xE3, "Retry": 0xF3}.items():
            head = bytes([first]) + b"\0\0\0\1" + ids + b"\0" * (name == "Initial")
            left = 1198 - len(head)
            answer = udp(port, head + struct.pack("!H", 0x4000 | left) + os.urandom(left), 0.2)
            out[f"{name} for {length} bytes of ID"] = answer and len(answer)
    return out


def unfinished(port):
    """What the server repeats for somebody who starts a handshake and falls silent."""
    quic = quic_client.QuicConnection(configuration=configuration())
    quic.connect(("127.0.0.1", port), 0.0)
    out, start = [], time.monotonic()
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect(("127.0.0.1", port))
        for data, _ in quic.datagrams_to_send(0.0):
            s.send(data)
        while (left := start + 24 - time.monotonic()) > 0:
            s.settimeout(left)
            try:
                size = len(s.recv(2048))
            except OSError:
                break
            out.append([round(time.monotonic() - start, 1), size])
    return [packet for packet in out if packet[0] > 0.1]


def versions(port, size, in_order=True):
    ids = b"\x08" + b"d" * 8 + b"\x08" + b"s" * 8
    packet = b"\xc0" + struct.pack("!I", 0x1A2A3A4A) + ids
    answer = udp(port, packet + bytes(size - len(packet)))
    if answer is None:
        return None
    listed = struct.unpack(f"!{(len(answer) - 23) // 4}I", answer[23:])
    listed = ["GREASE" if v & 0x0F0F0F0F == GREASE_VERSION else hex(v) for v in listed]
    return [hex(answer[0]), *(sorted(listed) if in_order else listed)]


async def main(port):
    out = {}
    slow = {
        "silence after the first packet": (unfinished, port),
        "packets after an end by the client": (after_the_end, port, "by the client"),
        "packets after an end by the server": (after_the_end, port, "by the server"),
        "idle connection": (idle, port),
        "many stateless resets": (many_resets, port),
        "stray packets": (stray, port),
    }
    slow = {k: asyncio.create_task(asyncio.to_thread(*v)) for k, v in slow.items()}
    first, *others = await asyncio.gather(*(with_client(port, basics) for _ in range(4)))
    if isinstance(first, list):
        sys.exit(f"no handshake: {first}")
    out["handshake"] = first
    orders = {tuple(p[0] for p in h["transport parameters"]) for h in (first, *others)}
    out["handshake"]["order of parameters is random"] = len(orders) > 1
    first["transport parameters"].sort()
    # Now and then, Envoy puts more into one.
    first["tokens"] = min(t for h in (first, *others) for t in h["tokens"])
    for Connection.length in (9, 18, 20):
        first[f"the server's ID after {Connection.length} bytes"] = await with_client(port, ids)
    Connection.length = 8
    out["packet size"] = await with_client(port, packet_sizes)
    out["framing"] = await with_client(port, framing, raw=True)
    out["tickets"] = await with_client(port, tickets)
    # The first message of the handshake does not fit into one packet.
    out["second packet comes late"] = await with_client(port, start, late=True)

    limit = asyncio.Semaphore(24)

    async def probe(group, name, work, **named):
        async with limit:
            out.setdefault(group, {})[name] = await with_client(port, work, **named)

    def asking(what):
        headers, *more = what if isinstance(what, tuple) else (what,)
        return lambda c: c.ask(headers, *more)

    jobs = [probe("requests", k, asking(v)) for k, v in REQUESTS.items()]
    for k, (data, end) in ON_REQUEST_STREAM.items():
        work = lambda c, s=("bidi", data, end): c.write(CONTROL, s)
        jobs.append(probe("on a request stream", k, work, raw=True))
    for k, (data, end) in ON_CONTROL_STREAM.items():
        work = lambda c, s=("uni", data, end): c.write(s)
        jobs.append(probe("on the control stream", k, work, raw=True))
    for k, streams in UNIDIRECTIONAL.items():
        work = lambda c, s=streams: c.write(*s)
        jobs.append(probe("unidirectional streams", k, work, raw=True))
    for k, config in {"other protocol": configuration(["hq-interop"]),
                      "empty list of protocols": configuration([]),
                      "no protocols": configuration(None),
                      "no name": configuration(name=None),
                      "other name": configuration(name="other.example.net")}.items():
        jobs.append(probe("TLS", k, asking(request()), config=config))
    await asyncio.gather(*jobs)

    for name, work in slow.items():
        out[name] = await work
    out["version negotiation"] = versions(port, 1200)
    out["version negotiation, small packet"] = versions(port, 300)
    out["order of versions is random"] = len({str(versions(port, 1200, False)) for _ in range(8)}) > 1
    unknown = {}
    for size in (20, 21, 22, 30, 41, 42, 43, 44, 61, 200, 1200):
        packet, answers = b"\x40" + os.urandom(size - 1), []
        for _ in range(2):
            answers.append(udp(port, packet, 0.3))
        got = [a for a in answers if a]
        tokens = {a[-16:] for a in got}
        unknown[size] = [sorted({len(a) for a in got}), len(tokens) == 1]
    out["stateless resets"] = unknown
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.settimeout(0.3)
        for _ in range(5):
            s.sendto(b"\x40" + os.urandom(99), ("127.0.0.1", port))
        answers = 0
        try:
            while s.recv(2048):
                answers += 1
        except OSError:
            out["stateless resets for five packets"] = answers
    print(json.dumps(out, indent=1))


if __name__ == "__main__":
    asyncio.run(main(int(sys.argv[1])))
