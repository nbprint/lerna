// Copyright (c) Lerna Contributors. All Rights Reserved
//! The config tree: typed nodes, flags, and reads and writes on them.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use indexmap::IndexMap;

use super::errors::{ErrorKind, OmegaConfError, Result};
use super::flags::Flags;
use super::grammar;
use super::schema::{EnumRef, Input, ObjectType, StructRef};
use super::text::{float_repr, parse_float, parse_int, py_repr};
use super::yaml;
use crate::config::{ConfigDict, ConfigValue};

/// A handle to a node of a [`Config`]. It is only meaningful for the config that
/// returned it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub(crate) usize);

impl NodeId {
    /// The id of this node after [`Config::absorb`] moved it by `offset`.
    pub fn offset(self, offset: usize) -> NodeId {
        NodeId(self.0 + offset)
    }
}

/// The type a node accepts.
#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Any,
    Bool,
    Int,
    Float,
    Str,
    Path,
    List(Box<TypeSpec>),
    Tuple(Vec<TypeSpec>),
    Union(Vec<TypeSpec>),
    VariadicTuple(Box<TypeSpec>),
    Dict(Box<TypeSpec>),
    Enum(EnumRef),
    Struct(StructRef),
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Any => write!(f, "Any"),
            Type::Bool => write!(f, "bool"),
            Type::Int => write!(f, "int"),
            Type::Float => write!(f, "float"),
            Type::Str => write!(f, "str"),
            Type::Path => write!(f, "Path"),
            Type::List(element) => write!(f, "List[{}]", element.ty),
            Type::Tuple(fields) | Type::Union(fields) => write!(
                f,
                "{}[{}]",
                if matches!(self, Type::Union(_)) {
                    "Union"
                } else {
                    "Tuple"
                },
                fields
                    .iter()
                    .map(|s| s.ty.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Type::VariadicTuple(element) => write!(f, "Tuple[{}, ...]", element.ty),
            Type::Dict(element) => write!(f, "Dict[str, {}]", element.ty),
            Type::Enum(reference) => write!(f, "{}", reference.name()),
            Type::Struct(reference) => write!(f, "{}", reference.name()),
        }
    }
}

/// A type and whether `None` is accepted in its place.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeSpec {
    pub ty: Type,
    pub optional: bool,
}

impl TypeSpec {
    /// An untyped node, as plain dicts and lists hold.
    pub fn any() -> Self {
        Self {
            ty: Type::Any,
            optional: true,
        }
    }

    /// A node that must hold `ty`.
    pub fn required(ty: Type) -> Self {
        Self {
            ty,
            optional: false,
        }
    }

    /// A node that holds `ty` or `None`.
    pub fn optional(ty: Type) -> Self {
        Self { ty, optional: true }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Content {
    None,
    Missing,
    Interpolation(String),
    /// A boolean, integer, float or string.
    Value(ConfigValue),
    Dict(IndexMap<String, NodeId>),
    List(Vec<NodeId>),
}

#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub(crate) parent: Option<NodeId>,
    /// The original key of a dict entry whose key is not a string.
    pub(crate) typed_key: Option<ConfigValue>,
    key_type: Option<Box<ConfigValue>>,
    /// The key of a node that its parent does not list.
    pub(crate) detached_key: Option<ConfigValue>,
    pub(crate) spec: TypeSpec,
    pub(crate) flags: Flags,
    /// Set when the node does not inherit the flags of its parent.
    pub(crate) flags_root: bool,
    pub(crate) content: Content,
    /// Set when the content is a struct instance or an enum member.
    pub(crate) object: Option<ObjectType>,
}

/// The outcome of reading a node: a node of the config, or a value an
/// interpolation computed that is not stored in the config.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    Node(NodeId),
    Value(ConfigValue),
}

impl From<ConfigValue> for Resolved {
    fn from(value: ConfigValue) -> Self {
        Resolved::Value(value)
    }
}

pub(crate) type ResolverCache = HashMap<(String, Vec<String>), ConfigValue>;

/// An OmegaConf config: a tree of nodes rooted at a dict or a list.
///
/// Nodes are addressed by [`NodeId`]. A node removed from its parent stays
/// allocated until the config is dropped.
#[derive(Debug)]
pub struct Config {
    pub(crate) nodes: Vec<Node>,
    pub(crate) root: NodeId,
    pub(crate) cache: Mutex<ResolverCache>,
}

impl Clone for Config {
    fn clone(&self) -> Self {
        Self {
            nodes: self.nodes.clone(),
            root: self.root,
            cache: Mutex::new(self.cache.lock().unwrap().clone()),
        }
    }
}

pub(crate) fn err(kind: ErrorKind, message: impl Into<String>) -> OmegaConfError {
    OmegaConfError::new(kind, message)
}

/// The content of a value that is `None`, missing or an interpolation.
fn special(value: &ConfigValue) -> Option<Content> {
    match value {
        ConfigValue::Null => Some(Content::None),
        ConfigValue::Missing => Some(Content::Missing),
        ConfigValue::Interpolation(text) => Some(Content::Interpolation(text.clone())),
        ConfigValue::String(text) if text == "???" => Some(Content::Missing),
        ConfigValue::String(text) if text.contains("${") => {
            Some(Content::Interpolation(text.clone()))
        }
        _ => None,
    }
}

/// The name of the enum member that a value selects: the name itself, with or without
/// the enum name in front, or the value of a member.
fn enum_member(reference: EnumRef, value: &ConfigValue) -> Result<ConfigValue> {
    let def = reference.def();
    let found = match value {
        ConfigValue::String(text) => {
            let name = text.strip_prefix(&format!("{}.", def.name)).unwrap_or(text);
            def.members
                .iter()
                .find(|(member, _)| member == name)
                .or_else(|| def.members.iter().find(|(_, member)| member == value))
        }
        ConfigValue::Int(_) => def.members.iter().find(|(_, member)| member == value),
        _ => None,
    };
    found
        .map(|(name, _)| ConfigValue::String(name.clone()))
        .ok_or_else(|| {
            let valid: Vec<&str> = def.members.iter().map(|(name, _)| name.as_str()).collect();
            let shown = match value {
                ConfigValue::String(text) => text.clone(),
                other => other.to_string(),
            };
            err(
                ErrorKind::Validation,
                format!(
                    "Invalid value '{shown}', expected one of [{}]",
                    valid.join(", ")
                ),
            )
        })
}

