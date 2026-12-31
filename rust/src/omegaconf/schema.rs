// Copyright (c) Lerna Contributors. All Rights Reserved
//! Structured config schemas: classes with typed fields, and enums.
//!
//! A schema is registered once and referred to by a [`StructRef`] or an [`EnumRef`].
//! A struct may name itself, or a struct defined later, in the type of a field:
//! reserve its reference with [`reserve_struct`] and define it with [`define_struct`].

use std::sync::{Arc, RwLock};

use indexmap::IndexMap;

use super::config::TypeSpec;
use crate::config::{ConfigDict, ConfigValue};

/// A reference to a registered [`StructDef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StructRef(usize);

/// A reference to a registered [`EnumDef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EnumRef(usize);

/// An enum: its members by name, in declaration order, with their values.
#[derive(Debug, Clone)]
pub struct EnumDef {
    pub name: String,
    pub members: Vec<(String, ConfigValue)>,
}

/// A class with typed fields, such as a Python dataclass.
#[derive(Debug, Clone)]
pub struct StructDef {
    pub name: String,
    /// Every class this one derives from, directly or not.
    pub bases: Vec<StructRef>,
    pub fields: IndexMap<String, TypeSpec>,
    /// The values of a new instance. A field without one is missing.
    pub defaults: Vec<(String, Input)>,
    /// Instances are read-only.
    pub frozen: bool,
}

/// What a node holds when it is an instance of a struct or a member of an enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectType {
    Struct(StructRef),
    Enum(EnumRef),
    Tuple,
}

/// A value to put in a config that may hold struct instances and enum members,
/// which a plain [`ConfigValue`] cannot express.
#[derive(Debug, Clone)]
pub enum Input {
    Value(ConfigValue),
    /// A nested config retains its schema, flags and typed keys in untyped fields.
    Config(Box<super::Config>),
    /// An enum member, by name.
    Enum(EnumRef, String),
    List(Vec<Input>),
    Tuple(Vec<Input>),
    /// A dict. A key is a string, a boolean, an integer or a float.
    Dict(Vec<(ConfigValue, Input)>),
    /// An instance of a struct and the values of its fields.
    Struct(StructRef, Vec<(String, Input)>),
}

impl From<ConfigValue> for Input {
    fn from(value: ConfigValue) -> Self {
        Input::Value(value)
    }
}

impl Input {
    /// The plain value: an enum member is its name and a struct instance is a dict.
    pub fn to_value(&self) -> ConfigValue {
        match self {
            Input::Value(value) => value.clone(),
            Input::Config(cfg) => cfg.to_input(cfg.root()).to_value(),
            Input::Enum(_, name) => ConfigValue::String(name.clone()),
            Input::List(items) | Input::Tuple(items) => {
                ConfigValue::List(items.iter().map(Input::to_value).collect())
            }
            Input::Dict(items) => {
                let mut dict = ConfigDict::new();
                for (key, item) in items {
                    match key {
                        ConfigValue::String(name) => dict.insert(name.clone(), item.to_value()),
                        typed => dict.insert_typed(typed.clone(), item.to_value()),
                    }
                }
                ConfigValue::Dict(dict)
            }
            Input::Struct(_, fields) => {
                let mut dict = ConfigDict::new();
                for (name, item) in fields {
                    dict.insert(name.clone(), item.to_value());
                }
                ConfigValue::Dict(dict)
            }
        }
    }
}

type Factory = Arc<dyn Fn() -> super::errors::Result<Input> + Send + Sync>;

#[derive(Default)]
struct Registration {
    identity: Option<StructRef>,
    definition: Option<Arc<StructDef>>,
    factory: Option<Factory>,
}

static STRUCTS: RwLock<Vec<Registration>> = RwLock::new(Vec::new());
static ENUMS: RwLock<Vec<Arc<EnumDef>>> = RwLock::new(Vec::new());

/// Reserve a reference for a struct that is defined later with [`define_struct`].
pub fn reserve_struct() -> StructRef {
    let mut structs = STRUCTS.write().unwrap();
    structs.push(Registration::default());
    StructRef(structs.len() - 1)
}

/// Define a struct whose reference was reserved.
pub fn define_struct(reference: StructRef, def: StructDef) {
    STRUCTS.write().unwrap()[reference.0].definition = Some(Arc::new(def));
}

