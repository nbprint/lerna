// Copyright (c) Lerna Contributors. All Rights Reserved
//! Resolvers: the functions behind `${name:args}` interpolations.
//!
//! The registry is global, as in OmegaConf, and starts with the built-in `oc.*`
//! resolvers. Custom resolvers are added with [`register_resolver`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};

use super::config::{err, Config, NodeId, Resolved};
use super::errors::{ErrorKind, Result};
use super::grammar;
use super::interpolation::Memo;
use super::text::py_str;
use super::yaml;
use crate::config::ConfigValue;

/// What a resolver can see of the config it is called for.
pub struct ResolverContext<'a> {
    /// The config being resolved.
    pub config: &'a Config,
    /// The node holding the interpolation.
    pub node: NodeId,
    pub(crate) memo: RefCell<&'a mut Memo>,
}

impl ResolverContext<'_> {
    /// The container holding the interpolation's node, `_parent_` in OmegaConf.
    pub fn parent(&self) -> Option<NodeId> {
        self.config.parent(self.node)
    }

    /// Select a key path as an interpolation would: from the root, or relative to the
    /// parent with leading dots. `None` if the path does not exist.
    pub fn select(&self, key: &str, throw_on_missing: bool) -> Result<Option<Resolved>> {
        let start = self.parent().unwrap_or(self.config.root_of(self.node));
        let mut memo = self.memo.borrow_mut();
        self.config
            .select_from(start, key, throw_on_missing, true, &mut **memo)
    }

    /// Parse and evaluate a string as a resolver argument, as `oc.decode` does.
    pub fn decode(&self, expression: &str) -> Result<ConfigValue> {
        let element = grammar::parse_element(expression)?;
        let mut memo = self.memo.borrow_mut();
        self.config.eval_element(&element, self.node, &mut **memo)
    }
}

