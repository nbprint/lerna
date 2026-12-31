// Copyright (c) Lerna Contributors. All Rights Reserved
//! Interpolation resolution and key selection.

use std::cell::RefCell;
use std::collections::HashSet;

use super::config::{convert, err, Config, Content, NodeId, Resolved, Type};
use super::errors::{ErrorKind, OmegaConfError, Result};
use super::grammar::{self, insert_key, Element, Interpolation, Part};
use super::resolvers::{self, ResolverContext};
use super::schema::{Input, ObjectType};
use super::text::py_str;
use crate::config::{ConfigDict, ConfigValue};

/// The nodes being resolved, to detect an interpolation that depends on itself.
pub(crate) type Memo = HashSet<NodeId>;

/// Split a key path into its components: `a.b[c].d` is `a`, `b`, `c`, `d`. A leading
/// dot yields an empty component.
pub fn split_key(key: &str) -> Vec<String> {
    let bytes = key.as_bytes();
    let mut pos = 0;
    while bytes.get(pos) == Some(&b'.') {
        pos += 1;
    }
    while pos < bytes.len() && bytes[pos] != b'.' && bytes[pos] != b'[' {
        pos += 1;
    }
    let mut tokens: Vec<String> = key[..pos].split('.').map(String::from).collect();
    if bytes.get(pos) == Some(&b'[') && tokens.last().is_some_and(String::is_empty) {
        tokens.pop();
    }
    while pos < bytes.len() {
        let start = pos + 1;
        match bytes[pos] {
            b'.' => {
                pos = start;
                while pos < bytes.len() && bytes[pos] != b'.' && bytes[pos] != b'[' {
                    pos += 1;
                }
                tokens.push(key[start..pos].to_string());
            }
            b'[' => match key[start..].find(']') {
                Some(len) => {
                    tokens.push(key[start..start + len].to_string());
                    pos = start + len + 1;
                }
                None => break,
            },
            _ => pos += 1,
        }
    }
    tokens
}

impl Config {
    /// Resolve a node while recording it as in progress.
    pub(crate) fn resolve_tracked(&self, id: NodeId, memo: &mut Memo) -> Result<Resolved> {
        if !memo.insert(id) {
            return Err(err(
                ErrorKind::InterpolationResolution,
                "Recursive interpolation detected",
            ));
        }
        let out = self.resolve_node(id, memo);
        memo.remove(&id);
        out
    }

    /// The node itself, or what its interpolation evaluates to.
    fn resolve_node(&self, id: NodeId, memo: &mut Memo) -> Result<Resolved> {
        let node = self.node(id);
        let Content::Interpolation(text) = &node.content else {
            return Ok(Resolved::Node(id));
        };
        let parts = grammar::parse(text)?;
        let resolved = self.eval_text(&parts, id, memo).map_err(|e| {
            if e.kind.is_interpolation_resolution() {
                e
            } else {
                err(
                    ErrorKind::InterpolationResolution,
                    format!(
                        "{} raised while resolving interpolation: {e}",
                        e.kind.name()
                    ),
                )
            }
        })?;
        // A typed value node validates what its interpolation resolves to.
        if let (Type::Union(members), Resolved::Node(target)) = (&node.spec.ty, &resolved) {
            if let Some(ObjectType::Struct(actual)) = self.object_type(*target) {
                if members.iter().any(|member| matches!(member.ty, Type::Struct(expected) if actual.is_subclass_of(expected))) {
                    return Ok(resolved);
                }
            }
        }
        if matches!(
            node.spec.ty,
            Type::Any
                | Type::Dict(_)
                | Type::List(_)
                | Type::Tuple(_)
                | Type::VariadicTuple(_)
                | Type::Struct(_)
        ) {
            return Ok(resolved);
        }
        let value = self.plain(&resolved)?;
        let converted = match &value {
            ConfigValue::Null if node.spec.optional => return Ok(resolved),
            ConfigValue::Null => Err(err(
                ErrorKind::Validation,
                "Non optional field cannot be None",
            )),
            value => convert(&node.spec.ty, value),
        }
        .map_err(|e| {
            err(
                ErrorKind::InterpolationValidation,
                format!("While dereferencing interpolation '{text}': {e}"),
            )
        })?;
        if converted == value {
            Ok(resolved)
        } else {
            Ok(Resolved::Value(converted))
        }
    }

