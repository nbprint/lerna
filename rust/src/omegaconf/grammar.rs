// Copyright (c) Lerna Contributors. All Rights Reserved
//! Parser for OmegaConf's interpolation grammar.
//!
//! This is a hand-written port of `OmegaConfGrammarLexer.g4` and
//! `OmegaConfGrammarParser.g4`. Escape sequences are resolved while parsing, so the
//! tree holds literal text and interpolations only.

use super::errors::{ErrorKind, OmegaConfError, Result};
use crate::config::{ConfigDict, ConfigValue};

/// A piece of text: literal characters or an interpolation.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Lit(String),
    Inter(Interpolation),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Interpolation {
    /// `${a.b[c]}`. The parts concatenate into the key path, dots and brackets included.
    Node(Vec<Part>),
    /// `${name:arg1,arg2}`. The name parts concatenate into the resolver name.
    Resolver { name: Vec<Part>, args: Vec<Arg> },
}

/// A resolver argument and its source text, which keys the resolver cache.
#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    pub element: Element,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Element {
    /// A constant: `null`, `true`, `10`, `1.5`, `abc`.
    Literal(ConfigValue),
    /// Unquoted text holding at least one interpolation. A lone interpolation keeps
    /// the type of its value, anything else is a string.
    Text(Vec<Part>),
    /// A quoted string, always a string.
    Quoted(Vec<Part>),
    List(Vec<Element>),
    Dict(Vec<(ConfigValue, Element)>),
}

/// Parse a config value such as `"http://${host}:${port}"`.
pub fn parse(text: &str) -> Result<Vec<Part>> {
    let mut parser = Parser::new(text);
    parser.text(None)
}

