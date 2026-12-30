//! Client and server over real sockets, with quinn in Chromium's place.

mod common;
mod lan;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{H3, NAME, Running, USER, echo, lossy, quic, server, slow_second};
use h3::error::{Code, StreamError};
use http::{Method, StatusCode};
use kanade_client::config::Limits;
use kanade_client::inbound::{self, Kind};
use kanade_client::inbound_udp::{self, Flows, Listener};
use kanade_client::recovery::{self, Status};
use kanade_client::relay::{Relay, Upstream};
use kanade_client::transport::Transport;
use kanade_client::tunnel::{Client, Unbound};
use kanade_link::Link;
use kanade_proto::basic::Credentials;
use socket2::SockRef;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;

fn client(server: &Running, address: SocketAddr) -> Arc<Client<H3>> {
    client_of(USER, server, address)
}

fn client_of(user: (&str, &str), server: &Running, address: SocketAddr) -> Arc<Client<H3>> {
    let credentials = Credentials::new(user.0, user.1).unwrap();
    Arc::new(Client::new(H3::new(server, address), credentials))
}

#[tokio::test]
async fn credentials_without_the_current_version_cannot_open_a_tunnel() {
    let server = server(true);
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap().to_string();
    let h3 = H3::new(&server, server.address);
    let login = Credentials::new(USER.0, USER.1).unwrap();
    for version in [None, Some("1")] {
        let mut headers = vec![("proxy-authorization", login.as_header().to_owned())];
        if let Some(value) = version {
            headers.push(("kanade-version", value.to_owned()));
        }
        let (head, _) = h3.connect(&address, headers.clone()).await.unwrap();
        assert_eq!(head.status, 404);
        headers.push(("capsule-protocol", "?1".to_owned()));
        let (head, _, _) = h3
            .connect_datagrams(
                "connect-udp",
                "/.well-known/masque/udp/127.0.0.1/9000/",
                headers,
            )
            .await
            .unwrap();
        assert_eq!(head.status, 404);
    }
    for format in [None, Some("1")] {
        let mut headers = vec![
            ("proxy-authorization", login.as_header().to_owned()),
            ("kanade-version", kanade_proto::version::WIRE.to_owned()),
            ("capsule-protocol", "?1".to_owned()),
        ];
        if let Some(value) = format {
            headers.push(("kanade-udp-parts", value.to_owned()));
        }
        let (head, _, _) = h3
            .connect_datagrams(
                "connect-udp",
                "/.well-known/masque/udp/127.0.0.1/9000/",
                headers,
            )
            .await
            .unwrap();
        assert_eq!(head.status, 400);
    }
    assert!(
        timeout(Duration::from_millis(100), target.accept())
            .await
            .is_err()
    );
}

async fn listen(kind: Kind, client: &Arc<Client<H3>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let flows = Arc::new(Flows::new(Arc::clone(client), None));
    tokio::spawn(inbound::serve(
        listener,
        kind,
        Arc::clone(client),
        Some(flows),
        None,
    ));
    address
}

/// A SOCKS5 CONNECT to an IPv4 address. Returns the reply code.
async fn socks5(inbound: SocketAddr, target: SocketAddr) -> (TcpStream, u8) {
    let SocketAddr::V4(target) = target else {
        panic!("not IPv4")
    };
    let mut tcp = TcpStream::connect(inbound).await.unwrap();
    let mut request = b"\x05\x01\x00\x05\x01\x00\x01".to_vec();
    request.extend_from_slice(&target.ip().octets());
    request.extend_from_slice(&target.port().to_be_bytes());
    tcp.write_all(&request).await.unwrap();
    let mut reply = [0; 12];
    tcp.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[..3], [5, 0, 5]);
    (tcp, reply[3])
}

