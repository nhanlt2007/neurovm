//! Private Unix socket pairs for a latency-sensitive child.
//! Each direction has a dedicated reader. A short bounded poll can avoid
//! descheduling it during a burst. Idle readers sleep in a blocking read.
use std::{
    io::{self, Read},
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

/// A dedicated private socket reader that blocks after a bounded polling window.
pub struct BurstReader {
    stream: UnixStream,
    budget: Duration,
    polling: bool,
    backoff: Backoff,
}
// A slow peer should not keep both sides active for a full window on
// every request. State is per reader and never changes the wire protocol.
#[derive(Default)]
struct Backoff {
    missed: bool,
    blocking_left: u8,
    sleep_left: Duration,
}

impl Backoff {
    fn window(&self, budget: Duration) -> Duration {
        if self.missed { budget / 2 } else { budget }
    }
    fn exhausted(&mut self) {
        if self.missed {
            self.blocking_left = 8;
            self.sleep_left = Duration::from_micros(96);
        }
        self.missed = true;
    }
    fn after_blocking(&mut self, elapsed: Duration) -> bool {
        if elapsed >= Duration::from_micros(500) {
            *self = Self::default();
            return false;
        }
        if self.blocking_left != 0 {
            self.blocking_left -= 1;
            // Cap accumulated blocking time too. A single slow handoff
            // must not force seven more context switches on a busy peer.
            self.sleep_left = self.sleep_left.saturating_sub(elapsed);
            if self.blocking_left == 0 || self.sleep_left.is_zero() {
                self.blocking_left = 0;
                self.missed = false;
                return true;
            }
            return false;
        }
        true
    }
}

impl BurstReader {
    pub fn new(stream: UnixStream, budget: Duration) -> io::Result<Self> {
        if !stream.peer_addr()?.is_unnamed() || !stream.local_addr()?.is_unnamed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected private socket pair",
            ));
        }
        stream.set_nonblocking(false)?;
        Ok(Self {
            stream,
            budget: budget.min(Duration::from_micros(112)),
            polling: false,
            backoff: Backoff::default(),
        })
    }

    // Start asleep. Sparse senders never arm a spin window. A quick
    // blocking read identifies a burst without timing the ready path.
    fn blocking_read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.polling {
            self.stream.set_nonblocking(false)?;
            self.polling = false;
        }
        if self.budget.is_zero() {
            return self.stream.read(buf);
        }
        let start = Instant::now();
        let count = self.stream.read(buf)?;
        if count != 0 && self.backoff.after_blocking(start.elapsed()) {
            self.stream.set_nonblocking(true)?;
            self.polling = true;
        }
        Ok(count)
    }
}
impl Read for BurstReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if !self.polling {
            return self.blocking_read(buf);
        }
        // Drain ready data with one read. Only start a timer on contention.
        match self.stream.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            other => {
                self.backoff.missed = false;
                return other;
            }
        }
        let window = self.backoff.window(self.budget);
        let started = Instant::now();
        // Keep the gap short on x86. Long PAUSE trains can delay a ready
        // socket and the next deadline check, especially on virtual CPUs.
        // Space out ARM reads during longer waits to avoid competing
        // with the writer for the socket. Keep the wall-clock cap.
        // A single miss may be a compilation. Only consecutive misses
        // trigger the blocking period.
        for attempt in 0..144 {
            #[cfg(target_arch = "x86_64")]
            let hints = if attempt < 4 { 2 } else { 4 };
            #[cfg(not(target_arch = "x86_64"))]
            let hints = match attempt {
                0..=3 => 4,
                4..=11 => 12,
                12..=23 => 24,
                _ => 40,
            };
            for _ in 0..hints {
                std::hint::spin_loop();
            }
            match self.stream.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                other => {
                    self.backoff.missed = false;
                    return other;
                }
            }
            if started.elapsed() >= window {
                break;
            }
        }
        self.backoff.exhausted();
        self.blocking_read(buf)
    }
}

/// Spawn a private IPC child with dedicated Unix socket pairs. Pass a command
/// already configured with the trusted executable, `ipc` and host policy args.
/// Close the returned writer at EOF, then reap the child with `wait`.
pub fn spawn_pair(
    mut command: std::process::Command,
) -> io::Result<(std::process::Child, UnixStream, BurstReader)> {
    use std::{os::fd::OwnedFd, process::Stdio};
    let (tx, child_rx) = UnixStream::pair()?;
    let (child_tx, rx) = UnixStream::pair()?;
    // A response may include native compilation. Let a busy client wait
    // longer than the worker, which only waits for the next request.
    let reader = BurstReader::new(rx, Duration::from_micros(112))?;
    let child = command
        .arg("--socket-pair")
        .stdin(Stdio::from(OwnedFd::from(child_rx)))
        .stdout(Stdio::from(OwnedFd::from(child_tx)))
        .spawn()?;
    // Drop the Command with its copies of both child endpoints before I/O.
    Ok((child, tx, reader))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn exhausted_windows_bound_polling_and_recover() {
        let mut state = Backoff::default();
        let full = Duration::from_micros(112);
        let quick = Duration::from_micros(10);
        assert_eq!(state.window(full), full);
        state.exhausted();
        assert!(state.after_blocking(quick));
        assert_eq!(state.window(full), full / 2);
        state.exhausted();
        for _ in 0..7 {
            assert!(!state.after_blocking(quick));
        }
        assert!(state.after_blocking(quick));
        assert_eq!(state.window(full), full);
        state.exhausted();
        assert!(!state.after_blocking(Duration::from_micros(500)));
        assert_eq!(state.window(full), full);
    }
    #[test]
    fn slow_handoffs_shorten_the_blocking_period() {
        let mut state = Backoff::default();
        let full = Duration::from_micros(48);
        for delay in [96, 120, 499] {
            state.exhausted();
            state.exhausted();
            assert!(state.after_blocking(Duration::from_micros(delay)));
            assert_eq!(state.window(full), full);
            assert_eq!(state.blocking_left, 0);
        }
        state.exhausted();
        state.exhausted();
        assert!(!state.after_blocking(Duration::from_micros(95)));
        assert!(state.after_blocking(Duration::from_micros(1)));
        assert_eq!(state.window(full), full);
    }
    #[test]
    fn polling_modes_and_partial_reads() -> io::Result<()> {
        for budget in [Duration::ZERO, Duration::MAX] {
            let (mut tx, rx) = UnixStream::pair()?;
            let mut r = BurstReader::new(rx, budget)?;
            assert!(!r.polling);
            assert!(r.budget <= Duration::from_micros(112));
            assert_eq!(r.read(&mut [])?, 0);
            tx.write_all(b"abcdef")?;
            let mut bytes = [0; 3];
            r.read_exact(&mut bytes)?;
            assert_eq!(&bytes, b"abc");
            if budget.is_zero() {
                assert!(!r.polling);
            }
            r.read_exact(&mut bytes)?;
            assert_eq!(&bytes, b"def");
            drop(tx);
            assert_eq!(r.read(&mut bytes)?, 0);
        }
        Ok(())
    }
    #[test]
    fn delayed_input_and_eof() -> io::Result<()> {
        let (mut tx, rx) = UnixStream::pair()?;
        let mut reader = BurstReader::new(rx, Duration::ZERO)?;
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(3));
            tx.write_all(b"late")
        });
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        writer
            .join()
            .map_err(|_| io::Error::other("writer failed"))??;
        assert_eq!(data, b"late");
        Ok(())
    }
}
