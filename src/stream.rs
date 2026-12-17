//! Live text streaming: groups the text a run writes into ~100 ms chunks, each
//! with its byte position, for `/events?task=` (tasks) and MCP progress (ask).

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// How long text is gathered before it is sent.
pub const BATCH: Duration = Duration::from_millis(100);

/// A run of text and where it sits: bytes `offset..next` of the stream
/// (for a task, of its `output.log`, so `task_log since=next` continues it).
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub offset: u64,
    pub next: u64,
    pub text: String,
}

/// Sending side: push text with its start position. Dropping every clone
/// sends what is left and ends the batcher.
#[derive(Clone)]
pub struct Batcher {
    tx: mpsc::UnboundedSender<(u64, String)>,
}

impl Batcher {
    pub fn push(&self, offset: u64, text: &str) {
        if !text.is_empty() {
            let _ = self.tx.send((offset, text.to_string()));
        }
    }
}

/// Start a batcher; `send` gets each chunk in order. Pieces that don't follow
/// on from the previous one (another writer in between) start a new chunk.
pub fn batcher<F, Fut>(mut send: F) -> (Batcher, JoinHandle<()>)
where
    F: FnMut(Chunk) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<(u64, String)>();
    let handle = tokio::spawn(async move {
        while let Some((offset, text)) = rx.recv().await {
            let mut cur = Chunk { offset, next: offset + text.len() as u64, text };
            let until = tokio::time::Instant::now() + BATCH;
            let mut closed = false;
            loop {
                tokio::select! {
                    m = rx.recv() => match m {
                        Some((off, t)) if off == cur.next => {
                            cur.next += t.len() as u64;
                            cur.text.push_str(&t);
                        }
                        Some((off, t)) => {
                            let next = Chunk { offset: off, next: off + t.len() as u64, text: t };
                            send(std::mem::replace(&mut cur, next)).await;
                        }
                        None => { closed = true; break; }
                    },
                    _ = tokio::time::sleep_until(until) => break,
                }
            }
            send(cur).await;
            if closed {
                break;
            }
        }
    });
    (Batcher { tx }, handle)
}

/// A batcher for a stream with no file behind it (ask): positions count the
/// bytes sent so far.
pub struct Counter {
    pos: Mutex<u64>,
    b: Batcher,
}

impl Counter {
    pub fn new(b: Batcher) -> Arc<Self> {
        Arc::new(Counter { pos: Mutex::new(0), b })
    }
    /// Bytes of text pushed so far.
    pub fn pos(&self) -> u64 {
        *self.pos.lock().unwrap()
    }
    pub fn push(&self, text: &str) {
        let mut pos = self.pos.lock().unwrap();
        self.b.push(*pos, text);
        *pos += text.len() as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn groups_contiguous_text_and_splits_gaps() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let (b, h) = batcher(move |c| {
            let g = g.clone();
            async move { g.lock().unwrap().push(c) }
        });
        b.push(0, "Hel");
        b.push(3, "lo");
        b.push(10, "[gap]");
        tokio::time::sleep(BATCH * 3).await;
        b.push(15, " later");
        drop(b);
        h.await.unwrap();
        let got = got.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                Chunk { offset: 0, next: 5, text: "Hello".into() },
                Chunk { offset: 10, next: 15, text: "[gap]".into() },
                Chunk { offset: 15, next: 21, text: " later".into() },
            ]
        );
    }
}
