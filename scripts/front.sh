#!/usr/bin/env bash
# End-to-end tests with independent TCP and HTTP/3 Envoy processes.
#
#   scripts/front.sh <libcronet.so> <directory of the programs> <envoy> [python]
#
# Use a Python environment with aioquic and h2 for the website tests.
#
# LOSS (0.03) is the share of packets lost each way, UDP_SHARE (0.96) what has
# to come back with recovery.
#
# Linux only. Needs root for a network namespace, and curl, ethtool,
# iptables, openssl, setpriv and python3. Leaves nothing behind.
set -euo pipefail

library=$(realpath "$1")
programs=$(realpath "$2")
envoy=$(realpath "$3")
http_python=${4:-python3}
http_tests=$(realpath "$(dirname "$0")/front_http.py")
examples=$(realpath "$(dirname "$0")/../examples")
loss_rate=${LOSS:-0.03}
udp=$(realpath "$(dirname "$0")/udp.py")
ends=$(realpath "$(dirname "$0")/ends.py")
held=$(realpath "$(dirname "$0")/held.py")
verify=$(realpath "$(dirname "$0")/../skills/kanade/scripts/verify-deployment.py")
name=proxy.example.org
address=192.0.2.6
ns=kanade-front-$$
net=kanade-net-$$
work=$(mktemp -d)

