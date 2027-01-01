use super::*;
use std::cell::Cell;
use tokio::time::timeout;

async fn flows(mode: Datagrams) -> (Listener, Client, Vec<(Datagram, Datagram)>) {
    let key = Zeroizing::new([11; 32]);
    let mut listener = Listener::bind(
        "127.0.0.1:0".parse().unwrap(),
        vec![User {
            name: "one".into(),
            key: key.clone(),
        }],
        ServerConfig::default(),
    )
    .unwrap();
    let client = Client::connect(
        listener.local_addr(),
        key,
        ClientConfig {
            link: Link {
                datagrams: mode,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut flows = Vec::new();
    for id in 0..LIMIT {
        let tx = client.open_udp("peer.test:53").unwrap();
        tx.send(&[id as u8]).unwrap();
        let Flow::Udp(mut rx) = listener.accept().await.unwrap().flow else {
            panic!()
        };
        assert_eq!(rx.recv().await.unwrap(), [id as u8]);
        flows.push((tx, rx));
    }
    (listener, client, flows)
}

#[cfg(target_os = "linux")]
fn start(f: Pin<&mut impl Future>) {
    assert!(f.poll(&mut Context::from_waker(Waker::noop())).is_pending());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_full_group_preserves_flow_ids_and_accounts_even_if_senders_are_cancelled() {
    timeout(Duration::from_secs(8), async {
        let (_listener, _client, mut flows) = flows(Datagrams::Packet).await;
        let peer = flows[0].1.0.peer.clone();
        let payloads: Vec<_> = (0..LIMIT).map(|id| vec![id as u8; 1200]).collect();
        let calls = Cell::new(0);
        let mut pending: Vec<_> = flows
            .iter_mut()
            .zip(&payloads)
            .map(|((_, flow), data)| {
                Box::pin(flow.send_coalesced_if_fits(data, || {
                    assert!(peer.replies.jobs.try_lock().is_ok());
                    calls.set(calls.get() + 1);
                }))
            })
            .collect();
        for write in &mut pending[..LIMIT - 1] {
            start(write.as_mut());
        }
        assert_eq!(peer.replies.jobs.lock().unwrap().len(), LIMIT - 1);
        assert_eq!(calls.get(), 0);
        assert!(pending.pop().unwrap().await.unwrap());
        assert_eq!(calls.get(), 1);
        assert!(peer.replies.jobs.lock().unwrap().is_empty());
        drop(pending);
        assert_eq!(calls.get(), LIMIT);
        for ((rx, _), expected) in flows.iter_mut().zip(payloads) {
            assert_eq!(rx.recv().await.unwrap(), expected);
        }
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelling_before_the_flush_removes_only_that_reply() {
    timeout(Duration::from_secs(8), async {
        let (_listener, _client, mut flows) = flows(Datagrams::Packet).await;
        let [(rx, first), (other, second), ..] = &mut flows[..] else {
            panic!()
        };
        let peer = first.0.peer.clone();
        let mut cancel = Box::pin(
            first.send_coalesced_if_fits(b"cancelled", || panic!("cancelled reply was charged")),
        );
        start(cancel.as_mut());
        let calls = Cell::new(0);
        let mut kept =
            Box::pin(second.send_coalesced_if_fits(b"kept", || calls.set(calls.get() + 1)));
        start(kept.as_mut());
        drop(cancel);
        assert_eq!(peer.replies.jobs.lock().unwrap().len(), 1);
        assert!(kept.await.unwrap());
        assert_eq!(calls.get(), 1);
        assert!(
            first
                .send_coalesced_if_fits(&[], || calls.set(calls.get() + 1))
                .await
                .unwrap()
        );
        assert_eq!(calls.get(), 2);
        assert_eq!(other.recv().await.unwrap(), b"kept");
        assert!(rx.recv().await.unwrap().is_empty());
        assert!(peer.replies.jobs.lock().unwrap().is_empty());
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn queued_buffers_move_and_return_on_completion_and_cancellation() {
    timeout(Duration::from_secs(8), async {
        let (_listener, _client, mut flows) = flows(Datagrams::Packet).await;
        let [(rx, first), (other, second), ..] = &mut flows[..] else {
            panic!()
        };
        let peer = first.0.peer.clone();
        let mut buf = Vec::with_capacity(96 * 1024);
        let original = (buf.as_ptr(), buf.capacity());
        let mut job = None;
        let calls = Cell::new(0);
        for n in 0..3 {
            buf.clear();
            buf.resize(n * 600, n as u8);
            let mut send = Box::pin(first.send_coalesced_buffer_if_fits(&mut buf, || {
                drop(peer.lock());
                assert!(peer.replies.jobs.try_lock().is_ok());
                calls.set(calls.get() + 1);
            }));
            start(send.as_mut());
            {
                let jobs = peer.replies.jobs.lock().unwrap();
                let queued = &jobs[0];
                assert_eq!(queued.bytes.as_ptr(), original.0);
                assert_eq!(Arc::as_ptr(queued), *job.get_or_insert(Arc::as_ptr(queued)));
            }
            match n {
                0 => assert!(send.await.unwrap()),
                1 => drop(send),
                _ => {
                    let other_send = second.send_coalesced_if_fits(b"other", || {});
                    assert!(other_send.await.unwrap());
                    drop(send);
                    assert_eq!(other.recv().await.unwrap(), b"other");
                }
            }
            assert!(peer.replies.jobs.lock().unwrap().is_empty());
            assert_eq!((buf.as_ptr(), buf.capacity()), original);
            assert_eq!(buf, vec![n as u8; n * 600]);
            if n != 1 {
                assert_eq!(rx.recv().await.unwrap(), buf);
            }
            // Reuse the same slot for a borrowed slice between buffer loans.
            assert!(first.send_coalesced_if_fits(b"new", || {}).await.unwrap());
            assert_eq!(rx.recv().await.unwrap(), b"new");
        }
        assert_eq!(calls.get(), 2);
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_reset_while_queued_does_not_fail_other_flows() {
    timeout(Duration::from_secs(8), async {
        let (_listener, _client, mut flows) = flows(Datagrams::Packet).await;
        let [(_, first), (other, second), ..] = &mut flows[..] else {
            panic!()
        };
        let peer = first.0.peer.clone();
        let id = first.0.id;
        let mut buf = b"reset".to_vec();
        let original = buf.as_ptr();
        let mut a = Box::pin(
            first.send_coalesced_buffer_if_fits(&mut buf, || panic!("reset reply charged")),
        );
        start(a.as_mut());
        let accepted = Cell::new(false);
        let mut b = Box::pin(second.send_coalesced_if_fits(b"other", || accepted.set(true)));
        start(b.as_mut());
        peer.lock().reset(id);
        assert_eq!(a.await.unwrap_err().kind(), ErrorKind::ConnectionReset);
        assert_eq!(buf.as_ptr(), original);
        assert_eq!(buf, b"reset");
        assert!(b.await.unwrap());
        assert!(accepted.get());
        assert_eq!(other.recv().await.unwrap(), b"other");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn inline_and_large_replies_preserve_direct_send_semantics() {
    timeout(Duration::from_secs(8), async {
        for mode in [Datagrams::Inline, Datagrams::Packet] {
            let (_listener, _client, mut flows) = flows(mode).await;
            let (client, server) = &mut flows[0];
            let calls = Cell::new(0);
            let mut buf = vec![0x40; 4096];
            let original = buf.as_ptr();
            assert!(
                !server
                    .send_coalesced_buffer_if_fits(&mut buf, || panic!("charged oversize"))
                    .await
                    .unwrap()
            );
            assert_eq!(buf.as_ptr(), original);
            assert_eq!(buf, vec![0x40; 4096]);
            assert!(
                server
                    .send_coalesced_if_fits(b"ok", || calls.set(calls.get() + 1))
                    .await
                    .unwrap()
            );
            assert_eq!(calls.get(), 1);
            assert_eq!(client.recv().await.unwrap(), b"ok");
            assert!(server.0.peer.replies.jobs.lock().unwrap().is_empty());
        }
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancellation_on_another_thread_matches_what_reached_the_socket() {
    use std::sync::{Barrier, atomic::AtomicUsize};

    timeout(Duration::from_secs(10), async {
        let (_listener, _client, mut flows) = flows(Datagrams::Packet).await;
        let [(rx, first), (other, second), ..] = &mut flows[..] else {
            panic!()
        };
        for n in 0..16u8 {
            let charged = AtomicUsize::new(0);
            let mut data = vec![n];
            let original = data.as_ptr();
            let mut a = Box::pin(first.send_coalesced_buffer_if_fits(&mut data, || {
                charged.fetch_add(1, Ordering::Relaxed);
            }));
            let mut b = Box::pin(second.send_coalesced_if_fits(b"other", || {}));
            start(a.as_mut());
            start(b.as_mut());
            let barrier = Barrier::new(2);
            std::thread::scope(|s| {
                let stop = &barrier;
                s.spawn(move || {
                    stop.wait();
                    drop(a);
                });
                barrier.wait();
                let result = b.as_mut().poll(&mut Context::from_waker(Waker::noop()));
                assert!(matches!(result, Poll::Ready(Ok(true))));
            });
            assert_eq!(data.as_ptr(), original);
            assert_eq!(data, [n]);
            assert_eq!(other.recv().await.unwrap(), b"other");
            first.send(b"end").unwrap();
            let arrived = rx.recv().await.unwrap();
            if arrived == data {
                assert_eq!(charged.load(Ordering::Relaxed), 1);
                assert_eq!(rx.recv().await.unwrap(), b"end");
            } else {
                assert_eq!(charged.load(Ordering::Relaxed), 0);
                assert_eq!(arrived, b"end");
            }
        }
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn only_empty_allocations_survive_a_reply_turn() {
    timeout(Duration::from_secs(8), async {
        let (_listener, _client, mut a) = flows(Datagrams::Packet).await;
        let (_other_listener, _other_client, mut b) = flows(Datagrams::Packet).await;
        let (remote, local) = &mut a[0];
        let mut first = vec![17; 1200];
        local
            .send_coalesced_buffer_if_fits(&mut first, || {})
            .await
            .unwrap();
        assert_eq!(remote.recv().await.unwrap(), first);
        let allocation = JOBS.with(|slot| {
            let jobs = slot.take();
            assert!(jobs.is_empty() && jobs.capacity() > 0);
            let ptr = jobs.as_ptr() as usize;
            slot.set(jobs);
            ptr
        });
        let (other_remote, other_local) = &mut b[0];
        other_local
            .send_coalesced_if_fits(b"short", || {})
            .await
            .unwrap();
        assert_eq!(other_remote.recv().await.unwrap(), b"short");
        {
            let jobs = other_local.0.peer.replies.jobs.lock().unwrap();
            assert!(jobs.is_empty());
            assert_eq!(jobs.as_ptr() as usize, allocation);
        }
        JOBS.with(|slot| assert!(slot.take().is_empty()));
        local.send_coalesced_if_fits(&[], || {}).await.unwrap();
        assert!(remote.recv().await.unwrap().is_empty());
    })
    .await
    .unwrap();
}
