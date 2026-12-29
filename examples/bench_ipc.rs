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
    let mut cases = vec![];
    for path in args {
        cases.push(fs::read_to_string(path)?);
    }
    if cases.len() != 42 {
        return Err("expected 42 source files".into());
    }
    let mut packet = Vec::with_capacity(2048);
    let mut results = Vec::with_capacity(42 * 112);
    let mut line = String::with_capacity(512);
    let launched = Instant::now();
    let mut child = Command::new(binary)
        .args(["ipc", "--backend", "jit", "--fuel", "600000"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("missing stdin")?;
    let mut reader = BufReader::new(child.stdout.take().ok_or("missing stdout")?);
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
            line.clear();
            (&mut reader).take(65537).read_line(&mut line)?;
            if !line.ends_with('\n') || line.len() > 65536 {
                return Err("bad response frame".into());
            }
            let parsed = json::parse(&line).ok_or("bad receipt")?;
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
            results.push((ns, line.clone()));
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
        "{{\"backend\":{},\"launch_to_first_ns\":{first}}}",
        json::quote("jit")
    )?;
    for (ns, line) in results {
        write!(out, "{ns} {line}")?;
    }
    out.flush()?;
    Ok(())
}
