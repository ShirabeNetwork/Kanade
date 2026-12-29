//! A visitor and a gateway, both on real connections to one server.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use kanade_client::inbound::{self, Kind};
use kanade_client::inbound_udp::{self, Flows, Listener};
use kanade_client::lan::Device;
use kanade_client::lan::gateway::{Gateway, Guest};
use kanade_client::lan::visitor::Visitor;
use kanade_client::tunnel::Client;
use kanade_proto::lan::PublicKey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};

use super::common::{GATEWAY, H3, Running, echo, lossy, server};
use super::{
    associate, client, client_of, receive, round_trip, socks5, socks5_packet, udp_echo, udp_socket,
};

/// A new key.
fn device() -> Device {
    let name = format!("kanade-{}", u128::from_ne_bytes(kanade_link::random()));
    let path = std::env::temp_dir().join(name);
    let device = Device::create(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    device
}

/// Let `visitor` in, from a connection of the gateway's own.
fn gateway(
    server: &Running,
    device: &Device,
    visitor: PublicKey,
    allow: &[String],
) -> (JoinHandle<()>, Arc<Client<H3>>) {
    let guest = Guest {
        name: "guest".into(),
        key: visitor,
        rules: allow.iter().map(|rule| rule.parse().unwrap()).collect(),
    };
    let gateway = Arc::new(Gateway::new(device, "home", vec![guest]).unwrap());
    let client = client_of(GATEWAY, server, server.address);
    (tokio::spawn(gateway.serve(Arc::clone(&client))), client)
}

/// Wait until somebody answers calls for `home`.
async fn ready(client: &Client<H3>, visitor: &Visitor) {
    let nowhere = "127.0.0.1:1".parse().unwrap();
    for _ in 0..100 {
        let error = visitor.open(client, &nowhere).await.unwrap_err();
        if !format!("{error:#}").contains("not there") {
            return;
        }
        sleep(Duration::from_millis(50)).await;
    }
    panic!("no gateway");
}

/// A visitor's inbound for TCP, or with SOCKS5 for both.
async fn listen(kind: Kind, client: &Arc<Client<H3>>, visitor: &Arc<Visitor>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let via = Some(Arc::clone(visitor));
    let flows = Arc::new(Flows::new(Arc::clone(client), via.clone()));
    let client = Arc::clone(client);
    tokio::spawn(inbound::serve(listener, kind, client, Some(flows), via));
    address
}

async fn all_closed(client: &Client<H3>) {
    let mut open = client.open_tunnels();
    let closed = open.wait_for(|n| *n == 0);
    timeout(Duration::from_secs(5), closed)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn tcp_through_a_gateway() {
    // The server itself may not connect to private addresses.
    let server = server(false);
    let (home, laptop) = (device(), device());
    let target = echo().await;
    let allow = [format!("tcp://{target}")];
    let (_task, inside) = gateway(&server, &home, laptop.public(), &allow);
    let client = client(&server, server.address);
    let visitor = Arc::new(Visitor::new(&laptop, "home", home.public()).unwrap());
    ready(&client, &visitor).await;

    let socks = listen(Kind::Socks5(None), &client, &visitor).await;
    let mut transfers = JoinSet::new();
    for len in [0, 1, 700, 70_000, 3_000_000] {
        transfers.spawn(async move {
            let (tcp, reply) = socks5(socks, target).await;
            assert_eq!(reply, 0);
            round_trip(tcp, len).await;
        });
    }
    let kind = Kind::Forward(target.to_string().parse().unwrap());
    let forward = listen(kind, &client, &visitor).await;
    transfers.spawn(async move {
        round_trip(TcpStream::connect(forward).await.unwrap(), 5000).await;
    });
    while let Some(done) = transfers.join_next().await {
        done.unwrap();
    }
    all_closed(&client).await;
    all_closed(&inside).await;

    // Another port of the same host.
    let other = echo().await;
    let to_other = other.to_string().parse().unwrap();
    let error = visitor.open(&client, &to_other).await.unwrap_err();
    assert!(error.to_string().contains("not allow"), "{error:#}");
    assert_eq!(socks5(socks, other).await.1, 1);
}

/// The end of a connection says whether everything has arrived.
#[tokio::test(flavor = "multi_thread")]
async fn a_reset_is_no_normal_end_behind_a_gateway() {
    let server = server(false);
    let (home, laptop) = (device(), device());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = listener.local_addr().unwrap();
    let allow = [format!("tcp://{target}")];
    let (_task, _client) = gateway(&server, &home, laptop.public(), &allow);
    let client = client(&server, server.address);
    let visitor = Arc::new(Visitor::new(&laptop, "home", home.public()).unwrap());
    ready(&client, &visitor).await;
    let kind = Kind::Forward(target.to_string().parse().unwrap());
    let forward = listen(kind, &client, &visitor).await;
    for reset in [false, true] {
        let serve = async {
            let (mut tcp, _) = listener.accept().await.unwrap();
            tcp.write_all(b"half of it").await.unwrap();
            sleep(Duration::from_millis(200)).await;
            if reset {
                let now = Some(Duration::ZERO);
                socket2::SockRef::from(&tcp).set_linger(now).unwrap();
            }
        };
        let read = async {
            let mut tcp = TcpStream::connect(forward).await.unwrap();
            let mut data = Vec::new();
            tcp.read_to_end(&mut data).await.map(|_| data)
        };
        let both = async { tokio::join!(read, serve).0 };
        let heard = timeout(Duration::from_secs(5), both).await.unwrap();
        if reset {
            assert!(heard.is_err(), "{heard:?}");
        } else {
            assert_eq!(heard.unwrap(), b"half of it");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn udp_through_a_gateway() {
    let server = server(false);
    let (home, laptop) = (device(), device());
    let targets = [udp_echo().await, udp_echo().await];
    let secret = udp_echo().await;
    let allow = targets.map(|target| format!("udp://{target}"));
    let (_task, inside) = gateway(&server, &home, laptop.public(), &allow);
    let client = client(&server, server.address);
    let visitor = Arc::new(Visitor::new(&laptop, "home", home.public()).unwrap());
    ready(&client, &visitor).await;

    let listener = Listener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let forward = listener.local_addr().unwrap();
    let flows = Arc::new(Flows::new(Arc::clone(&client), Some(Arc::clone(&visitor))));
    let target = targets[0].to_string().parse().unwrap();
    let forwarding = tokio::spawn(inbound_udp::forward(listener, target, flows));
    let mut senders = JoinSet::new();
    for seed in 0..4u8 {
        senders.spawn(async move {
            let socket = udp_socket(forward).await;
            for len in [0, 1, 1000, 1300, 1500, 2300, 4096] {
                socket.send(&vec![seed; len]).await.unwrap();
                assert_eq!(receive(&socket).await, vec![seed; len]);
            }
        });
    }
    while let Some(done) = senders.join_next().await {
        done.unwrap();
    }
    forwarding.abort();
    all_closed(&client).await;
    all_closed(&inside).await;

    let (tcp, relay) = associate(listen(Kind::Socks5(None), &client, &visitor).await, 0).await;
    let socket = udp_socket(relay).await;
    for target in targets {
        let packet = socks5_packet(target, b"hello");
        socket.send(&packet).await.unwrap();
        assert_eq!(receive(&socket).await, packet);
    }
    let packet = socks5_packet(secret, b"hello");
    socket.send(&packet).await.unwrap();
    let mut buf = [0; 9];
    let nothing = timeout(Duration::from_millis(500), socket.recv(&mut buf));
    assert!(nothing.await.is_err(), "no rule for this one");
    drop(tcp);
    all_closed(&client).await;
    all_closed(&inside).await;
}

/// The server's user is not enough: each end insists on the other's key.
#[tokio::test(flavor = "multi_thread")]
async fn strangers_at_both_ends() {
    let server = server(false);
    let (home, laptop) = (device(), device());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = listener.local_addr().unwrap();
    let allow = [format!("tcp://{target}")];
    let (_task, _client) = gateway(&server, &home, laptop.public(), &allow);
    let client = client(&server, server.address);
    let known = Visitor::new(&laptop, "home", home.public()).unwrap();
    ready(&client, &known).await;

    let target = target.to_string().parse().unwrap();
    let stranger = Visitor::new(&device(), "home", home.public()).unwrap();
    assert!(stranger.open(&client, &target).await.is_err());
    let elsewhere = Visitor::new(&laptop, "home", device().public()).unwrap();
    let error = elsewhere.open(&client, &target).await.unwrap_err();
    assert!(error.to_string().contains("no session"), "{error:#}");
    // Their users do not get to the gateway at all.
    let office = Visitor::new(&laptop, "office", home.public()).unwrap();
    let error = office.open(&client, &target).await.unwrap_err();
    assert!(
        error.to_string().contains("closed to this user"),
        "{error:#}"
    );
    let other = client_of(GATEWAY, &server, server.address);
    for error in [
        known.open(&other, &target).await.unwrap_err(),
        known.open_udp(&other, &target).await.unwrap_err(),
    ] {
        assert!(
            error.to_string().contains("closed to this user"),
            "{error:#}"
        );
    }
    let nothing = timeout(Duration::from_millis(200), listener.accept());
    assert!(nothing.await.is_err());
    assert!(known.open(&client, &target).await.is_ok());
}

/// A new gateway takes over, for example after the device was asleep.
#[tokio::test(flavor = "multi_thread")]
async fn the_newest_gateway_answers() {
    let server = server(false);
    let (old, new, laptop) = (device(), device(), device());
    let target = echo().await;
    let allow = [format!("tcp://{target}")];
    let client = client(&server, server.address);
    let (old_task, _old_client) = gateway(&server, &old, laptop.public(), &allow);
    let to_old = Visitor::new(&laptop, "home", old.public()).unwrap();
    ready(&client, &to_old).await;
    let target = target.to_string().parse().unwrap();
    assert!(to_old.open(&client, &target).await.is_ok());

    let (_new_task, _new_client) = gateway(&server, &new, laptop.public(), &allow);
    let to_new = Visitor::new(&laptop, "home", new.public()).unwrap();
    for _ in 0..100 {
        if to_new.open(&client, &target).await.is_ok() {
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    assert!(to_new.open(&client, &target).await.is_ok());
    assert!(to_old.open(&client, &target).await.is_err());
    assert!(!old_task.is_finished(), "it tries again later");
}

/// The visitor's side of the path loses packets; TCP must not notice, and
/// UDP must not wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_gateway_on_a_bad_path() {
    let server = server(false);
    let (home, laptop) = (device(), device());
    let (tcp, udp) = (echo().await, udp_echo().await);
    let allow = [format!("tcp://{tcp}"), format!("udp://{udp}")];
    let (_task, _client) = gateway(&server, &home, laptop.public(), &allow);
    let path = lossy(server.address, Duration::from_millis(10), 20).await;
    let client = client(&server, path);
    let visitor = Arc::new(Visitor::new(&laptop, "home", home.public()).unwrap());
    ready(&client, &visitor).await;
    let socks = listen(Kind::Socks5(None), &client, &visitor).await;
    let (stream, reply) = socks5(socks, tcp).await;
    assert_eq!(reply, 0);
    round_trip(stream, 300_000).await;

    let (_tcp, relay) = associate(socks, 0).await;
    let socket = udp_socket(relay).await;
    const PACKETS: usize = 200;
    let send = async {
        for i in 0..PACKETS as u8 {
            socket.send(&socks5_packet(udp, &[i])).await.unwrap();
            sleep(Duration::from_millis(5)).await;
        }
    };
    let mut seen = std::collections::HashSet::new();
    let receive = async {
        let mut buf = [0; 100];
        while let Ok(len) = timeout(Duration::from_secs(3), socket.recv(&mut buf)).await {
            let packet = &buf[..len.unwrap()];
            assert!(packet == socks5_packet(udp, &packet[packet.len() - 1..]));
            assert!(seen.insert(packet.to_vec()), "nothing arrives twice");
        }
    };
    tokio::join!(send, receive);
    // One in twenty is lost each way, on one of the two paths.
    let share = seen.len() as f64 / PACKETS as f64;
    assert!(share > 0.78, "{share}");
}