    /// Evaluate text for the node `ctx`. A lone interpolation keeps its value, anything
    /// else is concatenated into a string.
    fn eval_text(&self, parts: &[Part], ctx: NodeId, memo: &mut Memo) -> Result<Resolved> {
        if let [Part::Inter(inter)] = parts {
            return self.eval_interpolation(inter, ctx, memo);
        }
        let mut out = String::new();
        for part in parts {
            match part {
                Part::Lit(text) => out.push_str(text),
                Part::Inter(inter) => {
                    let value = match self.eval_interpolation(inter, ctx, memo)? {
                        Resolved::Node(id) => self.to_container(id, false, false)?,
                        Resolved::Value(value) => value,
                    };
                    if let Some(literal) = value.escaped_missing() {
                        out.push_str(literal);
                    } else {
                        out.push_str(&py_str(&value));
                    }
                }
            }
        }
        // The interpolated text is a literal, even when it spells a missing marker.
        if out
            .strip_suffix("???")
            .is_some_and(|prefix| prefix.bytes().all(|b| b == b'\\'))
        {
            out.insert(0, '\\');
        }
        Ok(Resolved::Value(ConfigValue::String(out)))
    }

    /// Concatenate the parts of a key path or a resolver name. An interpolation used
    /// there must resolve to a string.
    fn eval_name(
        &self,
        parts: &[Part],
        ctx: NodeId,
        memo: &mut Memo,
        what: &str,
    ) -> Result<String> {
        let mut out = String::new();
        for part in parts {
            match part {
                Part::Lit(text) => out.push_str(text),
                Part::Inter(inter) => {
                    let resolved = self.eval_interpolation(inter, ctx, memo)?;
                    match self.plain(&resolved)? {
                        ConfigValue::String(text) => out.push_str(&text),
                        other => {
                            return Err(err(
                                ErrorKind::InterpolationResolution,
                                format!(
                                    "An interpolation used as {what} must resolve to a string, \
                                     but resolved to `{}`",
                                    py_str(&other)
                                ),
                            ));
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    fn eval_interpolation(
        &self,
        inter: &Interpolation,
        ctx: NodeId,
        memo: &mut Memo,
    ) -> Result<Resolved> {
        match inter {
            Interpolation::Node(parts) => {
                let key = self.eval_name(parts, ctx, memo, "a config key")?;
                self.eval_node_interpolation(&key, ctx, memo)
            }
            Interpolation::Resolver { name, args } => {
                let name = self.eval_name(name, ctx, memo, "a resolver name")?;
                let mut values = Vec::with_capacity(args.len());
                for arg in args {
                    values.push(self.eval_element(&arg.element, ctx, memo)?);
                }
                let resolver = resolvers::get(&name).ok_or_else(|| {
                    err(
                        ErrorKind::UnsupportedInterpolationType,
                        format!("Unsupported interpolation type {name}"),
                    )
                })?;
                let cache_key = (name, args.iter().map(|arg| arg.text.clone()).collect());
                if resolver.use_cache {
                    if let Some(value) = self.cache.lock().unwrap().get(&cache_key) {
                        return Ok(Resolved::Value(value.clone()));
                    }
                }
                let context = ResolverContext {
                    config: self,
                    node: ctx,
                    memo: RefCell::new(&mut *memo),
                };
                let out = (resolver.func)(&context, &values)?;
                // A dict or a list returned by a resolver may hold interpolations.
                let out = match out {
                    Resolved::Value(value @ (ConfigValue::Dict(_) | ConfigValue::List(_))) => {
                        Resolved::Value(self.resolve_plain(&value, ctx, memo)?)
                    }
                    other => other,
                };
                if let (true, Resolved::Value(value)) = (resolver.use_cache, &out) {
                    self.cache.lock().unwrap().insert(cache_key, value.clone());
                }
                Ok(out)
            }
        }
    }

    /// Resolve `${key}` for the node `ctx`. A relative key starts at the container
    /// holding `ctx`.
    fn eval_node_interpolation(&self, key: &str, ctx: NodeId, memo: &mut Memo) -> Result<Resolved> {
        let parent = self.parent(ctx);
        let (start, path) = self.key_and_root(parent, key).map_err(|e| {
            err(
                ErrorKind::InterpolationKey,
                format!("ConfigKeyError while resolving interpolation: {e}"),
            )
        })?;
        let found = self.select_impl(start, path, true, memo).map_err(|e| {
            if e.kind == ErrorKind::MissingMandatoryValue {
                err(
                    ErrorKind::InterpolationToMissingValue,
                    format!("MissingMandatoryValue while resolving interpolation: {e}"),
                )
            } else {
                e
            }
        })?;
        let Some(found) = found else {
            return Err(err(
                ErrorKind::InterpolationKey,
                format!("Interpolation key '{key}' not found"),
            ));
        };
        if let Resolved::Node(target) = found {
            let mut ancestor = parent;
            while let Some(node) = ancestor {
                if node == target {
                    return Err(err(
                        ErrorKind::InterpolationResolution,
                        "Interpolation to parent node detected",
                    ));
                }
                ancestor = self.parent(node);
            }
        }
        Ok(found)
    }

    pub(crate) fn eval_element(
        &self,
        element: &Element,
        ctx: NodeId,
        memo: &mut Memo,
    ) -> Result<ConfigValue> {
        Ok(match element {
            Element::Literal(value) => value.clone(),
            Element::Text(parts) => self.plain(&self.eval_text(parts, ctx, memo)?)?,
            Element::Quoted(parts) => {
                let value = match self.eval_text(parts, ctx, memo)? {
                    Resolved::Node(id) => self.to_container(id, false, false)?,
                    Resolved::Value(value) => value,
                };
                ConfigValue::String(py_str(&value))
            }
            Element::List(items) => ConfigValue::List(
                items
                    .iter()
                    .map(|item| self.eval_element(item, ctx, memo))
                    .collect::<Result<_>>()?,
            ),
            Element::Dict(pairs) => {
                let mut dict = ConfigDict::new();
                for (key, value) in pairs {
                    insert_key(&mut dict, key.clone(), self.eval_element(value, ctx, memo)?);
                }
                ConfigValue::Dict(dict)
            }
        })
    }

    /// Resolve the interpolations held by a plain value, for the node `ctx`.
    fn resolve_plain(
        &self,
        value: &ConfigValue,
        ctx: NodeId,
        memo: &mut Memo,
    ) -> Result<ConfigValue> {
        Ok(match value {
            ConfigValue::Interpolation(text) => {
                self.plain(&self.eval_text(&grammar::parse(text)?, ctx, memo)?)?
            }
            ConfigValue::String(text) if text.contains("${") => {
                self.plain(&self.eval_text(&grammar::parse(text)?, ctx, memo)?)?
            }
            ConfigValue::List(items) => ConfigValue::List(
                items
                    .iter()
                    .map(|item| self.resolve_plain(item, ctx, memo))
                    .collect::<Result<_>>()?,
            ),
            ConfigValue::Dict(dict) => {
                let mut out = ConfigDict::new();
                for (key, item) in dict.iter() {
                    let item = self.resolve_plain(item, ctx, memo)?;
                    match dict.typed_key(key) {
                        Some(typed) => out.insert_typed(typed.clone(), item),
                        None => out.insert(key.to_string(), item),
                    }
                }
                ConfigValue::Dict(out)
            }
            other => other.clone(),
        })
    }

    /// The node a key starts from and the key without its leading dots. A key with no
    /// leading dot starts at the root. One dot is `start`, each further dot a parent.
    pub(crate) fn key_and_root<'k>(
        &self,
        start: Option<NodeId>,
        key: &'k str,
    ) -> Result<(NodeId, &'k str)> {
        let Some(mut rest) = key.strip_prefix('.') else {
            // A node outside the tree of the root resolves from its own topmost ancestor.
            return Ok((start.map_or(self.root, |start| self.root_of(start)), key));
        };
        let unresolved = || err(ErrorKind::ConfigKey, format!("Error resolving key '{key}'"));
        let mut root = start.ok_or_else(unresolved)?;
        while let Some(stripped) = rest.strip_prefix('.') {
            rest = stripped;
            root = self.parent(root).ok_or_else(unresolved)?;
        }
        Ok((root, rest))
    }

    /// The item of container `id` at `key`, without resolving it.
    pub(crate) fn select_one(
        &self,
        id: NodeId,
        key: &str,
        throw_on_missing: bool,
    ) -> Result<Option<NodeId>> {
        let child = match &self.node(id).content {
            Content::Dict(map) => map.get(key).copied(),
            Content::List(items) => {
                let index = key.parse::<i64>().map_err(|_| {
                    err(
                        ErrorKind::Type,
                        format!("Index '{key}' (str) is not an int"),
                    )
                })?;
                usize::try_from(index)
                    .ok()
                    .and_then(|i| items.get(i))
                    .copied()
            }
            _ => None,
        };
        match child {
            Some(child) if throw_on_missing && self.is_missing(child) => Err(err(
                ErrorKind::MissingMandatoryValue,
                format!("Missing mandatory value: {}", self.full_key(child)),
            )),
            child => Ok(child),
        }
    }

    /// Walk a key path from `start`, resolving each step. `None` if a key is absent.
    pub(crate) fn select_impl(
        &self,
        start: NodeId,
        key: &str,
        throw_on_missing: bool,
        memo: &mut Memo,
    ) -> Result<Option<Resolved>> {
        let mut current = Resolved::Node(start);
        if key.is_empty() {
            return Ok(Some(current));
        }
        let split = split_key(key);
        for (i, part) in split.iter().enumerate() {
            let not_a_container = || {
                err(
                    ErrorKind::ConfigType,
                    format!(
                        "Error trying to access {key}: node `{}` is not a container and thus \
                         cannot contain `{part}`",
                        split[..i].join(".")
                    ),
                )
            };
            let next = match &current {
                Resolved::Node(id) if !self.is_container(*id) => return Err(not_a_container()),
                Resolved::Node(id) => match self.select_one(*id, part, throw_on_missing)? {
                    Some(child) => Some(self.resolve_tracked(child, memo)?),
                    None => None,
                },
                Resolved::Value(ConfigValue::Dict(dict)) => {
                    dict.get(part).cloned().map(Resolved::Value)
                }
                Resolved::Value(ConfigValue::List(items)) => part
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| items.get(index))
                    .cloned()
                    .map(Resolved::Value),
                Resolved::Value(_) => return Err(not_a_container()),
            };
            match next {
                Some(next) => current = next,
                None => return Ok(None),
            }
        }
        Ok(Some(current))
    }

    pub(crate) fn select_from(
        &self,
        id: NodeId,
        key: &str,
        throw_on_missing: bool,
        absolute_key: bool,
        memo: &mut Memo,
    ) -> Result<Option<Resolved>> {
        let relative;
        let key = if absolute_key || key.starts_with('.') {
            key
        } else {
            relative = format!(".{key}");
            &relative
        };
        let (start, path) = self.key_and_root(Some(id), key)?;
        match self.select_impl(start, path, throw_on_missing, memo) {
            Err(OmegaConfError {
                kind: ErrorKind::ConfigType,
                ..
            }) => Ok(None),
            other => other,
        }
    }

    /// Select by key path, as `OmegaConf.select` does. The key is relative to `id`
    /// unless `absolute_key` is set, in which case a key with no leading dot starts at
    /// the root. `None` if the path does not exist. A missing value is returned as its
    /// node unless `throw_on_missing` is set.
    pub fn select_node(
        &self,
        id: NodeId,
        key: &str,
        throw_on_missing: bool,
        absolute_key: bool,
    ) -> Result<Option<Resolved>> {
        self.select_from(id, key, throw_on_missing, absolute_key, &mut Memo::new())
    }

    /// Select a plain, resolved value from the root. `None` if the path does not exist
    /// or the value is missing.
    pub fn select(&self, key: &str) -> Result<Option<ConfigValue>> {
        match self.select_node(self.root, key, false, false)? {
            Some(Resolved::Node(id)) if self.is_missing(id) => Ok(None),
            Some(resolved) => self.plain(&resolved).map(Some),
            None => Ok(None),
        }
    }

    /// Replace every interpolation below `id` with its value, as `OmegaConf.resolve`
    /// does. An interpolation to a missing value becomes missing.
    pub fn resolve(&mut self, id: NodeId) -> Result<()> {
        let values = self.resolved_interpolations(id)?;
        self.set_resolved(&values)
    }

    // ConfigValue collapses tuples into lists. Keep the input shape when copying
    // a resolved container, including tuples nested inside a mapping.
    fn resolved_input(&self, id: NodeId, active: &mut Memo) -> Result<Input> {
        let target = match self.deref(id)? {
            Resolved::Value(value) => return Ok(Input::Value(value)),
            Resolved::Node(target) => target,
        };
        if !active.insert(target) {
            return Err(err(
                ErrorKind::InterpolationResolution,
                "Recursive interpolation detected",
            ));
        }
        let result = match (&self.node(target).content, self.object_type(target)) {
            (Content::List(children), _) => {
                let items = children
                    .iter()
                    .map(|child| self.resolved_input(*child, active))
                    .collect::<Result<_>>()?;
                if self.is_tuple(target) {
                    Input::Tuple(items)
                } else {
                    Input::List(items)
                }
            }
            (Content::Dict(children), Some(ObjectType::Struct(reference))) => Input::Struct(
                reference,
                children
                    .iter()
                    .map(|(key, child)| Ok((key.clone(), self.resolved_input(*child, active)?)))
                    .collect::<Result<_>>()?,
            ),
            (Content::Dict(children), _) => Input::Dict(
                children
                    .iter()
                    .map(|(name, child)| {
                        let key = self
                            .typed_key(*child)
                            .cloned()
                            .unwrap_or_else(|| ConfigValue::String(name.clone()));
                        Ok((key, self.resolved_input(*child, active)?))
                    })
                    .collect::<Result<_>>()?,
            ),
            _ => self.to_input(target),
        };
        active.remove(&target);
        Ok(result)
    }

    /// The value of every interpolation below `id`, with the container and the key
    /// that hold it. Reading and writing are separate steps so that a resolver can
    /// read the config while it is being resolved.
    pub fn resolved_interpolations(&self, id: NodeId) -> Result<Vec<(NodeId, String, Input)>> {
        let mut values = Vec::new();
        let mut pending = vec![id];
        while let Some(container) = pending.pop() {
            for key in self.keys(container) {
                let Some(child) = self.child(container, &key) else {
                    continue;
                };
                if !self.is_interpolation(child) {
                    pending.push(child);
                    continue;
                }
                let value = match self.resolved_input(child, &mut Memo::new()) {
                    Ok(value) => value,
                    Err(e) if e.kind == ErrorKind::InterpolationToMissingValue => {
                        Input::Value(ConfigValue::Missing)
                    }
                    Err(e) => return Err(e),
                };
                values.push((container, key, value));
            }
        }
        Ok(values)
    }

    /// Store the values that [`Config::resolved_interpolations`] found.
    pub fn set_resolved(&mut self, values: &[(NodeId, String, Input)]) -> Result<()> {
        for (container, key, value) in values {
            if self.is_tuple(*container) {
                // Resolution fills existing slots without exposing a mutable sequence.
                self.check_writable(*container)?;
                let child = self.child(*container, key).ok_or_else(|| {
                    err(ErrorKind::ConfigIndex, format!("Missing tuple index {key}"))
                })?;
                self.assign_input(child, value)?;
            } else {
                self.set_input(*container, key, value)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::omegaconf::config::TypeSpec;

    fn config(yaml: &str) -> Config {
        Config::from_yaml(yaml).unwrap()
    }

    fn get(cfg: &Config, key: &str) -> Result<ConfigValue> {
        match cfg.select_node(cfg.root(), key, true, false)? {
            Some(resolved) => cfg.plain(&resolved),
            None => Err(err(ErrorKind::ConfigKey, "not found")),
        }
    }

    fn s(text: &str) -> ConfigValue {
        ConfigValue::String(text.into())
    }

    #[test]
    fn test_split_key() {
        assert_eq!(split_key("a"), ["a"]);
        assert_eq!(split_key("a.b[c].d"), ["a", "b", "c", "d"]);
        assert_eq!(split_key("[a].b"), ["a", "b"]);
        assert_eq!(split_key(".a.b"), ["", "a", "b"]);
        assert_eq!(split_key("..[a]"), ["", "", "a"]);
        assert_eq!(split_key("a[0][1]"), ["a", "0", "1"]);
        assert_eq!(split_key(""), [""]);
    }

    #[test]
    fn test_node_interpolation() {
        let cfg = config("a: 1\nb: ${a}\nc: {d: '${b}', e: [10, '${c.d}']}\nf: ${c.e[1]}\ng: ${c}");
        assert_eq!(get(&cfg, "b").unwrap(), ConfigValue::Int(1));
        assert_eq!(get(&cfg, "c.d").unwrap(), ConfigValue::Int(1));
        assert_eq!(get(&cfg, "f").unwrap(), ConfigValue::Int(1));
        assert_eq!(get(&cfg, "g.e[0]").unwrap(), ConfigValue::Int(10));
        // An interpolation to a container resolves to the node itself.
        let g = cfg.get(cfg.root(), "g").unwrap();
        assert_eq!(g, Resolved::Node(cfg.child(cfg.root(), "c").unwrap()));
    }

    #[test]
    fn test_relative_interpolation() {
        let cfg = config(
            "x: 1\na: {x: 2, same: '${.x}', up: '${..x}', b: {up2: '${...x}', up1: '${..x}'}}",
        );
        assert_eq!(get(&cfg, "a.same").unwrap(), ConfigValue::Int(2));
        assert_eq!(get(&cfg, "a.up").unwrap(), ConfigValue::Int(1));
        assert_eq!(get(&cfg, "a.b.up2").unwrap(), ConfigValue::Int(1));
        assert_eq!(get(&cfg, "a.b.up1").unwrap(), ConfigValue::Int(2));
        let cfg = config("a: ${..x}");
        assert_eq!(
            get(&cfg, "a").unwrap_err().kind,
            ErrorKind::InterpolationKey
        );
    }

    #[test]
    fn test_nested_and_string_interpolation() {
        let cfg = config(
            "name: b\na: {b: 5}\nx: ${a.${name}}\nurl: http://${host}:${port}/${a}\nhost: h\nport: 80\n\
             t: '${flag} ${none} ${f}'\nflag: true\nnone: null\nf: 1.0",
        );
        assert_eq!(get(&cfg, "x").unwrap(), ConfigValue::Int(5));
        assert_eq!(get(&cfg, "url").unwrap(), s("http://h:80/{'b': 5}"));
        assert_eq!(get(&cfg, "t").unwrap(), s("True None 1.0"));
    }

    #[test]
    fn test_escaped_interpolation() {
        let cfg = config("a: 1\nb: '\\${a}'\nc: 'x \\\\${a}'");
        assert_eq!(get(&cfg, "b").unwrap(), s("${a}"));
        assert_eq!(get(&cfg, "c").unwrap(), s("x \\1"));
    }

    #[test]
    fn test_interpolation_errors() {
        let cfg = config(
            "a: ${nope}\nb: ${m}\nm: ???\nc: ${c}\nd: ${e}\ne: ${d}\nf: {g: '${f}'}\nh: ${a.b}",
        );
        assert_eq!(
            get(&cfg, "a").unwrap_err().kind,
            ErrorKind::InterpolationKey
        );
        assert_eq!(
            get(&cfg, "b").unwrap_err().kind,
            ErrorKind::InterpolationToMissingValue
        );
        for key in ["c", "d"] {
            let error = get(&cfg, key).unwrap_err();
            assert_eq!(error.message, "Recursive interpolation detected", "{key}");
        }
        assert_eq!(
            get(&cfg, "f.g").unwrap_err().message,
            "Interpolation to parent node detected"
        );
        assert_eq!(
            get(&cfg, "h").unwrap_err().kind,
            ErrorKind::InterpolationKey
        );
        assert_eq!(
            Config::from_yaml("i: '${'").unwrap_err().kind,
            ErrorKind::GrammarParse
        );
        assert_eq!(
            get(&cfg, "m").unwrap_err().kind,
            ErrorKind::MissingMandatoryValue
        );
    }

    #[test]
    fn test_select() {
        let cfg = config("a: {b: [1, {c: 2}]}\nm: ???\ni: ${a.b}");
        assert_eq!(cfg.select("a.b[1].c").unwrap(), Some(ConfigValue::Int(2)));
        assert_eq!(cfg.select("a.b.1.c").unwrap(), Some(ConfigValue::Int(2)));
        assert_eq!(cfg.select("i[0]").unwrap(), Some(ConfigValue::Int(1)));
        assert_eq!(cfg.select("a.x").unwrap(), None);
        assert_eq!(cfg.select("a.b[5]").unwrap(), None);
        assert_eq!(cfg.select("a.b[0].c").unwrap(), None);
        assert_eq!(cfg.select("m").unwrap(), None);
        let a = cfg.child(cfg.root(), "a").unwrap();
        let found = cfg.select_node(a, "b[0]", false, false).unwrap().unwrap();
        assert_eq!(cfg.plain(&found).unwrap(), ConfigValue::Int(1));
        let found = cfg.select_node(a, "a.b[0]", false, true).unwrap().unwrap();
        assert_eq!(cfg.plain(&found).unwrap(), ConfigValue::Int(1));
        assert_eq!(
            cfg.select_node(a, "..m", true, false).unwrap_err().kind,
            ErrorKind::MissingMandatoryValue
        );
    }

    #[test]
    fn test_to_container_resolve() {
        let cfg = config("a: 1\nb: {c: '${a}', d: 'x${a}'}");
        let ConfigValue::Dict(out) = cfg.to_container(cfg.root(), true, false).unwrap() else {
            panic!();
        };
        let ConfigValue::Dict(b) = out.get("b").unwrap() else {
            panic!()
        };
        assert_eq!(b.get("c"), Some(&ConfigValue::Int(1)));
        assert_eq!(b.get("d"), Some(&s("x1")));
        let ConfigValue::Dict(out) = cfg.to_container(cfg.root(), false, false).unwrap() else {
            panic!();
        };
        let ConfigValue::Dict(b) = out.get("b").unwrap() else {
            panic!()
        };
        assert_eq!(b.get("c"), Some(&ConfigValue::Interpolation("${a}".into())));
    }

    #[test]
    fn test_resolve_in_place() {
        let mut cfg = config("a: 1\nb: ${a}\nc: [x, '${d}']\nd: {e: 2}\nf: ${m}\nm: ???");
        let root = cfg.root();
        cfg.resolve(root).unwrap();
        assert!(!cfg.is_interpolation(cfg.child(root, "b").unwrap()));
        assert!(cfg.is_missing(cfg.child(root, "f").unwrap()));
        assert_eq!(
            cfg.to_yaml(root, false, false).unwrap(),
            "a: 1\nb: 1\nc:\n- x\n- e: 2\nd:\n  e: 2\nf: ???\nm: ???\n"
        );
    }

    #[test]
    fn test_typed_node_validates_interpolation() {
        let spec = TypeSpec::optional(Type::Dict(Box::new(TypeSpec::required(Type::Int))));
        let mut dict = ConfigDict::new();
        dict.insert("a".into(), ConfigValue::Int(1));
        let mut cfg = Config::typed(&spec, ConfigValue::Dict(dict)).unwrap();
        let root = cfg.root();
        cfg.set(root, "b", &s("${a}")).unwrap();
        cfg.set(root, "c", &s("1${a}")).unwrap();
        cfg.set(root, "d", &s("x${a}")).unwrap();
        assert_eq!(get(&cfg, "b").unwrap(), ConfigValue::Int(1));
        assert_eq!(get(&cfg, "c").unwrap(), ConfigValue::Int(11));
        let error = get(&cfg, "d").unwrap_err();
        assert_eq!(error.kind, ErrorKind::InterpolationValidation);
    }
}
