use crate::{json::quote, mcp};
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
fn number(v: Option<f64>) -> String {
    v.map_or_else(|| "null".into(), |x| format!("{x:.3}"))
}
pub fn receipt(r: &Report) -> String {
    let mut result = "null".to_string();
    let mut diag = "null".to_string();
    let status = match &r.outcome {
        Ok(Some(v)) => {
            result = value(*v);
            "executed"
        }
        Ok(None) => "verified",
        Err(e) => {
            diag = format!(
                r#"{{"line":{},"reason":{},"register":{},"abstract_interval":{},"detail":{}}}"#,
                e.line,
                quote(e.reason),
                e.register.map_or_else(|| "null".into(), |x| x.to_string()),
                e.abstract_interval
                    .as_deref()
                    .map_or_else(|| "null".into(), quote),
                quote(&e.detail)
            );
            if r.exec_us.is_some() {
                "trapped"
            } else {
                "rejected"
            }
        }
    };
    format!(
        r#"{{"backend":"{}","compile_us":{},"status":"{status}","result":{result},"diagnostic":{diag},"fuel_used":{},"peak_mem_bytes":{},"verify_us":{:.3},"exec_us":{},"elapsed_us":{:.3},"elapsed_ms":{:.6}}}"#,
        r.backend.name(),
        number(r.compile_us),
        r.stats.fuel_used,
        r.stats.peak_mem_bytes,
        r.verify_us,
        number(r.exec_us),
        r.elapsed_us,
        r.elapsed_us / 1000.0
    )
}
const HELP: &str = "neurovm verify|run|inspect FILE [--fuel N] [--mem-kb N] [--max-depth N]
    [--backend interpreter|jit|cranelift] [--strict-bounded-loops] [--deny-sin] [--trace] [--json]
neurovm bench [--backend interpreter|jit|cranelift]
neurovm mcp
neurovm ipc [--backend interpreter|jit|cranelift] [--fuel N] [--strict-bounded-loops] [--deny-sin]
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
    while let Some(a) = args.next() {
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
        crate::ipc::serve(backend, &p)?;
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
