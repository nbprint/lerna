// Copyright (c) Lerna Contributors. All Rights Reserved
//! Copies of subtrees, nodes with a parent that does not list them, and joining
//! two configs into one.

use std::sync::Mutex;

use crate::config::ConfigValue;

use super::config::{err, Config, Content, NodeId, TypeSpec};
use super::errors::{ErrorKind, Result};
use super::flags::Flags;

impl Config {
    /// The topmost ancestor of a node.
    pub fn root_of(&self, id: NodeId) -> NodeId {
        let mut current = id;
        while let Some(parent) = self.node(current).parent {
            current = parent;
        }
        current
    }

    /// The key of a node in its parent: a dict key, a list index, or the key given
    /// with [`Config::set_key`] when the parent does not list the node.
    pub fn key_of(&self, id: NodeId) -> Option<ConfigValue> {
        let node = self.node(id);
        if let Some(parent) = node.parent {
            match &self.node(parent).content {
                Content::Dict(map) => {
                    if let Some((name, _)) = map.iter().find(|(_, child)| **child == id) {
                        let typed = node.typed_key.clone();
                        return Some(typed.unwrap_or_else(|| ConfigValue::String(name.clone())));
                    }
                }
                Content::List(items) => {
                    if let Some(index) = items.iter().position(|child| *child == id) {
                        return Some(ConfigValue::Int(index as i64));
                    }
                }
                _ => {}
            }
        }
        node.detached_key.clone()
    }

    /// Name a node that its parent does not list, for its full key.
    pub fn set_key(&mut self, id: NodeId, key: Option<ConfigValue>) {
        self.nodes[id.0].detached_key = key;
    }

    /// Change the node that `id` resolves interpolations and inherits flags through.
    /// The node does not become an item of `parent`, and it keeps its key.
    pub fn set_parent(&mut self, id: NodeId, parent: Option<NodeId>) {
        let key = self.key_of(id);
        let node = &mut self.nodes[id.0];
        node.parent = parent;
        if node.detached_key.is_none() {
            node.detached_key = key;
        }
    }

    /// Move the nodes of another config into this one. A node `n` of `other` becomes
    /// node `n + offset` here, where `offset` is the returned value. The root of
    /// `other` is left without a parent.
    pub fn absorb(&mut self, other: Config) -> usize {
        let offset = self.nodes.len();
        let shift = |id: NodeId| NodeId(id.0 + offset);
        for mut node in other.nodes {
            node.parent = node.parent.map(shift);
            match &mut node.content {
                Content::Dict(map) => map.values_mut().for_each(|child| *child = shift(*child)),
                Content::List(items) => items.iter_mut().for_each(|child| *child = shift(*child)),
                _ => {}
            }
            self.nodes.push(node);
        }
        offset
    }

    /// A new config holding a copy of a node and everything below it.
    pub fn extract(&self, id: NodeId) -> Config {
        let mut config = Config {
            nodes: Vec::new(),
            root: NodeId(0),
            cache: Mutex::default(),
        };
        config.root = config.graft(self, id);
        config
    }

    /// Copy a node and everything below it. The copy has the parent and the key of
    /// the original, and the parent does not list it.
    pub fn duplicate(&mut self, id: NodeId) -> NodeId {
        let key = self.key_of(id);
        let parent = self.node(id).parent;
        let copy = self.extract(id);
        let new = self.graft(&copy, copy.root);
        self.nodes[new.0].parent = parent;
        self.nodes[new.0].detached_key = key;
        new
    }

    /// The flags set on a node itself, sorted by name.
    pub fn flags(&self, id: NodeId) -> Vec<(String, bool)> {
        self.node(id).flags.entries()
    }

    /// Make node `child` the item of dict or list `id` under `key`, as it is: it is
    /// not copied and not checked against the type of the container. A list takes
    /// an index up to its length. The item that was there keeps `id` as its parent.
    pub fn put_node(&mut self, id: NodeId, key: &ConfigValue, child: NodeId) -> Result<()> {
        let name = key.to_string();
        let previous = match &mut self.nodes[id.0].content {
            Content::Dict(map) => map.insert(name, child),
            Content::List(items) => match name.parse::<usize>() {
                Ok(index) if index < items.len() => {
                    Some(std::mem::replace(&mut items[index], child))
                }
                Ok(index) if index == items.len() => {
                    items.push(child);
                    None
                }
                _ => {
                    return Err(err(
                        ErrorKind::ConfigIndex,
                        format!("ListConfig index out of range: {name}"),
                    ))
                }
            },
            _ => {
                return Err(err(
                    ErrorKind::ConfigType,
                    format!(
                        "Cannot put an item in {}: it has no items",
                        self.full_key(id)
                    ),
                ))
            }
        };
        if let Some(previous) = previous.filter(|previous| *previous != child) {
            self.nodes[previous.0].detached_key = Some(key.clone());
        }
        let is_dict = matches!(self.nodes[id.0].content, Content::Dict(_));
        let node = &mut self.nodes[child.0];
        node.parent = Some(id);
        node.detached_key = None;
        node.typed_key = match key {
            ConfigValue::String(_) => None,
            typed => is_dict.then(|| typed.clone()),
        };
        Ok(())
    }

