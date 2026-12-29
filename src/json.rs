//! Bounded JSON decoder. Retain exact number spellings to round-trip RPC IDs.
use std::{collections::BTreeMap, fmt::Write};
pub fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0'..='\u{1f}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}
#[derive(Debug)]
pub enum Json {
    Obj(BTreeMap<String, Json>),
    Str(String),
    Num(String),
    Bool(bool),
    Array,
    Null,
}
impl Json {
    pub fn get(&self, key: &str) -> Option<&Self> {
        if let Self::Obj(m) = self {
            m.get(key)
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
struct Parser<'a>(&'a str);
pub fn parse(input: &str) -> Option<Json> {
    let mut p = Parser(input);
    let value = p.value(0)?;
    p.ws();
    p.0.is_empty().then_some(value)
}
impl Parser<'_> {
    fn ws(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\r', '\t', '\n'])
    }
    fn take(&mut self, s: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(s) {
            self.0 = rest;
            true
        } else {
            false
        }
    }
    fn next(&mut self) -> Option<char> {
        let c = self.0.chars().next()?;
        self.0 = &self.0[c.len_utf8()..];
        Some(c)
    }
    fn hex(&mut self) -> Option<u32> {
        let s = self.0.get(..4)?;
        if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.0 = &self.0[4..];
        u32::from_str_radix(s, 16).ok()
    }
    fn string(&mut self) -> Option<String> {
        if !self.take("\"") {
            return None;
        }
        let mut s = String::new();
        loop {
            let c = match self.next()? {
                '"' => return Some(s),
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
        let before = self.0.len();
        self.0 = self.0.trim_start_matches(|c: char| c.is_ascii_digit());
        (self.0.len() < before).then_some(())
    }
    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > 32 {
            return None;
        }
        self.ws();
        if self.take("{") {
            let mut m = BTreeMap::new();
            self.ws();
            if !self.take("}") {
                loop {
                    self.ws();
                    let key = self.string()?;
                    self.ws();
                    if !self.take(":") {
                        return None;
                    }
                    if m.insert(key, self.value(depth + 1)?).is_some() {
                        return None;
                    }
                    self.ws();
                    if self.take("}") {
                        break;
                    }
                    if !self.take(",") {
                        return None;
                    }
                }
            }
            Some(Json::Obj(m))
        } else if self.take("[") {
            self.ws();
            if !self.take("]") {
                loop {
                    self.value(depth + 1)?;
                    self.ws();
                    if self.take("]") {
                        break;
                    }
                    if !self.take(",") {
                        return None;
                    }
                }
            }
            Some(Json::Array)
        } else if self.0.starts_with('"') {
            self.string().map(Json::Str)
        } else if self.take("true") {
            Some(Json::Bool(true))
        } else if self.take("false") {
            Some(Json::Bool(false))
        } else if self.take("null") {
            Some(Json::Null)
        } else {
            let orig = self.0;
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
            Some(Json::Num(orig[..orig.len() - self.0.len()].into()))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
        ] {
            assert!(parse(s).is_none())
        }
        assert!(matches!(parse("\"\\ud83d\\ude00\""),Some(Json::Str(s)) if s=="😀"));
    }
}
