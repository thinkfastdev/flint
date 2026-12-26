//! Minimal, strict, zero-dependency recursive-descent JSON parser.
//! Shared by `flint-updater` (GitHub release payloads) and `flint-cli` (`fl mcp` JSON-RPC).

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    Str(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut p = Parser {
            src: input.as_bytes(),
            pos: 0,
            depth: 0,
        };
        let val = p.parse_value()?;
        p.skip_ws();
        if p.pos != p.src.len() {
            return Err(format!("trailing bytes at offset {}", p.pos));
        }
        Ok(val)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(s) => s.parse().ok(),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(map) => map.get(key),
            _ => None,
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Self::as_str)
    }

    pub fn raw_number_or_quoted(&self) -> Option<String> {
        match self {
            Self::Number(s) => Some(s.clone()),
            Self::Str(s) => Some(json_escape(s)),
            _ => None,
        }
    }
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.src.len()
            && matches!(self.src[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("JSON nesting depth exceeded".to_owned());
        }
        let res = match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(JsonValue::Str),
            Some(b't') => self.expect_bytes(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.expect_bytes(b"false", JsonValue::Bool(false)),
            Some(b'n') => self.expect_bytes(b"null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(b) => Err(format!("unexpected byte 0x{b:02x} at offset {}", self.pos)),
            None => Err("unexpected end of JSON".to_owned()),
        };
        self.depth -= 1;
        res
    }

    fn expect_bytes(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at offset {}", self.pos))
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("expected string key at offset {}", self.pos));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at offset {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(out));
        }
        loop {
            out.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(out));
                }
                _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.src[start..self.pos])
            .map_err(|_| "invalid UTF-8 in number".to_owned())?;
        Ok(JsonValue::Number(s.to_owned()))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self
                    .peek()
                    .ok_or_else(|| "unterminated escape".to_owned())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0C'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let u1 = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&u1) {
                            if self.src[self.pos..].starts_with(b"\\u") {
                                self.pos += 2;
                                let u2 = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&u2) {
                                    let cp = 0x10000
                                        + (((u1 - 0xD800) as u32) << 10)
                                        + ((u2 - 0xDC00) as u32);
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                    continue;
                                }
                            }
                            return Err("invalid UTF-16 surrogate pair".to_owned());
                        }
                        let ch = char::from_u32(u1 as u32)
                            .ok_or_else(|| "invalid Unicode scalar".to_owned())?;
                        out.push(ch);
                    }
                    _ => return Err(format!("invalid escape '\\{}'", esc as char)),
                }
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                // Multi-byte UTF-8 sequence
                let rest = std::str::from_utf8(&self.src[self.pos..])
                    .map_err(|_| "invalid UTF-8 in string".to_owned())?;
                let ch = rest
                    .chars()
                    .next()
                    .ok_or_else(|| "unexpected EOF in UTF-8".to_owned())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.src.len() {
            return Err("truncated \\uXXXX escape".to_owned());
        }
        let s = std::str::from_utf8(&self.src[self.pos..self.pos + 4])
            .map_err(|_| "invalid \\uXXXX bytes".to_owned())?;
        let val = u16::from_str_radix(s, 16).map_err(|_| format!("invalid hex escape '\\u{s}'"))?;
        self.pos += 4;
        Ok(val)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_json_unicode_and_resists_key_spoofing() {
        let raw = r#"{"jsonrpc":"2.0","params":{"name":"search_files","arguments":{"query":"\"id\":99 \u0130stanbul \u015firket \uD83D\uDE00","limit":10}},"id":"req-1"}"#;
        let v = JsonValue::parse(raw).unwrap();
        assert_eq!(v.get_str("id"), Some("req-1"));
        let args = v.get("params").unwrap().get("arguments").unwrap();
        assert_eq!(args.get("limit").and_then(JsonValue::as_u64), Some(10));
        assert_eq!(args.get_str("query"), Some("\"id\":99 İstanbul şirket 😀"));
    }

    #[test]
    fn rejects_deep_nesting_and_trailing_garbage() {
        let deep = format!("{}{}", "[".repeat(80), "]".repeat(80));
        assert!(JsonValue::parse(&deep).is_err());
        assert!(JsonValue::parse(r#"{"a":1} trailing"#).is_err());
    }
}
