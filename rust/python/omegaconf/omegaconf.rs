// Copyright (c) Lerna Contributors. All Rights Reserved
//! OmegaConf main API bindings

use std::collections::HashMap;
use std::path::PathBuf;

use pyo3::exceptions::{PyIOError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySet, PyString, PyTuple, PyType};

use lerna::config::{ConfigDict, ConfigValue};
use lerna::omegaconf::{
    clear_resolver, clear_resolvers, has_resolver, register_resolver, Config, ErrorKind,
    ListMergeMode, NodeId, ObjectType, OmegaConfError, Resolved, ResolverContext, TypeSpec,
};

use super::node::any_view;
use super::schema::{self, to_input, to_input_with};
use super::{
    active_tree, key_of, leaf_to_py, new_config, node_of, node_view, opaque, read,
    resolved_to_py,
    to_py_err, to_value, to_value_with, view_of,
    write, MissingMandatoryValue, PyDictConfig, PyListConfig, PyTree, PyTupleConfig,
};
use crate::config::config_value_to_py;

/// Python-facing ConfigValue enum
#[pyclass(name = "ConfigValue", from_py_object)]
#[derive(Debug, Clone)]
pub enum PyConfigValue {
    NoneValue {},
    Missing {},
    Bool {
        value: bool,
    },
    Int {
        value: i64,
    },
    Float {
        value: f64,
    },
    String {
        value: String,
    },
    List {
        items: Vec<PyConfigValue>,
    },
    Dict {
        items: HashMap<String, PyConfigValue>,
    },
    Interpolation {
        expr: String,
    },
}

#[pymethods]
impl PyConfigValue {
    /// Create a MISSING value
    #[staticmethod]
    fn missing() -> Self {
        PyConfigValue::Missing {}
    }

    /// Create a None value
    #[staticmethod]
    fn none() -> Self {
        PyConfigValue::NoneValue {}
    }

    /// Check if this is MISSING
    fn is_missing(&self) -> bool {
        matches!(self, PyConfigValue::Missing {})
    }

    /// Check if this is None
    fn is_none(&self) -> bool {
        matches!(self, PyConfigValue::NoneValue {})
    }

    /// Check if this is an interpolation
    fn is_interpolation(&self) -> bool {
        matches!(self, PyConfigValue::Interpolation { .. })
    }

    fn __repr__(&self) -> String {
        match self {
            PyConfigValue::NoneValue {} => "ConfigValue(None)".to_string(),
            PyConfigValue::Missing {} => "ConfigValue(???)".to_string(),
            PyConfigValue::Bool { value } => format!("ConfigValue({})", value),
            PyConfigValue::Int { value } => format!("ConfigValue({})", value),
            PyConfigValue::Float { value } => format!("ConfigValue({})", value),
            PyConfigValue::String { value } => format!("ConfigValue('{}')", value),
            PyConfigValue::List { items } => format!("ConfigValue([{} items])", items.len()),
            PyConfigValue::Dict { items } => format!("ConfigValue({{{} items}})", items.len()),
            PyConfigValue::Interpolation { expr } => format!("ConfigValue({})", expr),
        }
    }
}

/// A standalone config for an argument of `OmegaConf.merge`.
pub(crate) fn to_config(obj: &Bound<'_, PyAny>) -> PyResult<Config> {
    if let Ok((tree, id)) = view_of(obj) {
        return read(obj.py(), &tree, |cfg| Ok(cfg.extract(id)));
    }
    Config::from_input(&TypeSpec::any(), &to_input(obj)?).map_err(to_py_err)
}

/// The config of a `DictConfig(...)` or `ListConfig(...)` call. With a type, the
/// content can be `None` or `???`. Without content the config is empty.
pub(crate) fn construct(
    py: Python<'_>,
    content: &Bound<'_, PyAny>,
    ref_type: Option<&Bound<'_, PyAny>>,
    element_type: Option<&Bound<'_, PyAny>>,
    is_optional: bool,
    flags: Option<HashMap<String, bool>>,
    list: bool,
) -> PyResult<Config> {
    let flags = flags.unwrap_or_default();
    let objects = flags.get("allow_objects") == Some(&true);
    let value = to_input_with(content, objects)?;
    let spec = if content.is_none() || ref_type.is_some() || element_type.is_some() {
        schema::root_spec(py, ref_type, element_type, is_optional, list, objects)?
    } else {
        TypeSpec::any()
    };
    let mut cfg = Config::from_input(&spec, &value).map_err(to_py_err)?;
    for (name, value) in flags {
        cfg.set_flag(cfg.root(), &name, Some(value));
    }
    Ok(cfg)
}

