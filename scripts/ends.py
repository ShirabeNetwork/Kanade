"""Do tunnels end the way the TCP connections at their ends do?

    python3 scripts/ends.py <SOCKS port of a client> <network namespace of the server>

The targets listen on 127.0.0.1 in that namespace. Linux only, needs root.
"""

import ctypes
import os
import queue
import socket
import struct
import sys
import threading
import time

PROXY, NAMESPACE = int(sys.argv[1]), sys.argv[2]
SIZE = 3_000_000
TIMEOUT = 30
CLONE_NEWNET = 0x40000000
heard = queue.Queue()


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
    s.settimeout(TIMEOUT)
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


def target_heard():
    try:
        return heard.get(timeout=TIMEOUT)
    except queue.Empty:
        return 0, "nothing"


def target_ends_first():
    """The client can go on, but does not end its half: libcronet resets a
    stream when both ends are done, also if data is still on its way."""
    def handler(s):
        s.sendall(b"x")
        s.shutdown(socket.SHUT_WR)
        n = 0
        while n < SIZE and (data := s.recv(1 << 16)):
            n += len(data)
        heard.put(n)

    s = tunnel(target(handler))
    first = read(s)
    s.sendall(bytes(SIZE))
    return first, target_heard(), (1, "end"), SIZE


def client_ends_first():
    def handler(s):
        heard.put(read(s))
        s.sendall(bytes(SIZE))
        s.close()

    s = tunnel(target(handler))
    s.sendall(bytes(SIZE))
    s.shutdown(socket.SHUT_WR)
    return read(s), target_heard(), (SIZE, "end"), (SIZE, "end")


def target_aborts():
    def handler(s):
        s.sendall(b"half of it")
        time.sleep(0.3)
        abort(s)

    how = read(tunnel(target(handler)))[1]
    return how, None, "ConnectionResetError", None


def client_aborts():
    def handler(s):
        heard.put(read(s))

    s = tunnel(target(handler))
    s.sendall(b"half of it")
    time.sleep(0.3)
    abort(s)
    return target_heard()[1], None, "ConnectionResetError", None


wrong = 0
for case in (target_ends_first, client_ends_first, target_aborts, client_aborts):
    client, there, *want = case()
    if [client, there] != want:
        wrong += 1
        print(f"{case.__name__}: {client}, {there} instead of {want}")
print(f"ends: {wrong} wrong")
sys.exit(wrong > 0)
