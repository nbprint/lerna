// Copyright (c) Lerna Contributors. All Rights Reserved
//! Tokens of unquoted override values, as in Hydra's `OverrideLexer.g4`: the longest
//! token wins, and the first in the order of `Token` if two have the same length.

use crate::core::ParsedElement;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    Colon,
    Float,
    Int,
    Bool,
    Null,
    Char,
    Id,
    Escape,
    Whitespace,
    Interpolation,
}

impl Token {
    /// The text of the token in a string, without escapes
    pub fn text(self, chars: &[char]) -> String {
        match self {
            Token::Escape => chars.iter().skip(1).step_by(2).collect(),
            _ => chars.iter().collect(),
        }
    }

    /// The value of the token when it is the whole value
    pub fn value(self, chars: &[char]) -> ParsedElement {
        let text = self.text(chars);
        match self {
            Token::Int => {
                let digits = text.replace('_', "");
                match digits.parse() {
                    Ok(value) => ParsedElement::Int(value),
                    Err(_) => ParsedElement::BigInt(digits.trim_start_matches('+').to_string()),
                }
            }
            Token::Float => ParsedElement::Float(
                text.replace('_', "")
                    .parse()
                    .expect("the lexer only accepts valid floats"),
            ),
            Token::Bool => ParsedElement::Bool(text.eq_ignore_ascii_case("true")),
            Token::Null => ParsedElement::Null,
            _ => ParsedElement::String(text),
        }
    }
}

/// The token at the start of the input and its length. `None` at the end of the input and
/// at a character that ends the value, such as a comma or a bracket.
pub fn next(input: &[char]) -> Option<(Token, usize)> {
    let blank = count(input, |c| c.is_whitespace());
    match input.get(blank) {
        Some(':') => {
            let after = count(&input[blank + 1..], |c| c.is_whitespace());
            return Some((Token::Colon, blank + 1 + after));
        }
        Some('(' | ')' | '[' | ']' | '{' | '}' | ',' | '=') => return None,
        _ => {}
    }

    let id = id_len(input);
    let candidates = [
        (Token::Float, float_len(input)),
        (Token::Int, int_len(input)),
        (Token::Bool, keyword_len(input, &["true", "false"])),
        (Token::Null, keyword_len(input, &["null"])),
        (Token::Char, char_len(input)),
        (Token::Id, id),
        (Token::Escape, escape_len(input)),
        (Token::Whitespace, count(input, |c| matches!(c, ' ' | '\t'))),
        (Token::Interpolation, interpolation_len(input)),
    ];
    let longest = candidates.iter().map(|(_, len)| *len).max()?;
    candidates
        .into_iter()
        .find(|(_, len)| *len == longest && longest > 0)
}

fn count(input: &[char], matches: impl Fn(char) -> bool) -> usize {
    input.iter().take_while(|c| matches(**c)).count()
}

fn sign_len(input: &[char]) -> usize {
    usize::from(matches!(input.first(), Some('+' | '-')))
}

/// Digits with single underscores between them
fn digits_len(input: &[char]) -> usize {
    let is_digit = |i: usize| input.get(i).is_some_and(char::is_ascii_digit);
    let mut len = 0;
    loop {
        if is_digit(len) {
            len += 1;
        } else if len > 0 && input.get(len) == Some(&'_') && is_digit(len + 1) {
            len += 2;
        } else {
            return len;
        }
    }
}

/// `0`, or digits that do not start with 0
fn unsigned_len(input: &[char]) -> usize {
    match input.first() {
        Some('0') => 1,
        _ => digits_len(input),
    }
}

fn int_len(input: &[char]) -> usize {
    let sign = sign_len(input);
    match unsigned_len(&input[sign..]) {
        0 => 0,
        len => sign + len,
    }
}

fn float_len(input: &[char]) -> usize {
    let sign = sign_len(input);
    let number = &input[sign..];
    let keyword = keyword_len(number, &["inf", "nan"]);
    if keyword > 0 {
        return sign + keyword;
    }

    let whole = unsigned_len(number);
    let mut len = whole;
    let mut is_float = false;
    if number.get(whole) == Some(&'.') {
        let fraction = digits_len(&number[whole + 1..]);
        if whole > 0 || fraction > 0 {
            len = whole + 1 + fraction;
            is_float = true;
        }
    }
    if len > 0 && matches!(number.get(len), Some('e' | 'E')) {
        let exponent = &number[len + 1..];
        let exponent_sign = sign_len(exponent);
        let digits = digits_len(&exponent[exponent_sign..]);
        if digits > 0 {
            len += 1 + exponent_sign + digits;
            is_float = true;
        }
    }
    if is_float {
        sign + len
    } else {
        0
    }
}

fn keyword_len(input: &[char], keywords: &[&str]) -> usize {
    let matches = |keyword: &&&str| {
        keyword.len() <= input.len()
            && keyword
                .chars()
                .zip(input)
                .all(|(expected, c)| c.eq_ignore_ascii_case(&expected))
    };
    keywords.iter().find(matches).map_or(0, |k| k.len())
}

/// Other characters allowed in unquoted values. Hydra does not have the letters outside ASCII.
fn char_len(input: &[char]) -> usize {
    usize::from(
        input
            .first()
            .is_some_and(|c| "/-\\+.$%*@?|".contains(*c) || (!c.is_ascii() && c.is_alphanumeric())),
    )
}

fn id_len(input: &[char]) -> usize {
    match input.first() {
        Some(c) if c.is_ascii_alphabetic() || *c == '_' => count(input, |c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
        }),
        _ => 0,
    }
}

/// A sequence of escaped characters. Hydra does not have the quotes.
fn escape_len(input: &[char]) -> usize {
    let is_escape = |pair: &[char]| {
        matches!(
            pair,
            [
                '\\',
                '\\' | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | ':'
                    | '='
                    | ','
                    | ' '
                    | '\t'
                    | '\''
                    | '"'
            ]
        )
    };
    2 * input.chunks(2).take_while(|pair| is_escape(pair)).count()
}

/// `${...}`. Unlike in Hydra, the braces inside it can be nested.
fn interpolation_len(input: &[char]) -> usize {
    if !input.starts_with(&['$', '{']) {
        return 0;
    }
    let mut depth = 0;
    for (index, c) in input.iter().enumerate() {
        match c {
            '{' => depth += 1,
            '}' if depth == 1 => return index + 1,
            '}' => depth -= 1,
            _ => {}
        }
    }
    input
        .iter()
        .position(|c| *c == '}')
        .map_or(0, |end| end + 1)
}
