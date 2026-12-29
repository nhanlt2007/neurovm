//! Newline-delimited JSON-RPC over stdio, one request at a time.
use crate::{
    cli::receipt,
    json::{self, Json, quote},
};
use neurovm::{Policy, evaluate};
use std::io::{self, BufRead, Read, Write};
const LIMIT: u64 = 262144;
const TOOLS: &str = r#"{"tools":[{"name":"neurovm_verify_only","description":"Type-check and analyze NeuroVM source. Dynamic guards may still be needed.","inputSchema":{"type":"object","properties":{"source":{"type":"string","maxLength":65536},"strict_bounded_loops":{"type":"boolean"}},"required":["source"],"additionalProperties":false}},{"name":"neurovm_verify_and_run","description":"Verify and execute NeuroVM source within fixed host limits.","inputSchema":{"type":"object","properties":{"source":{"type":"string","maxLength":65536},"strict_bounded_loops":{"type":"boolean"}},"required":["source"],"additionalProperties":false}}]}"#;
fn error(id: &str, code: i32, msg: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":{code},"message":{}}}}}"#,
        quote(msg)
    )
}
fn tool(params: &Json) -> Option<String> {
    let execute = match params.string("name")? {
        "neurovm_verify_only" => false,
        "neurovm_verify_and_run" => true,
        _ => return None,
    };
    let args = params.get("arguments")?;
    let Json::Obj(map) = args else { return None };
    if map
        .keys()
        .any(|k| !matches!(k.as_str(), "source" | "strict_bounded_loops"))
    {
        return None;
    }
    let strict = match args.get("strict_bounded_loops") {
        None => false,
        Some(Json::Bool(b)) => *b,
        _ => return None,
    };
    let source = args.string("source")?;
    if source.len() > neurovm::frontend::SOURCE_LIMIT {
        return None;
    }
    let r = evaluate(
        source,
        &Policy {
            strict,
            ..Policy::default()
        },
        execute,
        false,
    );
    let text = quote(&receipt(&r));
    Some(format!(
        r#"{{"content":[{{"type":"text","text":{text}}}],"isError":{}}}"#,
        r.outcome.is_err()
    ))
}
#[derive(Default)]
enum Session {
    #[default]
    New,
    Starting,
    Ready,
}
impl Session {
    fn handle(&mut self, s: &str) -> Option<String> {
        let Some(q) = json::parse(s) else {
            return Some(error("null", -32700, "Parse error"));
        };
        let invalid = || Some(error("null", -32600, "Invalid Request"));
        let Some(method) = q.string("method") else {
            return invalid();
        };
        if q.string("jsonrpc") != Some("2.0")
            || q.get("result").is_some()
            || q.get("error").is_some()
        {
            return invalid();
        }
        let id = match q.get("id") {
            None => {
                if method == "notifications/initialized"
                    && matches!(self, Self::Starting)
                    && matches!(q.get("params"), None | Some(Json::Obj(_)))
                {
                    *self = Self::Ready
                }
                return None;
            }
            Some(Json::Str(x)) => quote(x),
            Some(Json::Num(n)) if n.parse::<i64>().is_ok() => n.clone(),
            _ => return invalid(),
        };
        let bad = || Some(error(&id, -32602, "Invalid params"));
        let params = q.get("params");
        if params.is_some_and(|v| !matches!(v, Json::Obj(_))) {
            return bad();
        }
        let result = match method {
            "initialize" if matches!(self, Self::New) => {
                let Some(init) = params else { return bad() };
                let Some(info) = init.get("clientInfo") else {
                    return bad();
                };
                if info.string("name").is_none()
                    || info.string("version").is_none()
                    || !matches!(init.get("capabilities"), Some(Json::Obj(_)))
                {
                    return bad();
                }
                let Some(requested) = init.string("protocolVersion").filter(|v| !v.is_empty())
                else {
                    return bad();
                };
                let version = match requested {
                    "2024-11-05" | "2025-03-26" | "2025-06-18" => requested,
                    _ => "2025-11-25",
                };
                *self = Self::Starting;
                format!(
                    r#"{{"protocolVersion":"{version}","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"neurovm","version":"{}"}}}}"#,
                    env!("CARGO_PKG_VERSION")
                )
            }
            "initialize" => return Some(error(&id, -32600, "Already initialized")),
            "ping" => "{}".into(),
            _ if !matches!(self, Self::Ready) => {
                return Some(error(&id, -32002, "Not initialized"));
            }
            "tools/list" => TOOLS.into(),
            "tools/call" => match params.and_then(tool) {
                Some(v) => v,
                None => return bad(),
            },
            _ => return Some(error(&id, -32601, "Method not found")),
        };
        Some(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#
        ))
    }
}
fn process(mut input: impl BufRead, mut out: impl Write) -> io::Result<()> {
    let mut session = Session::New;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = input.by_ref().take(LIMIT + 1).read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        let response = if n as u64 > LIMIT {
            if !buf.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            Some(error("null", -32600, "Message too large"))
        } else if let Ok(s) = std::str::from_utf8(&buf) {
            session.handle(s)
        } else {
            Some(error("null", -32700, "Parse error"))
        };
        if let Some(line) = response {
            writeln!(out, "{line}")?;
            out.flush()?
        }
    }
    Ok(())
}
pub fn serve() -> io::Result<()> {
    process(io::stdin().lock(), io::stdout().lock())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conversation() -> io::Result<()> {
        let input = r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"test","version":"1"},"capabilities":{}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"neurovm_verify_and_run","arguments":{"source":"return 6*7;"}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"neurovm_verify_only","arguments":{"source":"return 1/0;"}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"neurovm_verify_only","arguments":{"source":"while true {} return 1;"}}}
"#;
        let mut out = vec![];
        process(input.as_bytes(), &mut out)?;
        let text = String::from_utf8_lossy(&out);
        assert_eq!(text.lines().count(), 5);
        assert!(text.lines().all(|s| json::parse(s).is_some()));
        for term in [
            "protocolVersion",
            "inputSchema",
            "result\\\":42",
            "DivisionByZero",
            "verified",
        ] {
            assert!(text.contains(term), "{text}")
        }
        Ok(())
    }
    #[test]
    fn limit() -> io::Result<()> {
        let mut s = "a".repeat(300000);
        s.push_str("\n{\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n");
        let mut out = vec![];
        process(s.as_bytes(), &mut out)?;
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("too large") && text.contains("-32700") && text.contains("result"));
        Ok(())
    }

    #[test]
    fn lifecycle_and_policy() {
        let mut session = Session::New;
        let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"test","version":"1"},"capabilities":{}}}"#;
        assert!(session.handle(list).is_some_and(|s| s.contains("-32002")));
        assert!(
            session
                .handle(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
                .is_some_and(|s| s.contains("-32602"))
        );
        assert!(
            session
                .handle(init)
                .is_some_and(|s| s.contains("2025-06-18"))
        );
        assert!(
            session
                .handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":false}"#)
                .is_none()
        );
        assert!(session.handle(list).is_some_and(|s| s.contains("-32002")));
        session.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        assert!(session.handle(init).is_some_and(|s| s.contains("-32600")));
        assert!(session.handle(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"neurovm_verify_and_run","arguments":{"source":"return 0;","max_fuel":123}}}"#).is_some_and(|s|s.contains("-32602")));
        assert!(session.handle(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"neurovm_verify_and_run","arguments":{"source":"while true{}return 1;","strict_bounded_loops":true}}}"#).is_some_and(|s|s.contains("UnboundedLoop")));
    }
}
