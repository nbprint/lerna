// Copyright (c) Lerna Contributors. All Rights Reserved
//! Merging configs, and updating a config by key path.

use super::config::{err, Config, Content, NodeId, Resolved, Type, TypeSpec};
use super::errors::{ErrorKind, Result};
use super::interpolation::split_key;
use super::schema::{Input, ObjectType, StructRef};
use super::text::py_repr;
use crate::config::{ConfigDict, ConfigValue};

/// How a list is merged into another list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ListMergeMode {
    /// The source list replaces the destination.
    #[default]
    Replace,
    /// The source items are appended to the destination.
    Extend,
    /// The source items that the destination does not hold are appended.
    ExtendUnique,
}

impl Config {
    /// Merge configs into a new one, later configs taking precedence, as
    /// `OmegaConf.merge` does.
    pub fn merge(configs: &[&Config], mode: ListMergeMode) -> Result<Config> {
        let Some((first, rest)) = configs.split_first() else {
            return Config::new(ConfigValue::Dict(ConfigDict::new()));
        };
        let mut target = (*first).clone();
        let root = target.root;
        let previous = target.node_flag(root, "readonly");
        target.set_flag(root, "readonly", Some(false));
        for other in rest {
            target.merge_nodes(root, other, other.root, mode)?;
        }
        let turned_readonly = target.node_flag(root, "readonly") == Some(true);
        target.set_flag(
            root,
            "readonly",
            if turned_readonly {
                Some(true)
            } else {
                previous
            },
        );
        Ok(target)
    }

    /// Merge another config into this one.
    pub fn merge_with(&mut self, other: &Config, mode: ListMergeMode) -> Result<()> {
        self.merge_nodes(self.root, other, other.root, mode)
    }

    /// Merge another config into a node of this one.
    pub fn merge_node_with(
        &mut self,
        id: NodeId,
        other: &Config,
        mode: ListMergeMode,
    ) -> Result<()> {
        self.merge_nodes(id, other, other.root, mode)
    }

    /// Copy a node of another config, and everything below it, as a detached node.
    pub(crate) fn graft(&mut self, src: &Config, node: NodeId) -> NodeId {
        let mut copy = src.node(node).clone();
        copy.parent = None;
        let id = NodeId(self.nodes.len());
        self.nodes.push(copy);
        let content = match &src.node(node).content {
            Content::Dict(map) => Content::Dict(
                map.iter()
                    .map(|(key, child)| (key.clone(), self.graft_child(src, *child, id)))
                    .collect(),
            ),
            Content::List(items) => Content::List(
                items
                    .iter()
                    .map(|child| self.graft_child(src, *child, id))
                    .collect(),
            ),
            other => other.clone(),
        };
        self.nodes[id.0].content = content;
        id
    }

    fn graft_child(&mut self, src: &Config, child: NodeId, parent: NodeId) -> NodeId {
        let id = self.graft(src, child);
        self.nodes[id.0].parent = Some(parent);
        id
    }

    /// Assign a node of another config to a key, as `dest[key] = node` does.
    fn set_node(&mut self, dest: NodeId, key: &str, src: &Config, node: NodeId) -> Result<()> {
        let typed_target = self
            .child(dest, key)
            .is_some_and(|target| self.node(target).spec.ty != Type::Any);
        if typed_target || self.element_spec(dest).ty != Type::Any {
            // The destination decides the type: validate the value against it.
            return self.set_input(dest, key, &src.to_input(node));
        }
        // Otherwise the source node replaces the item, bringing its type and flags.
        self.check_writable(dest)?;
        if self.child(dest, key).is_none() {
            self.check_new_key(dest, key)?;
        }
        let copy = self.graft(src, node);
        self.attach(dest, key, copy);
        Ok(())
    }

    fn copy_flags(&mut self, dest: NodeId, src: &Config, node: NodeId) {
        for (name, value) in src.node(node).flags.to_map() {
            self.set_flag(dest, &name, Some(value));
        }
    }

