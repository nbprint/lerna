// Copyright (c) Lerna Contributors. All Rights Reserved
//! YAML output that matches `OmegaConf.to_yaml` byte for byte. This is a port of the
//! block-style half of PyYAML's emitter, with OmegaConf's rule for quoting strings.

use std::cmp::Ordering;

use super::resolver::{is_yaml_bool_word, resolve, Implicit, Schema};
use crate::config::{ConfigDict, ConfigValue};
use crate::omegaconf::text::{float_repr, parse_float, parse_int};

const BEST_INDENT: usize = 2;
const BEST_WIDTH: usize = 80;
/// A key at least this long, tag included, is written in the `? key` form.
const MAX_SIMPLE_KEY: usize = 128;

fn is_break(ch: char) -> bool {
    matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn is_space_or_break(ch: char) -> bool {
    matches!(ch, '\0' | ' ' | '\t' | '\r') || is_break(ch)
}

/// What PyYAML's `analyze_scalar` learns about a scalar.
struct Analysis {
    empty: bool,
    multiline: bool,
    allow_block_plain: bool,
    allow_single_quoted: bool,
}

fn analyze(text: &[char]) -> Analysis {
    if text.is_empty() {
        return Analysis {
            empty: true,
            multiline: false,
            allow_block_plain: true,
            allow_single_quoted: true,
        };
    }
    let mut block_indicators =
        text.starts_with(&['-', '-', '-']) || text.starts_with(&['.', '.', '.']);
    let mut line_breaks = false;
    let mut special_characters = false;
    let mut leading_space = false;
    let mut leading_break = false;
    let mut trailing_space = false;
    let mut trailing_break = false;
    let mut break_space = false;
    let mut space_break = false;
    let mut preceded_by_whitespace = true;
    let mut previous_space = false;
    let mut previous_break = false;
    let last = text.len() - 1;
    for (index, &ch) in text.iter().enumerate() {
        let followed_by_whitespace = text
            .get(index + 1)
            .is_none_or(|&next| is_space_or_break(next));
        if index == 0 {
            if "#,[]{}&*!|>'\"%@`".contains(ch) {
                block_indicators = true;
            }
            if (ch == '?' || ch == ':' || ch == '-') && followed_by_whitespace {
                block_indicators = true;
            }
        } else if (ch == ':' && followed_by_whitespace) || (ch == '#' && preceded_by_whitespace) {
            block_indicators = true;
        }
        if is_break(ch) {
            line_breaks = true;
        }
        if !(ch == '\n' || (' '..='~').contains(&ch)) {
            let printable = ch == '\u{85}'
                || ('\u{a0}'..='\u{d7ff}').contains(&ch)
                || ('\u{e000}'..='\u{fffd}').contains(&ch)
                || ('\u{10000}'..'\u{10ffff}').contains(&ch);
            if !printable || ch == '\u{feff}' {
                special_characters = true;
            }
        }
        if ch == ' ' {
            leading_space |= index == 0;
            trailing_space |= index == last;
            break_space |= previous_break;
            previous_space = true;
            previous_break = false;
        } else if is_break(ch) {
            leading_break |= index == 0;
            trailing_break |= index == last;
            space_break |= previous_space;
            previous_space = false;
            previous_break = true;
        } else {
            previous_space = false;
            previous_break = false;
        }
        preceded_by_whitespace = is_space_or_break(ch);
    }
    let mut allow_block_plain = true;
    let mut allow_single_quoted = true;
    if leading_space || leading_break || trailing_space || trailing_break {
        allow_block_plain = false;
    }
    if break_space {
        allow_block_plain = false;
        allow_single_quoted = false;
    }
    if space_break || special_characters {
        allow_block_plain = false;
        allow_single_quoted = false;
    }
    if line_breaks || block_indicators {
        allow_block_plain = false;
    }
    Analysis {
        empty: false,
        multiline: line_breaks,
        allow_block_plain,
        allow_single_quoted,
    }
}

/// A scalar ready to be written.
struct Scalar {
    text: Vec<char>,
    /// Length of the tag PyYAML attaches to the node (`!!str`), which counts toward the
    /// simple key limit even though it is not written.
    tag_len: usize,
    /// Whether the text reads back as the same type without quotes.
    plain: bool,
}

/// `repr(float)` in the form PyYAML writes: lowercase, with a `.0` before a bare exponent.
fn float_text(value: f64) -> String {
    if value.is_nan() {
        ".nan".to_string()
    } else if value.is_infinite() {
        if value > 0.0 { ".inf" } else { "-.inf" }.to_string()
    } else {
        let text = float_repr(value);
        if !text.contains('.') && text.contains('e') {
            text.replacen('e', ".0e", 1)
        } else {
            text
        }
    }
}

fn string_scalar(text: &str) -> Scalar {
    let quoted =
        is_yaml_bool_word(text) || parse_int(text).is_some() || parse_float(text).is_some();
    Scalar {
        text: text.chars().collect(),
        tag_len: "!!str".len(),
        plain: !quoted && resolve(text, Schema::Dumper) == Implicit::Str,
    }
}

fn scalar(value: &ConfigValue) -> Option<Scalar> {
    let (text, tag) = match value {
        ConfigValue::Null => ("null".to_string(), "!!null"),
        ConfigValue::Bool(b) => (b.to_string(), "!!bool"),
        ConfigValue::Int(i) => (i.to_string(), "!!int"),
        ConfigValue::BigInt(i) => (i.to_string(), "!!int"),
        ConfigValue::Float(f) => (float_text(*f), "!!float"),
        ConfigValue::String(text) | ConfigValue::Interpolation(text) => {
            return Some(string_scalar(text))
        }
        ConfigValue::Missing => return Some(string_scalar("???")),
        ConfigValue::Object(object) => return Some(string_scalar(&format!("{object:?}"))),
        ConfigValue::List(_) | ConfigValue::Dict(_) => return None,
    };
    Some(Scalar {
        text: text.chars().collect(),
        tag_len: tag.len(),
        plain: true,
    })
}

/// Order two mapping keys the way Python compares them, or `None` when Python would
/// raise `TypeError` (a string against a number).
fn compare_keys(a: &ConfigValue, b: &ConfigValue) -> Option<Ordering> {
    fn number(value: &ConfigValue) -> Option<f64> {
        match value {
            ConfigValue::Int(i) => Some(*i as f64),
            ConfigValue::Float(f) => Some(*f),
            ConfigValue::Bool(b) => Some(f64::from(u8::from(*b))),
            _ => None,
        }
    }
    match (a, b) {
        (ConfigValue::String(a), ConfigValue::String(b)) => Some(a.cmp(b)),
        (ConfigValue::Int(a), ConfigValue::Int(b)) => Some(a.cmp(b)),
        _ => number(a)?.partial_cmp(&number(b)?),
    }
}

fn entries(dict: &ConfigDict, sort_keys: bool) -> Vec<(ConfigValue, &ConfigValue)> {
    let mut entries: Vec<(ConfigValue, &ConfigValue)> = dict
        .iter()
        .map(|(name, value)| {
            let key = dict
                .typed_key(name)
                .cloned()
                .unwrap_or_else(|| ConfigValue::String(name.to_string()));
            (key, value)
        })
        .collect();
    let comparable = entries
        .iter()
        .all(|(key, _)| compare_keys(key, &entries[0].0).is_some());
    if sort_keys && comparable {
        entries.sort_by(|(a, _), (b, _)| compare_keys(a, b).unwrap_or(Ordering::Equal));
    }
    entries
}

struct Emitter {
    out: String,
    column: usize,
    whitespace: bool,
    indention: bool,
    indent: Option<usize>,
    open_ended: bool,
    sort_keys: bool,
}

impl Emitter {
    fn write(&mut self, text: &[char]) {
        self.column += text.len();
        self.out.extend(text);
    }

    fn write_str(&mut self, text: &str) {
        self.column += text.chars().count();
        self.out.push_str(text);
    }

    fn write_indicator(
        &mut self,
        indicator: &str,
        need_whitespace: bool,
        whitespace: bool,
        indention: bool,
    ) {
        if !(self.whitespace || !need_whitespace) {
            self.write_str(" ");
        }
        self.write_str(indicator);
        self.whitespace = whitespace;
        self.indention = self.indention && indention;
        self.open_ended = false;
    }

    fn write_indent(&mut self) {
        let indent = self.indent.unwrap_or(0);
        if !self.indention || self.column > indent || (self.column == indent && !self.whitespace) {
            self.write_line_break('\n');
        }
        if self.column < indent {
            self.whitespace = true;
            self.out
                .extend(std::iter::repeat_n(' ', indent - self.column));
            self.column = indent;
        }
    }

    fn write_line_break(&mut self, ch: char) {
        self.whitespace = true;
        self.indention = true;
        self.column = 0;
        self.out.push(ch);
    }

    /// The breaks in `text[start..end]`. A run that starts with `\n` gets one more,
    /// because a single break inside a scalar folds into a space when read back.
    fn write_breaks(&mut self, breaks: &[char]) {
        if breaks.first() == Some(&'\n') {
            self.write_line_break('\n');
        }
        for &ch in breaks {
            self.write_line_break(ch);
        }
        self.write_indent();
    }

    fn write_plain(&mut self, text: &[char], split: bool, root: bool) {
        if root {
            self.open_ended = true;
        }
        if text.is_empty() {
            return;
        }
        if !self.whitespace {
            self.write_str(" ");
        }
        self.whitespace = false;
        self.indention = false;
        let mut spaces = false;
        let mut breaks = false;
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end && self.column > BEST_WIDTH && split {
                        self.write_indent();
                        self.whitespace = false;
                        self.indention = false;
                    } else {
                        self.write(&text[start..end]);
                    }
                    start = end;
                }
            } else if breaks {
                if !ch.is_some_and(is_break) {
                    self.write_breaks(&text[start..end]);
                    self.whitespace = false;
                    self.indention = false;
                    start = end;
                }
            } else if ch.is_none_or(|ch| ch == ' ' || is_break(ch)) {
                self.write(&text[start..end]);
                start = end;
            }
            if let Some(ch) = ch {
                spaces = ch == ' ';
                breaks = is_break(ch);
            }
        }
    }

    fn write_single_quoted(&mut self, text: &[char], split: bool) {
        self.write_indicator("'", true, false, false);
        let mut spaces = false;
        let mut breaks = false;
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            if spaces {
                if ch != Some(' ') {
                    if start + 1 == end
                        && self.column > BEST_WIDTH
                        && split
                        && start != 0
                        && end != text.len()
                    {
                        self.write_indent();
                    } else {
                        self.write(&text[start..end]);
                    }
                    start = end;
                }
            } else if breaks {
                if !ch.is_some_and(is_break) {
                    self.write_breaks(&text[start..end]);
                    start = end;
                }
            } else if ch.is_none_or(|ch| ch == ' ' || ch == '\'' || is_break(ch)) && start < end {
                self.write(&text[start..end]);
                start = end;
            }
            if ch == Some('\'') {
                self.write_str("''");
                start = end + 1;
            }
            if let Some(ch) = ch {
                spaces = ch == ' ';
                breaks = is_break(ch);
            }
        }
        self.write_indicator("'", false, false, false);
    }

    fn write_double_quoted(&mut self, text: &[char], split: bool) {
        self.write_indicator("\"", true, false, false);
        let mut start = 0;
        for end in 0..=text.len() {
            let ch = text.get(end).copied();
            let verbatim = ch.is_some_and(|ch| {
                !"\"\\\u{85}\u{2028}\u{2029}\u{feff}".contains(ch)
                    && ((' '..='~').contains(&ch)
                        || ('\u{a0}'..='\u{d7ff}').contains(&ch)
                        || ('\u{e000}'..='\u{fffd}').contains(&ch))
            });
            if !verbatim {
                if start < end {
                    self.write(&text[start..end]);
                    start = end;
                }
                if let Some(ch) = ch {
                    let escape = match ch {
                        '\0' => "\\0".to_string(),
                        '\u{7}' => "\\a".to_string(),
                        '\u{8}' => "\\b".to_string(),
                        '\t' => "\\t".to_string(),
                        '\n' => "\\n".to_string(),
                        '\u{b}' => "\\v".to_string(),
                        '\u{c}' => "\\f".to_string(),
                        '\r' => "\\r".to_string(),
                        '\u{1b}' => "\\e".to_string(),
                        '"' => "\\\"".to_string(),
                        '\\' => "\\\\".to_string(),
                        '\u{85}' => "\\N".to_string(),
                        '\u{a0}' => "\\_".to_string(),
                        '\u{2028}' => "\\L".to_string(),
                        '\u{2029}' => "\\P".to_string(),
                        ch if ch <= '\u{ff}' => format!("\\x{:02X}", ch as u32),
                        ch if ch <= '\u{ffff}' => format!("\\u{:04X}", ch as u32),
                        ch => format!("\\U{:08X}", ch as u32),
                    };
                    self.write_str(&escape);
                    start = end + 1;
                }
            }
            if 0 < end
                && end + 1 < text.len()
                && (ch == Some(' ') || start >= end)
                && self.column + end > BEST_WIDTH + start
                && split
            {
                if start < end {
                    self.write(&text[start..end]);
                    start = end;
                }
                self.write_str("\\");
                self.write_indent();
                self.whitespace = false;
                self.indention = false;
                if text[start] == ' ' {
                    self.write_str("\\");
                }
            }
        }
        self.write_indicator("\"", false, false, false);
    }

    fn scalar(&mut self, scalar: &Scalar, root: bool, simple_key: bool) {
        let analysis = analyze(&scalar.text);
        let saved = self.indent;
        self.indent = Some(
            self.indent
                .map_or(BEST_INDENT, |indent| indent + BEST_INDENT),
        );
        let split = !simple_key;
        let plain = scalar.plain
            && !(simple_key && (analysis.empty || analysis.multiline))
            && analysis.allow_block_plain;
        if plain {
            self.write_plain(&scalar.text, split, root);
        } else if analysis.allow_single_quoted && !(simple_key && analysis.multiline) {
            self.write_single_quoted(&scalar.text, split);
        } else {
            self.write_double_quoted(&scalar.text, split);
        }
        self.indent = saved;
    }

    fn node(&mut self, value: &ConfigValue, root: bool, mapping: bool, simple_key: bool) {
        match value {
            ConfigValue::List(items) if items.is_empty() => {
                self.write_indicator("[", true, true, false);
                self.write_indicator("]", false, false, false);
            }
            ConfigValue::Dict(dict) if dict.is_empty() => {
                self.write_indicator("{", true, true, false);
                self.write_indicator("}", false, false, false);
            }
            ConfigValue::List(items) => {
                let indentless = mapping && !self.indention;
                let saved = self.indent;
                self.indent = Some(match self.indent {
                    None => 0,
                    Some(indent) if indentless => indent,
                    Some(indent) => indent + BEST_INDENT,
                });
                for item in items {
                    self.write_indent();
                    self.write_indicator("-", true, false, true);
                    self.node(item, false, false, false);
                }
                self.indent = saved;
            }
            ConfigValue::Dict(dict) => {
                let saved = self.indent;
                self.indent = Some(self.indent.map_or(0, |indent| indent + BEST_INDENT));
                for (key, item) in entries(dict, self.sort_keys) {
                    self.write_indent();
                    let Some(key) = scalar(&key) else { continue };
                    let analysis = analyze(&key.text);
                    let simple = key.tag_len + key.text.len() < MAX_SIMPLE_KEY
                        && !analysis.empty
                        && !analysis.multiline;
                    if simple {
                        self.scalar(&key, false, true);
                        self.write_indicator(":", false, false, false);
                    } else {
                        self.write_indicator("?", true, false, true);
                        self.scalar(&key, false, false);
                        self.write_indent();
                        self.write_indicator(":", true, false, true);
                    }
                    self.node(item, false, true, false);
                }
                self.indent = saved;
            }
            value => {
                if let Some(scalar) = scalar(value) {
                    self.scalar(&scalar, root, simple_key);
                }
            }
        }
    }
}

