//! A long upload can occupy the entire stream window. Keep unsent bytes
//! in bounded chunks so appending or releasing a prefix never relocates
//! several megabytes of unrelated data.
use super::VecDeque;

const CHUNK: usize = 32 << 10;

#[derive(Default)]
pub(super) struct Bytes {
    chunks: VecDeque<Vec<u8>>,
    head: usize,
    len: usize,
}

impl Bytes {
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn append(&mut self, mut bytes: &[u8]) {
        self.len += bytes.len();
        if let Some(tail) = self.chunks.back_mut() {
            let n = (CHUNK - tail.len()).min(bytes.len());
            tail.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
        }
        for part in bytes.chunks(CHUNK) {
            self.chunks.push_back(part.to_vec());
        }
    }
    pub fn take(&mut self, packet: &mut Vec<u8>, mut count: usize) {
        debug_assert!(count <= self.len);
        self.len -= count;
        while count > 0 {
            let front = &self.chunks[0][self.head..];
            let n = front.len().min(count);
            packet.extend_from_slice(&front[..n]);
            if n == front.len() {
                self.chunks.pop_front();
                self.head = 0;
            } else {
                self.head += n;
            }
            count -= n;
        }
    }
}

#[test]
fn fragmented_writes_and_reads_preserve_order_across_chunks() {
    let bytes: Vec<_> = (0..CHUNK * 9).map(|n| (n % 251) as u8).collect();
    let mut q = Bytes::default();
    let mut written = 0;
    let mut out = Vec::new();
    for (i, part) in bytes.chunks(1171).enumerate() {
        q.append(part);
        written += part.len();
        q.take(&mut out, q.len().min((i * 43) % 1800));
        assert_eq!(q.len(), written - out.len());
        assert!(q.chunks.iter().all(|c| c.len() <= CHUNK));
    }
    q.take(&mut out, q.len());
    assert!(q.chunks.is_empty());
    assert_eq!(out, bytes);
    q.append(&bytes);
    out.clear();
    q.take(&mut out, CHUNK - 1);
    q.take(&mut out, CHUNK + 2);
    q.take(&mut out, q.len());
    assert_eq!(out, bytes);
}
