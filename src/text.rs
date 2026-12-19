// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The text format of the metadata: `name { key = value ... section { ... } }`, with `#` comments,
//! integers, quoted strings and lists. The text is hostile: nesting, entry counts and list lengths
//! are capped, and a syntax error gives `None`.

const MAX_DEPTH: usize = 12;
const MAX_ENTRIES: usize = 250_000;
const MAX_LIST: usize = 100_000;

/// A value after `=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    Int(i64),
    Str(String),
    List(Vec<Value>),
}

/// An entry of a section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Item {
    Value(Value),
    Section(Node),
}

/// A section: its entries in file order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Node {
    pub(crate) entries: Vec<(String, Item)>,
}

impl Node {
    pub(crate) fn section(&self, key: &str) -> Option<&Node> {
        self.entries.iter().find_map(|(k, item)| match item {
            Item::Section(node) if k == key => Some(node),
            _ => None,
        })
    }

    fn value(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find_map(|(k, item)| match item {
            Item::Value(value) if k == key => Some(value),
            _ => None,
        })
    }

    pub(crate) fn int(&self, key: &str) -> Option<i64> {
        match self.value(key)? {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub(crate) fn uint(&self, key: &str) -> Option<u64> {
        u64::try_from(self.int(key)?).ok()
    }

    pub(crate) fn str(&self, key: &str) -> Option<&str> {
        match self.value(key)? {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn list(&self, key: &str) -> Option<&[Value]> {
        match self.value(key)? {
            Value::List(list) => Some(list),
            _ => None,
        }
    }

    /// The strings of a list such as `status`, ignoring other values.
    pub(crate) fn strings(&self, key: &str) -> Vec<&str> {
        self.list(key)
            .unwrap_or_default()
            .iter()
            .filter_map(|v| match v {
                Value::Str(s) => Some(s.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Appends every string in this section and the ones inside it, lists included, except the
    /// values of the key `skip`. The parser bounds the depth.
    pub(crate) fn collect_strings(&self, skip: &str, out: &mut Vec<String>) {
        fn value(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Str(s) => out.push(s.clone()),
                Value::List(list) => list.iter().for_each(|v| value(v, out)),
                Value::Int(_) => {}
            }
        }
        for (key, item) in &self.entries {
            match item {
                Item::Value(v) if key != skip => value(v, out),
                Item::Value(_) => {}
                Item::Section(node) => node.collect_strings(skip, out),
            }
        }
    }

    /// The sections directly inside, with their names.
    pub(crate) fn sections(&self) -> impl Iterator<Item = (&str, &Node)> {
        self.entries.iter().filter_map(|(k, item)| match item {
            Item::Section(node) => Some((k.as_str(), node)),
            Item::Value(_) => None,
        })
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    entries: usize,
}

/// Parses the metadata text; `None` when it is not valid or exceeds a limit.
pub(crate) fn parse(text: &str) -> Option<Node> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
        entries: 0,
    };
    parser.section(0, true)
}

fn is_key(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-')
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) {
        self.pos = self.pos.saturating_add(1);
    }

    fn skip(&mut self) {
        while let Some(byte) = self.peek() {
            if byte == b'#' {
                while self.peek().is_some_and(|b| b != b'\n') {
                    self.bump();
                }
            } else if byte.is_ascii_whitespace() || byte == 0 {
                self.bump();
            } else {
                break;
            }
        }
    }

    /// Entries up to `}` (or the end, at the top level).
    fn section(&mut self, depth: usize, top: bool) -> Option<Node> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut node = Node::default();
        loop {
            self.skip();
            match self.peek() {
                None if top => return Some(node),
                Some(b'}') if !top => {
                    self.bump();
                    return Some(node);
                }
                Some(byte) if is_key(byte) => {}
                _ => return None,
            }
            self.entries = self.entries.checked_add(1)?;
            if self.entries > MAX_ENTRIES {
                return None;
            }
            let start = self.pos;
            while self.peek().is_some_and(is_key) {
                self.bump();
            }
            let key = String::from_utf8_lossy(self.bytes.get(start..self.pos)?).into_owned();
            self.skip();
            let item = match self.peek()? {
                b'=' => {
                    self.bump();
                    Item::Value(self.value(depth)?)
                }
                b'{' => {
                    self.bump();
                    Item::Section(self.section(depth.checked_add(1)?, false)?)
                }
                _ => return None,
            };
            node.entries.push((key, item));
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.skip();
        match self.peek()? {
            b'"' => {
                self.bump();
                let mut out = Vec::new();
                loop {
                    let byte = self.peek()?;
                    self.bump();
                    match byte {
                        b'"' => break,
                        b'\\' => {
                            out.push(self.peek()?);
                            self.bump();
                        }
                        other => out.push(other),
                    }
                }
                Some(Value::Str(String::from_utf8_lossy(&out).into_owned()))
            }
            b'[' => {
                self.bump();
                let mut list = Vec::new();
                loop {
                    self.skip();
                    match self.peek()? {
                        b']' => {
                            self.bump();
                            return Some(Value::List(list));
                        }
                        b',' => self.bump(),
                        _ => {
                            if list.len() >= MAX_LIST {
                                return None;
                            }
                            list.push(self.value(depth.checked_add(1)?)?);
                        }
                    }
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = self.pos;
                self.bump();
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.bump();
                }
                let text = std::str::from_utf8(self.bytes.get(start..self.pos)?).ok()?;
                Some(Value::Int(text.parse().ok()?))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sections_lists_comments_and_escapes() {
        let node = parse(
            "vg { # a comment\n id = \"a\\\"b\"\n n = -3\n l = [ \"x\", 4,\n \"y\" ]\n s { k = 1 } }\ncontents = \"t\"\n",
        )
        .unwrap();
        let vg = node.section("vg").unwrap();
        assert_eq!(vg.str("id"), Some("a\"b"));
        assert_eq!(vg.int("n"), Some(-3));
        assert_eq!(vg.list("l").unwrap().len(), 3);
        assert_eq!(vg.section("s").unwrap().uint("k"), Some(1));
        assert_eq!(node.str("contents"), Some("t"));
    }

    #[test]
    fn hostile_text_is_refused_not_followed() {
        assert!(parse(&"a {".repeat(200)).is_none());
        assert!(parse("a { b = ").is_none());
        assert!(parse("a = \"unterminated").is_none());
        assert!(parse("a = [[[[[[[[[[[[[[[[[[[[[[[[1]]]]]]]]]]]]]]]]]]]]]]]]").is_none());
        assert!(parse("}").is_none());
        assert!(parse("x = 99999999999999999999").is_none());
    }
}