/// Dump a value as a YAML document in block style.
pub fn dump(value: &ConfigValue, sort_keys: bool) -> String {
    let mut emitter = Emitter {
        out: String::new(),
        column: 0,
        whitespace: true,
        indention: true,
        indent: None,
        open_ended: false,
        sort_keys,
    };
    emitter.node(value, true, false, false);
    emitter.write_indent();
    if emitter.open_ended {
        emitter.write_indicator("...", true, false, false);
        emitter.write_indent();
    }
    emitter.out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> ConfigValue {
        ConfigValue::List(items.iter().map(|&item| item.into()).collect())
    }

    fn dict(entries: Vec<(ConfigValue, ConfigValue)>) -> ConfigValue {
        let mut dict = ConfigDict::new();
        for (key, value) in entries {
            match key {
                ConfigValue::String(key) => dict.insert(key, value),
                key => dict.insert_typed(key, value),
            }
        }
        ConfigValue::Dict(dict)
    }

    // The expected text in these tests is the output of `OmegaConf.to_yaml` in omegaconf 2.3.

    #[test]
    fn test_scalars() {
        let value = dict(vec![
            ("n".into(), ConfigValue::Null),
            ("t".into(), true.into()),
            ("i".into(), (-3).into()),
            ("f".into(), 1.5.into()),
            ("big".into(), 1e20.into()),
            ("small".into(), 1.5e-5.into()),
            ("inf".into(), f64::INFINITY.into()),
            ("nan".into(), f64::NAN.into()),
            ("s".into(), "text".into()),
            ("m".into(), ConfigValue::Missing),
            ("r".into(), ConfigValue::Interpolation("${s}".into())),
        ]);
        assert_eq!(
            dump(&value, false),
            "'n': null\nt: true\ni: -3\nf: 1.5\nbig: 1.0e+20\nsmall: 1.5e-05\n'inf': .inf\n'nan': .nan\ns: text\nm: ???\nr: ${s}\n"
        );
    }

    #[test]
    fn test_strings_that_need_quotes() {
        let value = strings(&[
            "yes",
            "y",
            "1",
            "1e3",
            "1_0",
            "inf",
            "",
            "null",
            "~",
            "2001-01-01",
            "a: b",
            " lead",
            "#c",
            "- x",
            "<<",
            "=",
        ]);
        assert_eq!(
            dump(&value, false),
            "- 'yes'\n- 'y'\n- '1'\n- '1e3'\n- '1_0'\n- 'inf'\n- ''\n- 'null'\n- '~'\n- '2001-01-01'\n- 'a: b'\n- ' lead'\n- '#c'\n- '- x'\n- '<<'\n- '='\n"
        );
        let value = strings(&["a:b", "a#b", "x-y", "é", "1.2.3", "0x1g"]);
        assert_eq!(
            dump(&value, false),
            "- a:b\n- a#b\n- x-y\n- é\n- 1.2.3\n- 0x1g\n"
        );
        let value = strings(&["a\tb", "bell\u{7}", "trail \n", "\u{feff}", "it's"]);
        assert_eq!(
            dump(&value, false),
            "- \"a\\tb\"\n- \"bell\\a\"\n- \"trail \\n\"\n- \"\\uFEFF\"\n- it's\n"
        );
    }

    #[test]
    fn test_multiline_strings() {
        let value = dict(vec![
            ("a".into(), "one\ntwo".into()),
            ("b".into(), "one\n\ntwo\n".into()),
        ]);
        assert_eq!(
            dump(&value, false),
            "a: 'one\n\n  two'\nb: 'one\n\n\n  two\n\n  '\n"
        );
    }

    #[test]
    fn test_nesting() {
        let inner = dict(vec![
            ("b".into(), ConfigValue::List(vec![])),
            ("c".into(), dict(vec![])),
        ]);
        let item = dict(vec![
            ("f".into(), 1.into()),
            ("g".into(), ConfigValue::List(vec![2.into()])),
        ]);
        let value = dict(vec![
            (
                "a".into(),
                ConfigValue::List(vec![
                    1.into(),
                    ConfigValue::List(vec![2.into(), 3.into()]),
                    inner,
                ]),
            ),
            (
                "d".into(),
                dict(vec![("e".into(), ConfigValue::List(vec![item]))]),
            ),
        ]);
        assert_eq!(
            dump(&value, false),
            "a:\n- 1\n- - 2\n  - 3\n- b: []\n  c: {}\nd:\n  e:\n  - f: 1\n    g:\n    - 2\n"
        );
        assert_eq!(dump(&dict(vec![]), false), "{}\n");
        assert_eq!(dump(&ConfigValue::List(vec![]), false), "[]\n");
    }

    #[test]
    fn test_keys() {
        let longest_simple = "k".repeat(122);
        let too_long = "k".repeat(123);
        let value = dict(vec![
            (2.into(), "a".into()),
            (true.into(), "b".into()),
            (1.5.into(), "c".into()),
            ("".into(), "d".into()),
            ("multi\nline".into(), "e".into()),
            (too_long.as_str().into(), "f".into()),
            (longest_simple.as_str().into(), "g".into()),
        ]);
        assert_eq!(
            dump(&value, false),
            format!("2: a\ntrue: b\n1.5: c\n? ''\n: d\n? 'multi\n\n  line'\n: e\n? {too_long}\n: f\n{longest_simple}: g\n")
        );
    }

    #[test]
    fn test_long_lines_fold() {
        let long = "word ".repeat(20);
        let line =
            "word word word word word word word word word word word word word word word word";
        let value = dict(vec![
            ("a".into(), long.trim_end().into()),
            (
                "b".into(),
                ConfigValue::List(vec![format!("{long}it's").as_str().into()]),
            ),
            (
                "c".into(),
                dict(vec![("d".into(), format!("{long}\ttab").as_str().into())]),
            ),
        ]);
        assert_eq!(
            dump(&value, false),
            format!(
                "a: {line}\n  word word word word\nb:\n- {line}\n  word word word word it's\nc:\n  d: \"{line}\\\n    \\ word word word word \\ttab\"\n"
            )
        );
    }

    #[test]
    fn test_sort_keys() {
        let mixed = dict(vec![
            ("b".into(), 1.into()),
            ("a".into(), 2.into()),
            (10.into(), 3.into()),
            (9.into(), 4.into()),
        ]);
        // Strings and numbers do not compare in Python, so the order is kept.
        assert_eq!(dump(&mixed, true), "b: 1\na: 2\n10: 3\n9: 4\n");
        let numbers = dict(vec![
            (10.into(), 3.into()),
            (9.into(), 4.into()),
            (1.5.into(), 1.into()),
            (false.into(), 0.into()),
        ]);
        assert_eq!(dump(&numbers, true), "false: 0\n1.5: 1\n9: 4\n10: 3\n");
        let nested = dict(vec![
            ("b".into(), 1.into()),
            (
                "a".into(),
                dict(vec![("z".into(), 1.into()), ("y".into(), 2.into())]),
            ),
        ]);
        assert_eq!(dump(&nested, true), "a:\n  'y': 2\n  z: 1\nb: 1\n");
    }

    #[test]
    fn test_root_scalar() {
        assert_eq!(dump(&"abc".into(), false), "abc\n...\n");
        assert_eq!(dump(&"yes".into(), false), "'yes'\n");
    }
}
