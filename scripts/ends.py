"""Do tunnels end the way the TCP connections at their ends do?

    python3 scripts/ends.py <SOCKS port of a client> <network namespace of the server>

The targets listen on 127.0.0.1 in that namespace. Linux only, needs root.
"""

import ctypes
import os
import socket
import struct
import sys
import threading
import time

PROXY, NAMESPACE = int(sys.argv[1]), sys.argv[2]
SIZE = 3_000_000
CLONE_NEWNET = 0x40000000
heard = {}


def target(handler):
    """Let `handler` have the next connection to the port that this returns."""
    made = []

    def make():
        # Only this thread changes over, and what it opens stays there.
        namespace = os.open(f"/run/netns/{NAMESPACE}", os.O_RDONLY)
        if ctypes.CDLL(None).setns(namespace, CLONE_NEWNET) != 0:
            sys.exit(f"cannot enter {NAMESPACE}")
        made.append(socket.create_server(("127.0.0.1", 0)))

    thread = threading.Thread(target=make)
    thread.start()
    thread.join()
    threading.Thread(target=lambda: handler(made[0].accept()[0]), daemon=True).start()
    return made[0].getsockname()[1]


def tunnel(port):
    s = socket.create_connection(("127.0.0.1", PROXY))
    s.settimeout(15)
    s.sendall(b"\5\1\0" + b"\5\1\0\1\x7f\0\0\1" + struct.pack("!H", port))
    answer = b""
    while len(answer) < 12:
        answer += s.recv(12 - len(answer))
    return s


def abort(s):
    s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
    s.close()


def read(s):
    """How much comes, and how it ends."""
    n = 0
    try:
        while data := s.recv(1 << 16):
            n += len(data)
    except OSError as e:
        return n, type(e).__name__
    return n, "end"


def target_ends_first():
    def handler(s):
        s.sendall(b"x")
        s.shutdown(socket.SHUT_WR)
        heard["target"] = read(s)

    s = tunnel(target(handler))
    first = read(s)
    s.sendall(bytes(SIZE))
    s.shutdown(socket.SHUT_WR)
    time.sleep(1)
    return first, heard.get("target"), (1, "end"), (SIZE, "end")


def client_ends_first():
    def handler(s):
        heard["target"] = read(s)
        s.sendall(bytes(SIZE))
        s.close()

    s = tunnel(target(handler))
    s.sendall(bytes(SIZE))
    s.shutdown(socket.SHUT_WR)
    return read(s), heard.get("target"), (SIZE, "end"), (SIZE, "end")


def target_aborts():
    def handler(s):
        s.sendall(b"half of it")
        time.sleep(0.3)
        abort(s)

    how = read(tunnel(target(handler)))[1]
    return how, None, "ConnectionResetError", None


def client_aborts():
    def handler(s):
        heard["target"] = read(s)

    s = tunnel(target(handler))
    s.sendall(b"half of it")
    time.sleep(0.3)
    abort(s)
    time.sleep(1)
    return heard.get("target", (0, None))[1], None, "ConnectionResetError", None


wrong = 0
for case in (target_ends_first, client_ends_first, target_aborts, client_aborts):
    heard.clear()
    client, there, *want = case()
    if [client, there] != want:
        wrong += 1
        print(f"{case.__name__}: {client}, {there} instead of {want}")
print(f"ends: {wrong} wrong")
sys.exit(wrong > 0)
