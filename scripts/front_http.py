"""Public HTTP checks for the isolated network and private CA in front.sh."""

import asyncio
import base64
import socket
import ssl
import sys
from pathlib import Path

from aioquic.asyncio import QuicConnectionProtocol, connect
from aioquic.h3.connection import H3Connection
from aioquic.h3.events import DataReceived, HeadersReceived
from aioquic.quic.configuration import QuicConfiguration
from aioquic.quic.events import ConnectionTerminated
from h2.config import H2Configuration
from h2.connection import H2Connection
from h2.events import RemoteSettingsChanged, ResponseReceived
from hyperframe.frame import Frame, GoAwayFrame

NAME = "proxy.example.org"
ADDRESS = "192.0.2.6"


def website_h2():
    context = ssl.create_default_context(cafile="ca.pem")
    context.set_alpn_protocols(["h2"])
    with socket.create_connection((ADDRESS, 443), 10) as tcp:
        with context.wrap_socket(tcp, server_hostname=NAME) as tls:
            assert tls.selected_alpn_protocol() == "h2"
            # Ordinary CONNECT omits :scheme and :path (RFC 9113 section 8.5).
            client = H2Connection(config=H2Configuration(validate_outbound_headers=False))
            client.initiate_connection()
            tls.sendall(client.data_to_send())
            requested = False
            with tls.makefile("rb") as reader:
                while header := reader.read(9):
                    frame, size = Frame.parse_frame_header(memoryview(header))
                    payload = reader.read(size)
                    assert len(payload) == size
                    # Envoy can announce graceful drain before the last response.
                    # hyper-h2 treats any GOAWAY as terminal, even for this stream.
                    if isinstance(frame, GoAwayFrame):
                        frame.parse_body(memoryview(payload))
                        assert requested and frame.error_code == 0 and frame.last_stream_id >= 1, frame
                        print("HTTP/2 website: graceful drain", frame.last_stream_id)
                        continue
                    for event in client.receive_data(header + payload):
                        if isinstance(event, RemoteSettingsChanged) and not requested:
                            client.send_headers(1, [(b":method", b"CONNECT"),
                                                    (b":authority", b"127.0.0.1:8081")])
                            requested = True
                        if isinstance(event, ResponseReceived):
                            assert event.stream_id == 1 and dict(event.headers)[b":status"] == b"403", event
                            print("HTTP/2 website: CONNECT denied")
                            return
                    tls.sendall(client.data_to_send())
            raise AssertionError("no response to HTTP/2 CONNECT")


class Website(QuicConnectionProtocol):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.http = H3Connection(self._quic)
        self.events = asyncio.Queue()

    def quic_event_received(self, event):
        if isinstance(event, ConnectionTerminated):
            self.events.put_nowait(event)
        for response in self.http.handle_event(event):
            self.events.put_nowait(response)

    async def request(self, method, path, extra=()):
        stream = self._quic.get_next_available_stream_id()
        headers = [(b":method", method), (b":scheme", b"https"),
                   (b":authority", NAME.encode()), (b":path", path), *extra]
        self.http.send_headers(stream, headers, end_stream=method == b"GET")
        self.transmit()
        status, body = None, bytearray()
        while True:
            event = await self.events.get()
            if isinstance(event, ConnectionTerminated):
                raise AssertionError(event)
            if not isinstance(event, (HeadersReceived, DataReceived)) or event.stream_id != stream:
                continue
            if isinstance(event, HeadersReceived):
                status = dict(event.headers).get(b":status", status)
            else:
                body.extend(event.data)
            if event.stream_ended:
                return status, body


async def website_h3():
    config = QuicConfiguration(is_client=True, alpn_protocols=["h3"], server_name=NAME,
                               cafile="ca.pem", max_datagram_frame_size=65536)
    async with connect(ADDRESS, 443, configuration=config, create_protocol=Website) as client:
        assert await client.request(b"GET", b"/") == (b"200", Path("data").read_bytes())
        headers = [(b"authorization", b"Bearer test-origin"),
                   (b"proxy-authorization", b"Basic dGVzdDppbnZhbGlk"), (b"x-kanade-peer", b"test"),
                   (b"kanade-version", b"0.3.0")]
        assert await client.request(b"GET", b"/headers", headers) == (b"200", b"ready")
        print("HTTP/3 website: content and header isolation OK")
    udp = [(b":protocol", b"connect-udp"), (b"capsule-protocol", b"?1")]
    login = (b"proxy-authorization", b"Basic " + base64.b64encode(b"other:unused"))
    for extra in [[], [(b"kanade-version", b"0.3.0")], [login], [login, (b"kanade-version", b"1")]]:
        async with connect(ADDRESS, 443, configuration=config, create_protocol=Website) as client:
            status, _ = await client.request(b"CONNECT", b"/.well-known/masque/udp/127.0.0.1/9000/",
                                             udp + extra)
            assert status == b"403", status
    async with connect(ADDRESS, 443, configuration=config, create_protocol=Website) as client:
        assert await client.request(b"GET", b"/health") == (b"200", b"ready")
        print("HTTP/3: CONNECT-UDP denied without both version and credentials, website still available")


if __name__ == "__main__":
    if sys.argv[1] == "h2":
        website_h2()
    else:
        asyncio.run(asyncio.wait_for(website_h3(), 45))