/// Parse a single resolver argument such as `"[1, ${x}]"`, as `oc.decode` does.
pub fn parse_element(text: &str) -> Result<Element> {
    let mut parser = Parser::new(text);
    parser.skip_ws();
    let element = parser.element()?;
    parser.skip_ws();
    if parser.pos < parser.src.len() {
        return Err(parser.unexpected());
    }
    Ok(element)
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

/// A token of an unquoted value.
enum Piece {
    Raw(String),
    Esc(String),
    Inter(Interpolation),
}

/// A token inside `${...}` before the kind of interpolation is known.
enum Token {
    Dot,
    Open,
    Close,
    Key(String),
    Inter(Interpolation),
}

fn push_lit(parts: &mut Vec<Part>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Part::Lit(last)) = parts.last_mut() {
        last.push_str(text);
    } else {
        parts.push(Part::Lit(text.to_string()));
    }
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn at_inter_open(&self) -> bool {
        self.bytes[self.pos..].starts_with(b"${")
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn error(&self, message: impl AsRef<str>) -> OmegaConfError {
        OmegaConfError::new(
            ErrorKind::GrammarParse,
            format!(
                "{} at position {} of '{}'",
                message.as_ref(),
                self.pos,
                self.src
            ),
        )
    }

    fn unexpected(&self) -> OmegaConfError {
        match self.src[self.pos..].chars().next() {
            Some(c) => self.error(format!("unexpected character '{c}'")),
            None => self.error("unexpected end of input"),
        }
    }

    fn expect(&mut self, byte: u8) -> Result<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.unexpected())
        }
    }

    /// Top-level text, or the inside of a quoted string when `quote` is set. Stops
    /// before the closing quote.
    fn text(&mut self, quote: Option<u8>) -> Result<Vec<Part>> {
        let mut parts = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                if quote.is_some() {
                    return Err(self.error("unterminated quoted string"));
                }
                break;
            };
            if Some(c) == quote {
                break;
            }
            if c == b'\\' {
                let start = self.pos;
                while self.peek() == Some(b'\\') {
                    self.pos += 1;
                }
                let run = self.pos - start;
                let half = "\\".repeat(run / 2);
                if self.at_inter_open() {
                    // An odd run escapes the interpolation, an even run precedes one.
                    push_lit(&mut parts, &half);
                    if run % 2 == 1 {
                        push_lit(&mut parts, "${");
                        self.pos += 2;
                    }
                } else if quote.is_some() && self.peek() == quote {
                    // An odd run escapes the quote, an even run ends the string.
                    push_lit(&mut parts, &half);
                    if run % 2 == 1 {
                        push_lit(&mut parts, &self.src[self.pos..self.pos + 1]);
                        self.pos += 1;
                    }
                } else {
                    push_lit(&mut parts, &self.src[start..self.pos]);
                }
            } else if self.at_inter_open() {
                parts.push(Part::Inter(self.interpolation()?));
            } else {
                let start = self.pos;
                self.pos += 1;
                while let Some(c) = self.peek() {
                    if c == b'\\' || c == b'$' || Some(c) == quote {
                        break;
                    }
                    self.pos += 1;
                }
                push_lit(&mut parts, &self.src[start..self.pos]);
            }
        }
        Ok(parts)
    }

    /// An interpolation, starting at `${`.
    fn interpolation(&mut self) -> Result<Interpolation> {
        self.pos += 2;
        self.skip_ws();
        let mut tokens = Vec::new();
        loop {
            let ws_start = self.pos;
            self.skip_ws();
            match self.peek() {
                None => return Err(self.error("unterminated interpolation")),
                Some(b'}') => {
                    self.pos += 1;
                    return self.node_interpolation(tokens);
                }
                Some(b':') => {
                    self.pos += 1;
                    let name = self.resolver_name(tokens)?;
                    let args = self.sequence(b'}')?;
                    return Ok(Interpolation::Resolver { name, args });
                }
                _ if self.pos != ws_start => return Err(self.unexpected()),
                Some(b'.') => {
                    self.pos += 1;
                    tokens.push(Token::Dot);
                }
                Some(b'[') => {
                    self.pos += 1;
                    tokens.push(Token::Open);
                }
                Some(b']') => {
                    self.pos += 1;
                    tokens.push(Token::Close);
                }
                Some(_) if self.at_inter_open() => {
                    tokens.push(Token::Inter(self.interpolation()?));
                }
                Some(_) => {
                    let start = self.pos;
                    while let Some(c) = self.peek() {
                        if b"\\{}()[]:. \t'\"".contains(&c) {
                            break;
                        }
                        self.pos += 1;
                    }
                    if self.pos == start {
                        return Err(self.unexpected());
                    }
                    tokens.push(Token::Key(self.src[start..self.pos].to_string()));
                }
            }
        }
    }

    /// `DOT* (key | [key]) (.key | [key])*`
    fn node_interpolation(&self, tokens: Vec<Token>) -> Result<Interpolation> {
        let mut parts = Vec::new();
        let mut tokens = tokens.into_iter().peekable();
        while matches!(tokens.peek(), Some(Token::Dot)) {
            tokens.next();
            push_lit(&mut parts, ".");
        }
        let mut first = true;
        loop {
            let bracketed = match tokens.peek() {
                None if !first => break,
                Some(Token::Dot) if !first => {
                    tokens.next();
                    push_lit(&mut parts, ".");
                    false
                }
                Some(Token::Open) => {
                    tokens.next();
                    push_lit(&mut parts, "[");
                    true
                }
                Some(Token::Key(_) | Token::Inter(_)) if first => false,
                _ => return Err(self.error("invalid node interpolation")),
            };
            match tokens.next() {
                Some(Token::Key(key)) => push_lit(&mut parts, &key),
                Some(Token::Inter(inter)) => parts.push(Part::Inter(inter)),
                _ => return Err(self.error("invalid node interpolation")),
            }
            if bracketed {
                match tokens.next() {
                    Some(Token::Close) => push_lit(&mut parts, "]"),
                    _ => return Err(self.error("invalid node interpolation")),
                }
            }
            first = false;
        }
        Ok(Interpolation::Node(parts))
    }

    /// `(ID | interpolation) (. (ID | interpolation))*`
    fn resolver_name(&self, tokens: Vec<Token>) -> Result<Vec<Part>> {
        let mut parts = Vec::new();
        let mut expect_name = true;
        for token in tokens {
            match token {
                Token::Key(key) if expect_name && is_id(&key) => push_lit(&mut parts, &key),
                Token::Inter(inter) if expect_name => parts.push(Part::Inter(inter)),
                Token::Dot if !expect_name => push_lit(&mut parts, "."),
                _ => return Err(self.error("invalid resolver name")),
            }
            expect_name = !expect_name;
        }
        if expect_name {
            return Err(self.error("invalid resolver name"));
        }
        Ok(parts)
    }

    /// Comma-separated elements up to and including `close`. A missing element is an
    /// empty string.
    fn sequence(&mut self, close: u8) -> Result<Vec<Arg>> {
        let mut args = Vec::new();
        self.skip_ws();
        if self.peek() == Some(close) {
            self.pos += 1;
            return Ok(args);
        }
        loop {
            self.skip_ws();
            if matches!(self.peek(), Some(c) if c == b',' || c == close) {
                args.push(Arg {
                    element: Element::Literal(ConfigValue::String(String::new())),
                    text: String::new(),
                });
            } else {
                let start = self.pos;
                let element = self.element()?;
                let text = self.src[start..self.pos]
                    .trim_end_matches([' ', '\t'])
                    .to_string();
                args.push(Arg { element, text });
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(c) if c == close => {
                    self.pos += 1;
                    return Ok(args);
                }
                _ => return Err(self.unexpected()),
            }
        }
    }

    fn element(&mut self) -> Result<Element> {
        match self.peek() {
            Some(quote @ (b'\'' | b'"')) => {
                self.pos += 1;
                let parts = self.text(Some(quote))?;
                self.expect(quote)?;
                Ok(Element::Quoted(parts))
            }
            Some(b'[') => {
                self.pos += 1;
                let items = self.sequence(b']')?;
                Ok(Element::List(
                    items.into_iter().map(|arg| arg.element).collect(),
                ))
            }
            Some(b'{') => {
                self.pos += 1;
                self.dict()
            }
            _ => self.primitive(),
        }
    }

    /// A dict, after its opening brace.
    fn dict(&mut self) -> Result<Element> {
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Element::Dict(pairs));
        }
        loop {
            self.skip_ws();
            let pieces = self.pieces(false)?;
            let key = match literal(pieces) {
                Ok(Some(key)) => key,
                _ => return Err(self.unexpected()),
            };
            self.expect(b':')?;
            self.skip_ws();
            pairs.push((key, self.element()?));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Element::Dict(pairs));
                }
                _ => return Err(self.unexpected()),
            }
        }
    }

    fn primitive(&mut self) -> Result<Element> {
        let pieces = self.pieces(true)?;
        match literal(pieces) {
            Ok(Some(value)) => Ok(Element::Literal(value)),
            Ok(None) => Err(self.unexpected()),
            Err(pieces) => {
                let mut parts = Vec::new();
                for piece in pieces {
                    match piece {
                        Piece::Raw(text) | Piece::Esc(text) => push_lit(&mut parts, &text),
                        Piece::Inter(inter) => parts.push(Part::Inter(inter)),
                    }
                }
                Ok(Element::Text(parts))
            }
        }
    }

    /// The tokens of an unquoted value, up to the next `,`, `}` or `]` or the end. A dict key
    /// (`value` unset) also stops at `:` and holds no interpolation.
    fn pieces(&mut self, value: bool) -> Result<Vec<Piece>> {
        let mut pieces: Vec<Piece> = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                break;
            };
            match c {
                b',' | b'}' | b']' => break,
                b':' if !value => break,
                b'$' if self.at_inter_open() => {
                    if !value {
                        return Err(self.unexpected());
                    }
                    pieces.push(Piece::Inter(self.interpolation()?));
                }
                b'\\' => {
                    self.pos += 1;
                    match self.peek() {
                        Some(next) if b"\\()[]{}:=, \t".contains(&next) => {
                            self.pos += 1;
                            pieces.push(Piece::Esc((next as char).to_string()));
                        }
                        _ => push_raw(&mut pieces, "\\"),
                    }
                }
                _ if c.is_ascii_alphanumeric() || b"_-/+.$%*@?|: \t".contains(&c) => {
                    self.pos += 1;
                    push_raw(&mut pieces, &self.src[self.pos - 1..self.pos]);
                }
                _ => return Err(self.unexpected()),
            }
        }
        // Whitespace before a separator belongs to the separator.
        if let Some(Piece::Raw(last)) = pieces.last_mut() {
            let trimmed = last.trim_end_matches([' ', '\t']).len();
            last.truncate(trimmed);
            if last.is_empty() {
                pieces.pop();
            }
        }
        Ok(pieces)
    }
}

