//! Minimal project-specific JSON parser and string escaper (replaces serde/serde_json).

#[derive(Debug, Clone)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonVal::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            JsonVal::Num(n) => Some(n.round() as i64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            JsonVal::Obj(fields) => fields.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn get_str(&self, key: &str) -> String {
        self.get(key).and_then(Self::as_str).unwrap_or("").to_string()
    }

    pub fn get_str_vec(&self, key: &str) -> Vec<String> {
        self.get(key)
            .and_then(Self::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
}

pub fn parse(input: &str) -> Option<JsonVal> {
    let mut p = Parser {
        b: input.as_bytes(),
        i: 0,
    };
    let v = p.value()?;
    p.ws();
    (p.i == p.b.len()).then_some(v)
}

/// Append a JSON-quoted, properly escaped string literal to `out`.
pub fn push_quoted(out: &mut String, s: &str) {
    use std::fmt::Write;
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, prefix: &[u8]) -> bool {
        if self.b[self.i..].starts_with(prefix) {
            self.i += prefix.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<JsonVal> {
        match self.peek()? {
            b'"' => Some(JsonVal::Str(self.string()?)),
            b'{' => self.object(),
            b'[' => self.array(),
            b't' if self.eat(b"true") => Some(JsonVal::Bool(true)),
            b'f' if self.eat(b"false") => Some(JsonVal::Bool(false)),
            b'n' if self.eat(b"null") => Some(JsonVal::Null),
            b'-' | b'0'..=b'9' => {
                let start = self.i;
                self.number()?;
                let s = std::str::from_utf8(&self.b[start..self.i]).ok()?;
                Some(JsonVal::Num(s.parse().ok()?))
            }
            _ => None,
        }
    }

    fn string(&mut self) -> Option<String> {
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let start = self.i;
            while self.i < self.b.len() {
                let c = self.b[self.i];
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.i += 1;
            }
            out.push_str(std::str::from_utf8(&self.b[start..self.i]).ok()?);
            if self.i >= self.b.len() {
                return None;
            }
            match self.b[self.i] {
                b'"' => {
                    self.i += 1;
                    return Some(out);
                }
                b'\\' => {
                    self.i += 1;
                    let esc = *self.b.get(self.i)?;
                    self.i += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) && self.eat(b"\\u") {
                                let low = self.hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let cp = 0x10000
                                        + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    out.push(char::from_u32(cp)?);
                                    continue;
                                }
                            }
                            out.push(char::from_u32(code as u32).unwrap_or('\u{FFFD}'));
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        None
    }

    fn hex4(&mut self) -> Option<u16> {
        let s = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
        let val = u16::from_str_radix(s, 16).ok()?;
        self.i += 4;
        Some(val)
    }

    fn number(&mut self) -> Option<()> {
        if self.b.get(self.i) == Some(&b'-') {
            self.i += 1;
        }
        let d0 = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
        }
        if self.i == d0 {
            return None;
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            let f0 = self.i;
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
                self.i += 1;
            }
            if self.i == f0 {
                return None;
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            let e0 = self.i;
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
                self.i += 1;
            }
            if self.i == e0 {
                return None;
            }
        }
        Some(())
    }

    fn array(&mut self) -> Option<JsonVal> {
        self.i += 1;
        let mut items = Vec::new();
        if self.peek()? == b']' {
            self.i += 1;
            return Some(JsonVal::Arr(items));
        }
        loop {
            items.push(self.value()?);
            match self.peek()? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(JsonVal::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn object(&mut self) -> Option<JsonVal> {
        self.i += 1;
        let mut fields = Vec::new();
        if self.peek()? == b'}' {
            self.i += 1;
            return Some(JsonVal::Obj(fields));
        }
        loop {
            self.ws();
            let k = self.string()?;
            if self.peek()? != b':' {
                return None;
            }
            self.i += 1;
            let v = self.value()?;
            fields.push((k, v));
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Some(JsonVal::Obj(fields));
                }
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dock_and_hud_shapes_and_escapes() {
        let dock = parse(r#"[{"id":"firefox","name":"Web\u0020Browser","args":["firefox","--new"],"ignored":1.5e-2}]"#).unwrap();
        let arr = dock.as_array().unwrap();
        assert_eq!(arr[0].get_str("id"), "firefox");
        assert_eq!(arr[0].get_str("name"), "Web Browser");
        assert_eq!(arr[0].get_str_vec("args"), vec!["firefox", "--new"]);

        let hud = parse(r#"{"kind":"keys","keys":["Ctrl","Shift","\u21B5"],"ok":true,"n":null}"#).unwrap();
        assert_eq!(hud.get_str("kind"), "keys");
        assert_eq!(hud.get_str_vec("keys"), vec!["Ctrl", "Shift", "\u{21B5}"]);
        assert_eq!(hud.get("ok").and_then(JsonVal::as_bool), Some(true));
        assert!((arr[0].get("ignored").and_then(JsonVal::as_f64).unwrap() - 0.015).abs() < 1e-6);

        let mut quoted = String::new();
        push_quoted(&mut quoted, "a\"b\\c\n\x01");
        assert_eq!(quoted, "\"a\\\"b\\\\c\\n\\u0001\"");
    }
}
