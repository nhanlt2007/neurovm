#![cfg(unix)]
use neurovm::transport::spawn_pair;
use std::{
    io::{self, BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn pair_rechecks_policy_and_reassembles_large_frames() -> io::Result<()> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_neurovm"));
    command
        .args(["ipc", "--deny-sin", "--fuel", "500"])
        .stderr(Stdio::null());
    let (mut child, mut tx, rx) = spawn_pair(command)?;
    let mut reader = BufReader::new(rx);
    for (src, fuel, expected) in [
        (String::from(""), 500u32, "rejected"),
        ("return 42;".into(), 500, "\"result\":42"),
        ("return 42;".into(), 0, "FuelExhausted"),
        (
            "return cap_call(\"math.sin\",0.0);".into(),
            500,
            "UnauthorizedCapability",
        ),
        (
            format!("return 43;{}", " ".repeat(65536 - 10)),
            500,
            "\"result\":43",
        ),
    ] {
        tx.write_all(&(src.len() as u32).to_le_bytes())?;
        tx.write_all(&fuel.to_le_bytes())?;
        for chunk in src.as_bytes().chunks(4096) {
            tx.write_all(chunk)?;
        }
        let mut line = String::new();
        reader.read_line(&mut line)?;
        assert!(line.contains(expected), "{line}");
    }
    tx.write_all(&0u32.to_le_bytes())?;
    tx.write_all(&501u32.to_le_bytes())?;
    drop(tx);
    assert!(!child.wait()?.success());
    assert!(reader.fill_buf()?.is_empty());
    Ok(())
}
