//! JSON tree for Codex: ordered duplicate properties, last-property lookup.
//!
//! serde_json's `deserialize_any` can present arbitrary-precision numbers as
//! private maps indistinguishable from real objects. `RawValue` also has a
//! reserved-name restriction while scanning nested objects. Instead, this small
//! structural scanner delegates every string and primitive to serde_json, and
//! never interprets a property name as an internal sentinel.
use serde::de::Error as _;
use serde_json::{Number, Value};

#[derive(Debug)]
pub(super) enum Node {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
}

pub(super) fn parse(text: &str) -> Result<Node, serde_json::Error> {
    let mut parser = Parser { text, pos: 0 };
    let result = parser.value(0)?;
    parser.whitespace();
    if parser.pos != text.len() { return Err(invalid()); }
    Ok(result)
}

fn invalid() -> serde_json::Error { serde_json::Error::custom("invalid JSON") }

struct Parser<'a> { text: &'a str, pos: usize }

impl Parser<'_> {
    fn whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) { self.pos += 1; }
    }
    fn peek(&self) -> Option<u8> { self.text.as_bytes().get(self.pos).copied() }
    fn take(&mut self, byte: u8) -> bool {
        self.whitespace();
        if self.peek() == Some(byte) { self.pos += 1; true } else { false }
    }
    fn string(&mut self) -> Result<String, serde_json::Error> {
        let start = self.pos;
        if self.peek() != Some(b'"') { return Err(invalid()); }
        self.pos += 1;
        while let Some(byte) = self.peek() {
            self.pos += 1;
            match byte {
                b'"' => return serde_json::from_str(&self.text[start..self.pos]),
                b'\\' => { if self.peek().is_none() { return Err(invalid()); } self.pos += 1; }
                _ => {}
            }
        }
        Err(invalid())
    }
    fn value(&mut self, depth: usize) -> Result<Node, serde_json::Error> {
        self.whitespace();
        match self.peek() {
            Some(b'{' | b'[') => {
                // serde_json starts at 128 and rejects the 128th container.
                if depth >= 127 { return Err(invalid()); }
                if self.peek() == Some(b'{') { self.object(depth + 1) } else { self.array(depth + 1) }
            }
            Some(b'"') => self.string().map(Node::String),
            Some(_) => {
                let start = self.pos;
                while !matches!(self.peek(), None | Some(b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}')) { self.pos += 1; }
                let value: Value = serde_json::from_str(&self.text[start..self.pos])?;
                match value {
                    Value::Null => Ok(Node::Null),
                    Value::Bool(v) => Ok(Node::Bool(v)),
                    Value::Number(v) => Ok(Node::Number(v)),
                    _ => Err(invalid()),
                }
            }
            None => Err(invalid()),
        }
    }
    fn array(&mut self, depth: usize) -> Result<Node, serde_json::Error> {
        self.pos += 1;
        let mut items = Vec::new();
        if self.take(b']') { return Ok(Node::Array(items)); }
        loop {
            items.push(self.value(depth)?);
            if self.take(b']') { break; }
            if !self.take(b',') { return Err(invalid()); }
        }
        Ok(Node::Array(items))
    }
    fn object(&mut self, depth: usize) -> Result<Node, serde_json::Error> {
        self.pos += 1;
        let mut properties = Vec::new();
        if self.take(b'}') { return Ok(Node::Object(properties)); }
        loop {
            self.whitespace();
            let key = self.string()?;
            if !self.take(b':') { return Err(invalid()); }
            properties.push((key, self.value(depth)?));
            if self.take(b'}') { break; }
            if !self.take(b',') { return Err(invalid()); }
        }
        Ok(Node::Object(properties))
    }
}

