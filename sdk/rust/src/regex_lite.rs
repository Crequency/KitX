//! 面向 KTM constraints.pattern 与 schema pattern 的极小正则引擎（零依赖）。
//!
//! 支持：^ $ . 字符类 [...]（含 ^ 取反、范围、\d \w \s 与 \uXXXX），
//! 转义、分组 (...)、或 |、量词 * + ? {m} {m,} {m,n}。
//! 采用回溯/可达位置集合匹配（非贪婪优先不影响布尔结果）。不支持反向引用与环视。

#[derive(Debug, Clone)]
pub enum Atom {
    Literal(char),
    Any,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
    Start,
    End,
    Group(Vec<Vec<Term>>),
}

#[derive(Debug, Clone)]
pub struct Term {
    pub atom: Atom,
    pub min: usize,
    pub max: Option<usize>,
}

struct RxParser {
    chars: Vec<char>,
    pos: usize,
}

/// 便捷入口：pattern 是否匹配 text（未锚定则允许从任意位置开始的子串匹配）。
pub fn is_match(pattern: &str, text: &str) -> bool {
    match compile(pattern) {
        Ok(prog) => {
            let chars: Vec<char> = text.chars().collect();
            for start in 0..=chars.len() {
                if !match_branches(&prog, &chars, start).is_empty() {
                    return true;
                }
            }
            false
        }
        Err(_) => false,
    }
}

pub fn compile(pattern: &str) -> Result<Vec<Vec<Term>>, String> {
    let mut p = RxParser {
        chars: pattern.chars().collect(),
        pos: 0,
    };
    let branches = p.parse_alt()?;
    if p.pos != p.chars.len() {
        return Err(format!("unexpected regex character at {}", p.pos));
    }
    Ok(branches)
}

impl RxParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn parse_alt(&mut self) -> Result<Vec<Vec<Term>>, String> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_seq()?);
        }
        Ok(branches)
    }

    fn parse_seq(&mut self) -> Result<Vec<Term>, String> {
        let mut terms: Vec<Term> = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            terms.push(self.parse_term()?);
        }
        Ok(terms)
    }

    fn parse_term(&mut self) -> Result<Term, String> {
        let atom = self.parse_atom()?;
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0usize, None)
            }
            Some('+') => {
                self.pos += 1;
                (1usize, None)
            }
            Some('?') => {
                self.pos += 1;
                (0usize, Some(1usize))
            }
            Some('{') => self.parse_braces()?,
            _ => (1usize, Some(1usize)),
        };
        Ok(Term { atom, min, max })
    }

    fn parse_braces(&mut self) -> Result<(usize, Option<usize>), String> {
        self.pos += 1; // '{'
        let mut m = String::new();
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            m.push(self.next().unwrap_or('0'));
        }
        if m.is_empty() {
            return Err("bad repetition".to_string());
        }
        let min: usize = m.parse().map_err(|_| "bad repetition".to_string())?;
        match self.peek() {
            Some('}') => {
                self.pos += 1;
                Ok((min, Some(min)))
            }
            Some(',') => {
                self.pos += 1;
                let mut n = String::new();
                while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                    n.push(self.next().unwrap_or('0'));
                }
                if self.peek() != Some('}') {
                    return Err("bad repetition".to_string());
                }
                self.pos += 1;
                if n.is_empty() {
                    Ok((min, None))
                } else {
                    let maxv: usize = n.parse().map_err(|_| "bad repetition".to_string())?;
                    Ok((min, Some(maxv)))
                }
            }
            _ => Err("bad repetition".to_string()),
        }
    }

    fn parse_atom(&mut self) -> Result<Atom, String> {
        let c = match self.next() {
            Some(c) => c,
            None => return Err("unexpected end of regex".to_string()),
        };
        match c {
            '(' => {
                let branches = self.parse_alt()?;
                if self.next() != Some(')') {
                    return Err("unclosed group".to_string());
                }
                Ok(Atom::Group(branches))
            }
            '[' => self.parse_class(),
            '.' => Ok(Atom::Any),
            '^' => Ok(Atom::Start),
            '$' => Ok(Atom::End),
            '\\' => self.parse_escape_atom(),
            '*' | '+' | '?' => Err("quantifier without atom".to_string()),
            ')' => Err("unexpected ')'".to_string()),
            other => Ok(Atom::Literal(other)),
        }
    }

    fn parse_escape_atom(&mut self) -> Result<Atom, String> {
        let e = self.next().ok_or_else(|| "truncated escape".to_string())?;
        match e {
            'd' => Ok(Atom::Class {
                negated: false,
                ranges: vec![('0', '9')],
            }),
            'D' => Ok(Atom::Class {
                negated: true,
                ranges: vec![('0', '9')],
            }),
            'w' => Ok(Atom::Class {
                negated: false,
                ranges: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
            }),
            'W' => Ok(Atom::Class {
                negated: true,
                ranges: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
            }),
            's' => Ok(Atom::Class {
                negated: false,
                ranges: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')],
            }),
            'S' => Ok(Atom::Class {
                negated: true,
                ranges: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')],
            }),
            'n' => Ok(Atom::Literal('\n')),
            'r' => Ok(Atom::Literal('\r')),
            't' => Ok(Atom::Literal('\t')),
            'f' => Ok(Atom::Literal('\u{000c}')),
            'v' => Ok(Atom::Literal('\u{000b}')),
            'u' => {
                let ch = self.parse_hex_char()?;
                Ok(Atom::Literal(ch))
            }
            'x' => {
                let ch = self.parse_hex_n(2)?;
                Ok(Atom::Literal(ch))
            }
            other => Ok(Atom::Literal(other)),
        }
    }

    fn parse_hex_char(&mut self) -> Result<char, String> {
        self.parse_hex_n(4)
    }

    fn parse_hex_n(&mut self, n: usize) -> Result<char, String> {
        let mut v: u32 = 0;
        for _ in 0..n {
            let c = self
                .next()
                .ok_or_else(|| "truncated hex escape".to_string())?;
            let d = c.to_digit(16).ok_or_else(|| "bad hex escape".to_string())?;
            v = (v << 4) | d;
        }
        char::from_u32(v).ok_or_else(|| "invalid escaped code point".to_string())
    }

    fn parse_class(&mut self) -> Result<Atom, String> {
        let mut negated = false;
        if self.peek() == Some('^') {
            negated = true;
            self.pos += 1;
        }
        let mut ranges: Vec<(char, char)> = Vec::new();
        let mut first_item = true;
        loop {
            let c = match self.next() {
                Some(c) => c,
                None => return Err("unclosed character class".to_string()),
            };
            if c == ']' && !first_item {
                break;
            }
            first_item = false;
            let ch = if c == '\\' {
                let e = self.next().ok_or_else(|| "truncated escape".to_string())?;
                match e {
                    'd' => {
                        ranges.push(('0', '9'));
                        continue;
                    }
                    'w' => {
                        ranges.push(('a', 'z'));
                        ranges.push(('A', 'Z'));
                        ranges.push(('0', '9'));
                        ranges.push(('_', '_'));
                        continue;
                    }
                    's' => {
                        ranges.push((' ', ' '));
                        ranges.push(('\t', '\t'));
                        ranges.push(('\n', '\n'));
                        ranges.push(('\r', '\r'));
                        continue;
                    }
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'f' => '\u{000c}',
                    'v' => '\u{000b}',
                    'u' => self.parse_hex_char()?,
                    'x' => self.parse_hex_n(2)?,
                    other => other,
                }
            } else {
                c
            };
            // range a-z?
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).copied() != Some(']') {
                self.pos += 1; // '-'
                let c2 = self.next().ok_or_else(|| "truncated range".to_string())?;
                let end_ch = if c2 == '\\' {
                    let e = self.next().ok_or_else(|| "truncated escape".to_string())?;
                    match e {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'u' => self.parse_hex_char()?,
                        'x' => self.parse_hex_n(2)?,
                        other => other,
                    }
                } else {
                    c2
                };
                ranges.push((ch, end_ch));
            } else {
                ranges.push((ch, ch));
            }
        }
        Ok(Atom::Class { negated, ranges })
    }
}

