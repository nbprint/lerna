// Copyright (c) Lerna Contributors. All Rights Reserved
//! OmegaConf main API bindings

use std::collections::HashMap;
use std::path::PathBuf;

use pyo3::exceptions::{PyIOError, PyNotImplementedError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple, PyType};

use lerna::config::{ConfigDict, ConfigValue};
use lerna::omegaconf::{
    clear_resolver, clear_resolvers, has_resolver, register_resolver, Config, ErrorKind,
    ListMergeMode, NodeId, ObjectType, OmegaConfError, Resolved, TypeSpec,
};

use super::schema::{self, to_input};
use super::{
    key_of, leaf_to_py, new_config, node_view, read, resolved_to_py, to_py_err, to_value, view_of,
    write, MissingMandatoryValue, PyDictConfig, PyListConfig, PyTree,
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
fn to_config(obj: &Bound<'_, PyAny>) -> PyResult<Config> {
    if let Ok((tree, id)) = view_of(obj) {
        let whole = read(obj.py(), &tree, |cfg| {
            Ok((cfg.root() == id).then(|| cfg.clone()))
        })?;
        if let Some(cfg) = whole {
            return Ok(cfg);
        }
    }
    Config::from_input(&TypeSpec::any(), &to_input(obj)?).map_err(to_py_err)
}

/// How `to_container` returns the instances of structured configs.
#[derive(Clone, Copy, PartialEq)]
enum StructMode {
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
            Resolved::Value(value) => config_value_to_py(py, &value),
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
        return Ok(list.into_any().unbind());
    }
    if mode.enum_to_str && matches!(cfg.object_type(id), Some(ObjectType::Enum(_))) {
        as_written(id)
    } else {
        leaf_to_py(py, cfg, id)
    }
}

/// Python-facing OmegaConf class with static methods
#[pyclass(name = "OmegaConf")]
pub struct PyOmegaConf;

/// The path of a file given as a `str` or a `pathlib.Path`.
fn file_path(file: &Bound<'_, PyAny>) -> PyResult<PathBuf> {
    file.extract()
        .map_err(|_| PyTypeError::new_err("Unexpected file type"))
}