    pub(crate) fn merge_nodes(
        &mut self,
        dest: NodeId,
        src: &Config,
        node: NodeId,
        mode: ListMergeMode,
    ) -> Result<()> {
        self.check_writable(dest)?;
        if self.is_dict(dest) && src.is_dict(node) {
            self.merge_dicts(dest, src, node, mode)?;
        } else if self.is_list(dest) && src.is_list(node) {
            self.merge_lists(dest, src, node, mode)?;
        } else {
            return Err(err(
                ErrorKind::ConfigType,
                "Cannot merge DictConfig with ListConfig",
            ));
        }
        self.copy_flags(dest, src, node);
        Ok(())
    }

    /// The struct that a node of `src` is an instance of.
    fn instance_of(src: &Config, node: NodeId) -> Option<StructRef> {
        match src.object_type(node) {
            Some(ObjectType::Struct(reference)) => Some(reference),
            _ => None,
        }
    }

    /// Give a container that is None, missing or an interpolation the content a new
    /// container of its type has: the defaults of its struct, or nothing.
    fn expand(&mut self, id: NodeId, dict: bool) -> Result<()> {
        if let Type::Struct(reference) = self.spec(id).ty {
            self.assign_input(id, &reference.materialize()?)
        } else if dict {
            self.assign(id, &ConfigValue::Dict(ConfigDict::new()))
        } else {
            self.assign(id, &ConfigValue::List(Vec::new()))
        }
    }

    fn merge_dicts(
        &mut self,
        dest: NodeId,
        src: &Config,
        node: NodeId,
        mode: ListMergeMode,
    ) -> Result<()> {
        let source_struct = Self::instance_of(src, node);
        let Content::Dict(source) = &src.node(node).content else {
            if !src.is_missing(node) {
                // None or an interpolation replaces the destination.
                self.assign(dest, &src.to_container(node, false, false)?)?;
            }
            return Ok(());
        };
        if let Some(source_struct) = source_struct {
            let expected = match self.spec(dest).ty {
                Type::Struct(declared) if !matches!(self.node(dest).content, Content::Dict(_)) => {
                    Some(declared)
                }
                _ => Self::instance_of(self, dest),
            };
            if let Some(expected) = expected {
                if !source_struct.is_subclass_of(expected) {
                    return Err(err(
                        ErrorKind::Validation,
                        format!(
                            "Merge error: {} is not a subclass of {}. value: {}",
                            source_struct.name(),
                            expected.name(),
                            py_repr(&src.to_container(node, false, false)?)
                        ),
                    ));
                }
            }
        }
        if !matches!(self.node(dest).content, Content::Dict(_)) {
            self.expand(dest, true)?;
        }
        for (key, &src_child) in source {
            let src_missing = src.is_missing(src_child);
            let mut target = self.child(dest, key);
            if let Some(child) = target {
                // A missing schema field keeps the existing value but supplies
                // its declared type, including whether None is allowed.
                if src_missing
                    && self.spec(child).ty == Type::Any
                    && src.spec(src_child).ty != Type::Any
                {
                    self.nodes[child.0].spec = src.spec(src_child).clone();
                }
                if self.is_container(child)
                    && self.is_none(child)
                    && !src_missing
                    && !src.is_none(src_child)
                {
                    self.expand(child, self.is_dict(child))?;
                }
                // An interpolation to a container is replaced by a copy of the
                // container, which is then merged into.
                if self.is_interpolation(child) {
                    if let Ok(Resolved::Node(resolved)) = self.deref(child) {
                        if self.is_container(resolved) {
                            let value = self.to_input(resolved);
                            self.set_input(dest, key, &value)?;
                            target = self.child(dest, key);
                        }
                    }
                }
            }
            match target {
                Some(child)
                    if matches!(self.spec(child).ty, Type::Union(_))
                        && Self::instance_of(src, src_child).is_some() =>
                {
                    self.set_node(dest, key, src, src_child)?;
                }
                Some(child) if self.is_container(child) => {
                    if src.is_container(src_child) {
                        self.merge_nodes(child, src, src_child, mode)?;
                    } else if !src_missing {
                        self.set_node(dest, key, src, src_child)?;
                    }
                }
                // A missing source value keeps the destination value.
                Some(_) if src_missing => {}
                Some(_) => self.set_node(dest, key, src, src_child)?,
                None => {
                    let element = self.element_spec(dest);
                    let plain_dict = matches!(src.node(src_child).content, Content::Dict(_))
                        && Self::instance_of(src, src_child).is_none();
                    match element.ty {
                        // A dict merged into a new item of a struct type starts from the
                        // defaults of that struct.
                        Type::Struct(reference) if plain_dict => {
                            self.check_new_key(dest, key)?;
                            let child = self.wrap_input(&element, &reference.materialize()?)?;
                            self.attach(dest, key, child);
                            self.merge_nodes(child, src, src_child, mode)?;
                        }
                        // A field of a derived struct is added to an instance of its base.
                        _ if source_struct.is_some() => {
                            self.with_flag(dest, "struct", Some(false), |cfg| {
                                cfg.set_node(dest, key, src, src_child)
                            })?;
                        }
                        _ => self.set_node(dest, key, src, src_child)?,
                    }
                }
            }
        }
        if let Some(source_struct) = source_struct {
            self.nodes[dest.0].object = Some(ObjectType::Struct(source_struct));
        }
        Ok(())
    }

