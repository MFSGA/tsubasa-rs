#![cfg(feature = "transport")]
use std::{io::ErrorKind, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use tsubasa_wire_research::transport::*;
use zeroize::Zeroizing;

fn user(name: &str, byte: u8) -> User {
    User {
        name: name.into(),
        key: Zeroizing::new([byte; 32]),
    }
}
fn local() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}
fn server() -> Listener {
    Listener::bind(
        local(),
        vec![user("a", 1), user("b", 2)],
        Default::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn mux_identity_half_close_and_large_credit_window() {
    timeout(Duration::from_secs(60), async {
        let mut listener = server();
        let client = Client::connect(
            listener.local_addr(),
            user("", 2).key,
            ClientConfig {
                paths: 2,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut stream = client.open_tcp("echo.test:80").unwrap();
        let mut fast = client.open_background("[::1]:443").unwrap();
        let size = 9 * 1024 * 1024 + 17;
        let data = (0..size).map(|n| (n % 251) as u8).collect::<Vec<_>>();
        let outgoing = tokio::spawn(async move {
            stream.write_all(&data).await.unwrap();
            stream.shutdown().await.unwrap();
            let mut reply = Vec::new();
            stream.read_to_end(&mut reply).await.unwrap();
            assert_eq!(reply, b"complete");
        });
        fast.write_all(b"short").await.unwrap();
        fast.shutdown().await.unwrap();
        let mut slow = None;
        for _ in 0..2 {
            let msg = listener.accept().await.unwrap();
            assert_eq!(msg.user.as_ref(), "b");
            let Flow::Tcp(mut stream) = msg.flow else {
                panic!()
            };
            match msg.target.as_str() {
                "[::1]:443" => {
                    let mut data = Vec::new();
                    stream.read_to_end(&mut data).await.unwrap();
                    assert_eq!(data, b"short");
                    stream.write_all(b"yes").await.unwrap();
                    stream.shutdown().await.unwrap();
                }
                "echo.test:80" => slow = Some(stream),
                _ => panic!(),
            }
        }
        let mut reply = vec![];
        fast.read_to_end(&mut reply).await.unwrap();
        assert_eq!(reply, b"yes");
        let mut stream = slow.unwrap();
        let mut received = Vec::new();
        stream.read_to_end(&mut received).await.unwrap();
        assert_eq!(received.len(), size);
        assert!(
            received
                .iter()
                .enumerate()
                .all(|(i, &b)| b == (i % 251) as u8)
        );
        stream.write_all(b"complete").await.unwrap();
        stream.shutdown().await.unwrap();
        outgoing.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn datagrams_preserve_flow_boundaries_and_mode() {
    timeout(Duration::from_secs(10), async {
        for mode in [Datagrams::Inline, Datagrams::Packet] {
            let mut listener = server();
            let config = ClientConfig {
                link: Link {
                    datagrams: mode,
                    ..Default::default()
                },
                ..Default::default()
            };
            let client = Client::connect(listener.local_addr(), user("", 1).key, config)
                .await
                .unwrap();
            let mut a = client.open_udp("echo.test:53").unwrap();
            a.send(b"hello").unwrap();
            let msg = listener.accept().await.unwrap();
            assert_eq!(msg.user.as_ref(), "a");
            assert_eq!(msg.target, "echo.test:53");
            let Flow::Udp(mut b) = msg.flow else { panic!() };
            assert_eq!(b.recv().await.unwrap(), b"hello");
            assert!(!b.send_if_fits(&vec![0x40; 4096]).unwrap());
            assert!(!a.send_if_fits(&vec![0; 65508]).unwrap());
            assert!(a.send_if_fits(b"still open").unwrap());
            assert_eq!(b.recv().await.unwrap(), b"still open");
            for n in [0, 1, 256, 1024] {
                b.send(&vec![7; n]).unwrap();
                assert_eq!(a.recv().await.unwrap(), vec![7; n]);
            }
            assert_eq!(a.send_batch_if_fits(&[]).unwrap(), 0);
            let oversized = vec![0x40; 4096];
            let batch: &[&[u8]] = &[b"first", &oversized, b"", b"last"];
            assert_eq!(a.send_batch_if_fits(batch).unwrap(), 3);
            let mut got = vec![];
            for _ in 0..3 {
                got.push(b.recv().await.unwrap());
            }
            got.sort();
            assert_eq!(got, [b"".to_vec(), b"first".to_vec(), b"last".to_vec()]);
            assert_eq!(b.send_batch_if_fits(&[b"one"]).unwrap(), 1);
            assert_eq!(a.recv().await.unwrap(), b"one");
            assert_eq!(a.send_batch_tracked(&[], &mut []).unwrap(), 0);
            let mut short = [true; 3];
            assert_eq!(
                a.send_batch_tracked(batch, &mut short).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            assert_eq!(short, [false; 3]);
            let mut messages = vec![b"keep".to_vec()];
            assert_eq!(b.recv_many(&mut messages, 0).await.unwrap(), 0);
            assert!(
                timeout(Duration::from_millis(10), b.recv_many(&mut messages, 2))
                    .await
                    .is_err()
            );
            assert_eq!(messages, [b"keep".to_vec()]);
            let mut accepted = [true; 4];
            assert_eq!(a.send_batch_tracked(batch, &mut accepted).unwrap(), 3);
            assert_eq!(accepted, [true, false, true, true]);
            while messages.len() < 4 {
                let before = messages.len();
                let n = b.recv_many(&mut messages, 2).await.unwrap();
                assert!((1..=2).contains(&n));
                assert_eq!(messages.len(), before + n);
            }
            assert_eq!(messages.remove(0), b"keep");
            messages.sort();
            assert_eq!(messages, got);
            if mode == Datagrams::Packet {
                // Cross both the 64-packet wire burst and the 64-input
                // send turn. Keep delivered messages within the receiver's
                // 64-entry best-effort queue while this task is sending.
                let mut payloads: Vec<_> = (0..60u8).map(|n| vec![n; 1200]).collect();
                payloads.insert(58, vec![0; 12000]);
                let mut parts: Vec<_> = payloads.iter().map(Vec::as_slice).collect();
                parts.splice(4..4, [oversized.as_slice(); 6]);
                let mut expected = payloads.clone();
                expected.sort();
                for tracked in [false, true] {
                    if tracked {
                        let mut status = vec![false; parts.len()];
                        assert_eq!(
                            b.send_batch_tracked(&parts, &mut status).unwrap(),
                            payloads.len()
                        );
                        for (i, flag) in status.iter().enumerate() {
                            assert_eq!(*flag, !(4..10).contains(&i));
                        }
                    } else {
                        assert_eq!(b.send_batch_if_fits(&parts).unwrap(), payloads.len());
                    }
                    let mut received = Vec::new();
                    for _ in 0..payloads.len() {
                        received.push(a.recv().await.unwrap());
                    }
                    received.sort();

                    assert_eq!(received, expected);
                }
            }
            b.reset();
            assert!(a.recv().await.is_err());
            assert!(a.send_if_fits(b"closed").is_err());
            assert!(a.send_batch_if_fits(&[b"closed", b"again"]).is_err());
            let mut status = [true; 2];
            assert!(
                a.send_batch_tracked(&[b"closed", b"again"], &mut status)
                    .is_err()
            );
            assert_eq!(status, [false, false]);
            assert!(a.recv_many(&mut messages, 1).await.is_err());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reject_and_shutdown_wake_readers() {
    timeout(Duration::from_secs(10), async {
        let mut listener = server();
        let cfg = ClientConfig {
            link: Link {
                datagrams: Datagrams::Disabled,
                ..Default::default()
            },
            ..Default::default()
        };
        let client = Client::connect(listener.local_addr(), user("", 1).key, cfg)
            .await
            .unwrap();
        assert!(client.open_udp("test:9").is_err());
        for invalid in [
            "last/echo:7",
            "udp:echo:80",
            ":7",
            "[bad]:443",
            "host:0",
            "host:65536",
            "test\0host:7",
            "host:80/path",
        ] {
            assert!(client.open_tcp(invalid).is_err());
        }
        let mut a = client.open_tcp("rejected:9").unwrap();
        let Flow::Tcp(b) = listener.accept().await.unwrap().flow else {
            panic!()
        };
        b.reset();
        assert_eq!(
            a.read_u8().await.unwrap_err().kind(),
            ErrorKind::ConnectionReset
        );
        let _c = client.open_tcp("wait:80").unwrap();
        let Flow::Tcp(mut d) = listener.accept().await.unwrap().flow else {
            panic!()
        };
        drop(listener);
        assert!(d.read_u8().await.is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn config_rejects_duplicate_users_and_invalid_paths() {
    for users in [
        vec![],
        vec![user("a", 1), user("a", 2)],
        vec![user("a", 1), user("b", 1)],
    ] {
        assert!(Listener::bind(local(), users, ServerConfig::default()).is_err());
    }
    let server = server();
    for paths in [0, 17] {
        assert!(
            Client::connect(
                server.local_addr(),
                user("", 1).key,
                ClientConfig {
                    paths,
                    ..Default::default()
                }
            )
            .await
            .is_err()
        );
    }
}

#[tokio::test]
async fn wrong_key_never_exposes_a_target_and_listener_remains_usable() {
    let mut listener = server();
    let addr = listener.local_addr();
    let wrong = tokio::spawn(Client::connect(
        addr,
        user("", 8).key,
        ClientConfig::default(),
    ));
    assert!(
        timeout(Duration::from_millis(200), listener.accept())
            .await
            .is_err()
    );
    let good = Client::connect(addr, user("", 2).key, ClientConfig::default())
        .await
        .unwrap();
    let _stream = good.open_tcp("echo.test:7").unwrap();
    let msg = timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(msg.user.as_ref(), "b");
    assert!(wrong.await.unwrap().is_err());
}

#[tokio::test]
async fn a_closed_flow_releases_its_stream_slot() {
    timeout(Duration::from_secs(30), async {
        let mut listener = server();
        let client = Client::connect(listener.local_addr(), user("", 1).key, Default::default())
            .await
            .unwrap();
        for i in 0..272 {
            let mut a = client.open_tcp("echo.test:7").unwrap();
            a.write_u16(i).await.unwrap();
            a.shutdown().await.unwrap();
            let Flow::Tcp(mut b) = listener.accept().await.unwrap().flow else {
                panic!()
            };
            assert_eq!(b.read_u16().await.unwrap(), i);
            let mut buf = [0; 1];
            assert_eq!(b.read(&mut buf).await.unwrap(), 0);
            b.shutdown().await.unwrap();
            assert_eq!(a.read(&mut buf).await.unwrap(), 0);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn listener_releases_port_even_with_application_handles() {
    timeout(Duration::from_secs(3), async {
        let mut listener = server();
        let addr = listener.local_addr();
        let c = Client::connect(addr, user("", 2).key, ClientConfig::default())
            .await
            .unwrap();
        let _a = c.open_tcp("echo.test:7").unwrap();
        let Flow::Tcp(mut stream) = listener.accept().await.unwrap().flow else {
            panic!()
        };
        drop(listener);
        assert!(stream.read_u8().await.is_err());
        let _replacement = std::net::UdpSocket::bind(addr).unwrap();
        drop(stream);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn closing_a_client_notifies_the_peer_without_waiting_for_idle() {
    timeout(Duration::from_secs(3), async {
        let mut listener = server();
        let client = Client::connect(listener.local_addr(), user("", 1).key, Default::default())
            .await
            .unwrap();
        let _stream = client.open_tcp("echo.test:7").unwrap();
        let Flow::Tcp(mut stream) = listener.accept().await.unwrap().flow else {
            panic!()
        };
        client.close();
        assert!(stream.read_u8().await.is_err());
        assert!(client.open_tcp("other:80").is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_managed_driver_releases_the_port_when_dropped() {
    timeout(Duration::from_secs(5), async {
        let socket = std::net::UdpSocket::bind(local()).unwrap();
        let addr = socket.local_addr().unwrap();
        let (mut incoming, driver) =
            Listener::prepare(socket, vec![user("a", 1)], Default::default()).unwrap();
        let client = tokio::spawn(Client::connect(addr, user("", 1).key, Default::default()));
        let (client, mut stream) = {
            tokio::pin!(driver);
            let client = tokio::select! {
                result = &mut driver => panic!("driver stopped: {result:?}"),
                client = client => client.unwrap().unwrap(),
            };
            let outgoing = client.open_tcp("example.test:7").unwrap();
            let flow = tokio::select! {
                result = &mut driver => panic!("driver stopped: {result:?}"),
                message = incoming.recv() => message.unwrap().flow,
            };
            let Flow::Tcp(stream) = flow else { panic!() };
            ((client, outgoing), stream)
        };
        // No intervening await: neither the queue nor app handles own a socket.
        let socket = std::net::UdpSocket::bind(addr).unwrap();
        assert!(stream.read_u8().await.is_err());
        assert!(incoming.recv().await.is_none());
        drop(client);
        let (queue, driver) =
            Listener::prepare(socket, vec![user("a", 1)], Default::default()).unwrap();
        drop(queue);
        driver.await.unwrap();
        std::net::UdpSocket::bind(addr).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn udp_reads_wake_on_reset_and_abort_immediately_on_client_close() {
    timeout(Duration::from_secs(6), async {
        let mut listener = server();
        let client = Client::connect(listener.local_addr(), user("", 1).key, Default::default())
            .await
            .unwrap();
        let mut a = client.open_udp("echo.test:53").unwrap();
        a.send(b"start").unwrap();
        let Flow::Udp(mut b) = listener.accept().await.unwrap().flow else {
            panic!()
        };
        assert_eq!(b.recv().await.unwrap(), b"start");
        let (result, ()) = tokio::join!(biased; a.recv(), async { b.reset(); });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::ConnectionReset);
        assert_eq!(
            b.recv().await.unwrap_err().kind(),
            ErrorKind::ConnectionReset
        );

        let mut pending = client.open_udp("echo.test:54").unwrap();
        let mut other = client.open_udp("echo.test:55").unwrap();
        let (result, ()) = tokio::join!(biased; pending.recv(), async { client.close(); });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::ConnectionReset);
        assert_eq!(
            other.recv().await.unwrap_err().kind(),
            ErrorKind::ConnectionReset
        );
        assert_eq!(
            pending.send(b"closed").unwrap_err().kind(),
            ErrorKind::ConnectionReset
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn udp_bursts_do_not_starve_a_blocked_stream_writer() {
    timeout(Duration::from_secs(20), async {
        let mut listener = server();
        let client = Client::connect(listener.local_addr(), user("", 1).key, Default::default())
            .await
            .unwrap();
        let mut udp = client.open_udp("echo.test:53").unwrap();
        udp.send(b"start").unwrap();
        let Flow::Udp(mut receiver) = listener.accept().await.unwrap().flow else {
            panic!()
        };
        assert_eq!(receiver.recv().await.unwrap(), b"start");
        let mut writer = client.open_tcp("echo.test:443").unwrap();
        let Flow::Tcp(mut reader) = listener.accept().await.unwrap().flow else {
            panic!()
        };
        let payload = vec![0x37; 2 * 1024 * 1024];
        tokio::join!(
            async {
                writer.write_all(&payload).await.unwrap();
                writer.flush().await.unwrap();
                writer.shutdown().await.unwrap();
            },
            async {
                let mut output = Vec::new();
                reader.read_to_end(&mut output).await.unwrap();
                assert_eq!(output, payload);
            },
            async {
                for i in 0u8..32 {
                    let message = [i; 256];
                    let mut accepted = [false; 2];
                    assert_eq!(
                        udp.send_batch_tracked(&[&message, b""], &mut accepted)
                            .unwrap(),
                        2
                    );
                    assert_eq!(accepted, [true; 2]);
                    assert_eq!(receiver.recv().await.unwrap(), message);
                    assert_eq!(receiver.recv().await.unwrap(), b"");
                    receiver.send(&[i]).unwrap();
                    assert_eq!(udp.recv().await.unwrap(), [i]);
                }
            }
        );
    })
    .await
    .unwrap();
}