/// How `to_container` returns the instances of structured configs.
#[derive(Clone, Copy, PartialEq)]
enum StructMode {
    Raw,
    Dict,
    DictConfig,
    Instantiate,
}

struct Plain {
    resolve: bool,
    throw_on_missing: bool,
    enum_to_str: bool,
    structs: StructMode,
}

/// Convert a node and everything below it to plain Python objects.
fn node_to_py(
    py: Python<'_>,
    tree: &Py<PyTree>,
    cfg: &Config,
    id: NodeId,
    mode: &Plain,
) -> PyResult<Py<PyAny>> {
    let as_written =
        |id| config_value_to_py(py, &cfg.to_container(id, false, false).map_err(to_py_err)?);
    if cfg.is_interpolation(id) {
        if !mode.resolve {
            return as_written(id);
        }
        return match cfg.deref(id).map_err(to_py_err)? {
            Resolved::Node(target) => node_to_py(py, tree, cfg, target, mode),
            Resolved::Value(value) => super::scalar_to_py(py, &value),
        };
    }
    if cfg.is_missing(id) && mode.throw_on_missing {
        return Err(MissingMandatoryValue::new_err(format!(
            "Missing mandatory value: {}",
            cfg.full_key(id)
        )));
    }
    if cfg.is_none(id) || cfg.is_missing(id) {
        return as_written(id);
    }
    let instance = match cfg.object_type(id) {
        Some(ObjectType::Struct(reference)) => Some(reference),
        _ => None,
    };
    if cfg.is_dict(id) {
        if instance.is_some() && mode.structs == StructMode::DictConfig {
            return node_view(py, tree.clone_ref(py), cfg, id);
        }
        let dict = PyDict::new(py);
        for name in cfg.keys(id) {
            let Some(child) = cfg.child(id, &name) else {
                continue;
            };
            let value = node_to_py(py, tree, cfg, child, mode)?;
            match cfg.typed_key(child) {
                Some(typed) => dict.set_item(config_value_to_py(py, typed)?, value)?,
                None => dict.set_item(&name, value)?,
            }
        }
        if let (Some(reference), StructMode::Instantiate) = (instance, mode.structs) {
            if let Some(cls) = schema::struct_class(py, reference) {
                return Ok(schema::helper(py)?
                    .call_method1("instantiate", (cls, dict))?
                    .unbind());
            }
        }
        return Ok(dict.into_any().unbind());
    }
    if cfg.is_list(id) {
        let list = PyList::empty(py);
        for name in cfg.keys(id) {
            if let Some(child) = cfg.child(id, &name) {
                list.append(node_to_py(py, tree, cfg, child, mode)?)?;
            }
        }
        if cfg.is_tuple(id) {
            return Ok(list.to_tuple().into_any().unbind());
        }
        return Ok(list.into_any().unbind());
    }
    if mode.structs == StructMode::Raw || (mode.enum_to_str && matches!(cfg.object_type(id), Some(ObjectType::Enum(_)))) {
        as_written(id)
    } else {
        leaf_to_py(py, cfg, id)
    }
}

/// Python-facing OmegaConf class with static methods
#[pyclass(name = "OmegaConf", module = "lerna.lerna")]
pub struct PyOmegaConf;

/// The path of a file given as a `str` or a `pathlib.Path`.
fn file_path(file: &Bound<'_, PyAny>) -> PyResult<PathBuf> {
    file.extract()
        .map_err(|_| PyTypeError::new_err("Unexpected file type"))
}