    fn merge_lists(
        &mut self,
        dest: NodeId,
        src: &Config,
        node: NodeId,
        mode: ListMergeMode,
    ) -> Result<()> {
        let Content::List(source) = &src.node(node).content else {
            if !src.is_missing(node) {
                self.assign(dest, &src.to_container(node, false, false)?)?;
            }
            return Ok(());
        };
        let mut items = match &self.node(dest).content {
            Content::List(kept) if mode != ListMergeMode::Replace => {
                kept.iter().map(|child| self.to_input(*child)).collect()
            }
            _ => Vec::new(),
        };
        let element = self.element_spec(dest);
        for &child in source {
            let plain_dict = matches!(src.node(child).content, Content::Dict(_))
                && Self::instance_of(src, child).is_none();
            let value = match element.ty {
                // A dict in a list of a struct type is merged into the defaults of the struct.
                Type::Struct(reference) if plain_dict => {
                    let mut item = Config::from_input(
                        &TypeSpec::required(element.ty.clone()),
                        &reference.materialize()?,
                    )?;
                    item.merge_nodes(item.root, src, child, mode)?;
                    item.to_input(item.root)
                }
                _ => src.to_input(child),
            };
            let plain = value.to_value();
            if mode != ListMergeMode::ExtendUnique
                || !items.iter().any(|item: &Input| item.to_value() == plain)
            {
                items.push(value);
            }
        }
        let input = if self.is_tuple(dest) {
            Input::Tuple(items)
        } else {
            Input::List(items)
        };
        self.assign_input(dest, &input)
    }

    /// Set the value at a key path below `id`, creating the dicts on the way, as
    /// `OmegaConf.update` does.
    ///
    /// With `merge`, a dict or a list is merged into an existing container instead of
    /// replacing it. With `force_add`, keys are added even in struct mode.
    pub fn update(
        &mut self,
        id: NodeId,
        key: &str,
        value: &ConfigValue,
        merge: bool,
        force_add: bool,
    ) -> Result<()> {
        self.update_input(id, key, &Input::Value(value.clone()), merge, force_add)
    }

    /// [`Config::update`] for a value that may hold struct instances and enum members.
    pub fn update_input(
        &mut self,
        id: NodeId,
        key: &str,
        value: &Input,
        merge: bool,
        force_add: bool,
    ) -> Result<()> {
        let split = split_key(key);
        let (last, path) = split
            .split_last()
            .expect("a split key has at least one part");
        let empty = ConfigValue::Dict(ConfigDict::new());
        let mut current = id;
        for part in path {
            let part = &self.update_key(current, part);
            let child = self.select_one(current, part, false)?;
            if !child.is_some_and(|child| self.is_container(child)) {
                if force_add {
                    self.with_flag(current, "struct", Some(false), |cfg| {
                        cfg.set(current, part, &empty)
                    })?;
                } else {
                    self.set(current, part, &empty)?;
                }
            }
            current = match self.get(current, part)? {
                Resolved::Node(id) => id,
                Resolved::Value(_) => {
                    return Err(err(
                        ErrorKind::ConfigType,
                        format!("Cannot update '{key}' through the result of an interpolation"),
                    ));
                }
            };
        }
        let apply = |cfg: &mut Self| -> Result<()> {
            let last = &cfg.update_key(current, last);
            let container = matches!(
                value,
                Input::List(_)
                    | Input::Tuple(_)
                    | Input::Config(_)
                    | Input::Dict(_)
                    | Input::Struct(..)
                    | Input::Value(ConfigValue::Dict(_) | ConfigValue::List(_))
            );
            if merge && container {
                if let Some(target) = cfg.child(current, last) {
                    if cfg.is_container(target) {
                        let other = Config::from_input(&TypeSpec::any(), value)?;
                        return cfg.merge_nodes(target, &other, other.root, ListMergeMode::Replace);
                    }
                }
            }
            cfg.set_input(current, last, value)
        };
        if force_add {
            self.with_flag(current, "struct", Some(false), apply)
        } else {
            apply(self)
        }
    }

