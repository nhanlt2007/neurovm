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