fn push_raw(pieces: &mut Vec<Piece>, text: &str) {
    if let Some(Piece::Raw(last)) = pieces.last_mut() {
        last.push_str(text);
    } else {
        pieces.push(Piece::Raw(text.to_string()));
    }
}

/// The constant value of pieces that hold no interpolation, `None` when there are no
/// pieces, or the pieces back when one of them is an interpolation.
fn literal(pieces: Vec<Piece>) -> std::result::Result<Option<ConfigValue>, Vec<Piece>> {
    if pieces.iter().any(|piece| matches!(piece, Piece::Inter(_))) {
        return Err(pieces);
    }
    Ok(match pieces.as_slice() {
        [] => None,
        [Piece::Raw(text)] => Some(typed(text)),
        _ => Some(ConfigValue::String(
            pieces
                .iter()
                .map(|piece| match piece {
                    Piece::Raw(text) | Piece::Esc(text) => text.as_str(),
                    Piece::Inter(_) => "",
                })
                .collect(),
        )),
    })
}

/// The value of unquoted text that is a single token of the grammar: `null`, a
/// boolean, an integer or a float. Anything else is a string.
fn typed(text: &str) -> ConfigValue {
    let lower = text.to_ascii_lowercase();
    match lower.as_str() {
        "null" => return ConfigValue::Null,
        "true" => return ConfigValue::Bool(true),
        "false" => return ConfigValue::Bool(false),
        _ => {}
    }
    let digits = text.replace('_', "");
    if is_int(text) {
        if let Ok(value) = digits.parse::<i64>() {
            return ConfigValue::Int(value);
        }
    }
    if is_int(text) || is_float(text) {
        if let Ok(value) = digits.parse::<f64>() {
            return ConfigValue::Float(value);
        }
    }
    ConfigValue::String(text.to_string())
}

