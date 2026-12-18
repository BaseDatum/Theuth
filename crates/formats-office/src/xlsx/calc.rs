//! A small formula evaluator so created workbooks carry cached results (readers that do not recalculate — calamine,
//! Quick Look, theuth's own reader — then show values, not zeros). Covers numbers, same-sheet cell refs, `+ - * /`,
//! parentheses, unary minus and SUM / AVERAGE / MIN / MAX / COUNT / PRODUCT over refs and ranges. Anything else is
//! left without a cached result (Excel recalculates on open).

use std::collections::HashMap;

use super::a1;

/// Known cell values of one sheet, 0-based (row, col); NaN = a formula cell whose result is not known (yet).
pub type Values = HashMap<(u32, u16), f64>;

/// Evaluate `formula` (with or without a leading `=`) against `vals`. `None` when unsupported or a ref is unknown.
pub fn eval(formula: &str, vals: &Values) -> Option<f64> {
    let src = formula.trim().trim_start_matches('=');
    let toks = lex(src)?;
    let mut p = Parser {
        toks: &toks,
        i: 0,
        vals,
    };
    let v = p.expr()?;
    (p.i == toks.len() && v.is_finite()).then_some(v)
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ref(String),
    Func(String),
    Op(char),
}

fn lex(s: &str) -> Option<Vec<Tok>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() || c == '.' {
            let st = i;
            while i < b.len() && ((b[i] as char).is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            out.push(Tok::Num(s[st..i].parse().ok()?));
        } else if c.is_ascii_alphabetic() || c == '$' {
            let st = i;
            while i < b.len()
                && ((b[i] as char).is_ascii_alphanumeric() || b[i] == b'$' || b[i] == b':')
            {
                i += 1;
            }
            let w = &s[st..i];
            if i < b.len() && b[i] == b'(' {
                out.push(Tok::Func(w.to_ascii_uppercase()));
            } else {
                out.push(Tok::Ref(w.to_string()));
            }
        } else if "+-*/(),".contains(c) {
            out.push(Tok::Op(c));
            i += 1;
        } else {
            return None;
        }
    }
    Some(out)
}

struct Parser<'a> {
    toks: &'a [Tok],
    i: usize,
    vals: &'a Values,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i)
    }
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(&Tok::Op(c)) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        loop {
            if self.eat('+') {
                v += self.term()?;
            } else if self.eat('-') {
                v -= self.term()?;
            } else {
                return Some(v);
            }
        }
    }
    fn term(&mut self) -> Option<f64> {
        let mut v = self.unary()?;
        loop {
            if self.eat('*') {
                v *= self.unary()?;
            } else if self.eat('/') {
                let d = self.unary()?;
                if d == 0.0 {
                    return None;
                }
                v /= d;
            } else {
                return Some(v);
            }
        }
    }
    fn unary(&mut self) -> Option<f64> {
        if self.eat('-') {
            return Some(-self.unary()?);
        }
        if self.eat('+') {
            return self.unary();
        }
        self.atom()
    }
    fn atom(&mut self) -> Option<f64> {
        match self.peek()?.clone() {
            Tok::Num(n) => {
                self.i += 1;
                Some(n)
            }
            Tok::Ref(r) => {
                self.i += 1;
                if r.contains(':') {
                    return None;
                }
                let (row, col) = a1::cell(&r).ok()?;
                self.vals.get(&(row, col)).copied()
            }
            Tok::Op('(') => {
                self.i += 1;
                let v = self.expr()?;
                self.eat(')').then_some(v)
            }
            Tok::Func(name) => {
                self.i += 1;
                if !self.eat('(') {
                    return None;
                }
                let mut nums = Vec::new();
                if !self.eat(')') {
                    loop {
                        self.arg(&mut nums)?;
                        if self.eat(')') {
                            break;
                        }
                        if !self.eat(',') {
                            return None;
                        }
                    }
                }
                let n = nums.len() as f64;
                match name.as_str() {
                    "SUM" => Some(nums.iter().sum()),
                    "AVERAGE" if n > 0.0 => Some(nums.iter().sum::<f64>() / n),
                    "MIN" => Some(nums.iter().copied().fold(f64::INFINITY, f64::min))
                        .map(|v| if n > 0.0 { v } else { 0.0 }),
                    "MAX" => Some(nums.iter().copied().fold(f64::NEG_INFINITY, f64::max))
                        .map(|v| if n > 0.0 { v } else { 0.0 }),
                    "COUNT" => Some(n),
                    "PRODUCT" => Some(nums.iter().product()),
                    _ => None,
                }
            }
            Tok::Op(_) => None,
        }
    }
    /// A function argument: a range (numbers in it; blanks/text skipped like Excel) or an expression.
    fn arg(&mut self, nums: &mut Vec<f64>) -> Option<()> {
        if let Some(Tok::Ref(r)) = self.peek().cloned()
            && r.contains(':')
        {
            self.i += 1;
            let rc = a1::rect(&r).ok()?;
            if u64::from(rc.rows()) * u64::from(rc.cols()) > 1_000_000 {
                return None;
            }
            for row in rc.r0..=rc.r1 {
                for col in rc.c0..=rc.c1 {
                    if let Some(v) = self.vals.get(&(row, col)) {
                        // NaN marks a formula cell not computed yet: the range's result is unknown.
                        if v.is_nan() {
                            return None;
                        }
                        nums.push(*v);
                    }
                }
            }
            return Some(());
        }
        nums.push(self.expr()?);
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates() {
        let mut v = Values::new();
        v.insert((1, 1), 10.0);
        v.insert((1, 2), 12.5);
        assert_eq!(eval("=SUM(B2:C2)", &v), Some(22.5));
        assert_eq!(eval("=(B2+C2)/2*-1", &v), Some(-11.25));
        assert_eq!(eval("=AVERAGE(B2:C2, 1)", &v), Some(23.5 / 3.0));
        assert_eq!(eval("=VLOOKUP(1,A:B,2)", &v), None);
        assert_eq!(eval("=B2/0", &v), None);
        assert_eq!(eval("=Z9", &v), None);
    }
}
