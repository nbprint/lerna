// Copyright (c) Lerna Contributors. All Rights Reserved
//! Implicit typing of plain scalars, following PyYAML's YAML 1.1 resolvers.

/// The type PyYAML assigns to a plain scalar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Implicit {
    Bool,
    Float,
    Int,
    Merge,
    Null,
    Timestamp,
    Value,
    Str,
}

/// Which set of resolvers applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Schema {
    /// OmegaConf's loader: no timestamps, and floats may omit the dot (`1e3`).
    Loader,
    /// PyYAML's stock resolvers, which the dumper uses to decide what needs quotes.
    Dumper,
}

pub(super) fn resolve(text: &str, schema: Schema) -> Implicit {
    let bytes = text.as_bytes();
    if is_bool(text) {
        Implicit::Bool
    } else if is_float(bytes) {
        Implicit::Float
    } else if is_int(bytes) {
        Implicit::Int
    } else if text == "<<" {
        Implicit::Merge
    } else if matches!(text, "" | "~" | "null" | "Null" | "NULL") {
        Implicit::Null
    } else if schema == Schema::Dumper && is_timestamp(bytes) {
        Implicit::Timestamp
    } else if text == "=" {
        Implicit::Value
    } else if schema == Schema::Loader && is_omegaconf_float(bytes) {
        Implicit::Float
    } else {
        Implicit::Str
    }
}

fn is_bool(text: &str) -> bool {
    matches!(
        text,
        "yes"
            | "Yes"
            | "YES"
            | "no"
            | "No"
            | "NO"
            | "true"
            | "True"
            | "TRUE"
            | "false"
            | "False"
            | "FALSE"
            | "on"
            | "On"
            | "ON"
            | "off"
            | "Off"
            | "OFF"
    )
}

/// The spellings OmegaConf quotes on output so they read back as strings,
/// `y` and `n` included.
pub(super) fn is_yaml_bool_word(text: &str) -> bool {
    is_bool(text) || matches!(text, "y" | "Y" | "n" | "N")
}

/// A cursor over the bytes of a scalar, for matching the resolver patterns by hand.
#[derive(Clone, Copy)]
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn done(&self) -> bool {
        self.pos == self.bytes.len()
    }

    /// Consume one byte if it satisfies `accept`.
    fn one(&mut self, accept: impl Fn(u8) -> bool) -> bool {
        match self.peek() {
            Some(byte) if accept(byte) => {
                self.pos += 1;
                true
            }
            _ => false,
        }
    }

    /// Consume every leading byte that satisfies `accept` and return how many there were.
    fn many(&mut self, accept: impl Fn(u8) -> bool) -> usize {
        let start = self.pos;
        while self.one(&accept) {}
        self.pos - start
    }

    fn literal(&mut self, text: &str) -> bool {
        if self.bytes[self.pos..].starts_with(text.as_bytes()) {
            self.pos += text.len();
            true
        } else {
            false
        }
    }

    fn sign(&mut self) {
        self.one(|b| b == b'-' || b == b'+');
    }

    /// `(?::[0-5]?[0-9])+`
    fn sexagesimal_groups(&mut self) -> bool {
        let mut groups = 0;
        while self.peek() == Some(b':') {
            let digits = &self.bytes[self.pos + 1..];
            let count = digits.iter().take_while(|b| b.is_ascii_digit()).count();
            if count == 0 || count > 2 || (count == 2 && digits[0] > b'5') {
                return false;
            }
            self.pos += 1 + count;
            groups += 1;
        }
        groups > 0
    }

    /// `(?:[eE][-+][0-9]+)?`, or with an optional sign when `sign_optional`.
    fn exponent(&mut self, sign_optional: bool) -> bool {
        if !self.one(|b| b == b'e' || b == b'E') {
            return true;
        }
        let signed = self.one(|b| b == b'-' || b == b'+');
        (signed || sign_optional) && self.many(|b| b.is_ascii_digit()) > 0
    }

    /// `[0-9]+(?:_[0-9]+)*`
    fn grouped_digits(&mut self) -> bool {
        if self.many(|b| b.is_ascii_digit()) == 0 {
            return false;
        }
        while self.peek() == Some(b'_') {
            self.pos += 1;
            if self.many(|b| b.is_ascii_digit()) == 0 {
                return false;
            }
        }
        true
    }
}

