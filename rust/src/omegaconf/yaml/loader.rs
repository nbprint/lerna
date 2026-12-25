// Copyright (c) Lerna Contributors. All Rights Reserved
//! YAML loading with the rules of OmegaConf's PyYAML loader: YAML 1.1 scalar types,
//! merge keys, and an error on duplicate string keys.

use std::collections::{HashMap, HashSet};

use yaml_rust2::parser::{Event, Parser, Tag};
use yaml_rust2::scanner::TScalarStyle;

use super::resolver::{resolve, Implicit, Schema};
use crate::config::{ConfigDict, ConfigValue};
use crate::omegaconf::errors::{ErrorKind, OmegaConfError, Result};

const PREFIX: &str = "tag:yaml.org,2002:";

/// The most nodes a document may have once its aliases are expanded.
const MAX_EXPANDED_NODES: usize = 10_000;
/// How many times larger than the written document the expanded one may be.
const MAX_EXPANSION_RATIO: usize = 100;
/// Documents that expand to fewer nodes than this are exempt from the ratio.
const MIN_RATIO_NODES: usize = 1_000;

fn yaml_err(message: impl Into<String>) -> OmegaConfError {
    OmegaConfError::new(ErrorKind::Yaml, message)
}

#[derive(Clone)]
enum Kind {
    Scalar(String),
    Sequence(Vec<Node>),
    Mapping(Vec<(Node, Node)>),
}

/// A composed node: its content and its resolved tag.
#[derive(Clone)]
struct Node {
    tag: String,
    kind: Kind,
    /// Number of nodes in this subtree, aliases expanded.
    size: usize,
}

impl Node {
    fn kind_name(&self) -> &'static str {
        match self.kind {
            Kind::Scalar(_) => "scalar",
            Kind::Sequence(_) => "sequence",
            Kind::Mapping(_) => "mapping",
        }
    }

    fn is_tag(&self, name: &str) -> bool {
        self.tag.strip_prefix(PREFIX) == Some(name)
    }
}

fn standard_tag(name: &str) -> String {
    format!("{PREFIX}{name}")
}

fn implicit_tag(implicit: Implicit) -> String {
    standard_tag(match implicit {
        Implicit::Bool => "bool",
        Implicit::Float => "float",
        Implicit::Int => "int",
        Implicit::Merge => "merge",
        Implicit::Null => "null",
        Implicit::Timestamp => "timestamp",
        Implicit::Value => "value",
        Implicit::Str => "str",
    })
}

/// The explicit tag of an event. The non-specific tag `!` counts as no tag.
fn explicit_tag(tag: Option<Tag>) -> (Option<String>, bool) {
    match tag {
        None => (None, false),
        Some(tag) if tag.handle.is_empty() && tag.suffix == "!" => (None, true),
        Some(tag) => (Some(format!("{}{}", tag.handle, tag.suffix)), false),
    }
}

struct Composer<'a> {
    parser: Parser<std::str::Chars<'a>>,
    anchors: HashMap<usize, Node>,
    /// Nodes written in the document.
    written: usize,
    /// Nodes added by expanding aliases.
    aliased: usize,
}

