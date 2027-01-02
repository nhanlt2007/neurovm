//! Private, synchronous stdio. Each request is two little-endian u32s
//! (source byte length and fuel) followed by exactly that many UTF-8 bytes.
//! Each response is a single JSON receipt line. Close on framing errors.
use crate::cli::append_receipt;
use neurovm::{Backend, Policy, Resident, frontend::SOURCE_LIMIT};
use std::io::{self, BufRead, Write};

fn process(
    mut input: impl BufRead,
    mut output: impl Write,
    backend: Backend,
    host: &Policy,
) -> io::Result<()> {
    let mut resident = Resident::new(backend);
    let mut source = Vec::new();
    let mut line = String::with_capacity(512);
    let mut header = [0; 8];
    while !input.fill_buf()?.is_empty() {
        input.read_exact(&mut header)?;
        let [a, b, c, d, e, f, g, h] = header;
        let n = u32::from_le_bytes([a, b, c, d]) as usize;
        let max_fuel = u64::from(u32::from_le_bytes([e, f, g, h]));
        if n > SOURCE_LIMIT || max_fuel > host.max_fuel {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "IPC frame exceeds host limits",
            ));
        }
        let policy = Policy {
            max_fuel,
            ..host.clone()
        };
        let buffered = if n == 0 { &[][..] } else { input.fill_buf()? };
        let reply = |report| {
            line.clear();
            append_receipt(&mut line, &report).map_err(io::Error::other)?;
            line.push('\n');
            output.write_all(line.as_bytes())?;
            output.flush()
        };
        if let Some(bytes) = buffered.get(..n) {
            let src = std::str::from_utf8(bytes).map_err(io::Error::other)?;
            resident.run_with_reply(src, &policy, reply)?;
            input.consume(n);
        } else {
            source.resize(n, 0);
            input.read_exact(&mut source)?;
            let src = std::str::from_utf8(&source).map_err(io::Error::other)?;
            resident.run_with_reply(src, &policy, reply)?;
        }
    }
    Ok(())
}
pub fn serve(backend: Backend, host: &Policy) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::{fs::File, io::IsTerminal, os::fd::AsFd};
        // Redirected pipes carry complete binary frames. Keep the console
        // on the standard stream path and never take ownership of fd 0/1.
        let (rx, tx) = (io::stdin(), io::stdout());
        if !rx.is_terminal() && !tx.is_terminal() {
            let input = File::from(rx.as_fd().try_clone_to_owned()?);
            let output = File::from(tx.as_fd().try_clone_to_owned()?);
            return process(io::BufReader::new(input), output, backend, host);
        }
    }
    #[cfg(windows)]
    {
        use std::{fs::File, io::IsTerminal, os::windows::io::AsHandle};
        // Use binary handles for redirected IPC. Keep the console path for
        // interactive use. Only duplicates are owned and closed here.
        let (rx, tx) = (io::stdin(), io::stdout());
        if !rx.is_terminal() && !tx.is_terminal() {
            let input = File::from(rx.as_handle().try_clone_to_owned()?);
            let output = File::from(tx.as_handle().try_clone_to_owned()?);
            return process(io::BufReader::new(input), output, backend, host);
        }
    }
    process(io::stdin().lock(), io::stdout().lock(), backend, host)
}
#[cfg(unix)]
pub fn serve_pair(backend: Backend, host: &Policy) -> io::Result<()> {
    use std::{
        os::{fd::AsFd, unix::net::UnixStream},
        time::Duration,
    };
    // Only the inherited reader is switched to nonblocking mode. Keep the
    // dedicated stdout writer blocking, including for partial writes.
    let rx = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let budget = 48;
    let input = neurovm::transport::BurstReader::new(rx, Duration::from_micros(budget))?;
    // Receipts are already framed. Write directly to the dedicated socket
    // without routing each one through stdout's line-buffering layer.
    let tx = UnixStream::from(io::stdout().as_fd().try_clone_to_owned()?);
    if !tx.peer_addr()?.is_unnamed() || !tx.local_addr()?.is_unnamed() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected private response socket",
        ));
    }
    process(io::BufReader::new(input), tx, backend, host)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn frame(bytes: &[u8], fuel: u32) -> Vec<u8> {
        [
            &(bytes.len() as u32).to_le_bytes()[..],
            &fuel.to_le_bytes(),
            bytes,
        ]
        .concat()
    }
    #[test]
    fn framing_is_bounded() {
        let good = frame(b"return 1;", 50);
        for bad in [
            &good[..1],
            &good[..7],
            &good[..good.len() - 1],
            &frame(&[255], 9),
            &frame(b"return 1;", 100001),
            &frame(&vec![32; SOURCE_LIMIT + 1], 1),
        ] {
            let mut out = vec![];
            assert!(process(bad, &mut out, Backend::Interpreter, &Policy::default()).is_err());
            assert!(out.is_empty());
        }
    }
    #[test]
    fn ordered_and_isolated() -> io::Result<()> {
        let ok = frame(b"return\n42;", 100);
        let requests = [
            ok.clone(),
            frame(b"return 1/0;", 9),
            frame(b"return\n42;", 0),
            frame(b"return cap_call(\"math.sin\",0.0);", 100),
            ok,
        ]
        .concat();
        let mut out = vec![];
        let policy = Policy {
            allow_sin: false,
            ..Policy::default()
        };
        process(
            io::BufReader::with_capacity(1, &requests[..]),
            &mut out,
            Backend::Interpreter,
            &policy,
        )?;
        let lines = std::str::from_utf8(&out)
            .map_err(io::Error::other)?
            .lines()
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 5);
        for (l, expected) in lines.iter().zip([
            "\"result\":42",
            "DivisionByZero",
            "FuelExhausted",
            "UnauthorizedCapability",
            "\"result\":42",
        ]) {
            assert!(l.contains(expected), "{l}");
        }
        assert!(lines[4].contains("\"compile_us\":null"));
        Ok(())
    }
}