fn digit_or_underscore(byte: u8) -> bool {
    byte.is_ascii_digit() || byte == b'_'
}

fn is_inf_or_nan(bytes: &[u8]) -> bool {
    let unsigned = bytes
        .strip_prefix(b"-")
        .or_else(|| bytes.strip_prefix(b"+"));
    matches!(unsigned.unwrap_or(bytes), b".inf" | b".Inf" | b".INF")
        || matches!(bytes, b".nan" | b".NaN" | b".NAN")
}

/// PyYAML's float pattern.
fn is_float(bytes: &[u8]) -> bool {
    if is_inf_or_nan(bytes) {
        return true;
    }
    // \.[0-9][0-9_]*(?:[eE][-+][0-9]+)?
    let mut c = Cursor::new(bytes);
    if c.one(|b| b == b'.') {
        return c.one(|b| b.is_ascii_digit()) && {
            c.many(digit_or_underscore);
            c.exponent(false) && c.done()
        };
    }
    c.sign();
    if !c.one(|b| b.is_ascii_digit()) {
        return false;
    }
    c.many(digit_or_underscore);
    // [-+]?[0-9][0-9_]*\.[0-9_]*(?:[eE][-+][0-9]+)?
    let mut plain = c;
    if plain.one(|b| b == b'.') {
        plain.many(digit_or_underscore);
        if plain.exponent(false) && plain.done() {
            return true;
        }
    }
    // [-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*
    c.sexagesimal_groups() && c.one(|b| b == b'.') && {
        c.many(digit_or_underscore);
        c.done()
    }
}

/// The float pattern OmegaConf adds to its loader.
fn is_omegaconf_float(bytes: &[u8]) -> bool {
    if is_inf_or_nan(bytes) {
        return true;
    }
    // \.[0-9]+(?:_[0-9]+)*(?:[eE][-+][0-9]+)?
    let mut c = Cursor::new(bytes);
    if c.one(|b| b == b'.') {
        return c.grouped_digits() && c.exponent(false) && c.done();
    }
    c.sign();
    if !c.grouped_digits() {
        return false;
    }
    // [-+]?[0-9]+(?:_[0-9]+)*\.[0-9_]*(?:[eE][-+]?[0-9]+)?
    let mut plain = c;
    if plain.one(|b| b == b'.') {
        plain.many(digit_or_underscore);
        if plain.exponent(true) && plain.done() {
            return true;
        }
    }
    // [-+]?[0-9]+(?:_[0-9]+)*(?:[eE][-+]?[0-9]+)
    let mut exponent = c;
    if matches!(exponent.peek(), Some(b'e' | b'E')) && exponent.exponent(true) && exponent.done() {
        return true;
    }
    // [-+]?[0-9]+(?:_[0-9]+)*(?::[0-5]?[0-9])+\.[0-9_]*
    c.sexagesimal_groups() && c.one(|b| b == b'.') && {
        c.many(digit_or_underscore);
        c.done()
    }
}

/// PyYAML's int pattern.
fn is_int(bytes: &[u8]) -> bool {
    let mut c = Cursor::new(bytes);
    c.sign();
    if c.literal("0b") {
        return c.many(|b| matches!(b, b'0' | b'1' | b'_')) > 0 && c.done();
    }
    if c.literal("0x") {
        return c.many(|b| b.is_ascii_hexdigit() || b == b'_') > 0 && c.done();
    }
    if c.one(|b| b == b'0') {
        // 0, or octal: 0[0-7_]+
        c.many(|b| matches!(b, b'0'..=b'7' | b'_'));
        return c.done();
    }
    if !c.one(|b| matches!(b, b'1'..=b'9')) {
        return false;
    }
    c.many(digit_or_underscore);
    c.done() || (c.sexagesimal_groups() && c.done())
}

