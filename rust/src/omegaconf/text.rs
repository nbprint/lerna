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
        ConfigValue::Float(f) => float_repr(*f),
        ConfigValue::String(text) | ConfigValue::Interpolation(text) => str_repr(text),
        ConfigValue::Missing => "'???'".to_string(),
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
    let scientific = format!("{f:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..16).contains(&exponent) {
        let plain = f.to_string();
        if plain.contains('.') {
            plain
        } else {
            format!("{plain}.0")
        }
    } else {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exponent.abs())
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
pub(crate) fn parse_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit() || c == b'_') {
        return None;
    }
    let digits = strip_underscores(digits)?;
    let value: i64 = digits.parse().ok()?;
    Some(if text.starts_with('-') { -value } else { value })
}

/// `float(text)`
pub(crate) fn parse_float(text: &str) -> Option<f64> {
    let text = text.trim();
    let valid = text
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"+-._".contains(&c));
    if !valid {
        return None;
    }
    strip_underscores(text)?.parse().ok()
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
        assert_eq!(parse_int("10"), Some(10));
        assert_eq!(parse_int(" -1_000 "), Some(-1000));
        assert_eq!(parse_int("+7"), Some(7));
        assert_eq!(parse_int("007"), Some(7));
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
        for text in ["", "abc", "1.0.0", "1 0", "_1.0"] {
            assert_eq!(parse_float(text), None, "{text}");
        }
    }
}