fn class_matches(negated: bool, ranges: &[(char, char)], c: char) -> bool {
    let mut hit = false;
    for (lo, hi) in ranges {
        if c >= *lo && c <= *hi {
            hit = true;
            break;
        }
    }
    if negated {
        !hit
    } else {
        hit
    }
}

fn match_branches(branches: &[Vec<Term>], chars: &[char], pos: usize) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for seq in branches {
        for q in match_terms(seq, chars, pos) {
            if !out.contains(&q) {
                out.push(q);
            }
        }
    }
    out
}

fn match_terms(terms: &[Term], chars: &[char], start: usize) -> Vec<usize> {
    let mut positions: Vec<usize> = vec![start];
    for term in terms {
        let mut next: Vec<usize> = Vec::new();
        for p in positions.iter() {
            for q in match_term(term, chars, *p) {
                if !next.contains(&q) {
                    next.push(q);
                }
            }
        }
        positions = next;
        if positions.is_empty() {
            break;
        }
    }
    positions
}

fn match_term(term: &Term, chars: &[char], pos: usize) -> Vec<usize> {
    let mut results: Vec<usize> = Vec::new();
    let mut current: Vec<usize> = vec![pos];
    let mut count: usize = 0;
    loop {
        if count >= term.min {
            for p in current.iter() {
                if !results.contains(p) {
                    results.push(*p);
                }
            }
        }
        if let Some(max) = term.max {
            if count >= max {
                break;
            }
        }
        let mut next: Vec<usize> = Vec::new();
        for p in current.iter() {
            for q in match_atom(&term.atom, chars, *p) {
                // 允许零宽匹配（^ / $）：重复次数由 min/max 与下方 count 上限约束。
                if !next.contains(&q) {
                    next.push(q);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        current = next;
        count += 1;
        if count > chars.len() + 1 {
            break;
        }
    }
    results
}

fn match_atom(atom: &Atom, chars: &[char], pos: usize) -> Vec<usize> {
    match atom {
        Atom::Literal(c) => {
            if chars.get(pos) == Some(c) {
                vec![pos + 1]
            } else {
                Vec::new()
            }
        }
        Atom::Any => {
            if pos < chars.len() {
                vec![pos + 1]
            } else {
                Vec::new()
            }
        }
        Atom::Class { negated, ranges } => {
            if let Some(c) = chars.get(pos) {
                if class_matches(*negated, ranges, *c) {
                    vec![pos + 1]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        }
        Atom::Start => {
            if pos == 0 {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Atom::End => {
            if pos == chars.len() {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Atom::Group(branches) => match_branches(branches, chars, pos),
    }
}