fn is_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    matches!(bytes.first(), Some(c) if c.is_ascii_alphabetic() || *c == b'_')
        && bytes
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

fn unsigned(text: &str) -> &[u8] {
    text.strip_prefix(['+', '-']).unwrap_or(text).as_bytes()
}

/// `DIGIT (_? DIGIT)*` from `start`, returning the end of the match.
fn digits(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes.get(start)?.is_ascii_digit() {
        return None;
    }
    let mut end = start + 1;
    loop {
        let next = if bytes.get(end) == Some(&b'_') {
            end + 1
        } else {
            end
        };
        if bytes.get(next).is_some_and(|c| c.is_ascii_digit()) {
            end = next + 1;
        } else {
            return Some(end);
        }
    }
}

/// `'0' | [1-9] (_? DIGIT)*` from `start`.
fn int_unsigned(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start)? {
        b'0' => Some(start + 1),
        b'1'..=b'9' => digits(bytes, start),
        _ => None,
    }
}

/// `INT_UNSIGNED '.' | INT_UNSIGNED? '.' DIGIT (_? DIGIT)*` from `start`.
fn point_float(bytes: &[u8], start: usize) -> Option<usize> {
    let int_end = int_unsigned(bytes, start);
    let dot = int_end.unwrap_or(start);
    if bytes.get(dot) != Some(&b'.') {
        return None;
    }
    match digits(bytes, dot + 1) {
        Some(end) => Some(end),
        None => int_end.map(|_| dot + 1),
    }
}

fn is_int(text: &str) -> bool {
    let bytes = unsigned(text);
    int_unsigned(bytes, 0) == Some(bytes.len())
}

fn is_float(text: &str) -> bool {
    let bytes = unsigned(text);
    if bytes.eq_ignore_ascii_case(b"inf") || bytes.eq_ignore_ascii_case(b"nan") {
        return true;
    }
    let Some(mantissa) = point_float(bytes, 0).or_else(|| int_unsigned(bytes, 0)) else {
        return false;
    };
    if mantissa == bytes.len() {
        return point_float(bytes, 0).is_some();
    }
    if !matches!(bytes[mantissa], b'e' | b'E') {
        return false;
    }
    let exponent = match bytes.get(mantissa + 1) {
        Some(b'+' | b'-') => mantissa + 2,
        _ => mantissa + 1,
    };
    digits(bytes, exponent) == Some(bytes.len())
}

impl Element {
    /// The value of an element that holds no interpolation.
    pub fn constant(&self) -> Option<ConfigValue> {
        match self {
            Element::Literal(value) => Some(value.clone()),
            Element::Quoted(parts) => match parts.as_slice() {
                [] => Some(ConfigValue::String(String::new())),
                [Part::Lit(text)] => Some(ConfigValue::String(text.clone())),
                _ => None,
            },
            Element::Text(_) => None,
            Element::List(items) => items
                .iter()
                .map(Element::constant)
                .collect::<Option<Vec<_>>>()
                .map(ConfigValue::List),
            Element::Dict(pairs) => {
                let mut dict = ConfigDict::new();
                for (key, value) in pairs {
                    insert_key(&mut dict, key.clone(), value.constant()?);
                }
                Some(ConfigValue::Dict(dict))
            }
        }
    }
}

