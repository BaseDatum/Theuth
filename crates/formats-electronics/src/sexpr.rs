//! Span-preserving S-expression parser for KiCad files. Every node keeps its byte span in the source so edits can
//! splice the original text and leave the rest of the file byte-identical.

use formats::FmtError;

#[derive(Debug, Clone)]
pub enum Node {
    List {
        items: Vec<Node>,
        span: (usize, usize),
    },
    Atom {
        text: String,
        quoted: bool,
        span: (usize, usize),
    },
}

impl Node {
    pub fn span(&self) -> (usize, usize) {
        match self {
            Node::List { span, .. } | Node::Atom { span, .. } => *span,
        }
    }

    pub fn items(&self) -> &[Node] {
        match self {
            Node::List { items, .. } => items,
            Node::Atom { .. } => &[],
        }
    }

    pub fn atom(&self) -> Option<&str> {
        match self {
            Node::Atom { text, .. } => Some(text),
            Node::List { .. } => None,
        }
    }

    /// The first atom of a list (its keyword).
    pub fn head(&self) -> Option<&str> {
        self.items().first().and_then(Node::atom)
    }

    pub fn is(&self, name: &str) -> bool {
        self.head() == Some(name)
    }

    /// Child lists whose head is `name`.
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.items().iter().filter(move |n| n.is(name))
    }

    /// First child list whose head is `name`.
    pub fn get(&self, name: &str) -> Option<&Node> {
        self.items().iter().find(|n| n.is(name))
    }

    /// Atom at position `i` (0 = head).
    pub fn str_at(&self, i: usize) -> Option<&str> {
        self.items().get(i).and_then(Node::atom)
    }

    pub fn f64_at(&self, i: usize) -> Option<f64> {
        self.str_at(i).and_then(|s| s.parse().ok())
    }

    /// `(name value)` → value as string.
    pub fn val(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(|n| n.str_at(1))
    }

    pub fn val_f64(&self, name: &str) -> Option<f64> {
        self.get(name).and_then(|n| n.f64_at(1))
    }

    /// Whether a bare flag atom (e.g. `hide`, `power`, `locked`) is a direct child, or `(flag yes)` is present.
    pub fn flag(&self, name: &str) -> bool {
        self.items().iter().skip(1).any(|n| match n {
            Node::Atom {
                text,
                quoted: false,
                ..
            } => text == name,
            Node::List { .. } => n.is(name) && n.str_at(1).is_none_or(|v| v == "yes"),
            _ => false,
        })
    }

    /// `(at x y [rot])`.
    pub fn at(&self) -> Option<(f64, f64, f64)> {
        let a = self.get("at")?;
        Some((a.f64_at(1)?, a.f64_at(2)?, a.f64_at(3).unwrap_or(0.0)))
    }

    /// `(name x y)` as a point.
    pub fn xy(&self, name: &str) -> Option<(f64, f64)> {
        let a = self.get(name)?;
        Some((a.f64_at(1)?, a.f64_at(2)?))
    }

    /// `(property "Key" "Value" ...)` lookups.
    pub fn property(&self, key: &str) -> Option<&str> {
        self.all("property")
            .find(|p| p.str_at(1) == Some(key))
            .and_then(|p| p.str_at(2))
    }
}

/// Parse a whole file; the result is the top-level list.
pub fn parse(src: &str) -> Result<Node, FmtError> {
    let b = src.as_bytes();
    let mut i = 0usize;
    let mut stack: Vec<(Vec<Node>, usize)> = Vec::new();
    let mut root: Option<Node> = None;
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'(' => {
                stack.push((Vec::new(), i));
                i += 1;
            }
            b')' => {
                let (items, start) = stack
                    .pop()
                    .ok_or_else(|| FmtError::Parse(format!("unbalanced ')' at byte {i}")))?;
                let node = Node::List {
                    items,
                    span: (start, i + 1),
                };
                i += 1;
                match stack.last_mut() {
                    Some((parent, _)) => parent.push(node),
                    None => {
                        if root.is_none() {
                            root = Some(node);
                        }
                    }
                }
            }
            b'"' => {
                let start = i;
                i += 1;
                let mut s = String::new();
                let mut seg = i;
                loop {
                    if i >= b.len() {
                        return Err(FmtError::Parse(format!(
                            "unterminated string at byte {start}"
                        )));
                    }
                    match b[i] {
                        b'"' => break,
                        b'\\' if i + 1 < b.len() => {
                            s.push_str(&src[seg..i]);
                            let e = b[i + 1];
                            s.push(match e {
                                b'n' => '\n',
                                b't' => '\t',
                                b'r' => '\r',
                                _ => e as char,
                            });
                            i += 2;
                            seg = i;
                            continue;
                        }
                        _ => i += 1,
                    }
                }
                s.push_str(&src[seg..i]);
                i += 1;
                let node = Node::Atom {
                    text: s,
                    quoted: true,
                    span: (start, i),
                };
                match stack.last_mut() {
                    Some((parent, _)) => parent.push(node),
                    None => return Err(FmtError::Parse("string outside a list".into())),
                }
            }
            _ => {
                let start = i;
                while i < b.len()
                    && !matches!(b[i], b' ' | b'\t' | b'\r' | b'\n' | b'(' | b')' | b'"')
                {
                    i += 1;
                }
                let node = Node::Atom {
                    text: src[start..i].to_string(),
                    quoted: false,
                    span: (start, i),
                };
                match stack.last_mut() {
                    Some((parent, _)) => parent.push(node),
                    None => {
                        return Err(FmtError::Parse(format!(
                            "atom outside a list at byte {start}"
                        )))
                    }
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err(FmtError::Parse(
            "unexpected end of file: unclosed '('".into(),
        ));
    }
    root.ok_or_else(|| FmtError::Parse("empty file".into()))
}

/// Quote a string for an S-expression.
pub fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            _ => o.push(c),
        }
    }
    o.push('"');
    o
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_with_spans() {
        let src = "(a (b \"x \\\"y\\\"\") (at 1 2.5 90) hide)";
        let n = super::parse(src).unwrap();
        assert_eq!(n.head(), Some("a"));
        let b = n.get("b").unwrap();
        assert_eq!(b.str_at(1), Some("x \"y\""));
        let (s, e) = b.items()[1].span();
        assert_eq!(&src[s..e], "\"x \\\"y\\\"\"");
        assert_eq!(n.at(), Some((1.0, 2.5, 90.0)));
        assert!(n.flag("hide"));
        assert!(super::parse("(a (b)").is_err());
    }
}