#[pymethods]
impl PyOmegaConf {
    /// Create a config from a dict, a list, a YAML string or another config.
    ///
    /// `flags` are set on the new config. `parent` is the config it resolves
    /// interpolations and inherits flags through, without becoming an item of it.
    #[staticmethod]
    #[pyo3(signature = (obj=None, parent=None, flags=None))]
    pub(crate) fn create(
        py: Python<'_>,
        obj: Option<&Bound<'_, PyAny>>,
        parent: Option<&Bound<'_, PyAny>>,
        flags: Option<HashMap<String, bool>>,
    ) -> PyResult<Py<PyAny>> {
        let cfg = match obj {
            None => Config::new(ConfigValue::Dict(ConfigDict::new())),
            Some(obj) if obj.is_none() => Ok(construct(py, obj, None, None, true, None, false)?),
            Some(obj) => match obj.cast::<PyString>() {
                Ok(yaml) => Config::from_yaml(&yaml.to_string()),
                Err(_) => {
                    let objects = flags
                        .as_ref()
                        .is_some_and(|flags| flags.get("allow_objects") == Some(&true));
                    Config::from_input(&TypeSpec::any(), &to_input_with(obj, objects)?)
                }
            },
        };
        let mut cfg = cfg.map_err(to_py_err)?;
        for (name, value) in flags.into_iter().flatten() {
            cfg.set_flag(cfg.root(), &name, Some(value));
        }
        let created = new_config(py, cfg)?;
        if let Some(parent) = parent.filter(|parent| !parent.is_none()) {
            let (tree, id) = view_of(created.bind(py))?;
            super::node::set_parent(py, &tree, id, Some(parent))?;
        }
        Ok(created)
    }

    /// Create a config from a dataclass or attrs class, or an instance of one.
    #[staticmethod]
    #[pyo3(signature = (obj, parent=None, flags=None))]
    fn structured(
        py: Python<'_>,
        obj: &Bound<'_, PyAny>,
        parent: Option<&Bound<'_, PyAny>>,
        flags: Option<HashMap<String, bool>>,
    ) -> PyResult<Py<PyAny>> {
        Self::create(py, Some(obj), parent, flags)
    }

    /// Create a config from a list of `key=value` strings, where a key is a path
    /// such as `a.b` and a value is read as YAML.
    #[staticmethod]
    fn from_dotlist(py: Python<'_>, dotlist: Vec<String>) -> PyResult<Py<PyAny>> {
        let mut cfg = Config::new(ConfigValue::Dict(ConfigDict::new())).map_err(to_py_err)?;
        for arg in dotlist {
            let (key, value) = match arg.split_once('=') {
                Some((key, value)) => (
                    key,
                    lerna::omegaconf::yaml::load(value)
                        .map_err(to_py_err)?
                        .unwrap_or(ConfigValue::Null),
                ),
                None => (arg.as_str(), ConfigValue::Null),
            };
            cfg.update(cfg.root(), key, &value, true, true)
                .map_err(to_py_err)?;
        }
        new_config(py, cfg)
    }

    /// A new dict config holding copies of the items of `conf` under `keys`.
    #[staticmethod]
    fn masked_copy(
        py: Python<'_>,
        conf: &Bound<'_, PyAny>,
        keys: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        if !conf.is_instance_of::<PyDictConfig>() {
            return Err(PyValueError::new_err(
                "masked_copy is only supported for DictConfig",
            ));
        }
        let keys: Vec<String> = match keys.cast::<PyString>() {
            Ok(key) => vec![key.to_cow()?.into_owned()],
            Err(_) => keys
                .try_iter()?
                .map(|key| Ok(key_of(&key?)?.0))
                .collect::<PyResult<_>>()?,
        };
        let (tree, id) = view_of(conf)?;
        new_config(py, read(py, &tree, |cfg| Ok(cfg.masked_copy(id, &keys)))?)
    }

    /// The full keys of the missing values of a config.
    #[staticmethod]
    fn missing_keys(py: Python<'_>, cfg: &Bound<'_, PyAny>) -> PyResult<Py<PySet>> {
        let keys = match view_of(cfg) {
            Ok((tree, id)) => read(py, &tree, |cfg| Ok(cfg.missing_keys(id)))?,
            Err(_) => {
                let cfg = to_config(cfg)?;
                cfg.missing_keys(cfg.root())
            }
        };
        Ok(PySet::new(py, keys)?.unbind())
    }

