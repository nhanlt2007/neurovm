//! Newline-delimited JSON-RPC over stdio, one request at a time.
use crate::{
    cli::receipt,
    json::{self, Json, quote},
};
use neurovm::{Policy, evaluate_cancellable};
use std::io::{self, BufRead, Read, Write};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
};
const LIMIT: u64 = 262144;
const TOOLS: &str = r#"{"tools":[{"name":"neurovm_verify_only","description":"Type-check and analyze NeuroVM source. Dynamic guards may still be needed.","inputSchema":{"type":"object","properties":{"source":{"type":"string","maxLength":65536},"strict_bounded_loops":{"type":"boolean"}},"required":["source"],"additionalProperties":false}},{"name":"neurovm_verify_and_run","description":"Verify and execute NeuroVM source within fixed host limits.","inputSchema":{"type":"object","properties":{"source":{"type":"string","maxLength":65536},"strict_bounded_loops":{"type":"boolean"}},"required":["source"],"additionalProperties":false}}]}"#;
fn error(id: &str, code: i32, msg: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":{code},"message":{}}}}}"#,
        quote(msg)
    )
}
fn tool(params: &Json, cancel: &AtomicBool) -> Option<String> {
    let execute = match params.string("name")? {
        "neurovm_verify_only" => false,
        "neurovm_verify_and_run" => true,
        _ => return None,
    };
    let args = params.get("arguments")?;
    let Json::Obj(map) = args else { return None };
    if map
        .iter()
        .any(|(k, _)| !matches!(k.as_ref(), "source" | "strict_bounded_loops"))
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
    let r = evaluate_cancellable(
        source,
        &Policy {
            strict,
            ..Policy::default()
        },
        execute,
        cancel,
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
    #[cfg(test)]
    fn handle(&mut self, s: &str) -> Option<String> {
        self.dispatch(s, &AtomicBool::new(false))
    }
    fn dispatch(&mut self, s: &str, cancel: &AtomicBool) -> Option<String> {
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
            Some(Json::Num(n)) if n.parse::<i64>().is_ok() => (*n).to_owned(),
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
            "tools/call" => match params.and_then(|p| tool(p, cancel)) {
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

enum Input {
    Frame(String, Arc<AtomicBool>),
    Error(String),
}

fn rpc_id(value: &Json) -> Option<String> {
    match value {
        Json::Str(s) => Some(quote(s)),
        Json::Num(n) => n.parse::<i64>().ok().map(|id| id.to_string()),
        _ => None,
    }
}

// Only the reader owns the index. Weak entries cannot keep completed
// requests alive. Bound memory and preserve ordering with a small FIFO.
fn read_frames(mut input: impl BufRead, tx: SyncSender<io::Result<Input>>) -> io::Result<()> {
    let mut pending = BTreeMap::<String, Weak<AtomicBool>>::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = input.by_ref().take(LIMIT + 1).read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let message = if n as u64 > LIMIT {
            if !buf.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            Input::Error(error("null", -32600, "Message too large"))
        } else if let Ok(line) = std::str::from_utf8(&buf) {
            let flag = Arc::new(AtomicBool::new(false));
            if let Some(q) = json::parse(line)
                && q.string("jsonrpc") == Some("2.0")
                && q.get("result").is_none()
                && q.get("error").is_none()
            {
                if q.string("method") == Some("notifications/cancelled") && q.get("id").is_none() {
                    if let Some(params) = q.get("params")
                        && matches!(params.get("reason"), None | Some(Json::Str(_)))
                        && let Some(id) = params.get("requestId").and_then(rpc_id)
                        && let Some(token) = pending.get(&id).and_then(Weak::upgrade)
                    {
                        token.store(true, Ordering::Release);
                    }
                    continue;
                }
                if q.string("method") == Some("tools/call")
                    && let Some(id) = q.get("id").and_then(rpc_id)
                {
                    pending.retain(|_, v| v.strong_count() != 0);
                    pending.insert(id, Arc::downgrade(&flag));
                }
            }
            Input::Frame(line.to_owned(), flag)
        } else {
            Input::Error(error("null", -32700, "Parse error"))
        };
        if tx.send(Ok(message)).is_err() {
            return Ok(());
        }
    }
}
fn respond(rx: Receiver<io::Result<Input>>, mut out: impl Write) -> io::Result<()> {
    let mut session = Session::New;
    for request in rx {
        let response = match request? {
            Input::Error(line) => Some(line),
            Input::Frame(line, token) => {
                if token.load(Ordering::Acquire) {
                    continue;
                }
                let reply = session.dispatch(&line, &token);
                if token.load(Ordering::Acquire) {
                    continue;
                }
                reply
            }
        };
        if let Some(line) = response {
            writeln!(out, "{line}")?;
            out.flush()?;
        }
    }
    Ok(())
}
pub fn serve() -> io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(8);
    let reader = thread::Builder::new()
        .name("mcp-reader".into())
        .spawn(move || {
            if let Err(e) = read_frames(io::stdin().lock(), tx.clone()) {
                let _ = tx.send(Err(e));
            }
        })?;
    respond(rx, io::stdout().lock())?;
    reader
        .join()
        .map_err(|_| io::Error::other("MCP reader failed"))
}
#[cfg(test)]
fn process(input: impl BufRead + Send, out: impl Write) -> io::Result<()> {
    thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(8);
        let reader = scope.spawn(move || read_frames(input, tx));
        respond(rx, out)?;
        reader
            .join()
            .map_err(|_| io::Error::other("MCP reader failed"))?
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancel_matching_id_only() -> io::Result<()> {
        let source = r#"{"jsonrpc":"2.0","method":"tools/call","id":"7"}
{"jsonrpc":"2.0","method":"tools/call","id":7}
{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"7"}}
{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7,"reason":false}}
{"jsonrpc":"2.0","method":"ping","id":9}
"#;
        let (tx, rx) = mpsc::sync_channel(8);
        read_frames(source.as_bytes(), tx)?;
        let mut out = Vec::new();
        respond(rx, &mut out)?;
        let text = String::from_utf8_lossy(&out);
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("\"id\":7,") && text.contains("\"id\":9,"));
        Ok(())
    }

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
