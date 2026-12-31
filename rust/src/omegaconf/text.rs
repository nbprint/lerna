// Copyright (c) Lerna Contributors. All Rights Reserved
//! Python-compatible conversions between values and text.
//!
//! OmegaConf builds strings with `str()` and converts strings with `int()` and
//! `float()`, so string interpolations and typed nodes depend on Python's formats.

use crate::config::ConfigValue;

/// `str(value)`
pub(crate) fn py_str(value: &ConfigValue) -> String {
    match value {
        ConfigValue::String(text) | ConfigValue::Interpolation(text) => text.clone(),
        ConfigValue::Missing => "???".to_string(),
        other => py_repr(other),
    }
}

/// `repr(value)`
pub(crate) fn py_repr(value: &ConfigValue) -> String {
    match value {
        ConfigValue::Null => "None".to_string(),
        ConfigValue::Bool(true) => "True".to_string(),
        ConfigValue::Bool(false) => "False".to_string(),
        ConfigValue::Int(i) => i.to_string(),
        ConfigValue::BigInt(i) => i.to_string(),
        ConfigValue::Float(f) => float_repr(*f),
        ConfigValue::String(text) | ConfigValue::Interpolation(text) => str_repr(text),
        ConfigValue::Missing => "'???'".to_string(),
        ConfigValue::Object(object) => format!("{object:?}"),
        ConfigValue::List(items) => {
            let items: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", items.join(", "))
        }
        ConfigValue::Dict(dict) => {
            let items: Vec<String> = dict
                .iter()
                .map(|(key, value)| {
                    let key = match dict.typed_key(key) {
                        Some(typed) => py_repr(typed),
                        None => str_repr(key),
                    };
                    format!("{key}: {}", py_repr(value))
                })
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

fn str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(float)`: the shortest round-tripping digits, in scientific notation when
/// the exponent is below -4 or at least 16.
pub(crate) fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let shortest = format!("{:e}", f.abs());
    let count = shortest
        .bytes()
        .take_while(|&b| b != b'e')
        .filter(u8::is_ascii_digit)
        .count();
    // When two candidates of that length are equally close, Python picks the even one.
    // Formatting to a fixed number of digits rounds the same way.
    let rounded = format!("{:.*e}", count - 1, f.abs());
    let scientific = if rounded.parse() == Ok(f.abs()) {
        rounded
    } else {
        shortest
    };
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = match digits.trim_end_matches('0') {
        "" => "0",
        trimmed => trimmed,
    };
    let sign = if f.is_sign_negative() { "-" } else { "" };
    if exponent >= 16 || exponent < -4 {
        let fraction = if digits.len() > 1 { "." } else { "" };
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        return format!(
            "{sign}{}{fraction}{}e{exponent_sign}{:02}",
            &digits[..1],
            &digits[1..],
            exponent.abs()
        );
    }
    if exponent < 0 {
        let zeros = "0".repeat(exponent.unsigned_abs() as usize - 1);
        return format!("{sign}0.{zeros}{digits}");
    }
    let whole = exponent as usize + 1;
    if digits.len() > whole {
        format!("{sign}{}.{}", &digits[..whole], &digits[whole..])
    } else {
        format!("{sign}{digits}{}.0", "0".repeat(whole - digits.len()))
    }
}

/// Drop the underscores Python allows between digits, or `None` if they are misplaced.
fn strip_underscores(text: &str) -> Option<String> {
    if text.starts_with('_') || text.ends_with('_') || text.contains("__") {
        return None;
    }
    Some(text.replace('_', ""))
}

/// `int(text)` for base 10.
pub(crate) fn parse_int(text: &str) -> Option<ConfigValue> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit() || c == b'_') {
        return None;
    }
    let digits = strip_underscores(digits)?;
    if let Ok(value) = digits.parse::<i64>() {
        return Some(ConfigValue::Int(if text.starts_with('-') {
            -value
        } else {
            value
        }));
    }
    let magnitude = digits.parse::<num_bigint::BigInt>().ok()?;
    let value = if text.starts_with('-') {
        -magnitude
    } else {
        magnitude
    };
    Some(ConfigValue::from(value))
}

/// `[0-9](_?[0-9])*` at the front of `bytes`, returning what follows it.
fn digit_part(bytes: &[u8]) -> Option<&[u8]> {
    let mut end = 0;
    loop {
        let digits = bytes[end..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        end += digits;
        if bytes.get(end) != Some(&b'_') {
            return Some(&bytes[end..]);
        }
        end += 1;
    }
}

/// Whether `bytes` is a number `float()` accepts: digits with an optional fraction and
/// exponent, where an underscore may only sit between two digits.
fn is_float_literal(bytes: &[u8]) -> bool {
    let (whole, mut rest) = match digit_part(bytes) {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    if let Some(after_dot) = rest.strip_prefix(b".") {
        rest = match digit_part(after_dot) {
            Some(rest) => rest,
            None if whole => after_dot,
            None => return false,
        };
    } else if !whole {
        return false;
    }
    match rest.split_first() {
        None => true,
        Some((b'e' | b'E', exponent)) => {
            let exponent = exponent
                .strip_prefix(b"+")
                .or_else(|| exponent.strip_prefix(b"-"))
                .unwrap_or(exponent);
            digit_part(exponent).is_some_and(<[u8]>::is_empty)
        }
        Some(_) => false,
    }
}

/// `float(text)`
pub(crate) fn parse_float(text: &str) -> Option<f64> {
    let text = text.trim();
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let named = ["inf", "infinity", "nan"]
        .iter()
        .any(|name| unsigned.eq_ignore_ascii_case(name));
    if !named && !is_float_literal(unsigned.as_bytes()) {
        return None;
    }
    text.replace('_', "").parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigDict;

    #[test]
    fn test_float_repr() {
        assert_eq!(float_repr(1.0), "1.0");
        assert_eq!(float_repr(-0.5), "-0.5");
        assert_eq!(float_repr(3.14), "3.14");
        assert_eq!(float_repr(1e15), "1000000000000000.0");
        assert_eq!(float_repr(1e16), "1e+16");
        assert_eq!(float_repr(1.5e-5), "1.5e-05");
        assert_eq!(float_repr(0.0001), "0.0001");
        assert_eq!(float_repr(-0.0), "-0.0");
        assert_eq!(float_repr(1e22), "1e+22");
        assert_eq!(float_repr(5e-324), "5e-324");
        assert_eq!(float_repr(123456789.125), "123456789.125");
        // Halfway between two 16-digit candidates: the even one, as in Python.
        assert_eq!(float_repr(9003698084711.0625), "9003698084711.062");
        assert_eq!(float_repr(f64::INFINITY), "inf");
        assert_eq!(float_repr(f64::NAN), "nan");
    }

    #[test]
    fn test_py_str() {
        assert_eq!(py_str(&ConfigValue::Null), "None");
        assert_eq!(py_str(&ConfigValue::Bool(true)), "True");
        assert_eq!(py_str(&ConfigValue::String("a b".into())), "a b");
        let mut dict = ConfigDict::new();
        dict.insert("a".into(), ConfigValue::List(vec![1.into(), "x".into()]));
        dict.insert_typed(ConfigValue::Int(2), ConfigValue::String("it's".into()));
        assert_eq!(
            py_str(&ConfigValue::Dict(dict)),
            "{'a': [1, 'x'], 2: \"it's\"}"
        );
    }

    #[test]
    fn test_parse_int() {
        assert_eq!(parse_int("10"), Some(ConfigValue::Int(10)));
        assert_eq!(parse_int(" -1_000 "), Some(ConfigValue::Int(-1000)));
        assert_eq!(parse_int("+7"), Some(ConfigValue::Int(7)));
        assert_eq!(parse_int("007"), Some(ConfigValue::Int(7)));
        for text in ["", "1.0", "1__0", "_1", "1_", "abc", "--1", "1e3"] {
            assert_eq!(parse_int(text), None, "{text}");
        }
    }

    #[test]
    fn test_parse_float() {
        assert_eq!(parse_float("1"), Some(1.0));
        assert_eq!(parse_float(" 1_0.5 "), Some(10.5));
        assert_eq!(parse_float("1e3"), Some(1000.0));
        assert_eq!(parse_float("-inf"), Some(f64::NEG_INFINITY));
        assert!(parse_float("NaN").unwrap().is_nan());
        assert_eq!(parse_float("1."), Some(1.0));
        assert_eq!(parse_float(".5e-1"), Some(0.05));
        assert_eq!(parse_float("+Infinity"), Some(f64::INFINITY));
        for text in [
            "", "abc", "1.0.0", "1 0", "_1.0", "1_.5", "1._5", "1e_5", "1e+_5", "1__0", ".", "e5",
            "1e", "0x10", "in",
        ] {
            assert_eq!(parse_float(text), None, "{text}");
        }
    }
}