    /// Make `to_config` use the cached resolver results of `from_config`.
    #[staticmethod]
    fn copy_cache(
        py: Python<'_>,
        from_config: &Bound<'_, PyAny>,
        to_config: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (from, _) = view_of(from_config)?;
        let (to, _) = view_of(to_config)?;
        if from.is(&to) {
            return Ok(());
        }
        let from = from.bind(py).try_borrow()?;
        to.bind(py).try_borrow()?.cfg.copy_cache_from(&from.cfg);
        Ok(())
    }

    /// Forget the cached resolver results of a config.
    #[staticmethod]
    fn clear_cache(py: Python<'_>, conf: &Bound<'_, PyAny>) -> PyResult<()> {
        let (tree, _) = view_of(conf)?;
        read(py, &tree, |cfg| {
            cfg.clear_cache();
            Ok(())
        })
    }

    /// Rebuild a pickled config.
    #[classmethod]
    #[pyo3(signature = (state, path, context=None))]
    fn _from_state(
        cls: &Bound<'_, PyType>,
        state: &Bound<'_, PyAny>,
        path: &Bound<'_, PyAny>,
        context: Option<(Py<PyAny>, Py<PyAny>)>,
    ) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let result = super::copy::from_state(py, state, path)?;
        if let Some((parent, key)) = context {
            let top = result.bind(py).call_method0("_get_root")?;
            top.call_method1("_set_parent", (parent,))?;
            top.call_method1("_set_key", (key,))?;
        }
        Ok(result)
    }

    /// The type of a config, or of the item under `key`: the class of a structured
    /// config, `dict`, `list`, or the type of a value.
    #[staticmethod]
    #[pyo3(signature = (obj, key=None))]
    fn get_type(
        py: Python<'_>,
        obj: &Bound<'_, PyAny>,
        key: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let Ok((tree, id)) = view_of(obj) else {
            return Ok(if obj.is_none() {
                py.None()
            } else if obj.is_instance_of::<PyType>() && schema::is_structured(obj)? {
                obj.clone().unbind()
            } else if obj.is_instance_of::<PyDict>() {
                py.get_type::<PyDict>().into_any().unbind()
            } else if obj.is_instance_of::<PyList>() {
                py.get_type::<PyList>().into_any().unbind()
            } else {
                obj.get_type().into_any().unbind()
            });
        };
        let name = key.map(|key| item_name(obj, key)).transpose()?;
        read(py, &tree, |cfg| {
            let node = match &name {
                Some(name) => cfg.child(id, name),
                None => Some(id),
            };
            let Some(node) = node else {
                return Ok(py.None());
            };
            if cfg.is_dict(node) {
                if cfg.is_none(node) || cfg.is_missing(node) {
                    return Ok(py.None());
                }
                let cls = match cfg.object_type(node) {
                    Some(ObjectType::Struct(reference)) => schema::struct_class(py, reference),
                    _ => None,
                };
                Ok(cls.unwrap_or_else(|| py.get_type::<PyDict>().into_any().unbind()))
            } else if cfg.is_tuple(node) {
                Ok(py.get_type::<PyTuple>().into_any().unbind())
            } else if cfg.is_list(node) {
                Ok(py.get_type::<PyList>().into_any().unbind())
            } else {
                Ok(leaf_to_py(py, cfg, node)?
                    .bind(py)
                    .get_type()
                    .into_any()
                    .unbind())
            }
        })
    }

    /// Convert a config to plain objects, creating an instance of its class for
    /// each structured config.
    #[staticmethod]
    fn to_object(py: Python<'_>, cfg: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let (tree, id) = view_of(cfg)?;
        let mode = Plain {
            resolve: true,
            throw_on_missing: true,
            enum_to_str: false,
            structs: StructMode::Instantiate,
        };
        read(py, &tree, |cfg| node_to_py(py, &tree, cfg, id, &mode))
    }

    /// Create a config from a YAML string.
    #[staticmethod]
    fn from_yaml(py: Python<'_>, yaml: &str) -> PyResult<Py<PyAny>> {
        new_config(py, Config::from_yaml(yaml).map_err(to_py_err)?)
    }

    /// Create a config from a YAML file, given as a path or an open file.
    #[staticmethod]
    fn load(py: Python<'_>, file_: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let yaml = if file_.hasattr("read")? {
            let content = file_.call_method0("read")?;
            match content.extract::<String>() {
                Ok(text) => text,
                Err(_) => String::from_utf8(content.extract::<Vec<u8>>()?)
                    .map_err(|e| PyValueError::new_err(e.to_string()))?,
            }
        } else {
            let path = file_path(file_)?;
            std::fs::read_to_string(&path).map_err(|e| {
                PyIOError::new_err(format!("Failed to read '{}': {e}", path.display()))
            })?
        };
        new_config(py, Config::from_yaml(&yaml).map_err(to_py_err)?)
    }

    /// Write a config as YAML to a path or an open file.
    #[staticmethod]
    #[pyo3(signature = (config, f, resolve=false))]
    fn save(
        py: Python<'_>,
        config: &Bound<'_, PyAny>,
        f: &Bound<'_, PyAny>,
        resolve: bool,
    ) -> PyResult<()> {
        let yaml = Self::to_yaml(py, config, resolve, false)?;
        if f.hasattr("write")? {
            f.call_method1("write", (yaml,))?;
            f.call_method0("flush")?;
            return Ok(());
        }
        let path = file_path(f)?;
        std::fs::write(&path, yaml)
            .map_err(|e| PyIOError::new_err(format!("Failed to write '{}': {e}", path.display())))
    }

    /// Compare raw content without invoking resolvers or decoding escaped markers.
    #[staticmethod]
    fn structural_equality(py: Python<'_>, cfg1: &Bound<'_, PyAny>, cfg2: &Bound<'_, PyAny>) -> PyResult<bool> {
        let raw = |obj: &Bound<'_, PyAny>| {
            let (tree, id) = view_of(obj)?;
            read(py, &tree, |cfg| {
                node_to_py(py, &tree, cfg, id, &Plain {
                    resolve: false,
                    throw_on_missing: false,
                    enum_to_str: false,
                    structs: StructMode::Raw,
                })
            })
        };
        raw(cfg1)?.bind(py).eq(raw(cfg2)?)
    }

    /// Check the stored marker without resolving interpolations or calling resolvers.
    #[staticmethod]
    #[pyo3(signature = (cfg, key=None))]
    fn is_missing(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        key: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        let Some(key) = key else {
            if let Ok((tree, id)) = node_of(cfg) {
                return read(py, &tree, |cfg| Ok(cfg.is_missing(id)));
            }
            return Ok(cfg.is_instance_of::<PyString>()
                && cfg.eq("???")?
                && !super::escaped_missing(cfg)?
                && !cfg.is_instance(&py.import("enum")?.getattr("Enum")?)?);
        };
        let (tree, id) = view_of(cfg)?;
        let name = item_name(cfg, key)?;
        read(py, &tree, |cfg| {
            Ok(cfg.child(id, &name).is_some_and(|child| cfg.is_missing(child)))
        })
    }

    /// Whether the value at `key` is an interpolation.
    #[staticmethod]
    fn is_interpolation(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let (tree, id) = view_of(cfg)?;
        let name = item_name(cfg, key)?;
        read(py, &tree, |cfg| {
            Ok(cfg
                .child(id, &name)
                .is_some_and(|child| cfg.is_interpolation(child)))
        })
    }

    #[staticmethod]
    #[pyo3(signature = (cfg, value))]
    fn set_readonly(py: Python<'_>, cfg: &Bound<'_, PyAny>, value: Option<bool>) -> PyResult<()> {
        set_flag(py, cfg, "readonly", value)
    }

    #[staticmethod]
    fn is_readonly(py: Python<'_>, cfg: &Bound<'_, PyAny>) -> PyResult<Option<bool>> {
        get_flag(py, cfg, "readonly")
    }

    #[staticmethod]
    #[pyo3(signature = (cfg, value))]
    fn set_struct(py: Python<'_>, cfg: &Bound<'_, PyAny>, value: Option<bool>) -> PyResult<()> {
        set_flag(py, cfg, "struct", value)
    }

    #[staticmethod]
    fn is_struct(py: Python<'_>, cfg: &Bound<'_, PyAny>) -> PyResult<Option<bool>> {
        get_flag(py, cfg, "struct")
    }

    /// Convert a config to plain dicts and lists.
    #[staticmethod]
    #[pyo3(signature = (cfg, *, resolve=false, throw_on_missing=false, enum_to_str=false, structured_config_mode=None))]
    fn to_container(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        resolve: bool,
        throw_on_missing: bool,
        enum_to_str: bool,
        structured_config_mode: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let (tree, id) = view_of(cfg)?;
        let structs = match structured_config_mode {
            None => StructMode::Dict,
            Some(mode) => match mode.getattr("name")?.extract::<String>()?.as_str() {
                "DICT" => StructMode::Dict,
                "DICT_CONFIG" => StructMode::DictConfig,
                "INSTANTIATE" => StructMode::Instantiate,
                other => {
                    return Err(PyValueError::new_err(format!(
                        "Unknown structured_config_mode: {other}"
                    )));
                }
            },
        };
        let mode = Plain {
            resolve,
            throw_on_missing,
            enum_to_str,
            structs,
        };
        read(py, &tree, |cfg| node_to_py(py, &tree, cfg, id, &mode))
    }

    /// Dump a config as YAML. A dict, a list or a structured config is made a config
    /// first.
    #[staticmethod]
    #[pyo3(signature = (cfg, *, resolve=false, sort_keys=false))]
    fn to_yaml(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        resolve: bool,
        sort_keys: bool,
    ) -> PyResult<String> {
        let created;
        let cfg = if Self::is_config(cfg) {
            cfg
        } else {
            created = Self::create(py, Some(cfg), None, None)?;
            created.bind(py)
        };
        let (tree, id) = view_of(cfg)?;
        read(py, &tree, |cfg| {
            cfg.to_yaml(id, resolve, sort_keys).map_err(to_py_err)
        })
    }

    /// Merge configs, dicts or lists into a new config. Later ones take precedence.
    #[staticmethod]
    #[pyo3(signature = (*configs))]
    fn merge(py: Python<'_>, configs: &Bound<'_, PyTuple>) -> PyResult<Py<PyAny>> {
        let objects = match configs.iter().next().as_ref().and_then(|obj| view_of(obj).ok()) {
            Some((tree,id)) => super::allows_objects(py, &tree, id)?,
            None => false,
        };
        let configs: Vec<Config> = configs
            .iter()
            .map(|cfg| if objects && !Self::is_config(&cfg) {
                Config::from_input(&TypeSpec::any(), &to_input_with(&cfg, true)?).map_err(to_py_err)
            } else { to_config(&cfg) })
            .collect::<PyResult<_>>()?;
        let refs: Vec<&Config> = configs.iter().collect();
        let merged = Config::merge(&refs, ListMergeMode::Replace).map_err(to_py_err)?;
        new_config(py, merged)
    }

    #[staticmethod]
    fn is_config(obj: &Bound<'_, PyAny>) -> bool {
        obj.is_instance_of::<PyDictConfig>() || Self::is_sequence(obj)
    }

    #[staticmethod]
    fn is_tuple(obj: &Bound<'_, PyAny>) -> bool {
        obj.is_instance_of::<PyTupleConfig>()
    }

    #[staticmethod]
    fn is_sequence(obj: &Bound<'_, PyAny>) -> bool {
        Self::is_tuple(obj) || Self::is_list(obj)
    }

    #[staticmethod]
    fn is_dict(obj: &Bound<'_, PyAny>) -> bool {
        obj.is_instance_of::<PyDictConfig>()
    }

    #[staticmethod]
    fn is_list(obj: &Bound<'_, PyAny>) -> bool {
        obj.is_instance_of::<PyListConfig>()
    }

    /// Select a value by key path such as `a.b[0]`. Returns `default` if the path does
    /// not exist or the value is missing.
    #[staticmethod]
    /// With `throw_on_resolution_failure` off, an interpolation that fails gives
    /// `default` as well.
    #[pyo3(signature = (cfg, key, *, default=None, throw_on_resolution_failure=true, throw_on_missing=false))]
    fn select(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        key: &str,
        default: Option<Py<PyAny>>,
        throw_on_resolution_failure: bool,
        throw_on_missing: bool,
    ) -> PyResult<Py<PyAny>> {
        let (tree, id) = view_of(cfg)?;
        read(py, &tree, |cfg| {
            let found = match cfg.select_node(id, key, throw_on_missing, false) {
                Err(error)
                    if !throw_on_resolution_failure && error.kind.is_interpolation_resolution() =>
                {
                    None
                }
                other => other.map_err(to_py_err)?,
            };
            match found {
                Some(Resolved::Node(node)) if cfg.is_missing(node) => {
                    Ok(default.unwrap_or_else(|| py.None()))
                }
                Some(resolved) => resolved_to_py(py, &tree, cfg, id, resolved),
                None => Ok(default.unwrap_or_else(|| py.None())),
            }
        })
    }

    /// Set the value at a key path such as `a.b[0]`, creating dicts on the way.
    #[staticmethod]
    #[pyo3(signature = (cfg, key, value=None, *, merge=true, force_add=false))]
    fn update(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        key: &str,
        value: Option<&Bound<'_, PyAny>>,
        merge: bool,
        force_add: bool,
    ) -> PyResult<()> {
        let (tree, id) = view_of(cfg)?;
        let value = match value {
            Some(value) => to_input(value)?,
            None => ConfigValue::Null.into(),
        };
        let mut owner = tree.bind(py).try_borrow_mut()?;
        let cfg = &mut owner.cfg;
        cfg.update_input(id, key, &value, merge, force_add)
            .map_err(|err| super::error_at(py, cfg, id, key, err))
    }

    /// A node that holds one value and has no parent. With the `allow_objects`
    /// flag, a value that is not a boolean, a number or a string is kept as it is.
    #[staticmethod]
    #[pyo3(signature = (value=None, flags=None))]
    fn _any_node(
        py: Python<'_>,
        value: Option<&Bound<'_, PyAny>>,
        flags: Option<HashMap<String, bool>>,
    ) -> PyResult<Py<PyAny>> {
        let flags = flags.unwrap_or_default();
        let objects = flags.get("allow_objects") == Some(&true);
        let content = match value {
            None => ConfigValue::Null,
            Some(value) => match to_value(value) {
                Ok(ConfigValue::Dict(_) | ConfigValue::List(_)) | Err(_) if objects => {
                    ConfigValue::Object(opaque(value)?)
                }
                other => other?,
            },
        };
        let mut items = ConfigDict::new();
        items.insert("value".to_string(), content);
        let mut cfg = Config::new(ConfigValue::Dict(items)).map_err(to_py_err)?;
        let node = cfg.child(cfg.root(), "value").expect("the item was just added");
        cfg.set_parent(node, None);
        cfg.set_key(node, None);
        for (name, value) in flags {
            cfg.set_flag(node, &name, Some(value));
        }
        let tree = Py::new(py, PyTree::new(cfg))?;
        read(py, &tree, |cfg| any_view(py, tree.clone_ref(py), cfg, node))
    }

    /// Replace the interpolations of a config with their values.
    #[staticmethod]
    fn resolve(py: Python<'_>, cfg: &Bound<'_, PyAny>) -> PyResult<()> {
        let (tree, id) = view_of(cfg).map_err(|_| PyValueError::new_err(
            format!("Invalid config type ({})", cfg.get_type().name().unwrap())
        ))?;
        // Read first, so that a resolver can use the config it is called for.
        let values = read(py, &tree, |cfg| {
            cfg.resolved_interpolations(id).map_err(to_py_err)
        })?;
        write(py, &tree, |cfg| cfg.set_resolved(&values))
    }

    /// Register a resolver under the name OmegaConf 2.4 gives this call. The
    /// annotations of the resolver are not checked, whatever `annotation_validation` is.
    #[staticmethod]
    #[pyo3(signature = (name, resolver, *, replace=false, use_cache=false, annotation_validation=None))]
    fn register_resolver(
        py: Python<'_>,
        name: &str,
        resolver: Py<PyAny>,
        replace: bool,
        use_cache: bool,
        annotation_validation: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let _ = annotation_validation;
        Self::register_new_resolver(py, name, resolver, replace, use_cache)
    }

    /// Register a callable as the resolver behind `${name:arg1,arg2}`.
    ///
    /// The callable receives the arguments as plain values. A callable with a
    /// parameter named `_parent_`, `_node_` or `_root_` also receives the container
    /// that holds the interpolation, its node, or the root of its config.
    #[staticmethod]
    #[pyo3(signature = (name, resolver, *, replace=false, use_cache=false))]
    fn register_new_resolver(
        py: Python<'_>,
        name: &str,
        resolver: Py<PyAny>,
        replace: bool,
        use_cache: bool,
    ) -> PyResult<()> {
        let parameters = py
            .import("inspect")?
            .call_method1("signature", (&resolver,))?
            .getattr("parameters")?;
        let takes = |special: &str| parameters.contains(special);
        let (parent, node, root) = (takes("_parent_")?, takes("_node_")?, takes("_root_")?);
        let call = move |ctx: &ResolverContext<'_>, args: &[ConfigValue]| -> PyResult<ConfigValue> {
            Python::attach(|py| {
                let args: Vec<Py<PyAny>> = args
                    .iter()
                    .map(|arg| super::scalar_to_py(py, arg))
                    .collect::<PyResult<_>>()?;
                let nodes = PyDict::new(py);
                if parent || node || root {
                    let cfg = ctx.config;
                    let tree = active_tree(py, cfg).ok_or_else(|| {
                        PyValueError::new_err(
                            "This resolver takes a node of the config, which is not available here",
                        )
                    })?;
                    let view = |id| any_view(py, tree.clone_ref(py), cfg, id);
                    if parent {
                        nodes.set_item("_parent_", ctx.parent().map(view).transpose()?)?;
                    }
                    if node {
                        nodes.set_item("_node_", view(ctx.node)?)?;
                    }
                    if root {
                        nodes.set_item("_root_", view(cfg.root_of(ctx.node))?)?;
                    }
                }
                let out = resolver.call(py, PyTuple::new(py, args)?, Some(&nodes))?;
                // Expanding a returned parent would evaluate this resolver again.
                if let Ok((tree, _)) = view_of(out.bind(py)) {
                    if active_tree(py, ctx.config).is_some_and(|active| active.is(&tree)) {
                        return Ok(ConfigValue::Object(opaque(out.bind(py))?));
                    }
                }
                // A resolver can return a value of any type.
                to_value_with(out.bind(py), true)
            })
        };
        register_resolver(
            name,
            move |ctx, args| {
                call(ctx, args).map(Resolved::Value).map_err(|error| {
                    Python::attach(|py| {
                        let kind = error
                            .get_type(py)
                            .name()
                            .map_or_else(|_| "Exception".to_string(), |name| name.to_string());
                        OmegaConfError::new(
                            ErrorKind::InterpolationResolution,
                            format!(
                                "{kind} raised while resolving interpolation: {}",
                                error.value(py)
                            ),
                        )
                    })
                })
            },
            replace,
            use_cache,
        )
        .map_err(to_py_err)
    }

    #[staticmethod]
    fn has_resolver(name: &str) -> bool {
        has_resolver(name)
    }

    /// Remove a resolver. Returns whether it was registered.
    #[staticmethod]
    fn clear_resolver(name: &str) -> bool {
        clear_resolver(name)
    }

    /// Remove every custom resolver and restore the built-in ones.
    #[staticmethod]
    fn clear_resolvers() {
        clear_resolvers()
    }
}

/// The name of a dict key or the position of a list index, for a child lookup.
fn item_name(cfg: &Bound<'_, PyAny>, key: &Bound<'_, PyAny>) -> PyResult<String> {
    if PyOmegaConf::is_sequence(cfg) {
        let index: isize = key.extract()?;
        let position = if index < 0 {
            index + cfg.len()? as isize
        } else {
            index
        };
        return Ok(position.to_string());
    }
    if let Ok(dict) = cfg.cast::<PyDictConfig>() {
        return Ok(dict.get().normalize(cfg.py(), key)?.0);
    }
    Ok(key_of(key)?.0)
}

fn get_flag(py: Python<'_>, cfg: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<bool>> {
    let (tree, id) = node_of(cfg)?;
    read(py, &tree, |cfg| Ok(cfg.get_flag(id, name)))
}

fn set_flag(
    py: Python<'_>,
    cfg: &Bound<'_, PyAny>,
    name: &str,
    value: Option<bool>,
) -> PyResult<()> {
    let (tree, id) = node_of(cfg)?;
    write(py, &tree, |cfg| {
        cfg.set_flag(id, name, value);
        Ok(())
    })
}