    /// Replace the items of list `id` with the given nodes, as they are.
    pub fn put_nodes(&mut self, id: NodeId, children: &[NodeId]) -> Result<()> {
        if !self.is_list(id) {
            return Err(err(
                ErrorKind::ConfigType,
                format!("{} is not a list", self.full_key(id)),
            ));
        }
        self.nodes[id.0].content = Content::List(children.to_vec());
        for child in children {
            let node = &mut self.nodes[child.0];
            node.parent = Some(id);
            node.detached_key = None;
            node.typed_key = None;
        }
        Ok(())
    }

    /// A new node holding `value`, with the parent and the key of node `like`. The
    /// parent does not list it.
    pub fn wrap_like(&mut self, like: NodeId, value: &ConfigValue) -> Result<NodeId> {
        let node = self.wrap(&TypeSpec::any(), value)?;
        let key = self.key_of(like);
        self.nodes[node.0].parent = self.nodes[like.0].parent;
        self.nodes[node.0].detached_key = key;
        Ok(node)
    }

    /// Put the items of list `id` in a new order: position `i` gets the item that was
    /// at `order[i]`.
    pub fn reorder(&mut self, id: NodeId, order: &[usize]) -> Result<()> {
        self.check_writable(id)?;
        if let Content::List(items) = &mut self.nodes[id.0].content {
            let reordered: Vec<NodeId> = order
                .iter()
                .filter_map(|i| items.get(*i).copied())
                .collect();
            if reordered.len() == items.len() {
                *items = reordered;
            }
        }
        Ok(())
    }

    /// The full keys of the missing values in and below a node.
    pub fn missing_keys(&self, id: NodeId) -> Vec<String> {
        let mut found = Vec::new();
        let mut pending = vec![id];
        while let Some(node) = pending.pop() {
            if self.is_missing(node) {
                found.push(self.full_key(node));
            }
            match &self.node(node).content {
                Content::Dict(map) => pending.extend(map.values().rev()),
                Content::List(items) => pending.extend(items.iter().rev()),
                _ => {}
            }
        }
        found
    }

    /// Use the cached resolver results of another config.
    pub fn copy_cache_from(&self, other: &Config) {
        let cache = other.cache.lock().unwrap().clone();
        *self.cache.lock().unwrap() = cache;
    }

    /// Forget the cached resolver results.
    pub fn clear_cache(&self) {
        self.cache.lock().unwrap().clear();
    }

