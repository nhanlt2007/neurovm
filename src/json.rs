//! Bounded JSON decoder. Retain exact number spellings to round-trip RPC IDs.
use std::{
    borrow::Cow,
    fmt::{self, Write},
};

pub struct Quoted<'a>(pub &'a str);
impl fmt::Display for Quoted<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_char('"')?;
        let mut start = 0;
        for (i, b) in self.0.bytes().enumerate() {
            if b >= 32 && b != b'"' && b != b'\\' {
                continue;
            }
            // Escape markers are ASCII, so both offsets are UTF-8 boundaries.
            out.write_str(&self.0[start..i])?;
            match b {
                b'"' => out.write_str("\\\"")?,
                b'\\' => out.write_str("\\\\")?,
                b'\n' => out.write_str("\\n")?,
                b'\r' => out.write_str("\\r")?,
                b'\t' => out.write_str("\\t")?,
                _ => write!(out, "\\u{b:04x}")?,
            }
            start = i + 1;
        }
        out.write_str(&self.0[start..])?;
        out.write_char('"')
    }
}
pub fn quote(s: &str) -> String {
    Quoted(s).to_string()
}
#[derive(Debug)]
pub enum Json<'a> {
    Obj(Vec<(Cow<'a, str>, Json<'a>)>),
    Str(Cow<'a, str>),
    Num(&'a str),
    Bool(bool),
    Array { _items: Vec<Json<'a>> },
    Null,
}
impl<'a> Json<'a> {
    pub fn get(&self, key: &str) -> Option<&Self> {
        if let Self::Obj(m) = self {
            m.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }
    pub fn string(&self, key: &str) -> Option<&str> {
        if let Some(Self::Str(s)) = self.get(key) {
            Some(s)
        } else {
            None
        }
    }
}
struct Parser<'a> {
    rest: &'a str,
    remaining: usize,
}
pub fn parse(input: &str) -> Option<Json<'_>> {
    let mut p = Parser {
        rest: input,
        remaining: 16_384,
    };
    let value = p.value(0)?;
    p.ws();
    p.rest.is_empty().then_some(value)
}
impl<'a> Parser<'a> {
    fn ws(&mut self) {
        // Most receipt fields are adjacent, with no whitespace to skip.
        while matches!(
            self.rest.as_bytes().first(),
            Some(b' ' | b'\r' | b'\t' | b'\n')
        ) {
            self.rest = &self.rest[1..];
        }
    }
    fn take(&mut self, s: &str) -> bool {
        if let Some(rest) = self.rest.strip_prefix(s) {
            self.rest = rest;
            true
        } else {
            false
        }
    }
    fn next(&mut self) -> Option<char> {
        let c = self.rest.chars().next()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(c)
    }
    fn hex(&mut self) -> Option<u32> {
        let s = self.rest.get(..4)?;
        if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.rest = &self.rest[4..];
        u32::from_str_radix(s, 16).ok()
    }
    fn string(&mut self) -> Option<Cow<'a, str>> {
        if !self.take("\"") {
            return None;
        }
        // Only ASCII delimiters can end a span, so both splits are UTF-8 boundaries.
        let end = self
            .rest
            .bytes()
            .position(|b| b < 0x20 || b == b'"' || b == b'\\')?;
        let (span, tail) = self.rest.split_at(end);
        self.rest = tail;
        if self.take("\"") {
            return Some(Cow::Borrowed(span));
        }
        let mut s = span.to_owned();
        loop {
            let c = match self.next()? {
                '"' => return Some(Cow::Owned(s)),
                '\\' => match self.next()? {
                    c @ ('"' | '/' | '\\') => c,
                    'b' => '\x08',
                    'f' => '\x0c',
                    'r' => '\r',
                    't' => '\t',
                    'n' => '\n',
                    'u' => {
                        let mut v = self.hex()?;
                        if (0xd800..=0xdbff).contains(&v) {
                            if !self.take("\\u") {
                                return None;
                            }
                            let w = self.hex()?;
                            if !(0xdc00..=0xdfff).contains(&w) {
                                return None;
                            }
                            v = 0x10000 + ((v - 0xd800) << 10) + (w - 0xdc00)
                        }
                        char::from_u32(v)?
                    }
                    _ => return None,
                },
                '\0'..='\u{1f}' => return None,
                c => c,
            };
            s.push(c)
        }
    }
    fn digits(&mut self) -> Option<()> {
        let bytes = self.rest.as_bytes();
        let n = bytes
            .iter()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(bytes.len());
        self.rest = &self.rest[n..];
        (n != 0).then_some(())
    }
    fn value(&mut self, depth: usize) -> Option<Json<'a>> {
        self.remaining = self.remaining.checked_sub(1)?;
        if depth > 32 {
            return None;
        }
        self.ws();
        if self.take("{") {
            let mut m = Vec::new();
            self.ws();
            if !self.take("}") {
                // Reserve once for common receipts. Do not reserve for empty objects.
                m.reserve_exact(if depth == 0 { 12 } else { 5 });
                loop {
                    self.ws();
                    let key = self.string()?;
                    self.ws();
                    if !self.take(":") {
                        return None;
                    }
                    m.push((key, self.value(depth + 1)?));
                    self.ws();
                    if self.take("}") {
                        break;
                    }
                    if !self.take(",") {
                        return None;
                    }
                }
            }
            // Large untrusted maps must never incur quadratic duplicate checks.
            // Compare decoded strings, including escaped spellings of the same key.
            if m.len() > 12 {
                m.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                if m.windows(2).any(|w| w[0].0 == w[1].0) {
                    return None;
                }
            } else {
                // Equal decoded keys always share a bit. A collision is only
                // a hint to compare full strings, never a reason to reject.
                let mut seen = 0_u64;
                for (i, (key, _)) in m.iter().enumerate() {
                    let lead = usize::from(key.as_bytes().first().copied().unwrap_or(0));
                    let bit = 1_u64 << ((key.len() ^ lead) & 63);
                    if seen & bit != 0 && m[..i].iter().any(|(prev, _)| prev == key) {
                        return None;
                    }
                    seen |= bit;
                }
            }
            Some(Json::Obj(m))
        } else if self.take("[") {
            let mut items = vec![];
            self.ws();
            if !self.take("]") {
                loop {
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    if self.take("]") {
                        break;
                    }
                    if !self.take(",") {
                        return None;
                    }
                }
            }
            Some(Json::Array { _items: items })
        } else if self.rest.starts_with('"') {
            self.string().map(Json::Str)
        } else if self.take("true") {
            Some(Json::Bool(true))
        } else if self.take("false") {
            Some(Json::Bool(false))
        } else if self.take("null") {
            Some(Json::Null)
        } else {
            let orig = self.rest;
            self.take("-");
            if !self.take("0") {
                self.digits()?
            }
            if self.take(".") {
                self.digits()?
            }
            if self.take("e") || self.take("E") {
                if !self.take("+") {
                    self.take("-");
                }
                self.digits()?
            }
            Some(Json::Num(&orig[..orig.len() - self.rest.len()]))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn borrow_unescaped_fields() {
        let text = r#"{"key":"é","other":"a\nb","num":-10.05e+2}"#;
        let v = parse(text);
        assert!(matches!(
            v.as_ref().and_then(|v| v.get("key")),
            Some(Json::Str(Cow::Borrowed("é")))
        ));
        assert!(
            matches!(v.as_ref().and_then(|v| v.get("other")),Some(Json::Str(Cow::Owned(s))) if s=="a\nb")
        );
        assert!(matches!(
            v.as_ref().and_then(|v| v.get("num")),
            Some(Json::Num("-10.05e+2"))
        ));
    }
    #[test]
    fn syntax() {
        for s in [
            "01",
            "[2,]",
            "{\"a\":1,\"a\":2}",
            "\"\\ud800\"",
            "-.2",
            "1e+",
            "[[]",
            "\"🦀raw\nline\"",
            "{\"abc\":1,\"a\\u0062c\":2}",
        ] {
            assert!(parse(s).is_none())
        }
        assert!(matches!(parse("\"\\ud83d\\ude00\""),Some(Json::Str(s)) if s=="😀"));
    }

    #[test]
    fn small_map_collisions_and_decoded_duplicates() {
        let fields = (0..12)
            .map(|n| format!(r#""key{n:02}":{n}"#))
            .collect::<Vec<_>>()
            .join(",");
        // Twelve distinct keys share a first byte and byte length.
        assert!(parse(&format!("{{{fields}}}")).is_some());
        for i in 0..11 {
            let repeated = fields.replace("key11", &format!(r"k\u0065y{i:02}"));
            assert!(parse(&format!("{{{repeated}}}")).is_none());
        }
        assert!(parse(r#"{"":1,"":2}"#).is_none());
        assert!(parse(r#"{"🦀":0,"\ud83e\udd80":1}"#).is_none());
        assert!(parse(r#"{"":1,"\u0000":2,"a":{"":3}}"#).is_some());
    }
    #[test]
    fn large_map_duplicate_escape() {
        let fields = (0..128)
            .map(|n| format!(r#""k{n}":{n}"#))
            .collect::<Vec<_>>()
            .join(",");
        let doc = format!("{{{fields}}}");
        assert!(matches!(
            parse(&doc).as_ref().and_then(|v| v.get("k42")),
            Some(Json::Num("42"))
        ));
        assert!(parse(&format!(r#"{{{fields},"\u006b42":false}}"#)).is_none());
    }
    #[test]
    fn bounded_input_and_strings() {
        assert!(parse(&format!("[{}0]", "0,".repeat(16_384))).is_none());
        assert!(parse(&format!("{}0{}", "[".repeat(33), "]".repeat(33))).is_none());
        for value in ["simple", "á β 🦀", "\n\r\t\x00\x1f", "a\\b\"c"] {
            assert!(matches!(parse(&quote(value)),Some(Json::Str(s)) if s==value));
        }
    }
}
