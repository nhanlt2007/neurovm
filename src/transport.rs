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
        })
    }

    // Start asleep. Sparse senders never arm a spin window. A quick
    // blocking read identifies a burst without timing the ready path.
    fn blocking_read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.polling {
            self.stream.set_nonblocking(false)?;
            self.polling = false;
        }
        let start = Instant::now();
        let count = self.stream.read(buf)?;
        if count != 0 && !self.budget.is_zero() && start.elapsed() < Duration::from_micros(500) {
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
            other => return other,
        }
        let started = Instant::now();
        // On Intel, avoid consulting the host clock inside every PAUSE
        // sequence. Check the deadline after each unsuccessful read.
        #[cfg(not(target_arch = "x86_64"))]
        let mut gap_ns = 100;
        for _ in 0..144 {
            #[cfg(target_arch = "x86_64")]
            for _ in 0..4 {
                std::hint::spin_loop();
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                let last = Instant::now();
                for _ in 0..16 {
                    std::hint::spin_loop();
                    if last.elapsed().as_nanos() >= gap_ns {
                        break;
                    }
                }
                gap_ns = (gap_ns + 125).min(1400);
            }
            match self.stream.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                other => return other,
            }
            if started.elapsed() >= self.budget {
                break;
            }
        }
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