    /// A new plain dict config holding copies of the items of dict `id` under `keys`.
    pub fn masked_copy(&self, id: NodeId, keys: &[String]) -> Config {
        let mut config = self.extract(id);
        let root = &mut config.nodes[config.root.0];
        root.flags = Flags::new();
        root.object = None;
        root.spec = TypeSpec::any();
        if let Content::Dict(map) = &mut root.content {
            map.retain(|key, _| keys.contains(key));
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::omegaconf::config::Resolved;

    fn value(cfg: &Config, id: NodeId, key: &str) -> ConfigValue {
        cfg.plain(&cfg.get(id, key).unwrap()).unwrap()
    }

    #[test]
    fn test_duplicate_keeps_parent_and_key() {
        let mut cfg = Config::from_yaml("x: 1\na: {b: '${x}', c: [1, 2]}").unwrap();
        let a = cfg.child(cfg.root(), "a").unwrap();
        let copy = cfg.duplicate(a);
        assert_ne!(copy, a);
        assert_eq!(cfg.parent(copy), Some(cfg.root()));
        assert_eq!(cfg.key_of(copy), Some(ConfigValue::String("a".into())));
        assert_eq!(cfg.full_key(copy), "a");
        // The copy resolves through the parent and changes to it leave the original alone.
        assert_eq!(value(&cfg, copy, "b"), ConfigValue::Int(1));
        cfg.set(copy, "b", &ConfigValue::Int(5)).unwrap();
        assert_eq!(value(&cfg, a, "b"), ConfigValue::Int(1));
        assert_eq!(cfg.child(cfg.root(), "a"), Some(a));
    }

    #[test]
    fn test_absorb_and_set_parent_resolve_through_other_config() {
        let mut cfg = Config::from_yaml("x: 7\nitems: [a]").unwrap();
        let other = Config::from_yaml("hydra: {y: '${x}', z: '${items[0]}', w: '${.y}'}").unwrap();
        let other_root = other.root();
        let offset = cfg.absorb(other);
        let moved_root = NodeId(other_root.0 + offset);
        let hydra = cfg.child(moved_root, "hydra").unwrap();
        assert!(cfg.get(hydra, "y").is_err());

        cfg.set_parent(hydra, Some(cfg.root()));
        assert_eq!(cfg.root_of(hydra), cfg.root());
        assert_eq!(value(&cfg, hydra, "y"), ConfigValue::Int(7));
        assert_eq!(value(&cfg, hydra, "z"), ConfigValue::String("a".into()));
        assert_eq!(value(&cfg, hydra, "w"), ConfigValue::Int(7));
        // The old root still lists the node, and the new parent does not.
        assert_eq!(cfg.child(moved_root, "hydra"), Some(hydra));
        assert_eq!(cfg.child(cfg.root(), "hydra"), None);
        assert_eq!(cfg.key_of(hydra), Some(ConfigValue::String("hydra".into())));
        assert_eq!(cfg.full_key(cfg.child(hydra, "y").unwrap()), "hydra.y");
        cfg.set_key(hydra, Some(ConfigValue::String("other".into())));
        assert_eq!(cfg.full_key(hydra), "other");
    }

    #[test]
    fn test_extract_copies_types_and_flags() {
        let mut cfg = Config::from_yaml("a: {b: 1}").unwrap();
        let a = cfg.child(cfg.root(), "a").unwrap();
        cfg.set_flag(a, "readonly", Some(true));
        let copy = cfg.extract(a);
        assert_eq!(copy.flags(copy.root()), [("readonly".to_string(), true)]);
        assert_eq!(
            copy.get(copy.root(), "b").unwrap(),
            Resolved::Node(copy.child(copy.root(), "b").unwrap())
        );
    }

    #[test]
    fn test_reorder_and_missing_keys() {
        let mut cfg = Config::from_yaml("l: [a, b, c]\nm: {x: '???', y: [1, '???']}").unwrap();
        let l = cfg.child(cfg.root(), "l").unwrap();
        cfg.reorder(l, &[2, 0, 1]).unwrap();
        assert_eq!(cfg.to_yaml(l, false, false).unwrap(), "- c\n- a\n- b\n");
        assert_eq!(cfg.missing_keys(cfg.root()), ["m.x", "m.y[1]"]);
        cfg.set_flag(l, "readonly", Some(true));
        assert!(cfg.reorder(l, &[0, 1, 2]).is_err());
    }

    #[test]
    fn test_put_node() {
        let mut cfg = Config::from_yaml("a: {b: 1}\nitems: [1, 2]\nint: 3").unwrap();
        let root = cfg.root();
        let a = cfg.child(root, "a").unwrap();
        let b = cfg.child(a, "b").unwrap();
        let items = cfg.child(root, "items").unwrap();
        let int = cfg.child(root, "int").unwrap();

        cfg.put_node(a, &ConfigValue::String("c".into()), int)
            .unwrap();
        assert_eq!(cfg.full_key(int), "a.c");
        cfg.put_node(a, &ConfigValue::String("b".into()), items)
            .unwrap();
        assert_eq!(cfg.child(a, "b"), Some(items));
        assert_eq!(cfg.full_key(b), "a.b");
        cfg.put_node(items, &ConfigValue::Int(2), b).unwrap();
        assert_eq!(cfg.full_key(b), "a.b[2]");
        assert!(cfg.put_node(items, &ConfigValue::Int(9), b).is_err());
        assert!(cfg.put_node(b, &ConfigValue::Int(0), int).is_err());

        cfg.put_nodes(items, &[int, b]).unwrap();
        assert_eq!(cfg.len(items), 2);
        assert_eq!(cfg.full_key(int), "a.b[0]");
        assert!(cfg.put_nodes(a, &[int]).is_err());
    }

    #[test]
    fn test_flags_root() {
        let mut cfg = Config::from_yaml("a: {b: 1}").unwrap();
        let root = cfg.root();
        let a = cfg.child(root, "a").unwrap();
        let b = cfg.child(a, "b").unwrap();
        cfg.set_flag(root, "readonly", Some(true));
        assert_eq!(cfg.get_flag(b, "readonly"), Some(true));
        cfg.set_flags_root(a, true);
        assert!(cfg.is_flags_root(a));
        assert_eq!(cfg.get_flag(b, "readonly"), None);
        cfg.set_flag(a, "readonly", Some(false));
        assert_eq!(cfg.get_flag(b, "readonly"), Some(false));
    }

    #[test]
    fn test_wrap_like() {
        let mut cfg = Config::from_yaml("x: 1\na: {b: '${x}'}").unwrap();
        let a = cfg.child(cfg.root(), "a").unwrap();
        let b = cfg.child(a, "b").unwrap();
        let node = cfg
            .wrap_like(b, &ConfigValue::String("${x}".into()))
            .unwrap();
        assert_eq!(cfg.full_key(node), "a.b");
        assert_eq!(cfg.parent(node), Some(a));
        assert_eq!(cfg.child(a, "b"), Some(b));
        assert_eq!(
            cfg.to_container(node, true, false).unwrap(),
            ConfigValue::Int(1)
        );
    }

    #[test]
    fn test_masked_copy() {
        let mut cfg = Config::from_yaml("a: 1\nb: {c: 2}\nd: 3").unwrap();
        let root = cfg.root();
        cfg.set_flag(root, "readonly", Some(true));
        let copy = cfg.masked_copy(
            root,
            &["d".to_string(), "b".to_string(), "nope".to_string()],
        );
        assert_eq!(copy.keys(copy.root()), ["b", "d"]);
        assert_eq!(copy.flags(copy.root()), []);
    }
}