/// Insert under a key parsed from a dict literal, keeping the type of a non-string key.
pub(crate) fn insert_key(dict: &mut ConfigDict, key: ConfigValue, value: ConfigValue) {
    match key {
        ConfigValue::String(key) => dict.insert(key, value),
        key => dict.insert_typed(key, value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(text: &str) -> Part {
        Part::Lit(text.to_string())
    }

    fn node(key: &str) -> Part {
        Part::Inter(Interpolation::Node(vec![lit(key)]))
    }

    fn arg(text: &str) -> ConfigValue {
        parse_element(text).unwrap().constant().unwrap()
    }

    #[test]
    fn test_node_interpolation() {
        assert_eq!(parse("${a.b}").unwrap(), vec![node("a.b")]);
        assert_eq!(parse("${ a.b }").unwrap(), vec![node("a.b")]);
        assert_eq!(parse("${..a[0].b}").unwrap(), vec![node("..a[0].b")]);
        assert_eq!(parse("${[a].b}").unwrap(), vec![node("[a].b")]);
        assert_eq!(parse("${$foo.bar$}").unwrap(), vec![node("$foo.bar$")]);
    }

    #[test]
    fn test_nested_node_interpolation() {
        assert_eq!(
            parse("${a.${b}}").unwrap(),
            vec![Part::Inter(Interpolation::Node(vec![lit("a."), node("b")]))]
        );
    }

    #[test]
    fn test_string_interpolation() {
        assert_eq!(
            parse("http://${host}:${port}/").unwrap(),
            vec![
                lit("http://"),
                node("host"),
                lit(":"),
                node("port"),
                lit("/")
            ]
        );
        assert_eq!(parse("$ {a} $x").unwrap(), vec![lit("$ {a} $x")]);
    }

    #[test]
    fn test_escaped_interpolation() {
        assert_eq!(parse(r"\${a}").unwrap(), vec![lit("${a}")]);
        assert_eq!(parse(r"\\${a}").unwrap(), vec![lit(r"\"), node("a")]);
        assert_eq!(parse(r"\\\${a}").unwrap(), vec![lit(r"\${a}")]);
        assert_eq!(parse(r"a\\b\$c").unwrap(), vec![lit(r"a\\b\$c")]);
        assert_eq!(parse(r"${a}\\").unwrap(), vec![node("a"), lit(r"\\")]);
    }

    #[test]
    fn test_invalid_node_interpolation() {
        for text in [
            "${a",
            "${}",
            "${a..b}",
            "${a.}",
            "${a b}",
            "${a[b}",
            "${a]}",
            "${foo${bar}}",
        ] {
            let err = parse(text).unwrap_err();
            assert_eq!(err.kind, ErrorKind::GrammarParse, "{text}");
        }
    }

    #[test]
    fn test_resolver() {
        let parts = parse("${oc.env:HOME, /tmp}").unwrap();
        let [Part::Inter(Interpolation::Resolver { name, args })] = parts.as_slice() else {
            panic!("{parts:?}");
        };
        assert_eq!(name, &vec![lit("oc.env")]);
        assert_eq!(args[0].text, "HOME");
        assert_eq!(args[1].text, "/tmp");
        assert_eq!(
            args[1].element,
            Element::Literal(ConfigValue::String("/tmp".into()))
        );
    }

    #[test]
    fn test_resolver_no_args() {
        for text in ["${foo:}", "${foo: }", "${ foo : }"] {
            let parts = parse(text).unwrap();
            let [Part::Inter(Interpolation::Resolver { args, .. })] = parts.as_slice() else {
                panic!("{parts:?}");
            };
            assert!(args.is_empty(), "{text}");
        }
    }

    #[test]
    fn test_resolver_empty_args() {
        let parts = parse("${foo:a,,}").unwrap();
        let [Part::Inter(Interpolation::Resolver { args, .. })] = parts.as_slice() else {
            panic!("{parts:?}");
        };
        let texts: Vec<&str> = args.iter().map(|arg| arg.text.as_str()).collect();
        assert_eq!(texts, ["a", "", ""]);
    }

    #[test]
    fn test_invalid_resolver() {
        for text in [
            "${:a}",
            "${a.:b}",
            "${a b:c}",
            "${foo:a",
            "${foo:'a}",
            "${foo:a=b}",
        ] {
            let err = parse(text).unwrap_err();
            assert_eq!(err.kind, ErrorKind::GrammarParse, "{text}");
        }
    }

    #[test]
    fn test_primitives() {
        assert_eq!(arg("null"), ConfigValue::Null);
        assert_eq!(arg("NULL"), ConfigValue::Null);
        assert_eq!(arg("TrUe"), ConfigValue::Bool(true));
        assert_eq!(arg("false"), ConfigValue::Bool(false));
        assert_eq!(arg("10"), ConfigValue::Int(10));
        assert_eq!(arg("-1_000"), ConfigValue::Int(-1000));
        assert_eq!(arg("3.14"), ConfigValue::Float(3.14));
        assert_eq!(arg("1."), ConfigValue::Float(1.0));
        assert_eq!(arg(".5"), ConfigValue::Float(0.5));
        assert_eq!(arg("-1e-3"), ConfigValue::Float(-0.001));
        assert_eq!(arg("+inf"), ConfigValue::Float(f64::INFINITY));
        assert!(matches!(arg("nan"), ConfigValue::Float(f) if f.is_nan()));
    }

    #[test]
    fn test_primitives_that_are_strings() {
        for text in [
            "abc", "foo-bar", "01", "1.5.3", "infinity", "true1", "a:b", "/a/b.c", "a b", "1_",
        ] {
            assert_eq!(arg(text), ConfigValue::String(text.into()), "{text}");
        }
    }

    #[test]
    fn test_escapes_in_primitives() {
        assert_eq!(arg(r"a\,b"), ConfigValue::String("a,b".into()));
        assert_eq!(arg(r"\ a\ "), ConfigValue::String(" a ".into()));
        assert_eq!(arg(r"a\b"), ConfigValue::String(r"a\b".into()));
        assert_eq!(arg(r"\\"), ConfigValue::String(r"\".into()));
    }

    #[test]
    fn test_quoted() {
        assert_eq!(arg("'a, b'"), ConfigValue::String("a, b".into()));
        assert_eq!(arg("\"10\""), ConfigValue::String("10".into()));
        assert_eq!(arg("''"), ConfigValue::String(String::new()));
        assert_eq!(arg(r"'it\'s'"), ConfigValue::String("it's".into()));
        assert_eq!(arg(r"'a\\'"), ConfigValue::String(r"a\".into()));
        assert_eq!(arg(r"'a\\b'"), ConfigValue::String(r"a\\b".into()));
        assert_eq!(arg(r"'\${a}'"), ConfigValue::String("${a}".into()));
    }

    #[test]
    fn test_containers() {
        assert_eq!(
            arg("[1, [a, 'b'], null]"),
            ConfigValue::List(vec![
                ConfigValue::Int(1),
                ConfigValue::List(vec![
                    ConfigValue::String("a".into()),
                    ConfigValue::String("b".into())
                ]),
                ConfigValue::Null,
            ])
        );
        assert_eq!(arg("[]"), ConfigValue::List(vec![]));
        let ConfigValue::Dict(dict) = arg("{a: 1, 2: [x], b c: {}}") else {
            panic!();
        };
        assert_eq!(dict.get("a"), Some(&ConfigValue::Int(1)));
        assert_eq!(dict.typed_key("2"), Some(&ConfigValue::Int(2)));
        assert_eq!(dict.get("b c"), Some(&ConfigValue::Dict(ConfigDict::new())));
    }

    #[test]
    fn test_element_with_interpolation() {
        assert_eq!(
            parse_element("${a}").unwrap(),
            Element::Text(vec![node("a")])
        );
        assert_eq!(
            parse_element("a_${b}").unwrap(),
            Element::Text(vec![lit("a_"), node("b")])
        );
        assert_eq!(
            parse_element("'${a} b'").unwrap(),
            Element::Quoted(vec![node("a"), lit(" b")])
        );
    }

    #[test]
    fn test_invalid_element() {
        for text in ["a, b", "[a", "{a}", "{${a}: 1}", "a'b'", "a ~ b", ""] {
            assert!(parse_element(text).is_err(), "{text}");
        }
    }
}
