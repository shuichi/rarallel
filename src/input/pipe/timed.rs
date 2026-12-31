//! Standard input is not generally cancellable. A dedicated blocking reader
//! and one bounded channel let the splitter release a partial block on time
//! even when an upstream pipe remains open without producing more bytes.
use super::READ_SIZE;
use bytes::Bytes;
use std::{
    io::{self, Read},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

pub(super) struct TimedInput {
    rx: Receiver<io::Result<Bytes>>,
    pending: Bytes,
    period: Duration,
    start: Option<Instant>,
}

impl TimedInput {
    pub(super) fn new(mut input: impl Read + Send + 'static, period: Duration) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("pipe-reader".into())
            .spawn(move || {
                loop {
                    let mut buf = vec![0; READ_SIZE];
                    let message = match input.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.truncate(n);
                            Ok(Bytes::from(buf))
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            break;
                        }
                    };
                    if tx.send(message).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            rx,
            pending: Bytes::new(),
            period,
            start: None,
        })
    }
}

impl Read for TimedInput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let elapsed = self.start.get_or_insert_with(Instant::now).elapsed();
        if self.pending.is_empty() {
            match self.rx.recv_timeout(self.period.saturating_sub(elapsed)) {
                Ok(message) => self.pending = message?,
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
                Err(RecvTimeoutError::Timeout) => {
                    self.start = None;
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending.split_to(n));
        if n == buf.len() {
            self.start = None;
        }
        Ok(n)
    }
}