/// Send `len` bytes, end the stream and expect all of them back.
async fn round_trip(tcp: TcpStream, len: usize) {
    let sent: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    let mut received = Vec::new();
    let (mut from, mut to) = tcp.into_split();
    let both = async {
        tokio::join!(
            async {
                to.write_all(&sent).await.unwrap();
                to.shutdown().await.unwrap();
            },
            async { from.read_to_end(&mut received).await.unwrap() },
        )
    };
    timeout(Duration::from_secs(30), both).await.unwrap();
    assert!(received == sent, "{} of {len} bytes", received.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn tunnels() {
    let server = server(true);
    let client = client(&server, server.address);
    let target = echo().await;
    let socks = listen(Kind::Socks5(None), &client).await;
    let mut transfers = tokio::task::JoinSet::new();
    for len in [0, 1, 99, 700, 70_000, 3_000_000] {
        transfers.spawn(async move {
            let (tcp, reply) = socks5(socks, target).await;
            assert_eq!(reply, 0);
            round_trip(tcp, len).await;
        });
    }
    let kind = Kind::Forward(target.to_string().parse().unwrap());
    let forward = listen(kind, &client).await;
    transfers.spawn(async move {
        round_trip(TcpStream::connect(forward).await.unwrap(), 5000).await;
    });
    while let Some(done) = transfers.join_next().await {
        done.unwrap();
    }
    let mut open = client.open_tunnels();
    let closed = open.wait_for(|n| *n == 0);
    timeout(Duration::from_secs(5), closed)
        .await
        .unwrap()
        .unwrap();
}

/// A download that breaks off must not look complete.
#[tokio::test(flavor = "multi_thread")]
async fn a_reset_is_no_normal_end() {
    let server = server(true);
    let client = H3::new(&server, server.address);
    for reset in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap();
        let serve = async {
            let (mut tcp, _) = listener.accept().await.unwrap();
            tcp.write_all(b"half of it").await.unwrap();
            // Let it arrive: a reset throws away what is on the way.
            tokio::time::sleep(Duration::from_millis(200)).await;
            if reset {
                SockRef::from(&tcp)
                    .set_linger(Some(Duration::ZERO))
                    .unwrap();
            }
        };
        let both = async { tokio::join!(client.listen_to(target), serve).0 };
        let heard = timeout(Duration::from_secs(5), both).await.unwrap();
        if reset {
            let code = Code::H3_CONNECT_ERROR;
            assert!(
                matches!(heard, Err(StreamError::RemoteTerminate { code: c, .. }) if c == code),
                "{heard:?}"
            );
        } else {
            assert_eq!(heard.unwrap(), b"half of it");
        }
    }
}

/// A browser's ClientHello takes two packets, which need not come together.
/// Without the server's settings, a client does not ask for UDP.
#[tokio::test(flavor = "multi_thread")]
async fn half_a_client_hello_does_not_cost_the_settings() {
    let server = server(true);
    let address = slow_second(server.address, Duration::from_millis(300)).await;
    // Too many protocols for one packet.
    let client = quic(&server, (0..8).map(|n| vec![b'0' + n; 200]));
    let settings = async {
        let connection = client.connect(address, NAME).unwrap().await.unwrap();
        let mut control = connection.accept_uni().await.unwrap();
        let mut start = [0; 2];
        control.read_exact(&mut start).await.unwrap();
        assert_eq!(start, [0, 4], "a control stream and its settings");
    };
    timeout(Duration::from_secs(5), settings).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals() {
    // Private targets are off limits unless allowed.
    let strict = server(false);
    let target = echo().await;
    let socks = listen(Kind::Socks5(None), &client(&strict, strict.address)).await;
    assert_eq!(socks5(socks, target).await.1, 4);

    let wrong = Credentials::new(USER.0, "wrong").unwrap();
    let stranger = Client::new(H3::new(&strict, strict.address), wrong);
    let error = stranger.open(&target.to_string().parse().unwrap()).await;
    assert!(error.unwrap_err().to_string().contains("404"));

    let visitor = H3::new(&strict, strict.address);
    let (status, _, body) = visitor.fetch(Method::GET, "/", None).await;
    assert_eq!((status, &body[..]), (StatusCode::NOT_FOUND, ""));
}

// Only the cross-platform client interop job launches this test executable.
// Neither the CLI nor the distributed server accepts a direct-listener option.
#[tokio::test]
#[ignore = "spawned on loopback by scripts/loopback.py"]
async fn interop_peer() {
    let port = std::env::var("KANADE_TEST_PORT").unwrap().parse().unwrap();
    let password = std::env::var("KANADE_TEST_PASSWORD").unwrap();
    let tls = crate::config::Tls {
        certificate: std::env::var_os("KANADE_TEST_CERT").unwrap().into(),
        key: "key.pem".into(),
    };
    let server = common::peer(
        port,
        tls,
        // It may visit itself.
        vec![crate::config::User {
            gateways: vec!["home".into()],
            networks: vec!["home".into()],
            ..common::user((USER.0, password.as_str()))
        }],
        true,
    );
    eprintln!("listening on {}", server.local_addr().unwrap());
    server.run().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_rebuilds_lost_packets_both_ways() {
    let server = server(true);
    let path = lossy(server.address, Duration::from_millis(20), 10).await;
    let relay = Relay::bind(Upstream::Address(path)).await.unwrap();
    let client = client(&server, relay.proxy_addr());
    let channel = H3::new(&server, relay.channel_addr());
    let status = Status::new(None);
    let mut link = status.subscribe();
    tokio::spawn(recovery::supervise(
        Arc::clone(&client),
        channel,
        relay,
        status,
    ));

    let socks = listen(Kind::Socks5(None), &client).await;
    let (tcp, reply) = socks5(socks, echo().await).await;
    assert_eq!(reply, 0);
    let up = timeout(Duration::from_secs(20), link.wait_for(Option::is_some));
    let link: Arc<Link> = up.await.unwrap().unwrap().clone().unwrap();

    let (mut from, mut to) = tcp.into_split();
    let writer = tokio::spawn(async move {
        for _ in 0..800 {
            to.write_all(&[7; 1000]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        to.shutdown().await.unwrap();
    });
    let mut received = Vec::new();
    let read = timeout(Duration::from_secs(40), from.read_to_end(&mut received));
    read.await.unwrap().unwrap();
    writer.await.unwrap();
    assert!(received.len() == 800_000 && received.iter().all(|b| *b == 7));

    let stats = link.stats();
    // The server reported what this end lost on the way up and got repairs;
    // this end rebuilt what was lost on the way down.
    assert!(stats.loss > 0.01, "{stats:?}");
    assert!(stats.repairs_sent > 0, "{stats:?}");
    assert!(stats.rebuilt > 0, "{stats:?}");
}

/// A UDP server that sends back what it gets.
async fn udp_echo() -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = vec![0; 65_535];
        while let Ok((len, from)) = socket.recv_from(&mut buf).await {
            socket.send_to(&buf[..len], from).await.unwrap();
        }
    });
    address
}

/// A local UDP port that leads to `target`.
fn forward_udp(target: SocketAddr, client: &Arc<Client<H3>>) -> SocketAddr {
    let listener = Listener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = listener.local_addr().unwrap();
    let target = target.to_string().parse().unwrap();
    let flows = Arc::new(Flows::new(Arc::clone(client), None));
    tokio::spawn(inbound_udp::forward(listener, target, flows));
    address
}

async fn udp_socket(to: SocketAddr) -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(to).await.unwrap();
    socket
}

async fn receive(socket: &UdpSocket) -> Vec<u8> {
    let mut buf = vec![0; 65_535];
    let received = timeout(Duration::from_secs(5), socket.recv(&mut buf));
    let len = received.await.unwrap().unwrap();
    buf.truncate(len);
    buf
}

#[tokio::test(flavor = "multi_thread")]
async fn udp_packets_of_every_size() {
    let server = server(true);
    let client = client(&server, server.address);
    let forward = forward_udp(udp_echo().await, &client);
    let mut senders = tokio::task::JoinSet::new();
    for seed in 0..4u8 {
        senders.spawn(async move {
            let socket = udp_socket(forward).await;
            let mut buf = vec![0; 65_535];
            // One datagram, then two, then as many as there may be; the last
            // one is too large and lost.
            for len in [0, 1, 1000, 1300, 1500, 2300, 4096, 4600, 9000] {
                let packet = vec![seed; len];
                socket.send(&packet).await.unwrap();
                let reply = timeout(Duration::from_secs(5), socket.recv(&mut buf)).await;
                match reply {
                    Ok(received) => assert_eq!(buf[..received.unwrap()], packet),
                    Err(_) => assert_eq!(len, 9000),
                }
            }
        });
    }
    while let Some(done) = senders.join_next().await {
        done.unwrap();
    }
}

/// Previous sessions must not change the UDP packet budget.
#[tokio::test(flavor = "multi_thread")]
async fn no_address_history_between_sessions() {
    let server = server(true);
    let echo = udp_echo().await;
    for _ in 0..2 {
        let h3 = H3::new(&server, server.address);
        let datagrams = Arc::clone(&h3.datagrams);
        let credentials = Credentials::new(USER.0, USER.1).unwrap();
        let client = Arc::new(Client::new(h3, credentials));
        let socket = udp_socket(forward_udp(echo, &client)).await;
        socket.send(b"hello").await.unwrap();
        receive(&socket).await;
        // For trying which packets arrive.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = datagrams.load(Ordering::Relaxed);
        socket.send(&[7; 1300]).await.unwrap();
        assert_eq!(receive(&socket).await, [7; 1300]);
        assert_eq!(datagrams.load(Ordering::Relaxed) - before, 2);
    }
}

/// Ask for a UDP association. Returns its connection and where to send.
async fn associate(inbound: SocketAddr, port: u16) -> (TcpStream, SocketAddr) {
    let mut tcp = TcpStream::connect(inbound).await.unwrap();
    let mut request = b"\x05\x01\x00\x05\x03\x00\x01\0\0\0\0".to_vec();
    request.extend_from_slice(&port.to_be_bytes());
    tcp.write_all(&request).await.unwrap();
    let mut reply = [0; 12];
    tcp.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[..10], [5, 0, 5, 0, 0, 1, 127, 0, 0, 1]);
    let port = u16::from_be_bytes([reply[10], reply[11]]);
    (tcp, ([127, 0, 0, 1], port).into())
}