/// Register a struct that does not refer to itself.
pub fn register_struct(def: StructDef) -> StructRef {
    let reference = reserve_struct();
    define_struct(reference, def);
    reference
}

pub fn register_enum(def: EnumDef) -> EnumRef {
    let mut enums = ENUMS.write().unwrap();
    enums.push(Arc::new(def));
    EnumRef(enums.len() - 1)
}

impl StructRef {
    /// Schemas with different conversion policies can describe the same class.
    pub fn set_identity(self, original: StructRef) {
        STRUCTS.write().unwrap()[self.0].identity = Some(original);
    }

    /// The definition, or `None` while the reference is only reserved.
    pub fn get(self) -> Option<Arc<StructDef>> {
        STRUCTS.read().unwrap()[self.0].definition.clone()
    }

    /// Language bindings can defer default factories until a merge needs an instance.
    pub fn set_factory(
        self,
        factory: impl Fn() -> super::errors::Result<Input> + Send + Sync + 'static,
    ) {
        STRUCTS.write().unwrap()[self.0].factory = Some(Arc::new(factory));
    }

    pub(crate) fn materialize(self) -> super::errors::Result<Input> {
        let factory = STRUCTS.read().unwrap()[self.0].factory.clone();
        match factory {
            Some(create) => create(),
            None => Ok(self.instance()),
        }
    }

    pub fn name(self) -> String {
        self.get()
            .map_or_else(|| "<undefined>".to_string(), |def| def.name.clone())
    }

    /// Whether this struct is `other` or derives from it.
    pub fn is_subclass_of(self, other: StructRef) -> bool {
        let registrations = STRUCTS.read().unwrap();
        let identity = |r: StructRef| registrations[r.0].identity.unwrap_or(r);
        let expected = identity(other);
        identity(self) == expected
            || registrations[self.0]
                .definition
                .as_ref()
                .is_some_and(|def| def.bases.iter().any(|&base| identity(base) == expected))
    }

    /// A new instance holding the default value of each field.
    pub fn instance(self) -> Input {
        let defaults = self.get().map(|def| def.defaults.clone());
        Input::Struct(self, defaults.unwrap_or_default())
    }
}

impl EnumRef {
    pub fn def(self) -> Arc<EnumDef> {
        ENUMS.read().unwrap()[self.0].clone()
    }