/// Validate a scalar against `ty` and convert it, as the typed nodes of OmegaConf do.
/// An enum member is returned as its name.
pub(crate) fn convert(ty: &Type, value: &ConfigValue) -> Result<ConfigValue> {
    if let Type::Enum(reference) = ty {
        return enum_member(*reference, value);
    }
    let converted = match (ty, value) {
        (Type::Any, _) => Some(value.clone()),
        (Type::Union(members), _)
            if members.iter().any(|member| {
                matches!(
                    (&member.ty, value),
                    (Type::Bool, ConfigValue::Bool(_))
                        | (Type::Int, ConfigValue::Int(_) | ConfigValue::BigInt(_))
                        | (Type::Float, ConfigValue::Float(_))
                        | (Type::Str, ConfigValue::String(_))
                )
            }) =>
        {
            Some(value.clone())
        }
        (Type::Bool, ConfigValue::Bool(_)) => Some(value.clone()),
        (Type::Bool, ConfigValue::Int(i)) => Some(ConfigValue::Bool(*i != 0)),
        (Type::Bool, ConfigValue::String(text)) => match parse_int(text) {
            Some(i) => Some(ConfigValue::Bool(i != ConfigValue::Int(0))),
            None => match text.to_lowercase().as_str() {
                "yes" | "y" | "on" | "true" => Some(ConfigValue::Bool(true)),
                "no" | "n" | "off" | "false" => Some(ConfigValue::Bool(false)),
                _ => None,
            },
        },
        (Type::Int, ConfigValue::Int(_) | ConfigValue::BigInt(_)) => Some(value.clone()),
        (Type::Bool, ConfigValue::BigInt(_)) => Some(ConfigValue::Bool(true)),
        (Type::Float, ConfigValue::BigInt(_)) => value.as_float().map(ConfigValue::Float),
        (Type::Int, ConfigValue::String(text)) => parse_int(text),
        (Type::Float, ConfigValue::Float(_)) => Some(value.clone()),
        (Type::Float, ConfigValue::Int(i)) => Some(ConfigValue::Float(*i as f64)),
        (Type::Float, ConfigValue::String(text)) => parse_float(text).map(ConfigValue::Float),
        (Type::Str, ConfigValue::String(_)) => Some(value.clone()),
        (Type::Str, ConfigValue::Bool(b)) => Some(ConfigValue::String(
            if *b { "True" } else { "False" }.into(),
        )),
        (Type::Str, ConfigValue::Int(i)) => Some(ConfigValue::String(i.to_string())),
        (Type::Str, ConfigValue::Float(f)) => Some(ConfigValue::String(float_repr(*f))),
        (Type::Path, ConfigValue::String(_)) => Some(value.clone()),
        _ => None,
    };
    converted.ok_or_else(|| {
        err(
            ErrorKind::Validation,
            format!(
                "Value {} could not be converted to {}",
                py_repr(value),
                if *ty == Type::Int {
                    "Integer".to_string()
                } else {
                    ty.to_string()
                }
            ),
        )
    })
}

impl Config {
    /// Create a config from a dict or a list, as `OmegaConf.create` does.
    pub fn new(value: ConfigValue) -> Result<Self> {
        Self::typed(&TypeSpec::any(), value)
    }

    /// Create a config whose root has a declared type, such as `Dict[str, int]`.
    pub fn typed(spec: &TypeSpec, value: ConfigValue) -> Result<Self> {
        let mut config = Config {
            nodes: Vec::new(),
            root: NodeId(0),
            cache: Mutex::default(),
        };
        config.root = config.wrap(spec, &value)?;
        if !config.is_container(config.root) {
            return Err(err(
                ErrorKind::Validation,
                format!("A config must be a dict or a list, got {}", py_repr(&value)),
            ));
        }
        Ok(config)
    }

