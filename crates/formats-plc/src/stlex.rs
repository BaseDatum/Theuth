//! IEC 61131-3 Structured Text tokenizer. Comments (`(* *)` nested, `/* */`, `//`) and pragmas (`{...}`) are
//! skipped; every token keeps its byte span and 1-based line so edits can splice the source.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tk {
    /// Identifier or keyword (keywords are matched case-insensitively by the parser).
    Ident,
    /// Number, typed literal (`T#5s`, `INT#3`, `16#FF`), or direct address (`%IX0.1`).
    Lit,
    /// `'...'` or `"..."`.
    Str,
    /// Operator / punctuation.
    Op,
}

#[derive(Clone, Debug)]
pub struct Tok {
    pub kind: Tk,
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

impl Tok {
    pub fn is(&self, kw: &str) -> bool {
        self.kind == Tk::Ident && self.text.eq_ignore_ascii_case(kw)
    }
    pub fn op(&self, op: &str) -> bool {
        self.kind == Tk::Op && self.text == op
    }
}

const DATEISH: &[&str] = &[
    "D",
    "DATE",
    "DT",
    "DATE_AND_TIME",
    "TOD",
    "TIME_OF_DAY",
    "LDT",
    "LDATE",
    "LTOD",
    "LDATE_AND_TIME",
    "LTIME_OF_DAY",
];

/// Tokenize `src`. Never fails: unknown bytes become single-char operator tokens.
pub fn lex(src: &str) -> Vec<Tok> {
    let b = src.as_bytes();
    let n = b.len();
    let mut i = 0;
    let mut line = 1;
    let mut out = Vec::new();
    let count_lines = |s: usize, e: usize| src[s..e].bytes().filter(|&c| c == b'\n').count();
    while i < n {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Comments and pragmas.
        if c == b'(' && i + 1 < n && b[i + 1] == b'*' {
            let s = i;
            let mut depth = 0;
            while i < n {
                if b[i] == b'(' && i + 1 < n && b[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && i + 1 < n && b[i + 1] == b')' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            line += count_lines(s, i.min(n));
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            let s = i;
            i += 2;
            while i < n && !(b[i] == b'*' && i + 1 < n && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            line += count_lines(s, i);
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'{' {
            let s = i;
            while i < n && b[i] != b'}' {
                i += 1;
            }
            i = (i + 1).min(n);
            line += count_lines(s, i);
            continue;
        }
        let start = i;
        let tline = line;
        let kind;
        if c == b'\'' || c == b'"' {
            i += 1;
            while i < n && b[i] != c {
                if b[i] == b'$' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(n);
            line += count_lines(start, i);
            kind = Tk::Str;
        } else if c == b'%' && i + 1 < n && b[i + 1].is_ascii_alphabetic() {
            i += 1;
            while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'*') {
                i += 1;
            }
            kind = Tk::Lit;
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] >= 0x80) {
                i += 1;
            }
            if i < n && b[i] == b'#' {
                let prefix = &src[start..i];
                let dateish = DATEISH.iter().any(|d| d.eq_ignore_ascii_case(prefix));
                i += 1;
                if i < n && (b[i] == b'\'' || b[i] == b'"') {
                    let q = b[i];
                    i += 1;
                    while i < n && b[i] != q {
                        i += 1;
                    }
                    i = (i + 1).min(n);
                } else {
                    let lit_start = i;
                    while i < n {
                        let d = b[i];
                        let ok = d.is_ascii_alphanumeric()
                            || d == b'_'
                            || d == b'#'
                            || (d == b'.' && i + 1 < n && b[i + 1].is_ascii_digit())
                            || ((d == b'-' || d == b'+') && (i == lit_start || dateish))
                            || (d == b':' && dateish);
                        if !ok {
                            break;
                        }
                        i += 1;
                    }
                }
                kind = Tk::Lit;
            } else {
                kind = Tk::Ident;
            }
        } else if c.is_ascii_digit() {
            while i < n && (b[i].is_ascii_digit() || b[i] == b'_') {
                i += 1;
            }
            if i < n && b[i] == b'#' {
                i += 1;
                while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.') {
                    i += 1;
                }
            } else {
                if i + 1 < n && b[i] == b'.' && b[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < n && (b[i].is_ascii_digit() || b[i] == b'_') {
                        i += 1;
                    }
                }
                if i < n && (b[i] == b'e' || b[i] == b'E') {
                    let mut j = i + 1;
                    if j < n && (b[j] == b'+' || b[j] == b'-') {
                        j += 1;
                    }
                    if j < n && b[j].is_ascii_digit() {
                        i = j;
                        while i < n && b[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
            }
            kind = Tk::Lit;
        } else {
            const OPS: [&str; 7] = [":=", "=>", "<=", ">=", "<>", "**", ".."];
            let rest = &src[i..];
            let mut matched = None;
            for op in OPS {
                if rest.starts_with(op) {
                    matched = Some(op.len());
                    break;
                }
            }
            i += matched.unwrap_or_else(|| rest.chars().next().map(char::len_utf8).unwrap_or(1));
            kind = Tk::Op;
        }
        out.push(Tok {
            kind,
            text: src[start..i].to_string(),
            start,
            end: i,
            line: tline,
        });
    }
    out
}

/// Rename every identifier token equal (case-insensitively) to `from` in `src`, skipping identifiers that follow a
/// `.` (member access of another object) and formal parameter names (`name :=` / `name =>` inside a call).
/// Returns the new text and the number of replacements.
pub fn rename_ident(src: &str, from: &str, to: &str) -> (String, usize) {
    let toks = lex(src);
    let mut out = String::with_capacity(src.len());
    let mut last = 0;
    let mut n = 0;
    let mut paren_depth = 0i32;
    for (k, t) in toks.iter().enumerate() {
        if t.op("(") {
            paren_depth += 1;
        } else if t.op(")") {
            paren_depth -= 1;
        }
        if t.kind != Tk::Ident || !t.text.eq_ignore_ascii_case(from) {
            continue;
        }
        if k > 0 && toks[k - 1].op(".") {
            continue;
        }
        if paren_depth > 0 && toks.get(k + 1).is_some_and(|x| x.op(":=") || x.op("=>")) {
            continue;
        }
        out.push_str(&src[last..t.start]);
        out.push_str(to);
        last = t.end;
        n += 1;
    }
    out.push_str(&src[last..]);
    (out, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_literals_comments_and_pragmas() {
        let t = lex(
            "(* a (* nested *) *) {external} x := T#1h_2m + 16#FF; // c\n d := DT#2020-01-01-12:00:00; %IX0.1 'it$'s'",
        );
        let texts: Vec<&str> = t.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "x",
                ":=",
                "T#1h_2m",
                "+",
                "16#FF",
                ";",
                "d",
                ":=",
                "DT#2020-01-01-12:00:00",
                ";",
                "%IX0.1",
                "'it$'s'"
            ]
        );
        assert_eq!(t[6].line, 2);
    }

    #[test]
    fn rename_skips_members_and_formals() {
        let (s, n) = rename_ident(
            "cnt := cnt + 1; fb(cnt := cnt); x.cnt := CNT;",
            "cnt",
            "count",
        );
        assert_eq!(s, "count := count + 1; fb(cnt := count); x.cnt := count;");
        assert_eq!(n, 4);
    }
}