impl Composer<'_> {
    fn next(&mut self) -> Result<Event> {
        self.parser
            .next_token()
            .map(|(event, _)| event)
            .map_err(|e| yaml_err(e.to_string()))
    }

    /// Compose the single document of the stream, or `None` if the stream is empty.
    fn document(&mut self) -> Result<Option<Node>> {
        let mut event = self.next()?;
        if event == Event::StreamStart {
            event = self.next()?;
        }
        if event == Event::StreamEnd {
            return Ok(None);
        }
        let first = self.next()?;
        let node = self.node(first)?;
        // The document end, then the end of the stream.
        self.next()?;
        if self.next()? != Event::StreamEnd {
            return Err(yaml_err(
                "expected a single document in the stream, but found another document",
            ));
        }
        Ok(Some(node))
    }

    fn node(&mut self, event: Event) -> Result<Node> {
        let (node, anchor) = match event {
            Event::Alias(id) => {
                let node = self
                    .anchors
                    .get(&id)
                    .ok_or_else(|| yaml_err("YAML recursive aliases are not supported."))?;
                self.aliased += node.size;
                self.check_expansion()?;
                return Ok(node.clone());
            }
            Event::Scalar(value, style, anchor, tag) => {
                let (tag, non_specific) = explicit_tag(tag);
                let tag = match tag {
                    Some(tag) => tag,
                    None if style == TScalarStyle::Plain || non_specific => {
                        implicit_tag(resolve(&value, Schema::Loader))
                    }
                    None => standard_tag("str"),
                };
                (
                    Node {
                        tag,
                        kind: Kind::Scalar(value),
                        size: 1,
                    },
                    anchor,
                )
            }
            Event::SequenceStart(anchor, tag) => {
                let mut items = Vec::new();
                let mut size = 1;
                loop {
                    let event = self.next()?;
                    if event == Event::SequenceEnd {
                        break;
                    }
                    let item = self.node(event)?;
                    size += item.size;
                    items.push(item);
                }
                let tag = explicit_tag(tag).0.unwrap_or_else(|| standard_tag("seq"));
                (
                    Node {
                        tag,
                        kind: Kind::Sequence(items),
                        size,
                    },
                    anchor,
                )
            }
            Event::MappingStart(anchor, tag) => {
                let mut pairs = Vec::new();
                let mut size = 1;
                loop {
                    let event = self.next()?;
                    if event == Event::MappingEnd {
                        break;
                    }
                    let key = self.node(event)?;
                    let event = self.next()?;
                    let value = self.node(event)?;
                    size += key.size + value.size;
                    pairs.push((key, value));
                }
                let tag = explicit_tag(tag).0.unwrap_or_else(|| standard_tag("map"));
                (
                    Node {
                        tag,
                        kind: Kind::Mapping(pairs),
                        size,
                    },
                    anchor,
                )
            }
            other => return Err(yaml_err(format!("unexpected YAML event {other:?}"))),
        };
        self.written += 1;
        if anchor > 0 {
            self.anchors.insert(anchor, node.clone());
        }
        Ok(node)
    }

    /// Stop documents whose aliases expand to far more nodes than were written,
    /// before the expansion is built.
    fn check_expansion(&self) -> Result<()> {
        let expanded = self.written + self.aliased;
        if expanded > MAX_EXPANDED_NODES {
            return Err(yaml_err(format!(
                "YAML node expansion exceeds the limit of {MAX_EXPANDED_NODES}."
            )));
        }
        if expanded > MIN_RATIO_NODES && expanded > self.written.max(1) * MAX_EXPANSION_RATIO {
            return Err(yaml_err(format!(
                "YAML aliases expand the document from {} nodes to {expanded} nodes, exceeding the supported ratio of {MAX_EXPANSION_RATIO}x.",
                self.written
            )));
        }
        Ok(())
    }
}

/// Fold `<<` merge keys into the mapping, as PyYAML's `flatten_mapping` does: merged
/// pairs come first, so the mapping's own keys override them.
fn flatten(pairs: Vec<(Node, Node)>) -> Result<Vec<(Node, Node)>> {
    let mut merged = Vec::new();
    let mut own = Vec::new();
    for (mut key, value) in pairs {
        if key.is_tag("merge") {
            match value.kind {
                Kind::Mapping(inner) => merged.extend(flatten(inner)?),
                Kind::Sequence(items) => {
                    let mut groups = Vec::new();
                    for item in items {
                        let name = item.kind_name();
                        match item.kind {
                            Kind::Mapping(inner) => groups.push(flatten(inner)?),
                            _ => {
                                return Err(yaml_err(format!(
                                    "while constructing a mapping, expected a mapping for merging, but found {name}"
                                )))
                            }
                        }
                    }
                    merged.extend(groups.into_iter().rev().flatten());
                }
                Kind::Scalar(_) => {
                    return Err(yaml_err(
                        "while constructing a mapping, expected a mapping or list of mappings for merging, but found scalar",
                    ))
                }
            }
        } else {
            if key.is_tag("value") {
                key.tag = standard_tag("str");
            }
            own.push((key, value));
        }
    }
    merged.extend(own);
    Ok(merged)
}

