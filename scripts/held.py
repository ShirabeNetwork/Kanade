"""Do some tunnels whose data nobody takes hold up the others?

    python3 scripts/held.py <network namespace of the server> \
        <downloads> <uploads> <SOCKS port of a client>...

Opens that many tunnels of each kind through every client, lets them run until
nothing moves any more, and then transfers something through each client. The
targets listen on 127.0.0.1 in that namespace. Linux only, needs root.
"""

import ctypes
import os
import resource
import socket
import struct
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor

NAMESPACE = sys.argv[1]
DOWNLOADS, UPLOADS = int(sys.argv[2]), int(sys.argv[3])
PORTS = [int(port) for port in sys.argv[4:]]
SIZE = 3_000_000
LATER = 40_000_000
# Tunnels that do nothing, together. They need more than one connection between
# Envoy and the server.
IDLE = 720
TIMEOUT = 15
CLONE_NEWNET = 0x40000000
PIECE = bytes(1 << 16)
moved = 0
lock = threading.Lock()


def count(n):
    global moved
    with lock:
        moved += n


def send_on(s):
    try:
        while True:
            count(s.send(PIECE))
    except OSError:
        pass


def serve(s):
    """The first byte says what the client wants."""
    kind = s.recv(1)
    if kind == b"s":  # Send without an end.
        send_on(s)
    elif kind == b"h":  # Hold, and take nothing.
        time.sleep(3600)
    elif kind == b"d":  # A download.
        s.sendall(bytes(SIZE))
    elif kind == b"u":  # An upload.
        n = 0
        while n < SIZE and (data := s.recv(1 << 16)):
            n += len(data)
        s.sendall(b"k")
    s.close()


def listen():
    made = []

    def make():
        # Only this thread changes over, and what it opens stays there.
        namespace = os.open(f"/run/netns/{NAMESPACE}", os.O_RDONLY)
        if ctypes.CDLL(None).setns(namespace, CLONE_NEWNET) != 0:
            sys.exit(f"cannot enter {NAMESPACE}")
        made.append(socket.create_server(("127.0.0.1", 0), backlog=512))

    thread = threading.Thread(target=make)
    thread.start()
    thread.join()

    def accept():
        while True:
            start(serve, made[0].accept()[0])

    start(accept)
    return made[0].getsockname()[1]


def start(function, *args):
    threading.Thread(target=function, args=args, daemon=True).start()


def tunnel(port, kind):
    s = socket.create_connection(("127.0.0.1", port))
    s.settimeout(TIMEOUT)
    s.sendall(b"\5\1\0" + b"\5\1\0\1\x7f\0\0\1" + struct.pack("!H", target) + kind)
    answer = b""
    while len(answer) < 12:
        data = s.recv(12 - len(answer))
        if not data:
            raise ConnectionError("refused")
        answer += data
    return s


def download(port):
    s = tunnel(port, b"d")
    n = 0
    while n < SIZE:
        data = s.recv(1 << 16)
        if not data:
            raise ConnectionError(f"ended after {n} bytes")
        n += len(data)


def upload(port):
    s = tunnel(port, b"u")
    s.sendall(bytes(SIZE))
    if s.recv(1) != b"k":
        raise ConnectionError("no answer")


def seconds(function, port):
    began = time.monotonic()
    try:
        function(port)
    except OSError as e:
        return f"{type(e).__name__} {e}"
    return time.monotonic() - began


def quiet():
    """Wait until nothing moves."""
    since, last = time.monotonic(), -1
    while time.monotonic() - since < 2:
        if moved != last:
            since, last = time.monotonic(), moved
        time.sleep(0.1)
    return last


resource.setrlimit(resource.RLIMIT_NOFILE, (resource.getrlimit(resource.RLIMIT_NOFILE)[1],) * 2)
target = listen()
wrong = 0
idle = [tunnel(port, b"h") for port in PORTS for _ in range(IDLE // len(PORTS))] if len(PORTS) > 1 else []
for name, held, kind in (("downloads", DOWNLOADS, b"s"), ("uploads", UPLOADS, b"h")):
    if not held:
        continue
    before = moved
    kept = [tunnel(port, kind) for port in PORTS for _ in range(held)]
    if kind == b"h":
        for s in kept:
            s.settimeout(None)
            start(send_on, s)
    stuck = (quiet() - before) / len(kept) / 1e6
    print(f"{len(kept)} {name} held, {stuck:.1f} MB each", flush=True)
    for function in (download, upload):
        with ThreadPoolExecutor(4) as pool:
            times = list(pool.map(lambda port: seconds(function, port), PORTS))
        failed = [t for t in times if isinstance(t, str)]
        wrong += len(failed)
        done = [t for t in times if t not in failed]
        slowest = f", in {max(done):.2f} s at most" if done else ""
        print(f"  {function.__name__}: {len(done)} of {len(times)}{slowest}", *failed[:1], flush=True)
    if kind == b"s":
        # They go on as soon as somebody reads.
        n = 0
        try:
            while n < LATER and (data := kept[0].recv(1 << 20)):
                n += len(data)
        except OSError as e:
            print(f"  {type(e).__name__}")
        wrong += n < LATER
        print(f"  one of those held gave {n / 1e6:.0f} MB more", flush=True)
    for s in kept:
        s.close()
    time.sleep(1)
print(f"held: {wrong} wrong")
sys.exit(wrong > 0)