/// PyYAML's timestamp pattern. The dumper quotes strings that match it.
fn is_timestamp(bytes: &[u8]) -> bool {
    let digit = |b: u8| b.is_ascii_digit();
    let mut c = Cursor::new(bytes);
    if !(c.one(digit) && c.one(digit) && c.one(digit) && c.one(digit) && c.one(|b| b == b'-')) {
        return false;
    }
    // [0-9][0-9]-[0-9][0-9] alone is a date.
    let mut date = c;
    if date.one(digit)
        && date.one(digit)
        && date.one(|b| b == b'-')
        && date.one(digit)
        && date.one(digit)
        && date.done()
    {
        return true;
    }
    let one_or_two = |c: &mut Cursor| {
        c.one(digit) && {
            c.one(digit);
            true
        }
    };
    let two = |c: &mut Cursor| c.one(digit) && c.one(digit);
    if !(one_or_two(&mut c) && c.one(|b| b == b'-') && one_or_two(&mut c)) {
        return false;
    }
    if !c.one(|b| b == b't' || b == b'T') && c.many(|b| b == b' ' || b == b'\t') == 0 {
        return false;
    }
    if !(one_or_two(&mut c)
        && c.one(|b| b == b':')
        && two(&mut c)
        && c.one(|b| b == b':')
        && two(&mut c))
    {
        return false;
    }
    if c.one(|b| b == b'.') {
        c.many(digit);
    }
    if c.done() {
        return true;
    }
    c.many(|b| b == b' ' || b == b'\t');
    if c.one(|b| b == b'Z') {
        return c.done();
    }
    if !(c.one(|b| b == b'-' || b == b'+') && one_or_two(&mut c)) {
        return false;
    }
    if c.one(|b| b == b':') && !two(&mut c) {
        return false;
    }
    c.done()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loader(text: &str) -> Implicit {
        resolve(text, Schema::Loader)
    }

    #[test]
    fn test_bool_and_null() {
        for text in ["yes", "No", "ON", "off", "true", "FALSE"] {
            assert_eq!(loader(text), Implicit::Bool, "{text}");
        }
        for text in ["y", "n", "Y", "tRue", "nO", "oN"] {
            assert_eq!(loader(text), Implicit::Str, "{text}");
        }
        for text in ["", "~", "null", "Null", "NULL"] {
            assert_eq!(loader(text), Implicit::Null, "{text}");
        }
        assert_eq!(loader("nULL"), Implicit::Str);
        assert_eq!(loader("<<"), Implicit::Merge);
        assert_eq!(loader("="), Implicit::Value);
    }

    #[test]
    fn test_int() {
        for text in [
            "0", "-0", "+1", "1_000", "017", "0_7", "0b11", "0x1F", "1:30", "-1:30:59", "1__0",
            "0_",
        ] {
            assert_eq!(loader(text), Implicit::Int, "{text}");
        }
        for text in [
            "09", "0o17", "1:60", "1:", "0b", "0x", "+", "-", "_1", "0b12", "1:300",
        ] {
            assert_eq!(loader(text), Implicit::Str, "{text}");
        }
    }

    #[test]
    fn test_float() {
        for text in [
            "1.0", "1.", ".5", "-1.5e+3", "1_0.0_1", "1:30.5", ".inf", "-.INF", "+.Inf", ".nan",
            ".NaN", "1e3", "1E-3", "1.5e3", "1_0e1", "1.e5",
        ] {
            assert_eq!(loader(text), Implicit::Float, "{text}");
        }
        for text in [
            ".", ".e3", "1e", "e3", ".5e3", "+.nan", "-.nan", ".Nan", "1_e3", "1__0e1", "1:30",
            "1.5.2", "._5",
        ] {
            assert_ne!(loader(text), Implicit::Float, "{text}");
        }
    }

    #[test]
    fn test_dumper_schema() {
        let dumper = |text| resolve(text, Schema::Dumper);
        // The stock float pattern needs a dot, and a signed exponent.
        assert_eq!(dumper("1e3"), Implicit::Str);
        assert_eq!(dumper("1.5e3"), Implicit::Str);
        assert_eq!(dumper("1.0e+20"), Implicit::Float);
        for text in [
            "2024-01-01",
            "2024-1-1 10:00:00",
            "2024-01-01T10:00:00.5Z",
            "2024-01-01 10:00:00 +05:30",
            "2024-01-01t1:00:00-5",
        ] {
            assert_eq!(dumper(text), Implicit::Timestamp, "{text}");
            assert_eq!(loader(text), Implicit::Str, "{text}");
        }
        for text in [
            "2024-1-1",
            "2024-01-01 10:00",
            "2024-01-01T10:00:00 ",
            "24-01-01",
            "2024-01-01T10:00:00+05:3",
        ] {
            assert_eq!(dumper(text), Implicit::Str, "{text}");
        }
    }
}
