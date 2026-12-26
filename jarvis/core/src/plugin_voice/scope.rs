//! One consumer. Freeze the length of the cancelled prefix, never drain a
//! newer generation that arrived before the engine noticed the interruption.
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};

#[derive(Default)]
pub(super) struct Output {
    pub tx: Option<SyncSender<Vec<i16>>>,
    pub queued: usize,
    current: u64,
    cancelled: bool,
    prefix: Option<usize>,
    legacy: bool,
}

impl Output {
    pub fn new(tx: SyncSender<Vec<i16>>) -> Self {
        Self {
            tx: Some(tx),
            ..Self::default()
        }
    }

    pub fn admit(&mut self, seq: Option<u64>) -> bool {
        let Some(n) = seq else {
            // Never mix unaddressed and addressed PCM on the same queue.
            if self.current != 0 {
                return false;
            }
            self.legacy = true;
            return true;
        };
        if self.legacy || n == 0 || n < self.current {
            return false;
        }
        if n > self.current {
            self.current = n;
            self.cancelled = false;
        }
        !self.cancelled
    }

    pub fn labelled(&self) -> bool {
        self.current != 0
    }

    pub fn addressed(&self) -> bool {
        self.current != 0 && !self.cancelled
    }

    pub fn cancel_current(&mut self) -> bool {
        self.cancel(self.current);
        self.current != 0
    }

    pub fn cancel(&mut self, seq: u64) {
        if seq != 0 && seq == self.current && !self.cancelled {
            self.cancelled = true;
            self.prefix = Some(self.queued);
        }
    }

    pub fn consume(
        &mut self,
        out: &Receiver<Vec<i16>>,
        frame: &mut Result<Vec<i16>, RecvTimeoutError>,
    ) -> bool {
        let prefix = self.prefix.take();
        if frame.is_ok() && !self.legacy {
            self.queued = self.queued.saturating_sub(1);
        }
        let Some(mut count) = prefix else {
            return false;
        };
        if count > 0 && frame.is_ok() {
            *frame = Err(RecvTimeoutError::Timeout);
            count -= 1;
        }
        for _ in 0..count {
            if out.try_recv().is_err() {
                break;
            }
            self.queued -= 1;
        }
        true
    }
}

#[test]
fn cancel_only_the_queued_prefix_even_if_the_consumer_is_late() {
    use std::sync::mpsc::sync_channel;
    let (tx, rx) = sync_channel(4);
    let mut s = Output::new(tx);
    let send = |s: &mut Output, seq| {
        assert!(s.admit(Some(seq)));
        s.tx.as_ref().unwrap().try_send(vec![seq as i16]).unwrap();
        s.queued += 1;
    };
    send(&mut s, 1);
    send(&mut s, 1);
    let mut frame = Ok(rx.try_recv().unwrap());
    s.cancel(1);
    assert!(!s.admit(Some(1)));
    send(&mut s, 2);
    s.cancel(1);
    assert!(s.consume(&rx, &mut frame));
    assert!(frame.is_err());
    let mut next = Ok(rx.try_recv().unwrap());
    assert!(!s.consume(&rx, &mut next));
    assert_eq!(next.unwrap(), [2]);
    // The generator and receiver have finished. The player still has a tail.
    s.cancel(2);
    send(&mut s, 3);
    let mut fresh = Ok(rx.try_recv().unwrap());
    assert!(s.consume(&rx, &mut fresh));
    assert_eq!(fresh.unwrap(), [3]);
    s.cancel(2);
    assert!(!s.consume(&rx, &mut Err(RecvTimeoutError::Timeout)));
    assert!(!s.admit(Some(2)));
}