cleanup() {
    kill $(jobs -p) 2>/dev/null || true
    ip netns pids "$ns" 2>/dev/null | xargs -r kill 2>/dev/null || true
    ip netns del "$ns" 2>/dev/null || true
    ip netns del "$net" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT
fail() {
    echo "FAILED: $*" >&2
    tail -n 40 "$work"/*.log >&2
    exit 1
}
cd "$work"

# The server and its target live behind a router that loses packets. They must
# not be lost at ingress where kanade-server would still see them.
ip netns add "$ns"
ip netns add "$net"
ip link add kan0 type veth peer name net0 netns "$net"
ip -n "$net" link add net1 type veth peer name kan1 netns "$ns"
ip addr add 192.0.2.1/30 dev kan0
ip -n "$net" addr add 192.0.2.2/30 dev net0
ip -n "$net" addr add 192.0.2.5/30 dev net1
ip -n "$ns" addr add $address/30 dev kan1
ip link set kan0 up
ip -n "$net" link set net0 up
ip -n "$net" link set net1 up
ip -n "$ns" link set kan1 up
ip -n "$ns" link set lo up
ip route add $address via 192.0.2.2
ip -n "$ns" route add default via 192.0.2.5
tc qdisc add dev kan0 root netem delay 10ms limit 10000
tc -n "$ns" qdisc add dev kan1 root netem delay 10ms limit 10000
# Lose single packets, not whole batches.
ethtool -K kan0 tx-udp-segmentation off gro off
ip netns exec "$ns" ethtool -K kan1 tx-udp-segmentation off gro off
ip netns exec "$net" ethtool -K net0 gro off
ip netns exec "$net" ethtool -K net1 gro off
ip netns exec "$net" sh -c "echo 1 >/proc/sys/net/ipv4/ip_forward"
ip netns exec "$net" iptables -I FORWARD -p udp -m statistic --mode random --probability "$loss_rate" -j DROP

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -subj "/CN=kanade interop root" -keyout ca.key -out ca.pem 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -subj "/CN=$name" -keyout privkey.pem -out leaf.csr 2>/dev/null
openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 2 \
    -extfile <(echo "subjectAltName=DNS:$name") -out fullchain.pem 2>/dev/null

# A small page for repeated TLS checks, a full download and an upload.
head -c 4000000 /dev/urandom >data
cat >target.py <<'PY'
import hashlib, http.server
class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def reply(self, body):
        self.send_response(200)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if self.path in ("/hints", "/headers"):
            if ("proxy-authorization" in self.headers or "x-kanade-peer" in self.headers
                    or "kanade-version" in self.headers or self.headers.get("authorization") != "Bearer test-origin"):
                return self.send_error(400)
            if self.path == "/headers":
                return self.reply(b"ready")
            self.send_response_only(103, "Early Hints")
            self.send_header("Link", "</style.css>; rel=preload; as=style")
            self.end_headers()
            return self.reply(b"ready")
        self.reply(b"ready" if self.path == "/health" else open("data", "rb").read())
    def do_POST(self):
        body = self.rfile.read(int(self.headers["content-length"]))
        if self.path == "/wait":
            if self.headers.get("expect") != "100-continue" or body != b"upload":
                return self.send_error(400)
            return self.reply(b"ready")
        self.reply(hashlib.sha256(body).hexdigest().encode())
http.server.ThreadingHTTPServer(("127.0.0.1", 8081), Handler).serve_forever()
PY
ip netns exec "$ns" python3 target.py >target.log 2>&1 &
ip netns exec "$ns" python3 "$udp" serve 9000 >udp.log 2>&1 &

password=$(openssl rand -hex 16)
umask 077
cat >server.toml <<EOF
min_version = "0.3.0"
listen = "127.0.0.1:8443"
front = { port = 443, recovery = true, socket = "$work/backend.sock" }
allow_private_targets = true
deny_targets = ["192.0.2.99"]
max_tunnels = 4096
max_tunnels_per_user = 1024
users = [
    { name = "other", password = "unused", gateways = ["home"] },
    { name = "alice", password = "$password", networks = ["home"] },
]
[tls]
certificate = "fullchain.pem"
key = "privkey.pem"
EOF
RUST_LOG=debug ip netns exec "$ns" "$programs/kanade-server" --config server.toml >server.log 2>&1 &
backend=$!

"$programs/kanade-server" --config server.toml --render-envoy "$name" |
    sed 's|/etc/ssl/certs/ca-certificates.crt|ca.pem|' >h3.yaml
for _ in $(seq 100); do
    test -S backend.sock && break
    sleep 0.1
done
test "$(stat -c %a backend.sock)" = 660 || fail "private H2 socket"
python3 - "$work/backend.sock" <<'PYTEST'
import os, pwd, socket, sys
account = pwd.getpwnam("nobody")
os.setgroups([])
os.setgid(account.pw_gid)
os.setuid(account.pw_uid)
with socket.socket(socket.AF_UNIX) as sock:
    try:
        sock.connect(sys.argv[1])
    except PermissionError:
        print("private H2 socket: unrelated uid denied")
    else:
        raise AssertionError("unrelated uid reached the backend")
PYTEST
if ip netns exec "$ns" ss -H -ltn 'sport = :8443' | grep -q .; then
    fail "unexpected cleartext TCP backend"
fi
"$envoy" --disable-hot-restart --mode validate -c h3.yaml
cp "$examples/envoy-front-tcp.yaml" tcp.yaml
if grep -Eiq 'allow_multiplexed_upstream_half_close|name: *proxy-authorization|Basic [A-Za-z0-9+/=]+' tcp.yaml; then
    fail "the TCP website must have neither the tunnel runtime setting nor logins"
fi

start_envoy() {
    local service=$1
    ip netns exec "$ns" "$envoy" -c "$service.yaml" --concurrency "${WORKERS:-2}" \
        --disable-hot-restart >"$service.log" 2>&1 &
    envoy_pid=$!
    for _ in $(seq 100); do
        kill -0 "$envoy_pid" 2>/dev/null || fail "$service stopped at startup"
        if grep -qs 'starting main dispatch loop' "$service.log"; then return; fi
        sleep 0.1
    done
    fail "$service was not ready in time"
}

website() {
    local version=$1 path=$2 result
    shift 2
    result=$(curl -q -fsS --noproxy '*' --max-time 25 --cacert ca.pem --resolve "$name:443:$address" \
        --dump-header headers --output response --write-out '%{http_version} %{response_code}' "$@" "https://$name/$path") ||
        fail "website, HTTP/$version $*"
    [ "$result" = "$version 200" ] || fail "expected HTTP/$version 200, got $result"
    if [ -n "$path" ]; then
        printf ready | cmp - response || fail "website health, HTTP/$version"
    else
        cmp data response || fail "website download, HTTP/$version"
    fi
}

website_headers() {
    website "$1" hints "$2" -H 'Authorization: Bearer test-origin' \
        -H 'Proxy-Authorization: Basic dGVzdDppbnZhbGlk' -H 'X-Kanade-Peer: test' -H 'Kanade-Version: 0.3.0'
    grep -Eq '^HTTP/[^ ]+ 103([[:space:]]|$)' headers || fail "missing HTTP/$1 Early Hints"
    website "$1" wait "$2" -H 'Expect: 100-continue' --data upload
    grep -Eq '^HTTP/[^ ]+ 100([[:space:]]|$)' headers || fail "missing HTTP/$1 Continue"
}

start_envoy tcp
tcp=$envoy_pid
start_envoy h3
h3=$envoy_pid
website 1.1 "" --http1.1
website 2 "" --http2
website_headers 1.1 --http1.1
website_headers 2 --http2
# The website listener cannot open tunnels, even to its own origin.
ip netns exec "$ns" python3 - "$name" "$address" <<'PYTEST'
import socket, ssl, sys
ctx = ssl.create_default_context(cafile="ca.pem")
ctx.set_alpn_protocols(["http/1.1"])
with socket.create_connection((sys.argv[2], 443), 5) as conn:
    with ctx.wrap_socket(conn, server_hostname=sys.argv[1]) as tls:
        tls.sendall(b"CONNECT 127.0.0.1:8081 HTTP/1.1\r\nHost: 127.0.0.1:8081\r\n\r\n")
        status = tls.makefile("rb").readline()
        assert status.startswith(b"HTTP/1.1 403 "), status
PYTEST
"$http_python" "$http_tests" h2 || fail "HTTP/2 website policy"
python3 "$verify" --config server.toml --kanade-bin "$programs/kanade-server" \
    --domain "$name" --connect-ip "$address" --ca-file ca.pem --path /health --expect-status 200 || fail "front verification"
for tls in 1.2 1.3; do
    website 1.1 health --http1.1 "--tlsv$tls" --tls-max "$tls"
    website 2 health --http2 "--tlsv$tls" --tls-max "$tls"
done

# Stop the TCP website. The real client below must still work in both modes.
kill "$tcp"
wait "$tcp" || fail "TCP shutdown"
"$http_python" "$http_tests" h3 || fail "HTTP/3 website and UDP policy"
if curl --version | grep -qw HTTP3; then
    website 3 health --http3-only
    website_headers 3 --http3-only
fi
# Check a refused HTTP/3 tunnel using the same real client as the success path.
cat >invalid.toml <<EOF
min_version = "0.3.0"
server = { name = "$name", ip = "$address", username = "no-such-user", password = "invalid", ca = "ca.pem" }
cronet = { library = "$library" }
forward = [{ listen = "127.0.0.1:1082", target = "127.0.0.1:8081" }]
EOF
"$programs/kanade-client" --config invalid.toml >invalid.log 2>&1 &
invalid=$!
python3 - <<'PYTEST'
import socket, time
for _ in range(100):
    try:
        conn = socket.create_connection(("127.0.0.1", 1082), 15)
        break
    except ConnectionRefusedError:
        time.sleep(0.1)
else:
    raise AssertionError("client did not start")
with conn:
    conn.sendall(b"GET /health HTTP/1.0\r\n\r\n")
    try:
        assert not conn.recv(1), "unauthorized stream reached the site"
    except ConnectionResetError:
        pass
PYTEST
grep -q 'status 403' invalid.log || fail "expected HTTP/3 CONNECT denial"
echo "unauthorized HTTP/3 CONNECT: denied"
kill "$invalid"
wait "$invalid" || true
# A client inside of a program asks the server before it says that it runs.
embedded() {
    KANADE_SERVER=$name KANADE_IP=$address KANADE_CA=ca.pem KANADE_LIBCRONET=$library \
        KANADE_USERNAME=alice KANADE_PASSWORD=$1 "$programs/examples/embed" </dev/null
}
embedded "$password" >embedded.log 2>&1 && grep -qx stopped embedded.log || fail "an embedded client"
if embedded wrong >embedded.log 2>&1; then fail "an embedded client with a wrong password"; fi
grep password embedded.log || fail "an embedded client does not say what is wrong"
for loss in b2on b2on+recovery; do
    cat >client.toml <<EOF
min_version = "0.3.0"
server = { name = "$name", ip = "$address", username = "alice", password = "$password", ca = "ca.pem" }
transport = { loss = "$loss" }
cronet = { library = "$library" }
socks5 = [{ listen = "127.0.0.1:1080" }]
forward = [{ listen = "127.0.0.1:1081", target = "127.0.0.1:8081" }]
EOF
    RUST_LOG=kanade_client=debug "$programs/kanade-client" --config client.toml >"client-$loss.log" 2>&1 &
    client=$!
    want=$(sha256sum <data | cut -d' ' -f1)
    fetch() { curl -sS --fail --max-time 60 "$@"; }
    fetch --retry 10 --retry-connrefused --retry-delay 1 http://127.0.0.1:1081/ | cmp - data ||
        fail "$loss: download through the forward"
    for round in 1 2 3; do
        fetch --proxy socks5h://127.0.0.1:1080 http://127.0.0.1:8081/ | cmp - data ||
            fail "$loss: download $round"
        got=$(fetch --proxy socks5h://127.0.0.1:1080 --data-binary @data \
            -w "%{stderr}$loss upload $round: %{speed_upload} bytes/s\\n" http://127.0.0.1:8081/)
        [ "$got" = "$want" ] || fail "$loss: upload $round"
    done
    python3 "$ends" 1080 "$ns" || fail "$loss: ends of tunnels"
    # At 3% loss per direction a four-part round trip can lose over 20%.
    share=${UDP_SHARE_WITHOUT:-0.88}
    [ "$loss" = b2on+recovery ] && share=${UDP_SHARE:-0.96}
    python3 "$udp" 1080 9000 "$share" || fail "$loss: UDP"
    if [ "$loss" = b2on+recovery ]; then
        # The channel closes 30 s after the last tunnel and logs its counters.
        for _ in $(seq 45); do
            grep -q 'recovery: Stats' client-b2on+recovery.log && break
            sleep 1
        done
        grep 'recovery: Stats' client-b2on+recovery.log || fail "the recovery channel never ended"
        grep -Eq 'rebuilt: [1-9]' client-b2on+recovery.log || fail "nothing was rebuilt for the client"
        sleep 1
        grep -aE 'Stats|Counters' server.log || fail "the server's channel never ended"
        grep -a 'Stats' server.log | grep -Eq 'rebuilt: [1-9]' || fail "nothing was rebuilt for Envoy"
    fi
    kill "$client"
    wait "$client" || true
    echo "$loss: ok"
done

# Tunnels that nobody reads from stop neither the others of their client nor,
# with many clients, everybody.
for count in 1 24; do
    ports=()
    held_clients=()
    for port in $(seq 2001 $((2000 + count))); do
        sed "/^forward/d; s/127.0.0.1:1080/127.0.0.1:$port/" client.toml >"held-$port.toml"
        "$programs/kanade-client" --config "held-$port.toml" >"held-$port.log" 2>&1 &
        held_clients+=($!)
        ports+=("$port")
    done
    for port in "${ports[@]}"; do
        fetch --retry 10 --retry-connrefused --retry-delay 1 --proxy "socks5h://127.0.0.1:$port" \
            http://127.0.0.1:8081/health | grep -q ready || fail "client at port $port"
    done
    python3 "$held" "$ns" 2 2 "${ports[@]}" || fail "tunnels that nobody reads from, $count clients"
    kill "${held_clients[@]}"
    wait "${held_clients[@]}" || true
done
echo "held: ok"

# Into a network that the server cannot reach, which is the one of this script,
# through another client. The packets cross the lossy link four times.
python3 target.py >lan-target.log 2>&1 &
python3 "$udp" serve 9000 >lan-udp.log 2>&1 &
home=$("$programs/kanade-client" --device-key home.key)
laptop=$("$programs/kanade-client" --device-key laptop.key)
[ "$home" = "$("$programs/kanade-client" --device-key home.key)" ] || fail "device key changed"
sed '/^socks5\|^forward/d' client.toml >alice.toml
sed 's/username = "alice", password = "[^"]*"/username = "other", password = "unused"/' alice.toml >other.toml
cat other.toml - >home.toml <<EOF
device = { key = "home.key" }
[gateway]
id = "home"
[[gateway.visitor]]
name = "laptop"
key = "$laptop"
allow = ["tcp://127.0.0.1:8081", "udp://127.0.0.1:9000"]
EOF
cat alice.toml - >laptop.toml <<EOF
device = { key = "laptop.key" }
network = [{ id = "home", key = "$home" }]
socks5 = [{ listen = "127.0.0.1:1080", via = "home" }]
forward = [
    { listen = "127.0.0.1:1081", target = "127.0.0.1:8081", via = "home" },
    { listen = "127.0.0.1:1082", target = "127.0.0.1:22", via = "home" },
]
EOF
"$programs/kanade-client" --config home.toml >home.log 2>&1 &
gateway=$!
"$programs/kanade-client" --config laptop.toml >laptop.log 2>&1 &
client=$!
for _ in $(seq 100); do
    grep -q 'is listening' home.log && break
    sleep 0.1
done
grep -q 'is listening' home.log || fail "the gateway does not listen"
fetch --retry 10 --retry-connrefused --retry-delay 1 http://127.0.0.1:1081/ | cmp - data ||
    fail "download through the gateway"
for round in 1 2; do
    got=$(fetch --data-binary @data -w "%{stderr}gateway upload $round: %{speed_upload} bytes/s\\n" \
        http://127.0.0.1:1081/)
    [ "$got" = "$want" ] || fail "upload $round through the gateway"
done
python3 "$udp" 1080 9000 "${UDP_SHARE_GATEWAY:-0.80}" || fail "UDP through the gateway"
if curl -s --max-time 10 http://127.0.0.1:1082/ >/dev/null; then fail "no rule allows this"; fi
grep -q 'does not allow this' laptop.log || fail "expected the gateway's refusal"
# The keys are right, but this user may not enter. Nor may the other be a gateway.
sed -n '/^device\|^network/p' laptop.toml | cat other.toml - >stranger.toml
echo 'forward = [{ listen = "127.0.0.1:1083", target = "127.0.0.1:8081", via = "home" }]' >>stranger.toml
sed -n '/^device/,$p' home.toml | cat alice.toml - >usurper.toml
"$programs/kanade-client" --config stranger.toml >stranger.log 2>&1 &
stranger=$!
"$programs/kanade-client" --config usurper.toml >usurper.log 2>&1 &
usurper=$!
sleep 2
if fetch --retry 5 --retry-connrefused --retry-delay 1 http://127.0.0.1:1083/health; then fail "a user without the right entered"; fi
grep -q 'closed to this user' stranger.log || fail "expected the server's refusal of a visitor"
grep -q 'not open to this user' usurper.log || fail "expected the server's refusal of a gateway"
kill "$stranger" "$usurper"
wait "$stranger" "$usurper" || true
# Nothing but the server's own messages for longer than most NATs remember.
sleep 40
fetch http://127.0.0.1:1081/health | grep -q ready || fail "the gateway after a pause"
# A NAT that suddenly uses another port. It is still the same connection.
ip netns exec "$net" iptables -t nat -A POSTROUTING -o net1 -p udp -j MASQUERADE --to-ports 50000-50999
fetch http://127.0.0.1:1081/ | cmp - data || fail "the gateway behind a new port"
sleep 20
fetch http://127.0.0.1:1081/health | grep -q ready || fail "the gateway later behind a new port"
ip netns exec "$net" iptables -t nat -L POSTROUTING -v -n | grep MASQUERADE
[ "$(grep -c 'is listening' home.log)" = 1 ] || fail "the gateway had to connect again"
kill "$client" "$gateway"
wait "$client" "$gateway" || true
ip netns exec "$net" iptables -t nat -F
echo "gateway: ok"

# Restart only the backend with the example's unprivileged recovery setting.
# A recovery client must still transfer the entire file over the main tunnel.
kill "$backend"
wait "$backend" || fail "backend shutdown"
test ! -e backend.sock || fail "stale backend socket"
sed 's/recovery = true/recovery = false/' server.toml >unprivileged.toml
ip netns exec "$ns" setpriv --bounding-set=-net_raw "$programs/kanade-server" \
    --config unprivileged.toml >unprivileged.log 2>&1 &
for _ in $(seq 100); do
    test -S backend.sock && break
    sleep 0.1
done
test -S backend.sock || fail "backend restart without CAP_NET_RAW"
"$programs/kanade-client" --config client.toml >no-repair.log 2>&1 &
client=$!
fetch --retry 10 --retry-connrefused --retry-delay 1 http://127.0.0.1:1081/ | cmp - data ||
    fail "main tunnel without recovery"
for _ in $(seq 100); do
    grep -q 'status 501' no-repair.log && break
    sleep 0.1
done
grep -q 'status 501' no-repair.log || fail "expected an explicit refusal of recovery"
kill "$client"
wait "$client" || true
echo "recovery disabled: repair declined, main tunnel OK"

# Restart TCP and stop HTTP/3. Neither service may own the other's port.
start_envoy tcp
tcp=$envoy_pid
kill "$h3"
wait "$h3" || fail "HTTP/3 shutdown"
website 1.1 health --http1.1
website 2 health --http2
kill -0 "$tcp" || fail "TCP did not survive the HTTP/3 shutdown"
echo "independent front services: ok"