#[pymethods]
impl PyOmegaConf {
    /// Create a config from a dict, a list, a YAML string or another config.
    #[staticmethod]
    #[pyo3(signature = (obj=None))]
    fn create(py: Python<'_>, obj: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        let cfg = match obj {
            None => Config::new(ConfigValue::Dict(ConfigDict::new())),
            Some(obj) => match obj.cast::<PyString>() {
                Ok(yaml) => Config::from_yaml(&yaml.to_string()),
                Err(_) => Config::from_input(&TypeSpec::any(), &to_input(obj)?),
            },
        };
        new_config(py, cfg.map_err(to_py_err)?)
    }

    /// Create a config from a dataclass or attrs class, or an instance of one.
    #[staticmethod]
    fn structured(py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Self::create(py, Some(obj))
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
            } else if obj.is_instance_of::<PyList>() || obj.is_instance_of::<PyTuple>() {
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

    /// Whether the value at `key` is missing, directly or through an interpolation.
    #[staticmethod]
    fn is_missing(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        key: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let (tree, id) = view_of(cfg)?;
        let name = item_name(cfg, key)?;
        read(py, &tree, |cfg| {
            let Some(child) = cfg.child(id, &name) else {
                return Ok(false);
            };
            Ok(match cfg.deref(child) {
                Ok(_) => false,
                Err(error) => matches!(
                    error.kind,
                    ErrorKind::MissingMandatoryValue | ErrorKind::InterpolationToMissingValue
                ),
            })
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

    /// Dump a config as YAML.
    #[staticmethod]
    #[pyo3(signature = (cfg, *, resolve=false, sort_keys=false))]
    fn to_yaml(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        resolve: bool,
        sort_keys: bool,
    ) -> PyResult<String> {
        let (tree, id) = view_of(cfg)?;
        read(py, &tree, |cfg| {
            cfg.to_yaml(id, resolve, sort_keys).map_err(to_py_err)
        })
    }

    /// Merge configs, dicts or lists into a new config. Later ones take precedence.
    #[staticmethod]
    #[pyo3(signature = (*configs))]
    fn merge(py: Python<'_>, configs: &Bound<'_, PyTuple>) -> PyResult<Py<PyAny>> {
        let configs: Vec<Config> = configs
            .iter()
            .map(|cfg| to_config(&cfg))
            .collect::<PyResult<_>>()?;
        let refs: Vec<&Config> = configs.iter().collect();
        let merged = Config::merge(&refs, ListMergeMode::Replace).map_err(to_py_err)?;
        new_config(py, merged)
    }

    #[staticmethod]
    fn is_config(obj: &Bound<'_, PyAny>) -> bool {
        obj.is_instance_of::<PyDictConfig>() || obj.is_instance_of::<PyListConfig>()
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
    #[pyo3(signature = (cfg, key, *, default=None, throw_on_missing=false))]
    fn select(
        py: Python<'_>,
        cfg: &Bound<'_, PyAny>,
        key: &str,
        default: Option<Py<PyAny>>,
        throw_on_missing: bool,
    ) -> PyResult<Py<PyAny>> {
        let (tree, id) = view_of(cfg)?;
        read(py, &tree, |cfg| {
            let found = cfg
                .select_node(id, key, throw_on_missing, false)
                .map_err(to_py_err)?;
            match found {
                Some(Resolved::Node(node)) if cfg.is_missing(node) => {
                    Ok(default.unwrap_or_else(|| py.None()))
                }
                Some(resolved) => resolved_to_py(py, &tree, cfg, resolved),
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
        write(py, &tree, |cfg| {
            cfg.update_input(id, key, &value, merge, force_add)
        })
    }

    /// Replace the interpolations of a config with their values.
    #[staticmethod]
    fn resolve(py: Python<'_>, cfg: &Bound<'_, PyAny>) -> PyResult<()> {
        let (tree, id) = view_of(cfg)?;
        write(py, &tree, |cfg| cfg.resolve(id))
    }

    /// Register a callable as the resolver behind `${name:arg1,arg2}`.
    ///
    /// The callable receives the arguments as plain values. Resolvers that take
    /// `_parent_`, `_node_` or `_root_` are not supported.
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
        for special in ["_parent_", "_node_", "_root_"] {
            if parameters.contains(special)? {
                return Err(PyNotImplementedError::new_err(format!(
                    "resolver '{name}' takes '{special}', which is not supported"
                )));
            }
        }
        let call = move |args: &[ConfigValue]| -> PyResult<ConfigValue> {
            Python::attach(|py| {
                let args: Vec<Py<PyAny>> = args
                    .iter()
                    .map(|arg| config_value_to_py(py, arg))
                    .collect::<PyResult<_>>()?;
                let out = resolver.call1(py, PyTuple::new(py, args)?)?;
                to_value(out.bind(py))
            })
        };
        register_resolver(
            name,
            move |_, args| {
                call(args).map(Resolved::Value).map_err(|error| {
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
    if cfg.is_instance_of::<PyListConfig>() {
        let index: isize = key.extract()?;
        let position = if index < 0 {
            index + cfg.len()? as isize
        } else {
            index
        };
        return Ok(position.to_string());
    }
    Ok(key_of(key)?.0)
}

fn get_flag(py: Python<'_>, cfg: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<bool>> {
    let (tree, id) = view_of(cfg)?;
    read(py, &tree, |cfg| Ok(cfg.get_flag(id, name)))
}

fn set_flag(
    py: Python<'_>,
    cfg: &Bound<'_, PyAny>,
    name: &str,
    value: Option<bool>,
) -> PyResult<()> {
    let (tree, id) = view_of(cfg)?;
    write(py, &tree, |cfg| {
        cfg.set_flag(id, name, value);
        Ok(())
    })
}