fn construct(node: Node) -> Result<ConfigValue> {
    let Some(name) = node.tag.strip_prefix(PREFIX) else {
        return Err(unknown_tag(&node.tag));
    };
    let found = node.kind_name();
    let expected = |kind: &str| yaml_err(format!("expected a {kind} node, but found {found}"));
    match (name, node.kind) {
        ("str", Kind::Scalar(text)) => Ok(string_value(text)),
        ("null", Kind::Scalar(_)) => Ok(ConfigValue::Null),
        ("bool", Kind::Scalar(text)) => construct_bool(&text),
        ("int", Kind::Scalar(text)) => construct_int(&text),
        ("float", Kind::Scalar(text)) => construct_float(&text),
        ("str" | "null" | "bool" | "int" | "float", _) => Err(expected("scalar")),
        ("seq", Kind::Sequence(items)) => items
            .into_iter()
            .map(construct)
            .collect::<Result<_>>()
            .map(ConfigValue::List),
        ("seq", _) => Err(expected("sequence")),
        ("map", Kind::Mapping(pairs)) => construct_mapping(pairs),
        ("map", _) => Err(expected("mapping")),
        _ => Err(unknown_tag(&node.tag)),
    }
}

fn unknown_tag(tag: &str) -> OmegaConfError {
    yaml_err(format!(
        "could not determine a constructor for the tag '{tag}'"
    ))
}

/// A string as OmegaConf stores it: `???` is the missing marker, and text holding
/// `${...}` is an interpolation.
fn string_value(text: String) -> ConfigValue {
    if text == "???" {
        ConfigValue::Missing
    } else if text.contains("${") && text.contains('}') {
        ConfigValue::Interpolation(text)
    } else {
        ConfigValue::String(text)
    }
}

fn construct_mapping(pairs: Vec<(Node, Node)>) -> Result<ConfigValue> {
    let mut seen = HashSet::new();
    for (key, _) in &pairs {
        if let (true, Kind::Scalar(text)) = (key.is_tag("str"), &key.kind) {
            if !seen.insert(text.as_str()) {
                return Err(yaml_err(format!(
                    "while constructing a mapping, found duplicate key {text}"
                )));
            }
        }
    }
    let mut dict = ConfigDict::new();
    for (key, value) in flatten(pairs)? {
        let is_string = key.is_tag("str");
        let key = match key.kind {
            Kind::Scalar(text) if is_string => ConfigValue::String(text),
            Kind::Scalar(_) => construct(key)?,
            _ => {
                return Err(yaml_err(
                    "while constructing a mapping, found unhashable key",
                ))
            }
        };
        let value = construct(value)?;
        match key {
            ConfigValue::String(text) => dict.insert(text, value),
            ConfigValue::Int(_) | ConfigValue::Float(_) | ConfigValue::Bool(_) => {
                dict.insert_typed(key, value)
            }
            _ => {
                return Err(OmegaConfError::new(
                    ErrorKind::Validation,
                    "Incompatible key type 'NoneType'",
                ))
            }
        }
    }
    Ok(ConfigValue::Dict(dict))
}

fn construct_bool(text: &str) -> Result<ConfigValue> {
    match text.to_lowercase().as_str() {
        "yes" | "true" | "on" => Ok(ConfigValue::Bool(true)),
        "no" | "false" | "off" => Ok(ConfigValue::Bool(false)),
        _ => Err(yaml_err(format!("invalid boolean value '{text}'"))),
    }
}

/// Split a sign off the front of a number.
fn split_sign(text: &str) -> (bool, &str) {
    match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    }
}

fn construct_int(text: &str) -> Result<ConfigValue> {
    let invalid = || yaml_err(format!("invalid integer value '{text}'"));
    let cleaned = text.replace('_', "");
    let (negative, digits) = split_sign(&cleaned);
    let magnitude: i128 = if digits == "0" {
        0
    } else if let Some(binary) = digits.strip_prefix("0b") {
        i128::from_str_radix(binary, 2).map_err(|_| invalid())?
    } else if let Some(hex) = digits.strip_prefix("0x") {
        i128::from_str_radix(hex, 16).map_err(|_| invalid())?
    } else if digits.starts_with('0') {
        // `int(text, 8)` also takes the `0o` prefix.
        let octal = digits.strip_prefix("0o").unwrap_or(digits);
        i128::from_str_radix(octal, 8).map_err(|_| invalid())?
    } else if digits.contains(':') {
        let mut total: i128 = 0;
        for part in digits.split(':') {
            let part: i128 = part.parse().map_err(|_| invalid())?;
            total = total
                .checked_mul(60)
                .and_then(|t| t.checked_add(part))
                .ok_or_else(invalid)?;
        }
        total
    } else {
        digits.parse().map_err(|_| invalid())?
    };
    let value = if negative { -magnitude } else { magnitude };
    i64::try_from(value)
        .map(ConfigValue::Int)
        .map_err(|_| yaml_err(format!("integer value '{text}' does not fit in 64 bits")))
}

