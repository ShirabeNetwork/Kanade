"""UDP through a SOCKS5 proxy to an echo server and back.

    python3 scripts/udp.py serve <port>
    python3 scripts/udp.py <port of the proxy> <port of the echo server> <share>

At least this share of the packets has to come back, and unchanged.
"""

from concurrent.futures import ThreadPoolExecutor
import socket
import struct
import sys
import threading
import time

PACKETS = 1000
SIZES = [4, 200, 1000, 1400]
LARGE = 4600  # requires four parts in both directions
INTERVAL = 25
# As an address and as a name, which take different ways to the server.
HOSTS = [b"\1\x7f\0\0\1", b"\3\x09127.0.0.1"]


def serve(port):
    """Returns the port."""
    echo = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    echo.bind(("127.0.0.1", port))

    def loop():
        while True:
            try:
                data, sender = echo.recvfrom(65535)
                echo.sendto(data, sender)
            except OSError:
                pass  # about a packet that was sent before

    threading.Thread(target=loop, daemon=True).start()
    return echo.getsockname()[1]


def share(proxy, target):
    """The share of the packets that come back."""
    control = socket.create_connection(("127.0.0.1", proxy))
    # No login, and no address that packets will come from.
    control.sendall(b"\5\1\0" + b"\5\3\0\1" + bytes(6))
    reply = control.makefile("rb").read(12)
    assert reply[:4] == b"\5\0\5\0", reply
    local = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    local.connect(("127.0.0.1", struct.unpack("!H", reply[10:])[0]))

    def packet(number):
        kind, host = divmod(number, len(HOSTS))
        header = b"\0\0\0" + HOSTS[host] + struct.pack("!H", target)
        size = LARGE if kind % INTERVAL == 0 else SIZES[kind % len(SIZES)]
        return header + (struct.pack("!I", number) * (size // 4))

    back = set()
    sent = threading.Event()
    local.settimeout(1)

    def receive():
        while True:
            try:
                data = local.recv(65535)
            except socket.timeout:
                if sent.is_set():
                    return
                continue
            except OSError:
                continue  # as above
            number = struct.unpack("!I", data[-4:])[0]
            assert number < PACKETS and data == packet(number), "a packet changed on the way"
            back.add(number)

    with control, local, ThreadPoolExecutor(max_workers=1) as pool:
        receiver = pool.submit(receive)
        try:
            for number in range(PACKETS):
                local.send(packet(number))
                time.sleep(0.002)
        finally:
            sent.set()
        receiver.result()  # Propagate truncation and payload errors to CI.
    for index, label in enumerate(["bound", "single target"]):
        large = range(index, PACKETS, INTERVAL * len(HOSTS))
        received = sum(n in back for n in large)
        print(f"UDP: {label} {LARGE} B received {received}/{len(large)}")
        assert received, f"no four-part echo for {label}"
    return len(back) / PACKETS


def check(proxy, target, least):
    arrived = share(proxy, target)
    print(f"UDP: {arrived:.1%} came back")
    assert arrived >= least, f"less than {least:.0%}"


if __name__ == "__main__":
    if sys.argv[1] == "serve":
        serve(int(sys.argv[2]))
        threading.Event().wait()
    check(int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]))
