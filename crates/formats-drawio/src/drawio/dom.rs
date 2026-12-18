//! A tiny ordered XML DOM: keeps element order, attribute order and text, so an
//! edited draw.io file round-trips everything we did not touch.

use formats::FmtError;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Element(Element),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Element {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn set_attr(&mut self, key: &str, value: &str) {
        match self.attrs.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value.to_string(),
            None => self.attrs.push((key.to_string(), value.to_string())),
        }
    }

    pub fn remove_attr(&mut self, key: &str) {
        self.attrs.retain(|(k, _)| k != key);
    }

    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut Element> {
        self.children.iter_mut().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    pub fn child(&self, name: &str) -> Option<&Element> {
        self.elements().find(|e| e.name == name)
    }

    pub fn child_mut(&mut self, name: &str) -> Option<&mut Element> {
        self.elements_mut().find(|e| e.name == name)
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        for c in &self.children {
            match c {
                Node::Text(t) => s.push_str(t),
                Node::Element(e) => s.push_str(&e.text()),
            }
        }
        s
    }

    pub fn write(&self, out: &mut String) {
        out.push('<');
        out.push_str(&self.name);
        for (k, v) in &self.attrs {
            out.push(' ');
            out.push_str(k);
            out.push_str("=\"");
            escape_into(v, true, out);
            out.push('"');
        }
        if self.children.is_empty() {
            out.push_str("/>");
            return;
        }
        out.push('>');
        for c in &self.children {
            match c {
                Node::Text(t) => escape_into(t, false, out),
                Node::Element(e) => e.write(out),
            }
        }
        out.push_str("</");
        out.push_str(&self.name);
        out.push('>');
    }

    pub fn to_xml(&self) -> String {
        let mut s = String::new();
        self.write(&mut s);
        s
    }
}

pub fn escape_into(s: &str, attr: bool, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\n' if attr => out.push_str("&#10;"),
            '\r' if attr => out.push_str("&#13;"),
            '\t' if attr => out.push_str("&#9;"),
            c => out.push(c),
        }
    }
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    escape_into(s, true, &mut o);
    o
}

fn convert(node: roxmltree::Node) -> Element {
    let tag = node.tag_name();
    let name = match node.lookup_prefix(tag.namespace().unwrap_or("")) {
        Some(p) if !p.is_empty() && tag.namespace().is_some() => format!("{p}:{}", tag.name()),
        _ => tag.name().to_string(),
    };
    let mut attrs = Vec::new();
    for ns in node.namespaces() {
        // Only namespaces declared on this element.
        if node
            .parent_element()
            .map(|p| p.namespaces().any(|q| q == ns))
            .unwrap_or(false)
        {
            continue;
        }
        match ns.name() {
            Some(n) => attrs.push((format!("xmlns:{n}"), ns.uri().to_string())),
            None => attrs.push(("xmlns".to_string(), ns.uri().to_string())),
        }
    }
    for a in node.attributes() {
        let key = match a.namespace().and_then(|ns| node.lookup_prefix(ns)) {
            Some(p) if !p.is_empty() => format!("{p}:{}", a.name()),
            _ => a.name().to_string(),
        };
        attrs.push((key, a.value().to_string()));
    }
    let mut children = Vec::new();
    for c in node.children() {
        if c.is_element() {
            children.push(Node::Element(convert(c)));
        } else if c.is_text()
            && let Some(t) = c.text()
        {
            children.push(Node::Text(t.to_string()));
        }
    }
    Element {
        name,
        attrs,
        children,
    }
}

pub fn parse(xml: &str) -> Result<Element, FmtError> {
    let opts = roxmltree::ParsingOptions {
        allow_dtd: true,
        nodes_limit: u32::MAX,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, opts)
        .map_err(|e| FmtError::Parse(format!("xml: {e}")))?;
    Ok(convert(doc.root_element()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_order_and_escapes() {
        let src = r#"<a z="1" b="x &amp; &quot;y&quot;"><c/>t&lt;<d e="&#10;"/></a>"#;
        let e = parse(src).unwrap();
        let out = e.to_xml();
        assert_eq!(parse(&out).unwrap(), e);
        assert!(out.starts_with(r#"<a z="1" b="x &amp; &quot;y&quot;">"#));
    }
}
