//! Independent parent process. Print receipts only after all timing windows.
#![forbid(unsafe_code)]
#[path = "../src/json.rs"]
mod json;
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    time::Instant,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let binary = args.next().ok_or("missing executable")?;
    let pair = match args.next().as_deref().and_then(|a| a.to_str()) {
        Some("socket_pair") => true,
        Some("pipes") => false,
        _ => return Err("expected socket_pair or pipes".into()),
    };
    let mut cases = vec![];
    for path in args {
        cases.push(fs::read_to_string(path)?);
    }
    if cases.len() != 42 {
        return Err("expected 42 source files".into());
    }
    let mut command = Command::new(binary);
    command.args(["ipc", "--backend", "jit", "--fuel", "600000"]);
    let launched = Instant::now();
    if pair {
        #[cfg(unix)]
        {
            let (child, tx, reader) = transport::spawn_pair(command)?;
            return measure(child, tx, reader, cases, launched, "socket_pair");
        }
        #[cfg(not(unix))]
        return Err("socket pairs require Unix".into());
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let tx = child.stdin.take().ok_or("missing stdin")?;
    let rx = child.stdout.take().ok_or("missing stdout")?;
    measure(child, tx, rx, cases, launched, "pipes")
}
#[cfg(unix)]
#[path = "../src/transport.rs"]
mod transport;
fn measure(
    mut child: std::process::Child,
    mut stdin: impl Write,
    rx: impl Read,
    cases: Vec<String>,
    launched: Instant,
    transport: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut packet = Vec::with_capacity(2048);
    let mut results = Vec::with_capacity(42 * 112);
    let mut receipts = String::with_capacity(42 * 112 * 320);
    let mut line = String::with_capacity(512);
    let mut reader = BufReader::new(rx);
    let mut first = 0;
    for pass in 0..112 {
        for (index, src) in cases.iter().enumerate() {
            let fuel: u32 = if matches!(index, 36 | 37) {
                600000
            } else {
                100000
            };
            // The final ten passes force unique keys without changing semantics.
            let unique;
            let source = if pass >= 102 {
                unique = format!("{src}{}", " ".repeat(pass - 101));
                &unique
            } else {
                src
            };
            let start = Instant::now();
            packet.clear();
            packet.extend_from_slice(&u32::try_from(source.len())?.to_le_bytes());
            packet.extend_from_slice(&fuel.to_le_bytes());
            packet.extend_from_slice(source.as_bytes());
            stdin.write_all(&packet)?;
            stdin.flush()?;
            // Decode a complete buffered receipt in place. A split line uses
            // the same bounded fallback as a long diagnostic.
            let pending = reader.fill_buf()?;
            let count = pending.iter().position(|b| *b == b'\n').map(|n| n + 1);
            let raw = if let Some(n) = count {
                std::str::from_utf8(&pending[..n])?
            } else {
                line.clear();
                (&mut reader).take(65537).read_line(&mut line)?;
                &line
            };
            if !raw.ends_with('\n') || raw.len() > 65536 {
                return Err("bad response frame".into());
            }
            let parsed = json::parse(raw).ok_or("bad receipt")?;
            if parsed.string("backend") != Some("jit") {
                return Err("unexpected backend".into());
            }
            if !matches!(parsed.get("fuel_used"),Some(json::Json::Num(n)) if n.parse::<u32>()?<=fuel)
            {
                return Err("invalid fuel receipt".into());
            }
            if index == 7
                && !matches!(parsed.get("result"),Some(json::Json::Bool(result)) if *result)
            {
                return Err("incorrect primality result".into());
            }
            let ns = start.elapsed().as_nanos();
            if results.is_empty() {
                first = launched.elapsed().as_nanos()
            }
            receipts.push_str(raw);
            results.push((ns, receipts.len()));
            if let Some(n) = count {
                reader.consume(n);
            }
        }
    }
    drop(stdin);
    let mut trailing = vec![];
    reader.take(1).read_to_end(&mut trailing)?;
    if !trailing.is_empty() || !child.wait()?.success() {
        return Err("bad IPC shutdown".into());
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    writeln!(
        out,
        "{{\"transport\":\"{transport}\",\"backend\":{},\"launch_to_first_ns\":{first}}}",
        json::quote("jit")
    )?;
    let mut offset = 0;
    for (ns, end) in results {
        let line = receipts
            .get(offset..end)
            .ok_or("invalid receipt boundary")?;
        offset = end;
        write!(out, "{ns} {line}")?;
    }
    out.flush()?;
    Ok(())
}
