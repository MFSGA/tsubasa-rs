//! One bounded receive queue per UDP flow. The driver can take this lock
//! under the session lock. Readers never acquire the session lock here.
use super::*;

#[derive(Clone, Default)]
pub(super) struct Inbox(Arc<Mutex<Queue>>);

#[derive(Default)]
struct Queue {
    packets: VecDeque<Vec<u8>>,
    reader: Option<Waker>,
    eof: bool,
    error: bool,
}

impl Inbox {
    pub fn push(&self, packet: Vec<u8>) -> Option<Waker> {
        let mut q = self.0.lock().unwrap();
        if q.eof {
            return None;
        }
        if q.packets.len() == 64 {
            q.packets.pop_front();
        }
        q.packets.push_back(packet);
        q.reader.take()
    }

    pub fn finish(&self, error: bool) -> Option<Waker> {
        let mut q = self.0.lock().unwrap();
        q.eof = true;
        if error {
            q.error = true;
            q.packets.clear();
        }
        q.reader.take()
    }

    pub fn poll<T>(
        &self,
        cx: &mut Context<'_>,
        session_closed: &AtomicBool,
        take: impl FnOnce(&mut VecDeque<Vec<u8>>) -> Option<T>,
    ) -> Poll<io::Result<T>> {
        let mut q = self.0.lock().unwrap();
        if session_closed.load(Ordering::Acquire) || q.error {
            return Poll::Ready(Err(closed()));
        }
        if let Some(data) = take(&mut q.packets) {
            return Poll::Ready(Ok(data));
        }
        if q.eof {
            return Poll::Ready(Err(ErrorKind::UnexpectedEof.into()));
        }
        handle::register(&mut q.reader, cx);
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(queue: &Inbox) -> Poll<io::Result<Vec<u8>>> {
        queue.poll(
            &mut Context::from_waker(Waker::noop()),
            &AtomicBool::new(false),
            VecDeque::pop_front,
        )
    }

    #[test]
    fn drop_oldest_and_drain_before_clean_eof() {
        let queue = Inbox::default();
        assert!(next(&queue).is_pending());
        for i in 0..70u8 {
            assert_eq!(queue.push(vec![i]).is_some(), i == 0);
        }
        assert!(queue.finish(false).is_none());
        assert!(queue.push(vec![70]).is_none());
        for i in 6..70u8 {
            assert!(matches!(next(&queue), Poll::Ready(Ok(p)) if p == [i]));
        }
        assert!(
            matches!(next(&queue), Poll::Ready(Err(e)) if e.kind() == ErrorKind::UnexpectedEof)
        );
    }

    #[test]
    fn reset_discards_pending_data_and_wakes_the_reader_once() {
        for buffered in [false, true] {
            let queue = Inbox::default();
            assert!(next(&queue).is_pending());
            if buffered {
                assert!(queue.push(Vec::new()).is_some());
            }
            assert_eq!(queue.finish(true).is_some(), !buffered);
            assert!(queue.finish(false).is_none());
            assert!(queue.push(vec![42]).is_none());
            assert!(
                matches!(next(&queue), Poll::Ready(Err(e)) if e.kind() == ErrorKind::ConnectionReset)
            );
        }
    }

    #[tokio::test]
    async fn close_is_visible_across_flows_before_per_flow_cleanup_completes() {
        let user = User {
            name: "test".into(),
            key: [5; 32].into(),
        };
        let listener = Listener::bind(
            "127.0.0.1:0".parse().unwrap(),
            vec![user],
            Default::default(),
        )
        .unwrap();
        let client = Client::connect(listener.local_addr(), [5; 32].into(), Default::default())
            .await
            .unwrap();
        let mut flows = (0..3)
            .map(|_| client.open_udp("echo.test:53").unwrap())
            .collect::<Vec<_>>();
        for flow in &flows {
            flow.1.push(vec![1]);
        }
        // The current-thread driver cannot reorder entries while this test
        // is synchronous. Hold the middle lock to stop the close halfway.
        let middle = *flows[0].0.peer.lock().flows.keys().nth(1).unwrap();
        let blocked = flows.remove(flows.iter().position(|f| f.0.id == middle).unwrap());
        std::thread::scope(|scope| {
            let guard = blocked.1.0.lock().unwrap();
            scope.spawn(|| client.close());
            let deadline = Instant::now() + Duration::from_secs(2);
            while !client.is_closed() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            for flow in &mut flows {
                let result = flow.poll_recv(&mut Context::from_waker(Waker::noop()));
                assert!(
                    matches!(result, Poll::Ready(Err(e)) if e.kind() == ErrorKind::ConnectionReset)
                );
            }
            drop(guard);
        });
    }
}