fn construct_float(text: &str) -> Result<ConfigValue> {
    let invalid = || yaml_err(format!("invalid float value '{text}'"));
    let cleaned = text.replace('_', "").to_lowercase();
    let (negative, digits) = split_sign(&cleaned);
    let parse = |part: &str| -> Result<f64> {
        // `float()` takes these spellings, and so does `str::parse`.
        if part.is_empty() || part.starts_with(['+', '-']) {
            return Err(invalid());
        }
        part.parse().map_err(|_| invalid())
    };
    let magnitude = if digits == ".inf" {
        f64::INFINITY
    } else if digits == ".nan" {
        return Ok(ConfigValue::Float(f64::NAN));
    } else if digits.contains(':') {
        let mut total = 0.0;
        let mut base = 1.0;
        for part in digits.rsplit(':') {
            total += parse(part)? * base;
            base *= 60.0;
        }
        total
    } else {
        parse(digits)?
    };
    Ok(ConfigValue::Float(if negative {
        -magnitude
    } else {
        magnitude
    }))
}

/// Load one YAML document as a plain value. An empty stream is `None`.
pub fn load(text: &str) -> Result<Option<ConfigValue>> {
    let mut composer = Composer {
        parser: Parser::new_from_str(text.strip_prefix('\u{feff}').unwrap_or(text)),
        anchors: HashMap::new(),
        written: 0,
        aliased: 0,
    };
    composer.document()?.map(construct).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(yaml: &str) -> ConfigValue {
        load(yaml).unwrap().unwrap()
    }

    fn get(yaml: &str, key: &str) -> ConfigValue {
        match value(yaml) {
            ConfigValue::Dict(dict) => dict.get(key).cloned().unwrap(),
            other => panic!("not a dict: {other:?}"),
        }
    }

    fn message(yaml: &str) -> String {
        load(yaml).unwrap_err().message
    }

    #[test]
    fn test_yaml_11_scalars() {
        let yaml = "a: yes\nb: Off\nc: 017\nd: 1_000\ne: 1:30\nf: 1e3\ng: 0x1F\nh: 0b11\ni: 1:30.5\nj: 1.\nk: .inf\nl: ~\nm:\n";
        assert_eq!(get(yaml, "a"), ConfigValue::Bool(true));
        assert_eq!(get(yaml, "b"), ConfigValue::Bool(false));
        assert_eq!(get(yaml, "c"), ConfigValue::Int(15));
        assert_eq!(get(yaml, "d"), ConfigValue::Int(1000));
        assert_eq!(get(yaml, "e"), ConfigValue::Int(90));
        assert_eq!(get(yaml, "f"), ConfigValue::Float(1000.0));
        assert_eq!(get(yaml, "g"), ConfigValue::Int(31));
        assert_eq!(get(yaml, "h"), ConfigValue::Int(3));
        assert_eq!(get(yaml, "i"), ConfigValue::Float(90.5));
        assert_eq!(get(yaml, "j"), ConfigValue::Float(1.0));
        assert_eq!(get(yaml, "k"), ConfigValue::Float(f64::INFINITY));
        assert_eq!(get(yaml, "l"), ConfigValue::Null);
        assert_eq!(get(yaml, "m"), ConfigValue::Null);
    }

    #[test]
    fn test_strings_stay_strings() {
        let yaml = "a: y\nb: 09\nc: 0o17\nd: 2001-01-01\ne: 'yes'\nf: \"1\"\ng: .e3\nh: |\n  1\n";
        for (key, text) in [
            ("a", "y"),
            ("b", "09"),
            ("c", "0o17"),
            ("d", "2001-01-01"),
            ("e", "yes"),
            ("f", "1"),
            ("g", ".e3"),
            ("h", "1\n"),
        ] {
            assert_eq!(get(yaml, key), ConfigValue::String(text.into()), "{key}");
        }
    }

    #[test]
    fn test_markers_and_tags() {
        let yaml = "a: ???\nb: ${a}\nc: !!str 1\nd: !!int '7'\ne: !!float 1\nf: ! yes\n";
        assert_eq!(get(yaml, "a"), ConfigValue::Missing);
        assert_eq!(get(yaml, "b"), ConfigValue::Interpolation("${a}".into()));
        assert_eq!(get(yaml, "c"), ConfigValue::String("1".into()));
        assert_eq!(get(yaml, "d"), ConfigValue::Int(7));
        assert_eq!(get(yaml, "e"), ConfigValue::Float(1.0));
        assert_eq!(get(yaml, "f"), ConfigValue::Bool(true));
        assert!(message("a: !custom 1")
            .contains("could not determine a constructor for the tag '!custom'"));
        assert!(message("a: =").contains("tag:yaml.org,2002:value"));
    }

    #[test]
    fn test_typed_keys() {
        let ConfigValue::Dict(dict) = value("1: a\ntrue: b\n1.5: c\nd: e\n") else {
            panic!("not a dict");
        };
        assert_eq!(dict.typed_key("1"), Some(&ConfigValue::Int(1)));
        assert_eq!(dict.typed_key("true"), Some(&ConfigValue::Bool(true)));
        assert_eq!(dict.typed_key("1.5"), Some(&ConfigValue::Float(1.5)));
        assert_eq!(dict.typed_key("d"), None);
        assert!(message("~: 1").contains("Incompatible key type"));
        assert!(message("[1, 2]: 3").contains("found unhashable key"));
    }

    #[test]
    fn test_duplicate_keys() {
        assert!(message("a: 1\na: 2\n").contains("found duplicate key a"));
        // Only string keys are checked. For other keys the last one wins.
        assert_eq!(get("1: a\n1: b\n", "1"), ConfigValue::String("b".into()));
    }

    #[test]
    fn test_merge_keys() {
        let yaml = "base: &base {a: 1, b: 2}\nother: &other {b: 20, c: 30}\none:\n  <<: *base\n  b: 3\n  d: 4\nmany:\n  <<: [*base, *other]\n";
        let ConfigValue::Dict(one) = get(yaml, "one") else {
            panic!("not a dict");
        };
        let items: Vec<_> = one.iter().collect();
        assert_eq!(
            items,
            vec![
                ("a", &ConfigValue::Int(1)),
                ("b", &ConfigValue::Int(3)),
                ("d", &ConfigValue::Int(4))
            ]
        );
        let ConfigValue::Dict(many) = get(yaml, "many") else {
            panic!("not a dict");
        };
        // The first mapping in the list takes precedence.
        assert_eq!(many.get("b"), Some(&ConfigValue::Int(2)));
        assert_eq!(many.get("c"), Some(&ConfigValue::Int(30)));
        assert!(message("a:\n  <<: 1\n").contains("expected a mapping or list of mappings"));
    }

    #[test]
    fn test_documents() {
        assert_eq!(load("").unwrap(), None);
        assert_eq!(load("# only a comment\n").unwrap(), None);
        assert_eq!(value("abc"), ConfigValue::String("abc".into()));
        assert!(message("a: 1\n---\nb: 2\n").contains("expected a single document"));
        assert!(load("a: [1, 2").is_err());
        assert!(message("a: 123456789012345678901234567890").contains("does not fit in 64 bits"));
    }

    #[test]
    fn test_alias_expansion_limit() {
        let mut yaml = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for level in 1..8 {
            let previous = level - 1;
            yaml.push_str(&format!(
                "a{level}: &a{level} [{}]\n",
                vec![format!("*a{previous}"); 10].join(", ")
            ));
        }
        assert!(message(&yaml).contains("YAML"));
        assert_eq!(
            get("a: &x [1, 2]\nb: *x\n", "b"),
            ConfigValue::List(vec![1.into(), 2.into()])
        );
        assert!(message("a: &x [*x]\n").contains("recursive"));
    }
}