    fn update_key(&self, id: NodeId, key: &str) -> String {
        if self.is_list(id) {
            if let Ok(index) = key.parse::<isize>() {
                if index < 0 {
                    return (self.len(id) as isize + index).to_string();
                }
            }
        }
        key.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::omegaconf::config::TypeSpec;

    fn config(yaml: &str) -> Config {
        Config::from_yaml(yaml).unwrap()
    }

    fn merged(a: &str, b: &str) -> String {
        merged_with(a, b, ListMergeMode::Replace)
    }

    fn merged_with(a: &str, b: &str, mode: ListMergeMode) -> String {
        let out = Config::merge(&[&config(a), &config(b)], mode).unwrap();
        out.to_yaml(out.root(), false, false).unwrap()
    }

    #[test]
    fn test_merge_dicts() {
        assert_eq!(
            merged("a: 1\nb: {c: 2, d: 3}", "b: {c: 20, e: 4}\nf: 5"),
            "a: 1\nb:\n  c: 20\n  d: 3\n  e: 4\nf: 5\n"
        );
    }

    #[test]
    fn test_merge_does_not_change_inputs() {
        let a = config("a: {b: 1}");
        let b = config("a: {c: 2}");
        let out = Config::merge(&[&a, &b], ListMergeMode::Replace).unwrap();
        assert_eq!(out.select("a.c").unwrap(), Some(ConfigValue::Int(2)));
        assert_eq!(a.select("a.c").unwrap(), None);
        assert_eq!(b.select("a.b").unwrap(), None);
    }

    #[test]
    fn test_merge_container_and_value() {
        assert_eq!(merged("a: {b: 1}", "a: 2"), "a: 2\n");
        assert_eq!(merged("a: 2", "a: {b: 1}"), "a:\n  b: 1\n");
        assert_eq!(merged("a: {b: 1}", "a: null"), "a: null\n");
        assert_eq!(merged("a: null", "a: {b: 1}"), "a:\n  b: 1\n");
    }

    #[test]
    fn test_merge_missing_keeps_value() {
        assert_eq!(
            merged("a: 1\nb: {c: 2}", "a: ???\nb: ???"),
            "a: 1\nb:\n  c: 2\n"
        );
        assert_eq!(merged("a: ???", "a: 1"), "a: 1\n");
        assert_eq!(merged("a: 1", "b: ???"), "a: 1\nb: ???\n");
    }

    #[test]
    fn test_merge_interpolations() {
        assert_eq!(merged("a: 1\nb: 2", "b: ${a}"), "a: 1\nb: ${a}\n");
        assert_eq!(merged("a: ${b}\nb: 2", "a: 3"), "a: 3\nb: 2\n");
        // An interpolation to a dict is expanded before a dict is merged into it.
        assert_eq!(
            merged("a: {x: 1}\nb: ${a}", "b: {y: 2}"),
            "a:\n  x: 1\nb:\n  x: 1\n  'y': 2\n"
        );
    }

    #[test]
    fn test_merge_lists() {
        let (a, b) = ("l: [1, 2]", "l: [2, 3]");
        assert_eq!(merged(a, b), "l:\n- 2\n- 3\n");
        assert_eq!(
            merged_with(a, b, ListMergeMode::Extend),
            "l:\n- 1\n- 2\n- 2\n- 3\n"
        );
        assert_eq!(
            merged_with(a, b, ListMergeMode::ExtendUnique),
            "l:\n- 1\n- 2\n- 3\n"
        );
    }

    #[test]
    fn test_merge_dict_with_list_fails() {
        let error =
            Config::merge(&[&config("a: 1"), &config("[1]")], ListMergeMode::Replace).unwrap_err();
        assert_eq!(error.kind, ErrorKind::ConfigType);
    }

    #[test]
    fn test_merge_struct_and_readonly() {
        let mut a = config("a: {b: 1}");
        a.set_flag(a.root(), "struct", Some(true));
        let error = Config::merge(&[&a, &config("a: {c: 2}")], ListMergeMode::Replace).unwrap_err();
        assert_eq!(error.kind, ErrorKind::ConfigKey);

        let mut a = config("a: {b: 1}");
        a.set_flag(a.root(), "readonly", Some(true));
        let b = config("a: {b: 2}");
        assert_eq!(
            a.merge_with(&b, ListMergeMode::Replace).unwrap_err().kind,
            ErrorKind::Readonly
        );
        // OmegaConf.merge lifts the root flag while merging and keeps it on the result.
        let out = Config::merge(&[&a, &b], ListMergeMode::Replace).unwrap();
        assert_eq!(out.select("a.b").unwrap(), Some(ConfigValue::Int(2)));
        assert_eq!(out.get_flag(out.root(), "readonly"), Some(true));
    }

    #[test]
    fn test_merge_into_typed_validates() {
        let spec = TypeSpec::optional(Type::Dict(Box::new(TypeSpec::required(Type::Int))));
        let mut dict = ConfigDict::new();
        dict.insert("a".into(), ConfigValue::Int(1));
        let typed = Config::typed(&spec, ConfigValue::Dict(dict)).unwrap();
        let out =
            Config::merge(&[&typed, &config("a: '2'\nb: 3")], ListMergeMode::Replace).unwrap();
        assert_eq!(out.select("a").unwrap(), Some(ConfigValue::Int(2)));
        assert_eq!(out.select("b").unwrap(), Some(ConfigValue::Int(3)));
        let error = Config::merge(&[&typed, &config("a: x")], ListMergeMode::Replace).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
    }

    #[test]
    fn test_update() {
        let mut cfg = config("a: {b: 1}\nl: [1, 2]");
        cfg.update(cfg.root(), "a.c.d", &ConfigValue::Int(2), true, false)
            .unwrap();
        cfg.update(cfg.root(), "l[1]", &ConfigValue::Int(20), true, false)
            .unwrap();
        let mut dict = ConfigDict::new();
        dict.insert("e".into(), ConfigValue::Int(3));
        cfg.update(
            cfg.root(),
            "a",
            &ConfigValue::Dict(dict.clone()),
            true,
            false,
        )
        .unwrap();
        assert_eq!(
            cfg.to_yaml(cfg.root(), false, false).unwrap(),
            "a:\n  b: 1\n  c:\n    d: 2\n  e: 3\nl:\n- 1\n- 20\n"
        );
        cfg.update(cfg.root(), "a", &ConfigValue::Dict(dict), false, false)
            .unwrap();
        assert_eq!(
            cfg.to_yaml(cfg.root(), false, false).unwrap(),
            "a:\n  e: 3\nl:\n- 1\n- 20\n"
        );
    }

    #[test]
    fn test_update_force_add() {
        let mut cfg = config("a: {b: 1}");
        cfg.set_flag(cfg.root(), "struct", Some(true));
        let error = cfg
            .update(cfg.root(), "a.c", &ConfigValue::Int(2), true, false)
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::ConfigKey);
        cfg.update(cfg.root(), "a.c", &ConfigValue::Int(2), true, true)
            .unwrap();
        cfg.update(cfg.root(), "x.y", &ConfigValue::Int(3), true, true)
            .unwrap();
        assert_eq!(cfg.select("a.c").unwrap(), Some(ConfigValue::Int(2)));
        assert_eq!(cfg.select("x.y").unwrap(), Some(ConfigValue::Int(3)));
        assert_eq!(cfg.get_flag(cfg.root(), "struct"), Some(true));
    }
}
