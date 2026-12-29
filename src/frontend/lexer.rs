use crate::{Error, Result};
#[derive(Clone, Copy)]
pub(super) struct Token<'a> {
    pub s: &'a str,
    pub line: usize,
}
pub(super) fn lex(source: &str) -> Result<Vec<Token<'_>>> {
    if source.len() > super::SOURCE_LIMIT || !source.is_ascii() {
        return Err(Error::new(
            1,
            "SourceLimit",
            "expected at most 65536 ASCII bytes",
        ));
    }
    let mut out = Vec::with_capacity((source.len() / 2 + 4).min(1024));
    let b = source.as_bytes();
    let (mut i, mut line) = (0, 1);
    while i < b.len() {
        let start = i;
        let c = b[i];
        i += 1;
        match c {
            b'\n' => {
                line += 1;
                continue;
            }
            b' ' | b'\t' | b'\r' => continue,
            b'/' if b.get(i) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1
                }
                continue;
            }
            b'"' => {
                while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                    i += 1
                }
                if b.get(i) != Some(&b'"') {
                    return Err(Error::new(line, "Syntax", "unterminated string"));
                }
                i += 1
            }
            b'0'..=b'9' => {
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1
                }
                if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1
                    }
                }
            }
            _ if c.is_ascii_alphabetic() || c == b'_' => {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1
                }
            }
            _ => {
                if matches!(
                    source.get(start..=i),
                    Some("->" | "==" | "!=" | "<=" | ">=" | ".." | "&&" | "||")
                ) {
                    i += 1
                }
            }
        }
        out.push(Token {
            s: &source[start..i],
            line,
        });
    }
    out.push(Token { s: "", line });
    Ok(out)
}
