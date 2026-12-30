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
}
impl BurstReader {
    pub fn new(stream: UnixStream, budget: Duration) -> io::Result<Self> {
        if !stream.peer_addr()?.is_unnamed() || !stream.local_addr()?.is_unnamed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected private socket pair",
            ));
        }
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            budget: budget.min(Duration::from_micros(160)),
        })
    }
}
impl Read for BurstReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Drain ready data with one read. Only start a timer on contention.
        match self.stream.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            other => return other,
        }
        let started = Instant::now();
        // On Intel, avoid consulting the host clock inside every PAUSE
        // sequence. Check the deadline after each unsuccessful read.
        #[cfg(not(target_arch = "x86_64"))]
        let mut gap_ns = 150;
        for _ in 0..192 {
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
                gap_ns = (gap_ns + 100).min(900);
            }
            match self.stream.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                other => return other,
            }
            if started.elapsed() >= self.budget {
                break;
            }
        }
        self.stream.set_nonblocking(false)?;
        let result = self.stream.read(buf);
        self.stream.set_nonblocking(true)?;
        result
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
    let reader = BurstReader::new(rx, Duration::from_micros(160))?;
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