#[tokio::test(flavor = "multi_thread")]
async fn udp_over_socks5() {
    let server = server(true);
    let client = client(&server, server.address);
    let socks = listen(Kind::Socks5(None), &client).await;
    let (tcp, relay) = associate(socks, 0).await;
    let socket = udp_socket(relay).await;
    let mut packets = Vec::new();
    for payload in [&b""[..], b"hello", &[7; 1400]] {
        // Two targets on one socket; answers say which one they are from.
        for echo in [udp_echo().await, udp_echo().await] {
            for address in [&b"\x01\x7f\0\0\x01"[..], b"\x03\x09127.0.0.1"] {
                let port = &echo.port().to_be_bytes()[..];
                let packet = [&b"\0\0\0"[..], address, port, payload].concat();
                socket.send(&packet).await.unwrap();
                assert!(receive(&socket).await == packet, "{address:?}");
                packets.push(packet);
            }
        }
    }

    // One flow for all addresses, and one for each name. Everything ends
    // with the connection.
    let mut open = client.open_tunnels();
    assert_eq!(*open.borrow(), 1 + packets.len() / 2);
    drop(tcp);
    let closed = open.wait_for(|n| *n == 0);
    timeout(Duration::from_secs(5), closed)
        .await
        .unwrap()
        .unwrap();

    // Who announces a port has to use it, and a fragment goes nowhere.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let (_tcp, relay) = associate(socks, port).await;
    let stranger = udp_socket(relay).await;
    stranger.send(&packets[4]).await.unwrap();
    let mut fragment = packets[4].clone();
    fragment[2] = 1;
    socket.send_to(&fragment, relay).await.unwrap();
    socket.send_to(&packets[6], relay).await.unwrap();
    assert_eq!(receive(&socket).await, packets[6]);
    assert!(stranger.try_recv(&mut [0; 9]).is_err());
    assert_eq!(client.open_tunnels().borrow().to_owned(), 1);
}

