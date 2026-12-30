use std::{io, process::Command};
#[test]
fn receipts_and_exit_codes() -> io::Result<()> {
    for (cmd, file, code, term) in [
        ("verify", "21_zero_div", 2, "DivisionByZero"),
        ("run", "11_spin", 3, "FuelExhausted"),
        ("inspect", "01_fibonacci", 0, "\"result\":55"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_neurovm"))
            .args([
                cmd,
                &format!("tests/payloads/{file}.nvm"),
                "--fuel",
                "50000",
                "--mem-kb",
                "4096",
            ])
            .output()?;
        assert_eq!(output.status.code(), Some(code));
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains(term));
        if cmd == "inspect" {
            assert!(String::from_utf8_lossy(&output.stderr).contains("Branch"))
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn private_socket_worker_checks_both_endpoints() -> io::Result<()> {
    use std::{
        io::{Read, Write},
        os::{fd::OwnedFd, unix::net::UnixStream},
        process::Stdio,
    };
    let (request, child_in) = UnixStream::pair()?;
    let out = Command::new(env!("CARGO_BIN_EXE_neurovm"))
        .args(["ipc", "--socket-pair"])
        .stdin(Stdio::from(OwnedFd::from(child_in)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    request.shutdown(std::net::Shutdown::Write)?;
    let out = out.wait_with_output()?;
    assert!(!out.status.success() && out.stdout.is_empty());

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_neurovm"));
    cmd.args(["ipc", "--deny-sin"]);
    let (mut child, mut tx, mut rx) = neurovm::transport::spawn_pair(cmd)?;
    for src in [
        "return 7;",
        "return cap_call(\"math.sin\",0.0);",
        "return 1/0;",
    ] {
        tx.write_all(&(src.len() as u32).to_le_bytes())?;
        tx.write_all(&100u32.to_le_bytes())?;
        tx.write_all(src.as_bytes())?;
    }
    tx.shutdown(std::net::Shutdown::Write)?;
    let mut replies = String::new();
    rx.read_to_string(&mut replies)?;
    assert!(child.wait()?.success());
    let mut lines = replies.lines();
    for part in ["\"result\":7", "UnauthorizedCapability", "DivisionByZero"] {
        assert!(lines.next().is_some_and(|v| v.contains(part)));
    }
    assert!(lines.next().is_none());
    Ok(())
}