pub type ResolverFn =
    dyn Fn(&ResolverContext<'_>, &[ConfigValue]) -> Result<Resolved> + Send + Sync;

#[derive(Clone)]
pub(crate) struct Resolver {
    pub(crate) func: Arc<ResolverFn>,
    pub(crate) use_cache: bool,
}

static REGISTRY: LazyLock<RwLock<HashMap<String, Resolver>>> =
    LazyLock::new(|| RwLock::new(builtins()));

/// Register a resolver under `name`, so that `${name:a,b}` calls it with `[a, b]`.
///
/// With `use_cache`, the result is stored on the config and reused for the same
/// argument text. Registering a name twice is an error unless `replace` is set.
pub fn register_resolver(
    name: &str,
    resolver: impl Fn(&ResolverContext<'_>, &[ConfigValue]) -> Result<Resolved> + Send + Sync + 'static,
    replace: bool,
    use_cache: bool,
) -> Result<()> {
    if name.is_empty() {
        return Err(err(
            ErrorKind::ConfigValue,
            "cannot use an empty resolver name",
        ));
    }
    let mut registry = REGISTRY.write().unwrap();
    if !replace && registry.contains_key(name) {
        return Err(err(
            ErrorKind::ConfigValue,
            format!("resolver '{name}' is already registered"),
        ));
    }
    registry.insert(
        name.to_string(),
        Resolver {
            func: Arc::new(resolver),
            use_cache,
        },
    );
    Ok(())
}

pub fn has_resolver(name: &str) -> bool {
    REGISTRY.read().unwrap().contains_key(name)
}

/// Remove a resolver. Returns whether it was registered.
pub fn clear_resolver(name: &str) -> bool {
    REGISTRY.write().unwrap().remove(name).is_some()
}

/// Remove every custom resolver and restore the built-in ones.
pub fn clear_resolvers() {
    *REGISTRY.write().unwrap() = builtins();
}

pub(crate) fn get(name: &str) -> Option<Resolver> {
    REGISTRY.read().unwrap().get(name).cloned()
}

fn builtins() -> HashMap<String, Resolver> {
    let builtins: [(
        &str,
        fn(&ResolverContext<'_>, &[ConfigValue]) -> Result<Resolved>,
    ); 7] = [
        ("oc.env", env),
        ("oc.decode", decode),
        ("oc.create", create),
        ("oc.select", select),
        ("oc.deprecated", deprecated),
        ("oc.dict.keys", dict_keys),
        ("oc.dict.values", dict_values),
    ];
    builtins
        .into_iter()
        .map(|(name, func)| {
            let resolver = Resolver {
                func: Arc::new(func),
                use_cache: false,
            };
            (name.to_string(), resolver)
        })
        .collect()
}

fn arity(name: &str, args: &[ConfigValue], min: usize, max: usize) -> Result<()> {
    if (min..=max).contains(&args.len()) {
        return Ok(());
    }
    Err(err(
        ErrorKind::ConfigType,
        format!(
            "{name} takes from {min} to {max} arguments but {} were given",
            args.len()
        ),
    ))
}

fn string_arg<'a>(name: &str, value: &'a ConfigValue) -> Result<&'a str> {
    match value {
        ConfigValue::String(text) => Ok(text),
        other => Err(err(
            ErrorKind::ConfigType,
            format!("{name}: expected a string, got `{}`", py_str(other)),
        )),
    }
}

/// `${oc.env:VAR}` or `${oc.env:VAR,default}`
fn env(_ctx: &ResolverContext<'_>, args: &[ConfigValue]) -> Result<Resolved> {
    arity("oc.env", args, 1, 2)?;
    let key = py_str(&args[0]);
    Ok(Resolved::Value(match (std::env::var(&key), args.get(1)) {
        (Ok(value), _) => ConfigValue::String(value),
        (Err(_), Some(ConfigValue::Null)) => ConfigValue::Null,
        (Err(_), Some(default)) => ConfigValue::String(py_str(default)),
        (Err(_), None) => {
            return Err(err(
                ErrorKind::ConfigKey,
                format!("Environment variable '{key}' not found"),
            ));
        }
    }))
}

/// `${oc.decode:'[1, 2]'}` parses a string into a value.
fn decode(ctx: &ResolverContext<'_>, args: &[ConfigValue]) -> Result<Resolved> {
    arity("oc.decode", args, 1, 1)?;
    match &args[0] {
        ConfigValue::Null => Ok(Resolved::Value(ConfigValue::Null)),
        value => ctx
            .decode(string_arg("oc.decode", value)?)
            .map(Resolved::Value),
    }
}

/// `${oc.create:{a: 1}}` turns a dict, a list or a YAML string into a config node.
fn create(_ctx: &ResolverContext<'_>, args: &[ConfigValue]) -> Result<Resolved> {
    arity("oc.create", args, 1, 1)?;
    match &args[0] {
        ConfigValue::String(text) => yaml::load_root(text).map(Resolved::Value),
        value => Ok(Resolved::Value(value.clone())),
    }
}

fn select_or(
    ctx: &ResolverContext<'_>,
    key: &str,
    default: Option<&ConfigValue>,
) -> Result<Option<Resolved>> {
    match ctx.select(key, false)? {
        Some(Resolved::Node(id)) if ctx.config.is_missing(id) => {}
        Some(found) => return Ok(Some(found)),
        None => {}
    }
    Ok(default.cloned().map(Resolved::Value))
}

/// `${oc.select:key}` or `${oc.select:key,default}`
fn select(ctx: &ResolverContext<'_>, args: &[ConfigValue]) -> Result<Resolved> {
    arity("oc.select", args, 1, 2)?;
    let key = string_arg("oc.select", &args[0])?;
    Ok(select_or(ctx, key, args.get(1))?.unwrap_or(Resolved::Value(ConfigValue::Null)))
}

/// `${oc.deprecated:new_key}` redirects to another key. OmegaConf also emits a
/// warning, which is not done here.
fn deprecated(ctx: &ResolverContext<'_>, args: &[ConfigValue]) -> Result<Resolved> {
    arity("oc.deprecated", args, 1, 2)?;
    let key = string_arg("oc.deprecated", &args[0])?;
    select_or(ctx, key, None)?.ok_or_else(|| {
        err(
            ErrorKind::InterpolationResolution,
            format!(
                "In oc.deprecated resolver at '{}': Key not found: '{key}'",
                ctx.config.full_key(ctx.node)
            ),
        )
    })
}

/// The dict at the key path given to an `oc.dict.*` resolver.
fn dict_input(name: &str, ctx: &ResolverContext<'_>, args: &[ConfigValue]) -> Result<ConfigValue> {
    arity(name, args, 1, 1)?;
    let key = string_arg(name, &args[0])?;
    let found = ctx
        .select(key, true)?
        .ok_or_else(|| err(ErrorKind::ConfigKey, format!("Key not found: '{key}'")))?;
    // Reading keys must not evaluate any values, including the resolver itself.
    let value = match found {
        Resolved::Node(id) if name == "oc.dict.keys" => {
            ctx.config.to_container(id, false, false)?
        }
        _ => ctx.config.plain(&found)?,
    };
    match value {
        value @ ConfigValue::Dict(_) => Ok(value),
        other => Err(err(
            ErrorKind::ConfigType,
            format!("`{name}` cannot be applied to `{}`", py_str(&other)),
        )),
    }
}

/// `${oc.dict.keys:key}`
fn dict_keys(ctx: &ResolverContext<'_>, args: &[ConfigValue]) -> Result<Resolved> {
    let ConfigValue::Dict(dict) = dict_input("oc.dict.keys", ctx, args)? else {
        unreachable!("dict_input returns a dict");
    };
    let keys = dict
        .keys()
        .map(|key| match dict.typed_key(key) {
            Some(typed) => typed.clone(),
            None => ConfigValue::String(key.to_string()),
        })
        .collect();
    Ok(Resolved::Value(ConfigValue::List(keys)))
}

/// `${oc.dict.values:key}`
fn dict_values(ctx: &ResolverContext<'_>, args: &[ConfigValue]) -> Result<Resolved> {
    let ConfigValue::Dict(dict) = dict_input("oc.dict.values", ctx, args)? else {
        unreachable!("dict_input returns a dict");
    };
    Ok(Resolved::Value(ConfigValue::List(
        dict.values().cloned().collect(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn config(yaml: &str) -> Config {
        Config::from_yaml(yaml).unwrap()
    }

    fn get(cfg: &Config, key: &str) -> Result<ConfigValue> {
        cfg.plain(&cfg.get(cfg.root(), key)?)
    }

    fn s(text: &str) -> ConfigValue {
        ConfigValue::String(text.into())
    }

    #[test]
    fn test_custom_resolver() {
        register_resolver(
            "test.add",
            |_, args| {
                let total = args.iter().filter_map(ConfigValue::as_int).sum::<i64>();
                Ok(ConfigValue::Int(total).into())
            },
            false,
            false,
        )
        .unwrap();
        let cfg = config(
            "a: 2\nb: '${test.add:1,${a},3}'\nc: 'n=${test.add:}'\nd: '${${ns}.add:4}'\nns: test",
        );
        assert_eq!(get(&cfg, "b").unwrap(), ConfigValue::Int(6));
        assert_eq!(get(&cfg, "c").unwrap(), s("n=0"));
        assert_eq!(get(&cfg, "d").unwrap(), ConfigValue::Int(4));
    }

    #[test]
    fn test_register_twice() {
        let resolver = |_: &ResolverContext<'_>, _: &[ConfigValue]| Ok(ConfigValue::Null.into());
        register_resolver("test.twice", resolver, false, false).unwrap();
        assert!(has_resolver("test.twice"));
        let error = register_resolver("test.twice", resolver, false, false).unwrap_err();
        assert_eq!(error.message, "resolver 'test.twice' is already registered");
        register_resolver("test.twice", resolver, true, false).unwrap();
        assert!(clear_resolver("test.twice"));
        assert!(!clear_resolver("test.twice"));
        assert!(register_resolver("", resolver, false, false).is_err());
    }

    #[test]
    fn test_unknown_resolver() {
        let cfg = config("a: '${test.unknown:1}'");
        let error = get(&cfg, "a").unwrap_err();
        assert_eq!(error.kind, ErrorKind::UnsupportedInterpolationType);
    }

    #[test]
    fn test_resolver_error_is_wrapped() {
        register_resolver(
            "test.fail",
            |_, _| Err(err(ErrorKind::ConfigValue, "boom")),
            false,
            false,
        )
        .unwrap();
        let cfg = config("a: '${test.fail:}'");
        let error = get(&cfg, "a").unwrap_err();
        assert_eq!(error.kind, ErrorKind::InterpolationResolution);
        assert_eq!(
            error.message,
            "ConfigValueError raised while resolving interpolation: boom"
        );
    }

    #[test]
    fn test_cache() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        register_resolver(
            "test.cached",
            |_, _| Ok(ConfigValue::Int(CALLS.fetch_add(1, Ordering::SeqCst) as i64).into()),
            false,
            true,
        )
        .unwrap();
        let cfg = config("a: '${test.cached:x}'\nb: '${test.cached:x}'\nc: '${test.cached:y}'");
        assert_eq!(get(&cfg, "a").unwrap(), ConfigValue::Int(0));
        assert_eq!(get(&cfg, "b").unwrap(), ConfigValue::Int(0));
        assert_eq!(get(&cfg, "a").unwrap(), ConfigValue::Int(0));
        assert_eq!(get(&cfg, "c").unwrap(), ConfigValue::Int(1));
        // The cache belongs to the config.
        let other = config("a: '${test.cached:x}'");
        assert_eq!(get(&other, "a").unwrap(), ConfigValue::Int(2));
    }

    #[test]
    fn test_resolver_sees_the_config() {
        register_resolver(
            "test.sibling",
            |ctx, args| {
                let key = format!(".{}", py_str(&args[0]));
                Ok(ctx.select(&key, true)?.unwrap_or(ConfigValue::Null.into()))
            },
            false,
            false,
        )
        .unwrap();
        let cfg = config("a: {x: 1, y: '${test.sibling:x}', z: '${test.sibling:z}'}");
        let a = cfg.child(cfg.root(), "a").unwrap();
        assert_eq!(
            cfg.plain(&cfg.get(a, "y").unwrap()).unwrap(),
            ConfigValue::Int(1)
        );
        let error = cfg.get(a, "z").unwrap_err();
        assert_eq!(error.message, "Recursive interpolation detected");
    }

    #[test]
    fn test_resolver_returning_container() {
        register_resolver(
            "test.pair",
            |_, args| Ok(ConfigValue::List(vec![args[0].clone(), s("${a}")]).into()),
            false,
            false,
        )
        .unwrap();
        let cfg = config("a: 1\nb: '${test.pair:x}'\nc: '${b[1]}'");
        assert_eq!(
            get(&cfg, "b").unwrap(),
            ConfigValue::List(vec![s("x"), ConfigValue::Int(1)])
        );
        assert_eq!(get(&cfg, "c").unwrap(), ConfigValue::Int(1));
    }

    #[test]
    fn test_oc_env() {
        std::env::set_var("LERNA_TEST_OC_ENV", "value");
        let cfg = config(
            "a: ${oc.env:LERNA_TEST_OC_ENV}\nb: ${oc.env:LERNA_TEST_UNSET,10}\n\
             c: ${oc.env:LERNA_TEST_UNSET,null}\nd: ${oc.env:LERNA_TEST_UNSET}",
        );
        assert_eq!(get(&cfg, "a").unwrap(), s("value"));
        assert_eq!(get(&cfg, "b").unwrap(), s("10"));
        assert_eq!(get(&cfg, "c").unwrap(), ConfigValue::Null);
        let error = get(&cfg, "d").unwrap_err();
        assert_eq!(error.kind, ErrorKind::InterpolationResolution);
        assert!(error
            .message
            .contains("Environment variable 'LERNA_TEST_UNSET' not found"));
    }

    #[test]
    fn test_oc_decode() {
        let cfg = config(
            "a: '${oc.decode:\"[1, {x: true}, abc]\"}'\nb: '${oc.decode:${s}}'\ns: '10'\n\
             c: ${oc.decode:null}\nd: \"${oc.decode:'${s}0'}\"",
        );
        assert_eq!(cfg.select("a[1].x").unwrap(), Some(ConfigValue::Bool(true)));
        assert_eq!(cfg.select("a[2]").unwrap(), Some(s("abc")));
        assert_eq!(get(&cfg, "b").unwrap(), ConfigValue::Int(10));
        assert_eq!(get(&cfg, "c").unwrap(), ConfigValue::Null);
        assert_eq!(get(&cfg, "d").unwrap(), ConfigValue::Int(100));
    }

    #[test]
    fn test_oc_create() {
        let cfg = config("x: 5\na: '${oc.create:{b: ${x}, c: [1]}}'\nd: ${a.b}");
        assert_eq!(get(&cfg, "d").unwrap(), ConfigValue::Int(5));
        assert_eq!(cfg.select("a.c[0]").unwrap(), Some(ConfigValue::Int(1)));
    }

    #[test]
    fn test_oc_select() {
        let cfg = config(
            "a: {b: 1}\nm: ???\nw: ${oc.select:a.b}\nx: ${oc.select:a.z,7}\ny: ${oc.select:a.z}\n\
             z: ${oc.select:m,d}\nn: {r: '${oc.select:.s}', s: 3}",
        );
        assert_eq!(get(&cfg, "w").unwrap(), ConfigValue::Int(1));
        assert_eq!(get(&cfg, "x").unwrap(), ConfigValue::Int(7));
        assert_eq!(get(&cfg, "y").unwrap(), ConfigValue::Null);
        assert_eq!(get(&cfg, "z").unwrap(), s("d"));
        assert_eq!(cfg.select("n.r").unwrap(), Some(ConfigValue::Int(3)));
    }

    #[test]
    fn test_oc_deprecated() {
        let cfg = config("new: 1\nold: ${oc.deprecated:new}\nbad: ${oc.deprecated:nope}");
        assert_eq!(get(&cfg, "old").unwrap(), ConfigValue::Int(1));
        let error = get(&cfg, "bad").unwrap_err();
        assert_eq!(
            error.message,
            "In oc.deprecated resolver at 'bad': Key not found: 'nope'"
        );
    }

    #[test]
    fn test_oc_dict() {
        let cfg = config(
            "d: {a: 1, b: '${x}'}\nx: 2\nk: ${oc.dict.keys:d}\nv: ${oc.dict.values:d}\n\
             k2: '${oc.dict.keys:${d}}'\nbad: ${oc.dict.keys:x}",
        );
        assert_eq!(
            get(&cfg, "k").unwrap(),
            ConfigValue::List(vec![s("a"), s("b")])
        );
        assert_eq!(
            get(&cfg, "v").unwrap(),
            ConfigValue::List(vec![ConfigValue::Int(1), ConfigValue::Int(2)])
        );
        for key in ["k2", "bad"] {
            let error = get(&cfg, key).unwrap_err();
            assert_eq!(error.kind, ErrorKind::InterpolationResolution, "{key}");
        }
    }
}