fn limited(server: &Running, limits: Limits) -> Arc<Client<H3>> {
    let credentials = Credentials::new(USER.0, USER.1).unwrap();
    let h3 = H3::new(server, server.address);
    Arc::new(Client::limited(h3, credentials, limits))
}

/// Whether it still carries data.
async fn works(tcp: &mut TcpStream) -> bool {
    let mut back = [0; 5];
    let there = async {
        tcp.write_all(b"hello").await?;
        tcp.read_exact(&mut back).await
    };
    let there = timeout(Duration::from_secs(5), there).await.unwrap();
    there.is_ok() && back == *b"hello"
}

/// Its end has to look like a failure: data may be missing.
async fn is_cut(tcp: &mut TcpStream) {
    let read = timeout(Duration::from_secs(5), tcp.read(&mut [0; 9])).await;
    let kind = read.unwrap().unwrap_err().kind();
    assert_eq!(kind, std::io::ErrorKind::ConnectionReset);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_connection_takes_the_place_of_a_quiet_one() {
    let server = server(true);
    let limits = Limits {
        connections: 2,
        ..Limits::default()
    };
    let client = limited(&server, limits);
    let kind = Kind::Forward(echo().await.to_string().parse().unwrap());
    let forward = listen(kind, &client).await;
    let mut quiet = TcpStream::connect(forward).await.unwrap();
    let mut busy = TcpStream::connect(forward).await.unwrap();
    assert!(works(&mut quiet).await && works(&mut busy).await);
    match TcpStream::connect(forward).await {
        Ok(mut refused) => is_cut(&mut refused).await,
        // That was so fast that it never saw the connection.
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset),
    }
    assert_eq!(client.stats().refused, 1);

    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert!(works(&mut busy).await);
    let mut new = TcpStream::connect(forward).await.unwrap();
    assert!(works(&mut new).await && works(&mut busy).await);
    is_cut(&mut quiet).await;
    let stats = client.stats();
    assert_eq!((stats.connections, stats.closed, stats.refused), (2, 1, 1));
    // Each time there and back.
    assert_eq!((stats.sent, stats.received), (25, 25));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_frees_everything_but_the_client() {
    let server = server(true);
    let client = limited(&server, Limits::default());
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let kind = Kind::Forward(target.local_addr().unwrap().to_string().parse().unwrap());
    let forward = listen(kind, &client).await;
    // One waits, and one has data that nobody reads.
    let mut waits = TcpStream::connect(forward).await.unwrap();
    let mut stalled = TcpStream::connect(forward).await.unwrap();
    let (mut first, _) = target.accept().await.unwrap();
    let (mut second, _) = target.accept().await.unwrap();
    let data = vec![1; 30_000_000];
    let fill = async { tokio::join!(first.write_all(&data), second.write_all(&data)) };
    let _ = timeout(Duration::from_secs(1), fill).await;
    let mut one = [0];
    waits.read_exact(&mut one).await.unwrap();
    stalled.read_exact(&mut one).await.unwrap();
    let stats = client.stats();
    assert_eq!(stats.connections, 2);
    assert!(stats.buffered > 0, "{stats:?}");

    assert_eq!(client.release(Duration::from_secs(60)).await, 0);
    assert_eq!(client.release(Duration::ZERO).await, 2);
    let stats = client.stats();
    assert_eq!((stats.connections, stats.buffered, stats.closed), (0, 0, 2));
    assert_eq!(*client.open_tunnels().borrow(), 0);
    for tcp in [&mut waits, &mut stalled] {
        // What had arrived before may still be there.
        let rest = tcp.read_to_end(&mut Vec::new()).await;
        let kind = rest.unwrap_err().kind();
        assert_eq!(kind, std::io::ErrorKind::ConnectionReset);
    }
    // So does one that has no tunnel yet.
    let socks = listen(Kind::Socks5(None), &client).await;
    let mut new = TcpStream::connect(socks).await.unwrap();
    while client.stats().connections == 0 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(client.release(Duration::ZERO).await, 1);
    is_cut(&mut new).await;

    let kind = Kind::Forward(echo().await.to_string().parse().unwrap());
    let forward = listen(kind, &client).await;
    assert!(works(&mut TcpStream::connect(forward).await.unwrap()).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_association_lives_as_long_as_its_packets() {
    let server = server(true);
    let limits = Limits {
        idle_timeout: Some(Duration::from_millis(800)),
        ..Limits::default()
    };
    let client = limited(&server, limits);
    let socks = listen(Kind::Socks5(None), &client).await;
    let (mut tcp, relay) = associate(socks, 0).await;
    let socket = udp_socket(relay).await;
    let packet = socks5_packet(udp_echo().await, b"hello");
    for _ in 0..12 {
        socket.send(&packet).await.unwrap();
        assert_eq!(receive(&socket).await, packet);
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let stats = client.stats();
    assert_eq!((stats.connections, stats.flows, stats.closed), (1, 1, 0));
    // It ends without any packets.
    let ended = timeout(Duration::from_secs(5), tcp.read(&mut [0; 9])).await;
    assert_eq!(ended.unwrap().unwrap_or(0), 0);
    let mut open = client.open_tunnels();
    let closed = open.wait_for(|n| *n == 0);
    timeout(Duration::from_secs(5), closed)
        .await
        .unwrap()
        .unwrap();
    // The flow may go first or with it.
    assert!((1..=2).contains(&client.stats().closed));
}

/// `payload` behind the SOCKS5 header with `address`.
fn socks5_packet(address: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut packet = b"\0\0\0\x01\x7f\0\0\x01".to_vec();
    packet.extend_from_slice(&address.port().to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

#[tokio::test(flavor = "multi_thread")]
async fn peers_find_each_other() {
    let server = server(true);
    let client = client(&server, server.address);
    let (_tcp, relay) = associate(listen(Kind::Socks5(None), &client).await, 0).await;
    let app = udp_socket(relay).await;
    let mut peers = Vec::new();
    for _ in 0..3 {
        peers.push(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    }
    let mut buf = [0; 100];
    let mut seen = Vec::new();
    for peer in &peers[..2] {
        let packet = socks5_packet(peer.local_addr().unwrap(), b"hello");
        app.send(&packet).await.unwrap();
        let received = timeout(Duration::from_secs(5), peer.recv_from(&mut buf));
        let (len, from) = received.await.unwrap().unwrap();
        assert_eq!(&buf[..len], b"hello");
        seen.push(from);
    }
    // Both see the same port, and it is open to a third that the application
    // knows nothing about.
    assert_eq!(seen[0], seen[1]);
    peers[2].send_to(b"surprise", seen[0]).await.unwrap();
    let expected = socks5_packet(peers[2].local_addr().unwrap(), b"surprise");
    assert_eq!(receive(&app).await, expected);

    // Another local port is another sender.
    let other = udp_socket(relay).await;
    let packet = socks5_packet(peers[0].local_addr().unwrap(), b"hello");
    other.send(&packet).await.unwrap();
    let received = timeout(Duration::from_secs(5), peers[0].recv_from(&mut buf));
    assert_ne!(received.await.unwrap().unwrap().1, seen[0]);
    assert_eq!(*client.open_tunnels().borrow(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_without_bound_flows() {
    let server = server(true);
    let mut transport = H3::new(&server, server.address);
    transport.bind = false;
    let credentials = Credentials::new(USER.0, USER.1).unwrap();
    let client = Arc::new(Client::new(transport, credentials));
    let error = client.open_bound().await.unwrap_err();
    assert!(error.is::<Unbound>(), "{error}");

    let (_tcp, relay) = associate(listen(Kind::Socks5(None), &client).await, 0).await;
    let app = udp_socket(relay).await;
    let packets = [udp_echo().await, udp_echo().await].map(|a| socks5_packet(a, b"hello"));
    // What is sent before the server has said no is lost.
    let mut buf = [0; 100];
    for _ in 0..20 {
        app.send(&packets[0]).await.unwrap();
        if let Ok(len) = timeout(Duration::from_millis(250), app.recv(&mut buf)).await {
            assert_eq!(buf[..len.unwrap()], packets[0]);
            break;
        }
    }
    app.send(&packets[1]).await.unwrap();
    // The other answer may come twice.
    while receive(&app).await != packets[1] {}
    assert_eq!(*client.open_tunnels().borrow(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn udp_refusals() {
    let strict = server(false);
    let target = udp_echo().await.to_string().parse().unwrap();
    let known = client(&strict, strict.address);
    let error = known.open_udp(&target).await.unwrap_err();
    assert!(error.to_string().contains("502"), "{error}");
    let wrong = Credentials::new(USER.0, "wrong").unwrap();
    let stranger = Client::new(H3::new(&strict, strict.address), wrong);
    let error = stranger.open_udp(&target).await.unwrap_err();
    assert!(error.to_string().contains("404"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_rebuilds_lost_udp_packets() {
    let server = server(true);
    let path = lossy(server.address, Duration::from_millis(20), 10).await;
    let relay = Relay::bind(Upstream::Address(path)).await.unwrap();
    let client = client(&server, relay.proxy_addr());
    let channel = H3::new(&server, relay.channel_addr());
    let status = Status::new(None);
    let mut link = status.subscribe();
    tokio::spawn(recovery::supervise(
        Arc::clone(&client),
        channel,
        relay,
        status,
    ));
    let socket = udp_socket(forward_udp(udp_echo().await, &client)).await;
    socket.send(b"open").await.unwrap();
    let up = timeout(Duration::from_secs(20), link.wait_for(Option::is_some));
    up.await.unwrap().unwrap();

    const PACKETS: usize = 1000;
    let send = async {
        for i in 0..PACKETS as u32 {
            socket
                .send(&[&i.to_be_bytes()[..], &[7; 996]].concat())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let mut seen = std::collections::HashSet::new();
    let receive = async {
        let mut buf = [0; 2048];
        while let Ok(len) = timeout(Duration::from_secs(8), socket.recv(&mut buf)).await {
            if len.unwrap() == 1000 {
                // Nothing arrives twice.
                assert!(seen.insert(buf[..4].to_vec()));
            }
        }
    };
    tokio::join!(send, receive);
    // One packet in ten is lost each way, which leaves 81 % without recovery.
    // With it, about 92 % arrive. Chance moves either by about 1 %.
    let share = seen.len() as f64 / PACKETS as f64;
    assert!(share > 0.87, "{share}");
}