impl Node {
    pub(super) fn get(&self, name: &str) -> Option<&Node> {
        self.as_object()?.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value)
    }
    pub(super) fn as_object(&self) -> Option<&[(String, Node)]> {
        if let Self::Object(value) = self { Some(value) } else { None }
    }
    pub(super) fn as_array(&self) -> Option<&[Node]> {
        if let Self::Array(value) = self { Some(value) } else { None }
    }
    pub(super) fn as_str(&self) -> Option<&str> {
        if let Self::String(value) = self { Some(value) } else { None }
    }
    pub(super) fn as_f64(&self) -> Option<f64> {
        if let Self::Number(value) = self { value.as_f64() } else { None }
    }
    pub(super) fn as_i64(&self) -> Option<i64> {
        if let Self::Number(value) = self { value.as_i64() } else { None }
    }
    pub(super) fn as_bool(&self) -> Option<bool> {
        if let Self::Bool(value) = self { Some(*value) } else { None }
    }
    pub(super) fn is_null(&self) -> bool { matches!(self, Self::Null) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collapse(node: Node) -> Value {
        match node {
            Node::Null => Value::Null,
            Node::Bool(v) => Value::Bool(v),
            Node::Number(v) => Value::Number(v),
            Node::String(v) => Value::String(v),
            Node::Array(v) => Value::Array(v.into_iter().map(collapse).collect()),
            Node::Object(v) => Value::Object(v.into_iter().map(|(k, v)| (k, collapse(v))).collect()),
        }
    }
    fn compare(text: &str) {
        let reference = serde_json::from_str::<Value>(text);
        let actual = parse(text);
        assert_eq!(actual.is_ok(), reference.is_ok(), "{text:?}: actual={actual:?}, reference={reference:?}");
        if let (Ok(node), Ok(value)) = (actual, reference) { assert_eq!(collapse(node), value, "{text:?}"); }
    }

    #[test]
    fn validates_full_document_and_numeric_boundaries_like_serde() {
        for text in ["", "  ", "null", "true", "false", "0", "-0", "0.5", "-1e-999", "1e400", "-1e400", "18446744073709551615", "18446744073709551616", "-9223372036854775809", "1.", "01", "+1", "NaN", "[1,]", "{\"a\":1,}", "true false", "[1 2]", "{\"x\":1}x", "\"\\uD800\"", "\"\\q\"", "\"a\n\"", "{\"x\":1e400,\"x\":2}", "{\"x\":1,\"x\":[0,]}"] { compare(text); }
        for depth in 0..=132 {
            compare(&format!("{}0{}", "[".repeat(depth), "]".repeat(depth)));
            compare(&format!("{}0{}", "{\"x\":".repeat(depth), "}".repeat(depth)));
        }
    }

    #[test]
    fn deterministic_mutations_match_serde_validation_and_values() {
        // Exercise malformed as well as valid inputs without any network or fuzz dependency.
        let seeds = [r#"{"a":[1,2,{"b":"x\\\"y","c":true}],"a":null}"#, r#"[0.1,-0,1e20,1e-20,12345678901234567890,"é😀\\u0061"]"#, r#"{"x":1,"y":{"z":[false,null,3]}}"#];
        let alphabet = b"{}[],:\"\\0123456789.-+eE truefalsnul\t\nxyz";
        let mut state = 0x52f1_a7d3_u64;
        for seed in seeds {
            for _ in 0..20_000 {
                let mut bytes = seed.as_bytes().to_vec();
                for _ in 0..1 + (state as usize % 4) {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let pos = (state as usize) % (bytes.len() + 1);
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let ch = alphabet[(state as usize) % alphabet.len()];
                    match (state >> 32) % 3 {
                        0 => bytes.insert(pos, ch),
                        1 if pos < bytes.len() => { bytes.remove(pos); },
                        _ if pos < bytes.len() => bytes[pos] = ch,
                        _ => {}
                    }
                }
                if let Ok(text) = std::str::from_utf8(&bytes) { compare(text); }
            }
        }
    }

    #[test]
    fn private_sentinel_names_are_ordinary_properties() {
        let text = r#"{"$serde_json::private::Number":{"used":0.2},"$serde_json::private::RawValue":{"used":0.3},"\u0024serde_json::private::Number":{"used":0.4}}"#;
        let node = parse(text).unwrap();
        let fields = node.as_object().unwrap();
        assert_eq!(fields.len(), 3);
        assert_eq!(node.get("$serde_json::private::Number").unwrap().get("used").unwrap().as_f64(), Some(0.4));
        assert_eq!(fields[0].1.get("used").unwrap().as_f64(), Some(0.2));
        assert_eq!(fields[1].1.get("used").unwrap().as_f64(), Some(0.3));
    }
}
