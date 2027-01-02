use crate::{json::Quoted, mcp};
use neurovm::{Backend, Engine, Policy, Report, vm::Value};
use std::{
    env,
    error::Error,
    fs::File,
    io::{self, Read, Write},
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub fn value(v: Value) -> String {
    match v {
        Value::Int(i) => i.to_string(),
        Value::Float(f) => format!("{f:?}"),
        Value::Bool(b) => b.to_string(),
    }
}
// Report times are derived from a monotonic clock at nanosecond precision.
// Render both scales from the same integer to avoid repeated float formatting.
fn nanos(us: f64) -> u64 {
    (us * 1000.0).round() as u64
}
// All timestamps have nanosecond resolution. Emit the decimal point and
// fractional zeroes in one pass, including the leading zero for tiny values.
fn duration<const DIGITS: usize>(out: &mut impl std::fmt::Write, mut ns: u64) -> std::fmt::Result {
    const { assert!(DIGITS == 3 || DIGITS == 6) };
    // At most 20 digits of u64 plus one separator.
    let mut bytes = [b'0'; 21];
    let point = bytes.len() - DIGITS - 1;
    bytes[point] = b'.';
    let mut start = bytes.len();
    loop {
        start -= 1;
        if start == point {
            start -= 1;
        }
        bytes[start] += (ns % 10) as u8;
        ns /= 10;
        if ns == 0 {
            break;
        }
    }
    out.write_str(std::str::from_utf8(&bytes[start.min(point - 1)..]).map_err(|_| std::fmt::Error)?)
}

fn optional_us(out: &mut impl std::fmt::Write, us: Option<f64>) -> std::fmt::Result {
    match us {
        Some(v) => duration::<3>(out, nanos(v)),
        None => out.write_str("null"),
    }
}

pub fn append_receipt(f: &mut impl std::fmt::Write, r: &Report) -> std::fmt::Result {
    let status = match &r.outcome {
        Ok(Some(_)) => "executed",
        Ok(None) => "verified",
        Err(_) if r.exec_us.is_some() => "trapped",
        Err(_) => "rejected",
    };
    f.write_str(r#"{"backend":""#)?;
    f.write_str(r.backend.name())?;
    f.write_str(r#"","compile_us":"#)?;
    optional_us(f, r.compile_us)?;
    f.write_str(r#","status":""#)?;
    f.write_str(status)?;
    f.write_str(r#"","result":"#)?;
    match &r.outcome {
        Ok(Some(Value::Int(i))) => write!(f, "{i}")?,
        Ok(Some(Value::Float(v))) => write!(f, "{v:?}")?,
        Ok(Some(Value::Bool(b))) => write!(f, "{b}")?,
        _ => f.write_str("null")?,
    }
    f.write_str(r#","diagnostic":"#)?;
    if let Err(e) = &r.outcome {
        write!(
            f,
            r#"{{"line":{},"reason":{},"register":"#,
            e.line,
            Quoted(e.reason)
        )?;
        if let Some(reg) = e.register {
            write!(f, "{reg}")?;
        } else {
            f.write_str("null")?;
        }
        f.write_str(r#","abstract_interval":"#)?;
        if let Some(s) = &e.abstract_interval {
            write!(f, "{}", Quoted(s))?;
        } else {
            f.write_str("null")?;
        }
        write!(f, r#","detail":{}}}"#, Quoted(&e.detail))?;
    } else {
        f.write_str("null")?;
    }
    let elapsed = nanos(r.elapsed_us);
    write!(
        f,
        r#","fuel_used":{},"peak_mem_bytes":{},"verify_us":"#,
        r.stats.fuel_used, r.stats.peak_mem_bytes
    )?;
    duration::<3>(f, nanos(r.verify_us))?;
    f.write_str(r#","exec_us":"#)?;
    optional_us(f, r.exec_us)?;
    f.write_str(r#","elapsed_us":"#)?;
    duration::<3>(f, elapsed)?;
    f.write_str(r#","elapsed_ms":"#)?;
    duration::<6>(f, elapsed)?;
    f.write_str("}")
}
struct Receipt<'a>(&'a Report);
impl std::fmt::Display for Receipt<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        append_receipt(f, self.0)
    }
}
pub fn receipt(r: &Report) -> String {
    Receipt(r).to_string()
}
const HELP: &str = "neurovm verify|run|inspect FILE [--fuel N] [--mem-kb N] [--max-depth N]
    [--backend interpreter|jit|cranelift] [--strict-bounded-loops] [--deny-sin] [--trace] [--json]
neurovm bench [--backend interpreter|jit|cranelift]
neurovm mcp
neurovm ipc [--socket-pair (Unix)] [--backend interpreter|jit|cranelift] [--fuel N] [--strict-bounded-loops] [--deny-sin]
Use - to read source from stdin. Receipts go to stdout, traces to stderr.";
pub fn dispatch() -> Result<u8> {
    let mut args = env::args_os()
        .skip(1)
        .map(|a| a.into_string().map_err(|_| "invalid UTF-8 argument"))
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter();
    let cmd = args.next().unwrap_or_default();
    match cmd.as_str() {
        "--help" | "-h" | "" => {
            writeln!(io::stdout(), "{HELP}")?;
            return Ok(0);
        }
        "--version" | "-V" => {
            writeln!(io::stdout(), "neurovm {}", env!("CARGO_PKG_VERSION"))?;
            return Ok(0);
        }
        "bench" => {
            let selected = match args.next().as_deref() {
                None => None,
                Some("--backend") if args.len() == 1 => {
                    Some(Backend::parse(&args.next().ok_or(HELP)?)?)
                }
                _ => return Err(HELP.into()),
            };
            return Ok(crate::bench::run(selected)?);
        }
        "mcp" if args.len() == 0 => {
            mcp::serve()?;
            return Ok(0);
        }
        "verify" | "run" | "inspect" | "ipc" => {}
        _ => return Err(HELP.into()),
    }
    let mut backend = Backend::Interpreter;
    let mut p = Policy::default();
    let mut trace = cmd == "inspect";
    let mut file = None;
    let mut pair = false;
    while let Some(a) = args.next() {
        if cmd == "ipc" && a == "--socket-pair" && !pair {
            pair = true;
            continue;
        }
        if cmd == "ipc"
            && !matches!(
                a.as_str(),
                "--backend" | "--fuel" | "--deny-sin" | "--strict-bounded-loops"
            )
        {
            return Err(HELP.into());
        }
        let mut next = || args.next().ok_or("missing option value");
        match a.as_str() {
            "--trace" => trace = true,
            "--json" => {}
            "--strict-bounded-loops" => p.strict = true,
            "--deny-sin" => p.allow_sin = false,
            "--backend" => backend = Backend::parse(&next()?)?,
            "--fuel" => p.max_fuel = next()?.parse()?,
            "--max-depth" => p.max_depth = next()?.parse()?,
            "--mem-kb" => {
                let n: usize = next()?.parse()?;
                if n > 65536 {
                    return Err("maximum is 65536 KiB".into());
                }
                p.max_bytes = n * 1024
            }
            _ if file.is_none() && (!a.starts_with('-') || a == "-") => file = Some(a),
            _ => return Err(HELP.into()),
        }
    }
    if cmd == "ipc" {
        if pair {
            #[cfg(unix)]
            crate::ipc::serve_pair(backend, &p)?;
            #[cfg(not(unix))]
            return Err("socket pairs require Unix".into());
        } else {
            crate::ipc::serve(backend, &p)?;
        }
        return Ok(0);
    }
    let file = file.ok_or(HELP)?;
    let reader: Box<dyn Read> = if file == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(File::open(file)?)
    };
    let mut src = String::new();
    reader
        .take(neurovm::frontend::SOURCE_LIMIT as u64 + 1)
        .read_to_string(&mut src)?;
    let r = Engine::new(backend).evaluate(&src, &p, cmd != "verify", trace);
    if let Some(log) = &r.trace {
        writeln!(
            io::stderr(),
            "{log}steps (function, pc), first 1024: {:?}",
            r.stats.steps
        )?
    }
    writeln!(io::stdout(), "{}", receipt(&r))?;
    Ok(if r.outcome.is_err() {
        if r.exec_us.is_some() { 3 } else { 2 }
    } else {
        0
    })
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    #[test]
    fn durations_match_fixed_point_reference() -> std::fmt::Result {
        let mut ns = 1_u64;
        for _ in 0..20 {
            for v in [ns - 1, ns, ns + 1, u64::MAX] {
                let mut actual = String::new();
                duration::<3>(&mut actual, v)?;
                assert_eq!(actual, format!("{}.{:03}", v / 1000, v % 1000));
                actual.clear();
                duration::<6>(&mut actual, v)?;
                assert_eq!(actual, format!("{}.{:06}", v / 1_000_000, v % 1_000_000));
            }
            ns = ns.saturating_mul(10);
        }
        Ok(())
    }

    #[test]
    fn receipt_writes_identical_json_to_cli_and_stream() -> std::fmt::Result {
        for src in [
            "return 3;",
            "return true;",
            "return 1.5;",
            "return 2/0;",
            "while true{}return 1;",
        ] {
            let mut r = neurovm::evaluate(src, &Policy::default(), true, false);
            r.elapsed_us = 1234.567;
            r.verify_us = 0.001;
            let mut buf = String::from("prior\n");
            append_receipt(&mut buf, &r)?;
            let line = &buf["prior\n".len()..];
            assert_eq!(line, receipt(&r));
            assert!(line.ends_with(r#""elapsed_us":1234.567,"elapsed_ms":1.234567}"#));
            assert!(line.contains(r#""verify_us":0.001"#));
            assert!(crate::json::parse(line).is_some());
        }
        Ok(())
    }
}
