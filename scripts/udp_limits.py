"""Where UDP through kanade ends: large packets and ever new ports.

    python3 scripts/udp_limits.py serve <address> <first port> <word>
    python3 scripts/udp_limits.py sizes|ports|rates <proxy port> <address> <first port> <word>

`serve` returns packets on PORTS ports, if they start with the word. The
others measure through a SOCKS5 proxy on this machine, or without one if its
port is 0, and print comma-separated values:

    sizes  payload, packets sent, packets that came back
    ports  1 for the first packet from a port and 2 for the second,
           payload, round trip in ms, or nothing if the packet did not come back
    rates  new ports per second, packets sent, packets that came back
"""

import concurrent.futures
import random
import selectors
import socket
import struct
import sys
import threading
import time

PORTS = 16
# kanade cuts a packet into four parts at most. 1203, 2407 and 3614 bytes are
# the most that fit into one, two and three.
SIZES = [20, 400, 800, 1203, 1204, 1472, 1900, 2407, 2408, 3000, 3614, 3615, 4100, 4600, 5200]
PER_SIZE = 500
PER_SECOND = 250
# Pairs of packets from a new port each, to one of PORTS ports.
WORKERS, ROUNDS = 24, 12
MIXED = [100, 1200, 1472, 2800, 4500]
RATES = [25, 50, 100, 150, 200, 300]
SECONDS = 5
PATIENCE = 2


def serve(address, first, word):
    ready = selectors.DefaultSelector()
    for port in range(first, first + PORTS):
        echo = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        echo.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 21)
        echo.bind((address, port))
        ready.register(echo, selectors.EVENT_READ)
    while True:
        for key, _ in ready.select():
            data, sender = key.fileobj.recvfrom(65535)
            if data.startswith(word):
                key.fileobj.sendto(data, sender)


class Path:
    """To the ports of `serve`, through the proxy or straight."""

    def __init__(self, proxy, address, first, word):
        self.address, self.first, self.word = address, first, word
        self.relay = None
        if proxy:
            self.control = socket.create_connection(("127.0.0.1", proxy))
            self.control.sendall(b"\5\1\0" + b"\5\3\0\1" + bytes(6))
            reply = self.control.makefile("rb").read(12)
            assert reply[:4] == b"\5\0\5\0", reply
            self.relay = ("127.0.0.1", struct.unpack("!H", reply[10:])[0])

    def socket(self):
        """With a port that nothing was sent from before."""
        local = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        local.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 21)
        local.bind(("0.0.0.0" if self.relay is None else "127.0.0.1", 0))
        local.settimeout(PATIENCE)
        return local

    def send(self, local, port, number, size):
        data = (self.word + struct.pack("!I", number)).ljust(size, b"\xa5")
        if self.relay is None:
            local.sendto(data, (self.address, self.first + port))
        else:
            header = b"\0\0\0\1" + socket.inet_aton(self.address)
            local.sendto(header + struct.pack("!H", self.first + port) + data, self.relay)

    def receive(self, local):
        """The number and size of the next packet, or None if there is none."""
        try:
            data = local.recv(65535)
        except (socket.timeout, BlockingIOError, ConnectionResetError):
            return None
        if self.relay is not None:
            data = data[10:]
        at = len(self.word)
        size = len(data)
        assert data == data[: at + 4].ljust(size, b"\xa5"), "a packet changed on the way"
        return struct.unpack("!I", data[at : at + 4])[0], size


def paced(count, rate):
    start = time.perf_counter()
    for number in range(count):
        time.sleep(max(0, start + number / rate - time.perf_counter()))
        yield number


def sizes(path):
    local = path.socket()
    path.send(local, 0, 0, SIZES[0])  # opens the flow
    path.receive(local)
    plan = [size for size in SIZES for _ in range(PER_SIZE)]
    random.shuffle(plan)
    back, done = {}, threading.Event()

    def collect():
        while True:
            got = path.receive(local)
            if got:
                back[got[0]] = got[1]
            elif done.is_set():
                return

    collector = threading.Thread(target=collect)
    collector.start()
    for number in paced(len(plan), PER_SECOND):
        path.send(local, 0, number, plan[number])
    done.set()
    collector.join()
    assert all(plan[number] == size for number, size in back.items())
    for size in SIZES:
        print(size, PER_SIZE, sum(got == size for got in back.values()), sep=",")


def ports(path):
    # A new connection sends slowly at first and drops what has to wait for
    # more than a round trip. That is not what this is about.
    with path.socket() as local:
        for number in paced(1500, 500):
            path.send(local, 0, number, 2400)
    time.sleep(1)

    def work(worker):
        chance, rows = random.Random(worker), []
        for step in range(ROUNDS):
            with path.socket() as local:
                port, size = chance.randrange(PORTS), chance.choice(MIXED)
                for nth in (1, 2):
                    start = time.perf_counter()
                    path.send(local, port, nth, size)
                    got = path.receive(local)
                    took = (time.perf_counter() - start) * 1000
                    rows.append(f"{nth},{size},{took:.2f}" if got == (nth, size) else f"{nth},{size},")
        return rows

    with concurrent.futures.ThreadPoolExecutor(WORKERS) as pool:
        for rows in pool.map(work, range(WORKERS)):
            print("\n".join(rows))


def rates(path):
    for rate in RATES:
        sent, used = rate * SECONDS, []
        for number in paced(sent, rate):
            local = path.socket()
            path.send(local, number % PORTS, number, 100)
            used.append(local)
        time.sleep(PATIENCE)
        back = 0
        for local in used:
            local.setblocking(False)
            back += path.receive(local) is not None
            local.close()
        print(rate, sent, back, sep=",", flush=True)
        time.sleep(2 * PATIENCE)  # until every flow counts as quiet


command, port, address, *rest = sys.argv[1:] if len(sys.argv) == 6 else [None] * 3
if command in ("sizes", "ports", "rates"):
    globals()[command](Path(int(port), address, int(rest[0]), rest[1].encode()))
elif len(sys.argv) == 5 and sys.argv[1] == "serve":
    serve(sys.argv[2], int(sys.argv[3]), sys.argv[4].encode())
else:
    sys.exit(__doc__)