    /// Create a config from a YAML document, read as `OmegaConf.create` reads a string.
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        Self::new(yaml::load_root(yaml)?)
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0]
    }

    fn alloc(&mut self, spec: TypeSpec) -> NodeId {
        self.nodes.push(Node {
            parent: None,
            typed_key: None,
            key_type: None,
            detached_key: None,
            spec,
            flags: Flags::new(),
            flags_root: false,
            content: Content::None,
            object: None,
        });
        NodeId(self.nodes.len() - 1)
    }

    /// Create a detached node of type `spec` holding `value`.
    pub(crate) fn wrap(&mut self, spec: &TypeSpec, value: &ConfigValue) -> Result<NodeId> {
        let id = self.alloc(spec.clone());
        self.assign(id, value)?;
        Ok(id)
    }

    /// Replace the content of a node, validating `value` against the node's type.
    pub(crate) fn assign(&mut self, id: NodeId, value: &ConfigValue) -> Result<()> {
        let spec = self.node(id).spec.clone();
        let content = if let Some(content) = special(value) {
            // A malformed interpolation is rejected when it is assigned.
            if let Content::Interpolation(text) = &content {
                grammar::parse(text)?;
            }
            if matches!(content, Content::None) && !spec.optional {
                return Err(err(
                    ErrorKind::Validation,
                    format!(
                        "Non optional field cannot be assigned None: {}",
                        self.full_key(id)
                    ),
                ));
            }
            content
        } else {
            let element = match (&spec.ty, value) {
                (Type::Tuple(_) | Type::VariadicTuple(_), ConfigValue::List(items)) => {
                    return self.assign_input(
                        id,
                        &Input::Tuple(items.iter().cloned().map(Input::Value).collect()),
                    );
                }
                (Type::Any, ConfigValue::Dict(_) | ConfigValue::List(_)) => TypeSpec::any(),
                (Type::Dict(element), ConfigValue::Dict(_))
                | (Type::List(element), ConfigValue::List(_)) => (**element).clone(),
                (Type::Struct(reference), ConfigValue::Dict(_)) => {
                    return Err(err(
                        ErrorKind::Validation,
                        format!(
                            "Invalid type assigned: dict is not a subclass of {}. value: {}",
                            reference.name(),
                            py_repr(value)
                        ),
                    ));
                }
                (
                    Type::Dict(_)
                    | Type::List(_)
                    | Type::Tuple(_)
                    | Type::VariadicTuple(_)
                    | Type::Struct(_),
                    _,
                )
                | (_, ConfigValue::Dict(_) | ConfigValue::List(_)) => {
                    return Err(err(
                        ErrorKind::Validation,
                        format!(
                            "Value {} cannot be assigned to a field of type {}",
                            py_repr(value),
                            spec.ty
                        ),
                    ));
                }
                (ty, scalar) => {
                    let content = Content::Value(convert(ty, scalar)?);
                    let object = match ty {
                        Type::Enum(reference) => Some(ObjectType::Enum(*reference)),
                        _ => None,
                    };
                    self.replace_content(id, content, object);
                    return Ok(());
                }
            };
            self.children_of(&element, value)?
        };
        self.replace_content(id, content, None);
        Ok(())
    }

    fn replace_content(&mut self, id: NodeId, content: Content, object: Option<ObjectType>) {
        self.detach_children(id);
        for child in children(&content) {
            self.nodes[child.0].parent = Some(id);
        }
        self.nodes[id.0].content = content;
        self.nodes[id.0].object = object;
    }

    /// Create a config from a value that may hold struct instances and enum members.
    pub fn from_input(spec: &TypeSpec, input: &Input) -> Result<Self> {
        let mut config = Config {
            nodes: Vec::new(),
            root: NodeId(0),
            cache: Mutex::default(),
        };
        config.root = config.wrap_input(spec, input)?;
        if !config.is_container(config.root) {
            return Err(err(
                ErrorKind::Validation,
                format!(
                    "A config must be a dict or a list, got {}",
                    py_repr(&input.to_value())
                ),
            ));
        }
        Ok(config)
    }

    /// Create a detached node of type `spec` holding `input`.
    pub(crate) fn wrap_input(&mut self, spec: &TypeSpec, input: &Input) -> Result<NodeId> {
        if let Input::Config(cfg) = input {
            if spec.ty == Type::Any {
                return Ok(self.graft(cfg, cfg.root()));
            }
        }
        let id = self.alloc(spec.clone());
        self.assign_input(id, input)?;
        Ok(id)
    }

    /// Replace the content of a node, validating `input` against the node's type.
    pub(crate) fn assign_input(&mut self, id: NodeId, input: &Input) -> Result<()> {
        let spec = self.node(id).spec.clone();
        let mismatch = |input: &Input| {
            if spec.ty == Type::Int {
                return err(
                    ErrorKind::Validation,
                    format!(
                        "Value '{}' could not be converted to Integer",
                        py_repr(&input.to_value())
                    ),
                );
            }
            err(
                ErrorKind::Validation,
                format!(
                    "Value {} cannot be assigned to a field of type {}",
                    py_repr(&input.to_value()),
                    spec.ty
                ),
            )
        };
        let (content, object) = match input {
            Input::Value(value) => return self.assign(id, value),
            Input::Config(cfg) => return self.assign_input(id, &cfg.to_input(cfg.root())),
            Input::Enum(reference, name) => {
                let value = match &spec.ty {
                    Type::Any => ConfigValue::String(name.clone()),
                    Type::Enum(expected) if expected == reference => {
                        ConfigValue::String(name.clone())
                    }
                    // A string node holds the text of the member, as `str(member)` gives it.
                    Type::Str => {
                        let text = format!("{}.{name}", reference.name());
                        return self.assign(id, &ConfigValue::String(text));
                    }
                    _ => return Err(mismatch(input)),
                };
                (Content::Value(value), Some(ObjectType::Enum(*reference)))
            }
            Input::List(items) | Input::Tuple(items) => {
                let tuple = match &spec.ty {
                    Type::Any => matches!(input, Input::Tuple(_)),
                    Type::List(_) => false,
                    Type::Tuple(fields) if fields.len() == items.len() => true,
                    Type::VariadicTuple(_) => true,
                    _ => return Err(mismatch(input)),
                };
                let mut list = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let element = match &spec.ty {
                        Type::Tuple(fields) => &fields[index],
                        Type::List(element) | Type::VariadicTuple(element) => element.as_ref(),
                        _ => &TypeSpec::any(),
                    };
                    let child = self.wrap_input(element, item)?;
                    if tuple && self.is_missing(child) {
                        return Err(err(
                            ErrorKind::Validation,
                            "TupleConfig elements cannot be missing",
                        ));
                    }
                    list.push(child);
                }
                (Content::List(list), tuple.then_some(ObjectType::Tuple))
            }
            Input::Dict(items) => {
                let element = match &spec.ty {
                    Type::Any => TypeSpec::any(),
                    Type::Dict(element) => (**element).clone(),
                    Type::Union(members) => {
                        let mut candidates = members.iter().filter_map(|member| match member.ty {
                            Type::Struct(reference) => Some(reference),
                            _ => None,
                        });
                        let reference = match self.object_type(id) {
                            Some(ObjectType::Struct(active)) => active,
                            _ => {
                                let first = candidates.next().ok_or_else(|| mismatch(input))?;
                                if candidates.next().is_some() {
                                    return Err(err(
                                        ErrorKind::Validation,
                                        format!("Ambiguous assignment to {}", spec.ty),
                                    ));
                                }
                                first
                            }
                        };
                        self.assign_input(id, &reference.materialize()?)?;
                        let patch = Self::from_input(&TypeSpec::any(), input)?;
                        return self.merge_nodes(
                            id,
                            &patch,
                            patch.root(),
                            super::merge::ListMergeMode::Replace,
                        );
                    }
                    Type::Struct(reference) => {
                        return Err(err(
                            ErrorKind::Validation,
                            format!(
                                "Invalid type assigned: dict is not a subclass of {}. value: {}",
                                reference.name(),
                                py_repr(&input.to_value())
                            ),
                        ));
                    }
                    _ => return Err(mismatch(input)),
                };
                let mut map = IndexMap::new();
                for (key, item) in items {
                    let child = self.wrap_input(&element, item)?;
                    if !matches!(key, ConfigValue::String(_)) {
                        self.nodes[child.0].typed_key = Some(key.clone());
                    }
                    let name = match key {
                        ConfigValue::String(name) => name.clone(),
                        typed => typed.to_string(),
                    };
                    map.insert(name, child);
                }
                (Content::Dict(map), None)
            }
            Input::Struct(reference, values) => {
                match &spec.ty {
                    Type::Any => {}
                    Type::Struct(expected) if reference.is_subclass_of(*expected) => {}
                    Type::Union(members) if members.iter().any(|member| matches!(
                        member.ty, Type::Struct(expected) if reference.is_subclass_of(expected)
                    )) => {}
                    Type::Struct(expected) => {
                        return Err(err(
                            ErrorKind::Validation,
                            format!(
                                "Invalid type assigned: {} is not a subclass of {}. value: {}",
                                reference.name(),
                                expected.name(),
                                py_repr(&input.to_value())
                            ),
                        ));
                    }
                    other => {
                        return Err(err(
                            ErrorKind::Validation,
                            format!("Cannot assign {} to {other}", reference.name()),
                        ));
                    }
                }
                let Some(def) = reference.get() else {
                    return Err(err(
                        ErrorKind::Validation,
                        "A struct was used before it was defined",
                    ));
                };
                let mut map = IndexMap::new();
                for (name, field) in &def.fields {
                    let child = match values.iter().find(|(given, _)| given == name) {
                        Some((_, value)) => self.wrap_input(field, value)?,
                        None => self.wrap(field, &ConfigValue::Missing)?,
                    };
                    map.insert(name.clone(), child);
                }
                // Keys added to an instance that are not fields of its struct.
                for (name, value) in values {
                    if !def.fields.contains_key(name) {
                        let child = self.wrap_input(&TypeSpec::any(), value)?;
                        map.insert(name.clone(), child);
                    }
                }
                if def.frozen {
                    self.nodes[id.0].flags.set("readonly", Some(true));
                }
                (Content::Dict(map), Some(ObjectType::Struct(*reference)))
            }
        };
        self.replace_content(id, content, object);
        Ok(())
    }

    /// What the node holds when it is a struct instance or an enum member.
    pub fn object_type(&self, id: NodeId) -> Option<ObjectType> {
        self.node(id).object
    }

    /// Change what a dict node is an instance of, without changing its items.
    pub fn set_object_type(&mut self, id: NodeId, object: Option<ObjectType>) {
        self.nodes[id.0].object = object;
    }

    /// The declared type of a node.
    pub fn spec(&self, id: NodeId) -> &TypeSpec {
        &self.node(id).spec
    }

    /// The struct a dict node is an instance of.
    fn struct_of(&self, id: NodeId) -> Option<StructRef> {
        match self.node(id).object {
            Some(ObjectType::Struct(reference)) => Some(reference),
            _ => None,
        }
    }

    /// A copy of a node and everything below it, with interpolations as written,
    /// that keeps struct instances and enum members.
    pub fn to_input(&self, id: NodeId) -> Input {
        let node = self.node(id);
        match (&node.content, node.object) {
            (Content::Dict(map), Some(ObjectType::Struct(reference))) => Input::Struct(
                reference,
                map.iter()
                    .map(|(key, child)| (key.clone(), self.to_input(*child)))
                    .collect(),
            ),
            (Content::Dict(map), _) => Input::Dict(
                map.iter()
                    .map(|(key, child)| {
                        let key = self
                            .node(*child)
                            .typed_key
                            .clone()
                            .unwrap_or_else(|| ConfigValue::String(key.clone()));
                        (key, self.to_input(*child))
                    })
                    .collect(),
            ),
            (Content::List(items), object) => {
                let items = items.iter().map(|child| self.to_input(*child)).collect();
                if object == Some(ObjectType::Tuple) {
                    Input::Tuple(items)
                } else {
                    Input::List(items)
                }
            }
            (Content::Value(ConfigValue::String(name)), Some(ObjectType::Enum(reference))) => {
                Input::Enum(reference, name.clone())
            }
            (Content::Value(value), _) => Input::Value(value.clone()),
            (Content::None, _) => Input::Value(ConfigValue::Null),
            (Content::Missing, _) => Input::Value(ConfigValue::Missing),
            (Content::Interpolation(text), _) => {
                Input::Value(ConfigValue::Interpolation(text.clone()))
            }
        }
    }

    /// Wrap the items of a dict or a list into detached nodes of type `element`.
    fn children_of(&mut self, element: &TypeSpec, value: &ConfigValue) -> Result<Content> {
        match value {
            ConfigValue::Dict(dict) => {
                let mut map = IndexMap::new();
                for (key, item) in dict.iter() {
                    let child = self.wrap(element, item)?;
                    self.nodes[child.0].typed_key = dict.typed_key(key).cloned();
                    map.insert(key.to_string(), child);
                }
                Ok(Content::Dict(map))
            }
            ConfigValue::List(items) => {
                let mut list = Vec::with_capacity(items.len());
                for item in items {
                    list.push(self.wrap(element, item)?);
                }
                Ok(Content::List(list))
            }
            _ => unreachable!("children_of is only called with a dict or a list"),
        }
    }

    fn detach_children(&mut self, id: NodeId) {
        for child in children(&self.nodes[id.0].content) {
            self.nodes[child.0].parent = None;
        }
    }

    /// Whether the node is a dict or a list, including one that is `None`, missing
    /// or an interpolation.
    pub fn is_container(&self, id: NodeId) -> bool {
        self.is_dict(id) || self.is_list(id)
    }

    pub fn is_dict(&self, id: NodeId) -> bool {
        let node = self.node(id);
        matches!(node.content, Content::Dict(_))
            || matches!(node.spec.ty, Type::Dict(_) | Type::Struct(_))
    }

    pub fn is_list(&self, id: NodeId) -> bool {
        let node = self.node(id);
        matches!(node.content, Content::List(_))
            || matches!(
                node.spec.ty,
                Type::List(_) | Type::Tuple(_) | Type::VariadicTuple(_)
            )
    }

    pub fn is_tuple(&self, id: NodeId) -> bool {
        self.object_type(id) == Some(ObjectType::Tuple)
            || matches!(self.spec(id).ty, Type::Tuple(_) | Type::VariadicTuple(_))
    }

    pub fn is_none(&self, id: NodeId) -> bool {
        matches!(self.node(id).content, Content::None)
    }

    pub fn is_missing(&self, id: NodeId) -> bool {
        matches!(self.node(id).content, Content::Missing)
    }

    pub fn is_interpolation(&self, id: NodeId) -> bool {
        matches!(self.node(id).content, Content::Interpolation(_))
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).parent
    }

    /// The type that the items of a container must have.
    pub(crate) fn element_spec(&self, id: NodeId) -> TypeSpec {
        match &self.node(id).spec.ty {
            Type::Dict(element) | Type::List(element) | Type::VariadicTuple(element) => {
                (**element).clone()
            }
            _ => TypeSpec::any(),
        }
    }

    /// Number of items of a container, 0 for any other node.
    pub fn len(&self, id: NodeId) -> usize {
        match &self.node(id).content {
            Content::Dict(map) => map.len(),
            Content::List(items) => items.len(),
            _ => 0,
        }
    }

    /// The keys of a dict, or the indices of a list, as strings.
    pub fn keys(&self, id: NodeId) -> Vec<String> {
        match &self.node(id).content {
            Content::Dict(map) => map.keys().cloned().collect(),
            Content::List(items) => (0..items.len()).map(|i| i.to_string()).collect(),
            _ => Vec::new(),
        }
    }

    /// The original key of a dict entry whose key is not a string.
    pub fn typed_key(&self, id: NodeId) -> Option<&ConfigValue> {
        self.node(id).typed_key.as_ref()
    }

    pub fn key_type(&self, id: NodeId) -> Option<&ConfigValue> {
        self.node(id).key_type.as_deref()
    }

    pub fn set_key_type(&mut self, id: NodeId, key_type: ConfigValue) {
        self.nodes[id.0].key_type = Some(Box::new(key_type));
    }

    /// The item stored under a dict key or a list index, without resolving it.
    pub fn child(&self, id: NodeId, key: &str) -> Option<NodeId> {
        match &self.node(id).content {
            Content::Dict(map) => map.get(key).copied(),
            Content::List(items) => items.get(key.parse::<usize>().ok()?).copied(),
            _ => None,
        }
    }

    /// The path of a node from the root, such as `a.b[0].c`.
    pub fn full_key(&self, id: NodeId) -> String {
        self.checked_full_key(id).unwrap_or_default()
    }

    /// An explicitly set parent can point back to a descendant.
    pub fn checked_full_key(&self, id: NodeId) -> Option<String> {
        let mut segments = Vec::new();
        let mut current = id;
        let mut remaining = self.nodes.len();
        while let Some(parent) = self.node(current).parent {
            remaining = remaining.checked_sub(1)?;
            let is_index = matches!(self.node(parent).content, Content::List(_));
            match self.key_of(current) {
                Some(ConfigValue::String(key)) => segments.push((key, is_index)),
                Some(key) => segments.push((key.to_string(), is_index)),
                None => {}
            }
            current = parent;
        }
        let mut out = String::new();
        for (segment, is_index) in segments.iter().rev() {
            if *is_index {
                out.push_str(&format!("[{segment}]"));
            } else {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(segment);
            }
        }
        Some(out)
    }

    /// The value of a flag on this node or, when unset, on its closest ancestor. The
    /// search stops at a flags root.
    pub fn get_flag(&self, id: NodeId, name: &str) -> Option<bool> {
        for node in self.ancestors(id) {
            if let Some(value) = self.node(node).flags.get(name) {
                return Some(value);
            }
            if self.node(node).flags_root {
                return None;
            }
        }
        None
    }

    pub(crate) fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(Some(id), |node| self.parent(*node)).take(self.nodes.len())
    }

    /// Whether the node ignores the flags of its ancestors.
    pub fn is_flags_root(&self, id: NodeId) -> bool {
        self.node(id).flags_root
    }

    pub fn set_flags_root(&mut self, id: NodeId, flags_root: bool) {
        self.nodes[id.0].flags_root = flags_root;
    }

    /// The value of a flag set on this node itself.
    pub fn node_flag(&self, id: NodeId, name: &str) -> Option<bool> {
        self.node(id).flags.get(name)
    }

    pub fn set_flag(&mut self, id: NodeId, name: &str, value: Option<bool>) {
        self.nodes[id.0].flags.set(name, value);
    }

    /// Run `f` with a flag overridden on a node.
    pub(crate) fn with_flag<T>(
        &mut self,
        id: NodeId,
        name: &str,
        value: Option<bool>,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = self.node_flag(id, name);
        self.set_flag(id, name, value);
        let out = f(self);
        self.set_flag(id, name, previous);
        out
    }

    pub(crate) fn check_writable(&self, id: NodeId) -> Result<()> {
        if self.get_flag(id, "readonly") == Some(true) {
            let mut error = err(
                ErrorKind::Readonly,
                "Cannot change read-only config container",
            );
            error.full_key = Some(self.full_key(id));
            return Err(error);
        }
        Ok(())
    }

    /// Check that a key that is not in the container may be added to it.
    pub(crate) fn check_new_key(&self, id: NodeId, key: &str) -> Result<()> {
        match &self.node(id).content {
            // A struct instance accepts only its fields, unless its own struct flag is off.
            Content::Dict(_) if self.node_flag(id, "struct") == Some(false) => Ok(()),
            Content::Dict(_) if self.struct_of(id).is_some() => Err(err(
                ErrorKind::ConfigKey,
                format!(
                    "Key '{key}' not in '{}'",
                    self.struct_of(id).map(StructRef::name).unwrap_or_default()
                ),
            )),
            Content::Dict(_) if self.get_flag(id, "struct") == Some(true) => Err(err(
                ErrorKind::ConfigKey,
                format!("Key '{key}' is not in struct"),
            )),
            Content::Dict(_) => Ok(()),
            Content::List(_) => Err(err(
                ErrorKind::ConfigIndex,
                format!("ListConfig index out of range: {key}"),
            )),
            _ => Err(err(
                ErrorKind::ConfigType,
                format!(
                    "Cannot set '{key}': '{}' is not a dict or a list",
                    self.full_key(id)
                ),
            )),
        }
    }

    /// Put a detached node in a container, replacing the item at `key` if any.
    pub(crate) fn attach(&mut self, parent: NodeId, key: &str, child: NodeId) {
        let previous = match &mut self.nodes[parent.0].content {
            Content::Dict(map) => map.insert(key.to_string(), child),
            Content::List(items) => key
                .parse::<usize>()
                .ok()
                .and_then(|index| items.get_mut(index))
                .map(|slot| std::mem::replace(slot, child)),
            _ => None,
        };
        if let Some(previous) = previous {
            self.nodes[previous.0].parent = None;
            if self.nodes[child.0].typed_key.is_none() {
                self.nodes[child.0].typed_key = self.nodes[previous.0].typed_key.clone();
            }
        }
        self.nodes[child.0].parent = Some(parent);
    }

    fn check_item_mutation(&self, id: NodeId) -> Result<()> {
        if self.is_tuple(id) {
            return Err(err(ErrorKind::ConfigType, "TupleConfig is immutable"));
        }
        self.check_writable(id)
    }

    /// Assign a value to a dict key or a list index.
    ///
    /// A typed item keeps its type and validates the value. An untyped item is
    /// replaced by a node of the container's element type.
    /// Assign a value that may hold struct instances and enum members, as [`Config::set`]
    /// does for plain values.
    pub fn set_input(&mut self, id: NodeId, key: &str, input: &Input) -> Result<()> {
        if let Input::Value(value) = input {
            return self.set(id, key, value);
        }
        self.check_item_mutation(id)?;
        let Some(target) = self.child(id, key) else {
            self.check_new_key(id, key)?;
            let child = self.wrap_input(&self.element_spec(id), input)?;
            self.attach(id, key, child);
            return Ok(());
        };
        if matches!(self.spec(target).ty, Type::Union(_)) {
            // A mapping selects the active member. Build a fresh node so a
            // failed assignment cannot change the original member or its views.
            let child = self.alloc(self.spec(target).clone());
            self.set_object_type(child, self.object_type(target));
            self.assign_input(child, input)?;
            self.attach(id, key, child);
            return Ok(());
        }
        let typed = self.node(target).spec.ty != Type::Any;
        let scalar_to_scalar = !matches!(
            self.node(target).content,
            Content::Dict(_) | Content::List(_)
        ) && matches!(input, Input::Enum(..));
        if typed || scalar_to_scalar {
            self.assign_input(target, input)
        } else {
            let child = self.wrap_input(&self.element_spec(id), input)?;
            self.attach(id, key, child);
            Ok(())
        }
    }

    pub fn set(&mut self, id: NodeId, key: &str, value: &ConfigValue) -> Result<()> {
        self.check_item_mutation(id)?;
        let Some(target) = self.child(id, key) else {
            self.check_new_key(id, key)?;
            let child = self.wrap(&self.element_spec(id), value)?;
            self.attach(id, key, child);
            return Ok(());
        };
        if matches!(self.spec(target).ty, Type::Union(_)) {
            let child = self.wrap(&self.spec(target).clone(), value)?;
            self.attach(id, key, child);
            return Ok(());
        }
        let typed = self.node(target).spec.ty != Type::Any;
        let scalar_to_scalar = !matches!(
            self.node(target).content,
            Content::Dict(_) | Content::List(_)
        ) && !matches!(value, ConfigValue::Dict(_) | ConfigValue::List(_));
        if typed || scalar_to_scalar {
            self.assign(target, value)
        } else {
            let child = self.wrap(&self.element_spec(id), value)?;
            self.attach(id, key, child);
            Ok(())
        }
    }

    /// Assign a value to a dict key under a key that is not a string.
    pub fn set_typed_key(
        &mut self,
        id: NodeId,
        key: ConfigValue,
        value: &ConfigValue,
    ) -> Result<()> {
        self.set_typed_key_input(id, key, &Input::Value(value.clone()))
    }

    /// Assign a value that may hold struct instances and enum members under a key
    /// that is not a string.
    pub fn set_typed_key_input(
        &mut self,
        id: NodeId,
        key: ConfigValue,
        value: &Input,
    ) -> Result<()> {
        let name = key.to_string();
        self.set_input(id, &name, value)?;
        if let Some(child) = self.child(id, &name) {
            self.nodes[child.0].typed_key = Some(key);
        }
        Ok(())
    }

    /// Insert a value in a list before `index`, or at the end if `index` is past it.
    pub fn insert(&mut self, id: NodeId, index: usize, value: &ConfigValue) -> Result<()> {
        self.check_item_mutation(id)?;
        if !matches!(self.node(id).content, Content::List(_)) {
            return Err(err(
                ErrorKind::ConfigType,
                format!("Cannot insert: '{}' is not a list", self.full_key(id)),
            ));
        }
        let child = self.wrap(&self.element_spec(id), value)?;
        self.nodes[child.0].parent = Some(id);
        if let Content::List(items) = &mut self.nodes[id.0].content {
            items.insert(index.min(items.len()), child);
        }
        Ok(())
    }

    /// Insert a value that may hold struct instances and enum members in a list.
    pub fn insert_input(&mut self, id: NodeId, index: usize, input: &Input) -> Result<()> {
        if let Input::Value(value) = input {
            return self.insert(id, index, value);
        }
        self.check_item_mutation(id)?;
        if !matches!(self.node(id).content, Content::List(_)) {
            return Err(err(
                ErrorKind::ConfigType,
                format!("Cannot insert: '{}' is not a list", self.full_key(id)),
            ));
        }
        let child = self.wrap_input(&self.element_spec(id), input)?;
        self.nodes[child.0].parent = Some(id);
        if let Content::List(items) = &mut self.nodes[id.0].content {
            items.insert(index.min(items.len()), child);
        }
        Ok(())
    }

    pub fn append(&mut self, id: NodeId, value: &ConfigValue) -> Result<()> {
        self.insert(id, self.len(id), value)
    }

    /// Remove a dict key or a list index.
    pub fn delete(&mut self, id: NodeId, key: &str) -> Result<()> {
        self.check_item_mutation(id)?;
        let struct_mode = self.get_flag(id, "struct") == Some(true);
        let node_struct = self.node_flag(id, "struct");
        let object = self.node(id).object;
        let removed = match &mut self.nodes[id.0].content {
            Content::Dict(_) if struct_mode => {
                return Err(err(
                    ErrorKind::ConfigType,
                    "DictConfig in struct mode does not support deletion",
                ));
            }
            Content::Dict(_)
                if matches!(object, Some(ObjectType::Struct(_))) && node_struct != Some(false) =>
            {
                let name = match object {
                    Some(ObjectType::Struct(reference)) => reference.name(),
                    _ => String::new(),
                };
                return Err(err(
                    ErrorKind::ConfigType,
                    format!("{name} (DictConfig) does not support deletion"),
                ));
            }
            Content::Dict(map) => map
                .shift_remove(key)
                .ok_or_else(|| err(ErrorKind::ConfigKey, format!("Key not found: '{key}'")))?,
            Content::List(items) => match key.parse::<usize>() {
                Ok(index) if index < items.len() => items.remove(index),
                _ => {
                    return Err(err(
                        ErrorKind::ConfigIndex,
                        format!("ListConfig index out of range: {key}"),
                    ));
                }
            },
            _ => {
                return Err(err(
                    ErrorKind::ConfigType,
                    format!("Cannot delete '{key}' from a node that is not a dict or a list"),
                ));
            }
        };
        self.nodes[removed.0].parent = None;
        Ok(())
    }

    /// Read a dict key or a list index, resolving interpolations.
    pub fn get(&self, id: NodeId, key: &str) -> Result<Resolved> {
        let child = self.child(id, key).ok_or_else(|| {
            let mut full_key = self.full_key(id);
            if self.is_list(id) {
                return err(
                    ErrorKind::ConfigIndex,
                    format!("ListConfig index out of range: {full_key}[{key}]"),
                );
            }
            if !full_key.is_empty() {
                full_key.push('.');
            }
            err(ErrorKind::ConfigKey, format!("Missing key {full_key}{key}"))
        })?;
        self.deref(child)
    }

    /// Resolve a node, failing if it is missing.
    pub fn deref(&self, id: NodeId) -> Result<Resolved> {
        if self.is_missing(id) {
            return Err(err(
                ErrorKind::MissingMandatoryValue,
                format!("Missing mandatory value: {}", self.full_key(id)),
            ));
        }
        self.resolve_tracked(id, &mut Default::default())
    }

    /// Convert a node and everything below it to plain values.
    ///
    /// With `resolve` unset, interpolations are returned as written.
    pub fn to_container(
        &self,
        id: NodeId,
        resolve: bool,
        throw_on_missing: bool,
    ) -> Result<ConfigValue> {
        Ok(match &self.node(id).content {
            Content::None => ConfigValue::Null,
            Content::Value(value) => value.clone(),
            Content::Missing if throw_on_missing => {
                return Err(err(
                    ErrorKind::MissingMandatoryValue,
                    format!("Missing mandatory value: {}", self.full_key(id)),
                ));
            }
            Content::Missing => ConfigValue::Missing,
            Content::Interpolation(text) if !resolve => ConfigValue::Interpolation(text.clone()),
            Content::Interpolation(_) => match self.deref(id)? {
                Resolved::Node(target) => self.to_container(target, resolve, throw_on_missing)?,
                Resolved::Value(value) => value,
            },
            Content::Dict(map) => {
                let mut dict = ConfigDict::new();
                for (key, child) in map {
                    let value = self.to_container(*child, resolve, throw_on_missing)?;
                    match &self.node(*child).typed_key {
                        Some(typed) => dict.insert_typed(typed.clone(), value),
                        None => dict.insert(key.clone(), value),
                    }
                }
                ConfigValue::Dict(dict)
            }
            Content::List(items) => ConfigValue::List(
                items
                    .iter()
                    .map(|child| self.to_container(*child, resolve, throw_on_missing))
                    .collect::<Result<_>>()?,
            ),
        })
    }

    /// The plain, fully resolved value of a read.
    pub fn plain(&self, resolved: &Resolved) -> Result<ConfigValue> {
        match resolved {
            Resolved::Node(id) => self.to_container(*id, true, false),
            Resolved::Value(value) => Ok(value.clone()),
        }
    }

    /// Dump a node as YAML, formatted as `OmegaConf.to_yaml` formats it.
    pub fn to_yaml(&self, id: NodeId, resolve: bool, sort_keys: bool) -> Result<String> {
        let value = self.to_container(id, resolve, false)?;
        Ok(yaml::dump(&value, sort_keys))
    }
}