    pub fn name(self) -> String {
        self.def().name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::omegaconf::config::{Config, Type};
    use crate::omegaconf::errors::ErrorKind;
    use crate::omegaconf::merge::ListMergeMode;

    fn text(value: &str) -> ConfigValue {
        ConfigValue::String(value.to_string())
    }

    fn color() -> EnumRef {
        static COLOR: std::sync::OnceLock<EnumRef> = std::sync::OnceLock::new();
        *COLOR.get_or_init(|| {
            register_enum(EnumDef {
                name: "Color".into(),
                members: vec![
                    ("RED".into(), ConfigValue::Int(1)),
                    ("GREEN".into(), ConfigValue::Int(2)),
                ],
            })
        })
    }

    /// `User(name: str = ???, age: int = 7, color: Color = RED)`
    fn user(bases: Vec<StructRef>, extra: Option<(&str, TypeSpec, ConfigValue)>) -> StructRef {
        let color = color();
        let mut fields = IndexMap::new();
        fields.insert("name".to_string(), TypeSpec::required(Type::Str));
        fields.insert("age".to_string(), TypeSpec::required(Type::Int));
        fields.insert("color".to_string(), TypeSpec::required(Type::Enum(color)));
        let mut defaults = vec![
            ("age".to_string(), Input::Value(ConfigValue::Int(7))),
            ("color".to_string(), Input::Enum(color, "RED".into())),
        ];
        if let Some((name, spec, value)) = extra {
            fields.insert(name.to_string(), spec);
            defaults.push((name.to_string(), Input::Value(value)));
        }
        register_struct(StructDef {
            name: if bases.is_empty() { "User" } else { "Admin" }.into(),
            bases,
            fields,
            defaults,
            frozen: false,
        })
    }

    fn instance(reference: StructRef) -> Config {
        Config::from_input(&TypeSpec::any(), &reference.instance()).unwrap()
    }

    fn field(cfg: &Config, key: &str) -> ConfigValue {
        let child = cfg.child(cfg.root(), key).unwrap();
        cfg.to_container(child, false, false).unwrap()
    }

    fn plain(cfg: &Config) -> String {
        cfg.to_yaml(cfg.root(), false, false).unwrap()
    }

    #[test]
    fn test_instance_has_defaults_and_typed_fields() {
        let user = user(vec![], None);
        let mut cfg = instance(user);
        let root = cfg.root();
        assert_eq!(plain(&cfg), "name: ???\nage: 7\ncolor: RED\n");
        assert_eq!(cfg.object_type(root), Some(ObjectType::Struct(user)));

        cfg.set(root, "age", &text("12")).unwrap();
        assert_eq!(field(&cfg, "age"), ConfigValue::Int(12));
        let e = cfg.set(root, "age", &text("old")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Validation);
    }

    #[test]
    fn test_instance_accepts_only_its_fields() {
        let mut cfg = instance(user(vec![], None));
        let root = cfg.root();
        let e = cfg.set(root, "email", &text("a@b")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConfigKey);
        assert_eq!(e.message, "Key 'email' not in 'User'");
        let e = cfg.delete(root, "age").unwrap_err();
        assert_eq!(e.message, "User (DictConfig) does not support deletion");

        cfg.set_flag(root, "struct", Some(false));
        cfg.set(root, "email", &text("a@b")).unwrap();
    }

    #[test]
    fn test_enum_field_accepts_name_and_value() {
        let mut cfg = instance(user(vec![], None));
        let root = cfg.root();
        let color = |cfg: &Config| Some(field(cfg, "color"));
        cfg.set(root, "color", &text("GREEN")).unwrap();
        assert_eq!(color(&cfg), Some(text("GREEN")));
        cfg.set(root, "color", &ConfigValue::Int(1)).unwrap();
        assert_eq!(color(&cfg), Some(text("RED")));
        cfg.set(root, "color", &text("Color.GREEN")).unwrap();
        assert_eq!(color(&cfg), Some(text("GREEN")));
        let e = cfg.set(root, "color", &text("BLUE")).unwrap_err();
        assert_eq!(
            e.message,
            "Invalid value 'BLUE', expected one of [RED, GREEN]"
        );
        let child = cfg.child(root, "color").unwrap();
        assert!(matches!(cfg.object_type(child), Some(ObjectType::Enum(_))));
    }

    #[test]
    fn test_struct_field_accepts_subclass_only() {
        let base = user(vec![], None);
        let admin = user(
            vec![base],
            Some(("level", TypeSpec::required(Type::Int), ConfigValue::Int(3))),
        );
        let other = user(vec![], None);
        let mut fields = IndexMap::new();
        fields.insert("owner".to_string(), TypeSpec::required(Type::Struct(base)));
        let team = register_struct(StructDef {
            name: "Team".into(),
            bases: vec![],
            fields,
            defaults: vec![("owner".into(), base.instance())],
            frozen: false,
        });
        let mut cfg = instance(team);
        let root = cfg.root();
        cfg.set_input(root, "owner", &admin.instance()).unwrap();
        let owner = cfg.child(root, "owner").unwrap();
        assert_eq!(cfg.object_type(owner), Some(ObjectType::Struct(admin)));
        assert_eq!(cfg.keys(owner), ["name", "age", "color", "level"]);

        let e = cfg.set_input(root, "owner", &other.instance()).unwrap_err();
        assert!(e
            .message
            .starts_with("Invalid type assigned: User is not a subclass of User"));
        let mut dict = ConfigDict::new();
        dict.insert("name".to_string(), text("x"));
        let e = cfg
            .set(root, "owner", &ConfigValue::Dict(dict))
            .unwrap_err();
        assert!(e
            .message
            .starts_with("Invalid type assigned: dict is not a subclass of User"));
    }

    #[test]
    fn test_merge_dict_into_instance() {
        let cfg = instance(user(vec![], None));
        let other = Config::from_yaml("name: joe\nage: '9'").unwrap();
        let merged = Config::merge(&[&cfg, &other], ListMergeMode::Replace).unwrap();
        assert_eq!(plain(&merged), "name: joe\nage: 9\ncolor: RED\n");
        assert!(merged.object_type(merged.root()).is_some());

        let unknown = Config::from_yaml("email: a@b").unwrap();
        let e = Config::merge(&[&cfg, &unknown], ListMergeMode::Replace).unwrap_err();
        assert_eq!(e.message, "Key 'email' not in 'User'");
    }

    #[test]
    fn test_merge_into_missing_struct_field_and_typed_containers() {
        let user = user(vec![], None);
        let mut fields = IndexMap::new();
        fields.insert("owner".to_string(), TypeSpec::required(Type::Struct(user)));
        fields.insert(
            "members".to_string(),
            TypeSpec::required(Type::Dict(Box::new(TypeSpec::required(Type::Struct(user))))),
        );
        fields.insert(
            "queue".to_string(),
            TypeSpec::required(Type::List(Box::new(TypeSpec::required(Type::Struct(user))))),
        );
        let team = register_struct(StructDef {
            name: "Team".into(),
            bases: vec![],
            fields,
            defaults: vec![
                ("members".into(), Input::Dict(vec![])),
                ("queue".into(), Input::List(vec![])),
            ],
            frozen: false,
        });
        let cfg = instance(team);
        let other =
            Config::from_yaml("owner: {name: ann}\nmembers: {a: {name: bob}}\nqueue: [{name: cy}]")
                .unwrap();
        let merged = Config::merge(&[&cfg, &other], ListMergeMode::Replace).unwrap();
        let root = merged.root();
        for path in [vec!["owner"], vec!["members", "a"], vec!["queue", "0"]] {
            let mut node = root;
            for key in path {
                node = merged.child(node, key).unwrap();
            }
            assert_eq!(merged.object_type(node), Some(ObjectType::Struct(user)));
            assert_eq!(merged.keys(node), ["name", "age", "color"]);
        }
    }

    #[test]
    fn test_merge_subclass_into_base_instance() {
        let base = user(vec![], None);
        let admin = user(
            vec![base],
            Some(("level", TypeSpec::required(Type::Int), ConfigValue::Int(3))),
        );
        let merged =
            Config::merge(&[&instance(base), &instance(admin)], ListMergeMode::Replace).unwrap();
        assert_eq!(
            merged.object_type(merged.root()),
            Some(ObjectType::Struct(admin))
        );
        assert_eq!(
            merged.keys(merged.root()),
            ["name", "age", "color", "level"]
        );

        let e = Config::merge(&[&instance(admin), &instance(base)], ListMergeMode::Replace)
            .unwrap_err();
        assert!(e
            .message
            .starts_with("Merge error: User is not a subclass of Admin"));
    }

    #[test]
    fn test_frozen_instance_is_readonly() {
        let frozen = register_struct(StructDef {
            name: "Frozen".into(),
            bases: vec![],
            fields: IndexMap::from([("x".to_string(), TypeSpec::required(Type::Int))]),
            defaults: vec![("x".into(), Input::Value(ConfigValue::Int(1)))],
            frozen: true,
        });
        let mut cfg = instance(frozen);
        let root = cfg.root();
        let e = cfg.set(root, "x", &ConfigValue::Int(2)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Readonly);
    }

    #[test]
    fn test_self_referential_struct() {
        let node = reserve_struct();
        define_struct(
            node,
            StructDef {
                name: "Node".into(),
                bases: vec![],
                fields: IndexMap::from([(
                    "next".to_string(),
                    TypeSpec::optional(Type::Struct(node)),
                )]),
                defaults: vec![("next".into(), Input::Value(ConfigValue::Null))],
                frozen: false,
            },
        );
        let mut cfg = instance(node);
        let root = cfg.root();
        cfg.set_input(root, "next", &node.instance()).unwrap();
        assert_eq!(plain(&cfg), "next:\n  next: null\n");
    }

    #[test]
    fn test_to_input_round_trip_keeps_types() {
        let user = user(vec![], None);
        let cfg = instance(user);
        let copy = Config::from_input(&TypeSpec::any(), &cfg.to_input(cfg.root())).unwrap();
        assert_eq!(
            copy.object_type(copy.root()),
            Some(ObjectType::Struct(user))
        );
        let color = copy.child(copy.root(), "color").unwrap();
        assert!(matches!(copy.object_type(color), Some(ObjectType::Enum(_))));
    }
}