fn children(content: &Content) -> Vec<NodeId> {
    match content {
        Content::Dict(map) => map.values().copied().collect(),
        Content::List(items) => items.clone(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(yaml: &str) -> Config {
        Config::from_yaml(yaml).unwrap()
    }

    fn value(cfg: &Config, key: &str) -> ConfigValue {
        cfg.plain(&cfg.get(cfg.root(), key).unwrap()).unwrap()
    }

    #[test]
    fn test_create_and_read() {
        let cfg = config("a: 1\nb: {c: [x, 2.5, true, null]}");
        assert_eq!(cfg.keys(cfg.root()), ["a", "b"]);
        assert_eq!(value(&cfg, "a"), ConfigValue::Int(1));
        let b = cfg.child(cfg.root(), "b").unwrap();
        let c = cfg.child(b, "c").unwrap();
        assert!(cfg.is_dict(b) && cfg.is_list(c));
        assert_eq!(cfg.len(c), 4);
        assert_eq!(cfg.full_key(cfg.child(c, "1").unwrap()), "b.c[1]");
        assert!(cfg.is_none(cfg.child(c, "3").unwrap()));
    }

    #[test]
    fn test_root_must_be_container() {
        assert!(Config::new(ConfigValue::Int(1)).is_err());
        assert_eq!(config("").len(NodeId(0)), 0);
    }

    #[test]
    fn test_key_order_is_preserved() {
        let cfg = config("z: 1\na: 2\nm: 3");
        assert_eq!(cfg.keys(cfg.root()), ["z", "a", "m"]);
    }

    #[test]
    fn test_missing() {
        let cfg = config("a: ???");
        let a = cfg.child(cfg.root(), "a").unwrap();
        assert!(cfg.is_missing(a));
        let error = cfg.get(cfg.root(), "a").unwrap_err();
        assert_eq!(error.kind, ErrorKind::MissingMandatoryValue);
        assert_eq!(error.message, "Missing mandatory value: a");
        assert_eq!(
            cfg.to_container(cfg.root(), true, true).unwrap_err().kind,
            ErrorKind::MissingMandatoryValue
        );
    }

    #[test]
    fn test_get_absent_key() {
        let cfg = config("a: {b: 1}\nl: [1]");
        let a = cfg.child(cfg.root(), "a").unwrap();
        let error = cfg.get(a, "x").unwrap_err();
        assert_eq!(error.kind, ErrorKind::ConfigKey);
        assert_eq!(error.message, "Missing key a.x");
        let l = cfg.child(cfg.root(), "l").unwrap();
        assert_eq!(cfg.get(l, "3").unwrap_err().kind, ErrorKind::ConfigIndex);
    }

    #[test]
    fn test_set_replaces_untyped_items() {
        let mut cfg = config("a: 1");
        let root = cfg.root();
        cfg.set(root, "a", &ConfigValue::String("x".into()))
            .unwrap();
        assert_eq!(value(&cfg, "a"), ConfigValue::String("x".into()));
        let mut dict = ConfigDict::new();
        dict.insert("b".into(), ConfigValue::Int(2));
        cfg.set(root, "a", &ConfigValue::Dict(dict)).unwrap();
        let a = cfg.child(root, "a").unwrap();
        assert_eq!(cfg.full_key(cfg.child(a, "b").unwrap()), "a.b");
        cfg.set(root, "a", &ConfigValue::Null).unwrap();
        assert_eq!(value(&cfg, "a"), ConfigValue::Null);
    }

    #[test]
    fn test_readonly() {
        let mut cfg = config("a: {b: 1}");
        let root = cfg.root();
        let a = cfg.child(root, "a").unwrap();
        cfg.set_flag(root, "readonly", Some(true));
        assert_eq!(cfg.get_flag(a, "readonly"), Some(true));
        assert_eq!(cfg.node_flag(a, "readonly"), None);
        let error = cfg.set(a, "b", &ConfigValue::Int(2)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Readonly);
        assert_eq!(cfg.delete(a, "b").unwrap_err().kind, ErrorKind::Readonly);
        cfg.set_flag(a, "readonly", Some(false));
        cfg.set(a, "b", &ConfigValue::Int(2)).unwrap();
    }

    #[test]
    fn test_struct() {
        let mut cfg = config("a: 1");
        let root = cfg.root();
        cfg.set_flag(root, "struct", Some(true));
        cfg.set(root, "a", &ConfigValue::Int(2)).unwrap();
        let error = cfg.set(root, "b", &ConfigValue::Int(2)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::ConfigKey);
        assert_eq!(
            cfg.delete(root, "a").unwrap_err().kind,
            ErrorKind::ConfigType
        );
    }

    #[test]
    fn test_list_operations() {
        let mut cfg = config("[1, 2]");
        let root = cfg.root();
        cfg.append(root, &ConfigValue::Int(3)).unwrap();
        cfg.insert(root, 0, &ConfigValue::Int(0)).unwrap();
        cfg.delete(root, "1").unwrap();
        cfg.set(root, "0", &ConfigValue::String("a".into()))
            .unwrap();
        assert_eq!(
            cfg.to_container(root, false, false).unwrap(),
            ConfigValue::List(vec!["a".into(), 2.into(), 3.into()])
        );
        assert_eq!(
            cfg.set(root, "3", &ConfigValue::Int(1)).unwrap_err().kind,
            ErrorKind::ConfigIndex
        );
    }

    #[test]
    fn test_typed_dict_converts_and_validates() {
        let spec = TypeSpec::optional(Type::Dict(Box::new(TypeSpec::required(Type::Int))));
        let mut dict = ConfigDict::new();
        dict.insert("a".into(), ConfigValue::String("10".into()));
        let mut cfg = Config::typed(&spec, ConfigValue::Dict(dict)).unwrap();
        let root = cfg.root();
        assert_eq!(value(&cfg, "a"), ConfigValue::Int(10));
        cfg.set(root, "b", &ConfigValue::String(" 1_000 ".into()))
            .unwrap();
        assert_eq!(value(&cfg, "b"), ConfigValue::Int(1000));
        for bad in [
            ConfigValue::String("x".into()),
            ConfigValue::Float(1.5),
            ConfigValue::Bool(true),
            ConfigValue::Null,
            ConfigValue::List(vec![]),
        ] {
            let error = cfg.set(root, "a", &bad).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Validation, "{bad:?}");
        }
        assert_eq!(value(&cfg, "a"), ConfigValue::Int(10));
    }

    #[test]
    fn test_convert() {
        let s = |text: &str| ConfigValue::String(text.into());
        assert_eq!(
            convert(&Type::Bool, &s("On")).unwrap(),
            ConfigValue::Bool(true)
        );
        assert_eq!(
            convert(&Type::Bool, &s("0")).unwrap(),
            ConfigValue::Bool(false)
        );
        assert_eq!(
            convert(&Type::Bool, &2.into()).unwrap(),
            ConfigValue::Bool(true)
        );
        assert!(convert(&Type::Bool, &s("maybe")).is_err());
        assert_eq!(
            convert(&Type::Float, &1.into()).unwrap(),
            ConfigValue::Float(1.0)
        );
        assert_eq!(
            convert(&Type::Float, &s("1e3")).unwrap(),
            ConfigValue::Float(1000.0)
        );
        assert_eq!(convert(&Type::Str, &1.5.into()).unwrap(), s("1.5"));
        assert_eq!(convert(&Type::Str, &true.into()).unwrap(), s("True"));
        assert!(convert(&Type::Int, &1.0.into()).is_err());
        assert!(convert(&Type::Path, &1.into()).is_err());
    }

    #[test]
    fn test_non_string_keys_round_trip() {
        let cfg = config("1: a\ntrue: b\nc: d");
        let out = cfg.to_container(cfg.root(), false, false).unwrap();
        let ConfigValue::Dict(dict) = out else {
            panic!()
        };
        assert_eq!(dict.typed_key("1"), Some(&ConfigValue::Int(1)));
        assert_eq!(dict.typed_key("true"), Some(&ConfigValue::Bool(true)));
        assert_eq!(dict.typed_key("c"), None);
    }

    #[test]
    fn test_to_yaml() {
        let cfg = config("b: {y: 1, x: '2'}\na:\n- 1\n- ???\n- ${b.y}");
        assert_eq!(
            cfg.to_yaml(cfg.root(), false, false).unwrap(),
            "b:\n  'y': 1\n  x: '2'\na:\n- 1\n- ???\n- ${b.y}\n"
        );
        assert_eq!(
            cfg.to_yaml(cfg.root(), true, true).unwrap(),
            "a:\n- 1\n- ???\n- 1\nb:\n  x: '2'\n  'y': 1\n"
        );
    }
}
