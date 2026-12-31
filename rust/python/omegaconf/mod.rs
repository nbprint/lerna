// Copyright (c) Lerna Contributors. All Rights Reserved
//! OmegaConf Python bindings
//!
//! `DictConfig` and `ListConfig` are views: each holds the config tree it belongs to
//! and the node it shows, so that `cfg.a.b = 1` changes `cfg`.

mod context;
mod dictconfig;
mod listconfig;
mod copy;
mod node;
mod omegaconf;
mod schema;
mod tupleconfig;

pub use context::PyFlagOverride;
pub use dictconfig::PyDictConfig;
pub use listconfig::PyListConfig;
pub use tupleconfig::PyTupleConfig;
pub use omegaconf::{PyConfigValue, PyOmegaConf};

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;

use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use pyo3::types::{PyWeakrefMethods, PyWeakrefReference};

use lerna::config::{ConfigDict, ConfigValue, Opaque};
use lerna::omegaconf::{
    Config, ErrorKind, NodeId, ObjectType, OmegaConfError, Resolved, Type, TypeSpec,
};

use crate::config::config_value_to_py;

create_exception!(omegaconf, OmegaConfBaseException, PyException);
create_exception!(omegaconf, MissingMandatoryValue, OmegaConfBaseException);
create_exception!(omegaconf, ValidationError, OmegaConfBaseException);
create_exception!(omegaconf, ReadonlyConfigError, OmegaConfBaseException);
create_exception!(omegaconf, GrammarParseError, OmegaConfBaseException);
create_exception!(
    omegaconf,
    InterpolationResolutionError,
    OmegaConfBaseException
);
create_exception!(
    omegaconf,
    UnsupportedInterpolationType,
    InterpolationResolutionError
);
create_exception!(
    omegaconf,
    InterpolationKeyError,
    InterpolationResolutionError
);
create_exception!(
    omegaconf,
    InterpolationToMissingValueError,
    InterpolationResolutionError
);
create_exception!(
    omegaconf,
    InterpolationValidationError,
    InterpolationResolutionError
);

/// `yaml.YAMLError`, the base of what `omegaconf` raises for bad YAML. It is only
/// available when PyYAML is installed.
fn yaml_error(py: Python<'_>, message: &str) -> PyResult<PyErr> {
    let error = py.import("yaml")?.getattr("YAMLError")?.call1((message,))?;
    Ok(PyErr::from_value(error))
}

fn attribute_error(py: Python<'_>, error: PyErr) -> PyErr {
    let source = error.value(py);
    let message = source.getattr("args").and_then(|args| args.get_item(0));
    let Ok(message) = message else { return error };
    let attr = config_error(py, "ConfigAttributeError", message.to_string());
    for name in ["full_key", "object_type"] {
        if let Ok(value) = source.getattr(name) {
            let _ = attr.value(py).setattr(name, value);
        }
    }
    attr
}

fn config_error(py: Python<'_>, name: &str, message: String) -> PyErr {
    match schema::helper(py).and_then(|module| module.call_method1(name, (message,))) {
        Ok(value) => PyErr::from_value(value),
        Err(err) => err,
    }
}

/// Include the containing node's Python type and the key that failed.
fn error_at(py: Python<'_>, cfg: &Config, id: NodeId, key: &str, mut error: OmegaConfError) -> PyErr {
    let mut parent = id;
    let path = lerna::omegaconf::split_key(key);
    for part in path.iter().take(path.len().saturating_sub(1)) {
        let Some(child) = cfg.child(parent, part) else { break };
        parent = child;
    }
    let object = match cfg.object_type(parent) {
        Some(ObjectType::Struct(reference)) => schema::struct_class(py, reference),
        _ => None,
    }.unwrap_or_else(|| if cfg.is_list(parent) {
        py.get_type::<PyList>().into_any().unbind()
    } else {
        py.get_type::<PyDict>().into_any().unbind()
    });
    let base = cfg.full_key(id);
    let full_key = if base.is_empty() { key.to_string() } else if cfg.is_list(id) {
        format!("{base}[{key}]")
    } else {
        format!("{base}.{key}")
    };
    let full_key = error.full_key.take().filter(|path| path.len() > full_key.len()).unwrap_or(full_key);
    let name = object.bind(py).getattr("__name__").map(|s| s.to_string()).unwrap_or_default();
    error.message.push_str(&format!("\n    full_key: {full_key}\n    object_type={name}"));
    let err = to_py_err(error);
    let value = err.value(py);
    let _ = value.setattr("full_key", full_key);
    let _ = value.setattr("object_type", object);
    err
}

/// Raise the Python exception that matches an error of the Rust implementation.
pub(crate) fn to_py_err(error: OmegaConfError) -> PyErr {
    let message = error.message;
    match error.kind {
        ErrorKind::MissingMandatoryValue => MissingMandatoryValue::new_err(message),
        ErrorKind::Validation => ValidationError::new_err(message),
        ErrorKind::Readonly => ReadonlyConfigError::new_err(message),
        ErrorKind::ConfigKey => Python::attach(|py| config_error(py, "ConfigKeyError", message)),
        ErrorKind::ConfigType => Python::attach(|py| config_error(py, "ConfigTypeError", message)),
        ErrorKind::Type => PyTypeError::new_err(message),
        ErrorKind::ConfigIndex => Python::attach(|py| config_error(py, "ConfigIndexError", message)),
        ErrorKind::ConfigValue => PyValueError::new_err(message),
        ErrorKind::Yaml => Python::attach(|py| yaml_error(py, &message))
            .unwrap_or_else(|_| PyValueError::new_err(message)),
        ErrorKind::GrammarParse => GrammarParseError::new_err(message),
        ErrorKind::InterpolationResolution => InterpolationResolutionError::new_err(message),
        ErrorKind::UnsupportedInterpolationType => UnsupportedInterpolationType::new_err(message),
        ErrorKind::InterpolationKey => InterpolationKeyError::new_err(message),
        ErrorKind::InterpolationToMissingValue => {
            InterpolationToMissingValueError::new_err(message)
        }
        ErrorKind::InterpolationValidation => InterpolationValidationError::new_err(message),
    }
}

/// A config tree shared by the views on its nodes.
#[pyclass(name = "_ConfigTree")]
pub struct PyTree {
    pub cfg: Config,
    // Resolver results have a separate tree and no slot in the source container.
    computed_parent: Option<Py<PyAny>>,
    // Views own the tree, so the reverse links must not keep them alive.
    views: Mutex<HashMap<NodeId, Py<PyWeakrefReference>>>,
    /// Set once the nodes of this tree have moved into another tree: that tree, and
    /// the offset that was added to the ids.
    moved: Option<(Py<PyTree>, usize)>,
    /// Python values that lerna keeps with the config. A copy does not have them.
    attributes: PyOnceLock<Py<PyDict>>,
}

impl PyTree {
    pub(crate) fn new(cfg: Config) -> Self {
        Self {
            cfg,
            computed_parent: None,
            views: Mutex::default(),
            moved: None,
            attributes: PyOnceLock::new(),
        }
    }
}

/// The dict of Python values kept with a tree.
pub(crate) fn attributes(py: Python<'_>, tree: &Py<PyTree>) -> PyResult<Py<PyDict>> {
    // A resolver asks for them while its config is being read.
    let tree = tree.bind(py).try_borrow()?;
    Ok(tree
        .attributes
        .get_or_init(py, || PyDict::new(py).unbind())
        .clone_ref(py))
}

/// Move the nodes of tree `source` into tree `target`, and return what is added to
/// their ids.
pub(crate) fn adopt(py: Python<'_>, target: &Py<PyTree>, source: &Py<PyTree>) -> PyResult<usize> {
    let mut into = target.bind(py).try_borrow_mut()?;
    let mut from = source.bind(py).try_borrow_mut()?;
    let empty = Config::new(ConfigValue::Dict(Default::default())).map_err(to_py_err)?;
    let offset = into.cfg.absorb(std::mem::replace(&mut from.cfg, empty));
    into.views.get_mut().unwrap().extend(
        from.views.get_mut().unwrap().drain().map(|(id, view)| (id.offset(offset), view)),
    );
    from.moved = Some((target.clone_ref(py), offset));
    Ok(offset)
}

/// The tree and the node of a DictConfig, a ListConfig or a ValueNode.
pub(crate) fn node_of(obj: &Bound<'_, PyAny>) -> PyResult<(Py<PyTree>, NodeId)> {
    match obj.cast::<node::PyValueNode>() {
        Ok(node) => node.get().at(obj.py()),
        Err(_) => view_of(obj),
    }
}

/// The tree that holds a node now, and its id there. A tree gives its nodes to
/// another tree when one of them gets a parent in that tree.
pub(crate) fn locate(py: Python<'_>, tree: &Py<PyTree>, id: NodeId) -> PyResult<(Py<PyTree>, NodeId)> {
    let mut tree = tree.clone_ref(py);
    let mut id = id;
    loop {
        let next = match &tree.bind(py).try_borrow()?.moved {
            Some((to, offset)) => (to.clone_ref(py), id.offset(*offset)),
            None => break,
        };
        (tree, id) = next;
    }
    Ok((tree, id))
}

/// Base class of DictConfig and ListConfig, for `isinstance(obj, Container)`.
#[pyclass(name = "Container", subclass, frozen, weakref)]
pub struct PyContainer {}

#[pymethods]
impl PyContainer {
    #[new]
    fn new() -> Self {
        Self {}
    }
}

/// The tree and node behind a DictConfig or a ListConfig.
pub(crate) fn view_of(obj: &Bound<'_, PyAny>) -> PyResult<(Py<PyTree>, NodeId)> {
    let py = obj.py();
    if let Ok(dict) = obj.cast::<PyDictConfig>() {
        dict.get().at(py)
    } else if let Ok(list) = obj.cast::<PyListConfig>() {
        list.get().at(py)
    } else if let Ok(tuple) = obj.cast::<PyTupleConfig>() {
        tuple.get().at(py)
    } else {
        Err(PyTypeError::new_err(format!(
            "Expected a DictConfig or a ListConfig, got {}",
            obj.get_type().name()?
        )))
    }
}

thread_local! {
    /// The trees whose configs are being read, innermost last, each with the
    /// address of its config.
    static ACTIVE: RefCell<Vec<(Py<PyTree>, usize)>> = const { RefCell::new(Vec::new()) };
}

/// Marks a tree as being read until it is dropped.
struct Active;

impl Active {
    fn enter(py: Python<'_>, tree: &Py<PyTree>, cfg: &Config) -> Self {
        let address = std::ptr::from_ref(cfg) as usize;
        ACTIVE.with(|active| active.borrow_mut().push((tree.clone_ref(py), address)));
        Active
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.with(|active| active.borrow_mut().pop());
    }
}

/// The tree that holds `cfg`, when `cfg` is being read through [`read`]. A resolver
/// uses this to hand the nodes of the config it is called for to Python.
pub(crate) fn active_tree(py: Python<'_>, cfg: &Config) -> Option<Py<PyTree>> {
    let address = std::ptr::from_ref(cfg) as usize;
    ACTIVE.with(|active| {
        active
            .borrow()
            .iter()
            .rev()
            .find(|(_, held)| *held == address)
            .map(|(tree, _)| tree.clone_ref(py))
    })
}

/// Run `f` on the config of a tree.
pub(crate) fn read<T>(
    py: Python<'_>,
    tree: &Py<PyTree>,
    f: impl FnOnce(&Config) -> PyResult<T>,
) -> PyResult<T> {
    let borrowed = tree.bind(py).try_borrow()?;
    let _active = Active::enter(py, tree, &borrowed.cfg);
    f(&borrowed.cfg)
}

/// Run `f` on the config of a tree, to change it. This fails while the config is
/// being read, such as from a resolver called by that config.
pub(crate) fn write<T>(
    py: Python<'_>,
    tree: &Py<PyTree>,
    f: impl FnOnce(&mut Config) -> Result<T, OmegaConfError>,
) -> PyResult<T> {
    f(&mut tree.bind(py).try_borrow_mut()?.cfg).map_err(to_py_err)
}

/// A DictConfig or ListConfig for a container node.
pub(crate) fn node_view(
    py: Python<'_>,
    tree: Py<PyTree>,
    cfg: &Config,
    id: NodeId,
) -> PyResult<Py<PyAny>> {
    let owner = tree.bind(py).try_borrow()?;
    if let Some(view) = owner.views.lock().unwrap().get(&id).and_then(|weak| weak.bind(py).upgrade()) {
        return Ok(view.unbind());
    }
    let base = PyClassInitializer::from(PyContainer {});
    let tree = tree.clone_ref(py);
    let view = if cfg.is_dict(id) {
        Py::new(py, base.add_subclass(PyDictConfig { tree, id }))?.into_any()
    } else if cfg.is_tuple(id) {
        Py::new(py, base.add_subclass(PyTupleConfig(PyListConfig { tree, id })))?.into_any()
    } else {
        Py::new(py, base.add_subclass(PyListConfig { tree, id }))?.into_any()
    };
    let weak = PyWeakrefReference::new(view.bind(py))?.unbind();
    let mut views = owner.views.lock().unwrap();
    if let Some(existing) = views.get(&id).and_then(|weak| weak.bind(py).upgrade()) {
        return Ok(existing.unbind());
    }
    views.insert(id, weak);
    Ok(view)
}

/// A DictConfig or ListConfig for a new config.
pub(crate) fn new_config(py: Python<'_>, cfg: Config) -> PyResult<Py<PyAny>> {
    let root = cfg.root();
    let tree = Py::new(py, PyTree::new(cfg))?;
    read(py, &tree.clone_ref(py), |cfg| {
        node_view(py, tree, cfg, root)
    })
}

/// The Python object for what a read returned: a view for a container, a plain value
/// otherwise. A container computed by a resolver is a new read-only config.
pub(crate) fn resolved_to_py(
    py: Python<'_>,
    tree: &Py<PyTree>,
    cfg: &Config,
    parent: NodeId,
    resolved: Resolved,
) -> PyResult<Py<PyAny>> {
    match resolved {
        Resolved::Node(id) if cfg.is_container(id) && !cfg.is_none(id) => {
            node_view(py, tree.clone_ref(py), cfg, id)
        }
        Resolved::Node(id) => leaf_to_py(py, cfg, id),
        Resolved::Value(value @ (ConfigValue::Dict(_) | ConfigValue::List(_))) => {
            let mut computed = Config::new(value).map_err(to_py_err)?;
            computed.set_flag(computed.root(), "readonly", Some(true));
            let root = computed.root();
            let mut owner = PyTree::new(computed);
            owner.computed_parent = Some(node_view(py, tree.clone_ref(py), cfg, parent)?);
            let result = Py::new(py, owner)?;
            read(py, &result, |cfg| node_view(py, result.clone_ref(py), cfg, root))
        }
        Resolved::Value(value) => scalar_to_py(py, &value),
    }
}

// Keep the escaped spelling in the tree for YAML and unresolved comparisons.
pub(crate) fn scalar_to_py(py: Python<'_>, value: &ConfigValue) -> PyResult<Py<PyAny>> {
    if let Some(literal) = value.escaped_missing() {
        return Ok(schema::helper(py)?
            .call_method1("_EscapedMissing", (literal,))?
            .unbind());
    }
    config_value_to_py(py, value)
}

fn escaped_missing(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(!obj.is_exact_instance_of::<PyString>()
        && obj.is_instance(&schema::helper(obj.py())?.getattr("_EscapedMissing")?)?)
}

/// The Python object for a node that is not a container. An enum member is returned
/// as the member of its Python enum.
pub(crate) fn leaf_to_py(py: Python<'_>, cfg: &Config, id: NodeId) -> PyResult<Py<PyAny>> {
    let value = cfg.to_container(id, false, false).map_err(to_py_err)?;
    if let (Some(ObjectType::Enum(reference)), ConfigValue::String(name)) =
        (cfg.object_type(id), &value)
    {
        return schema::enum_member(py, reference, name);
    }
    if let (Type::Path, ConfigValue::String(path)) = (&cfg.spec(id).ty, &value) {
        if !cfg.is_missing(id) && !cfg.is_interpolation(id) {
            return Ok(schema::helper(py)?
                .getattr("pathlib")?
                .call_method1("Path", (path,))?
                .unbind());
        }
    }
    scalar_to_py(py, &value)
}

/// The name a dict key is stored under and, for a key that is not a string, the key.
pub(crate) fn key_of(key: &Bound<'_, PyAny>) -> PyResult<(String, Option<ConfigValue>)> {
    if let Ok(name) = key.cast::<PyString>() {
        // The content of the string, which is not what str() gives for a string enum.
        return Ok((name.to_cow()?.into_owned(), None));
    }
    let typed = if key.is_instance_of::<PyBool>() {
        ConfigValue::Bool(key.extract()?)
    } else if key.is_instance_of::<PyInt>() {
        ConfigValue::Int(key.extract()?)
    } else if key.is_instance_of::<PyFloat>() {
        ConfigValue::Float(key.extract()?)
    } else if key.is_instance_of::<pyo3::types::PyBytes>() || schema::is_enum_member(key)? {
        // Distinguish opaque keys even when an enum defines a custom repr.
        let name = if key.is_instance_of::<pyo3::types::PyBytes>() {
            key.repr()?.to_string()
        } else {
            let cls = key.get_type();
            format!("{}.{}.{}", cls.module()?, cls.qualname()?, key.getattr("name")?)
        };
        ConfigValue::Object(Opaque::new(&name, key.clone().unbind()))
    } else {
        return Err(config_error(key.py(), "KeyValidationError", format!(
            "Incompatible key type '{}'",
            key.get_type().name()?
        )));
    };
    Ok((typed.to_string(), Some(typed)))
}

/// Whether an object is a DictConfig or ListConfig of the omegaconf package.
pub(crate) fn is_vanilla_container(obj: &Bound<'_, PyAny>) -> bool {
    obj.get_type()
        .module()
        .is_ok_and(|module| module == "omegaconf.dictconfig" || module == "omegaconf.listconfig")
}

/// Convert a Python object to a plain value.
///
/// Configs of this module and of the omegaconf package are accepted anywhere in the
/// object. They are copied without resolving their interpolations. A config of the
/// omegaconf package loses its types and flags.
pub(crate) fn to_value(obj: &Bound<'_, PyAny>) -> PyResult<ConfigValue> {
    to_value_with(obj, false)
}

/// [`to_value`] that, with `objects`, keeps a value of an unsupported type as it is.
/// The caller passes whether the node that receives the value has `allow_objects`.
pub(crate) fn to_value_with(obj: &Bound<'_, PyAny>, objects: bool) -> PyResult<ConfigValue> {
    let py = obj.py();
    if obj.is_none() {
        Ok(ConfigValue::Null)
    } else if obj.is_instance_of::<PyBool>() {
        Ok(ConfigValue::Bool(obj.extract()?))
    } else if obj.is_instance_of::<PyInt>() {
        match obj.extract::<i64>() {
            Ok(i) => Ok(ConfigValue::Int(i)),
            Err(_) => Ok(ConfigValue::BigInt(Box::new(obj.extract()?))),
        }
    } else if obj.is_instance_of::<PyFloat>() {
        Ok(ConfigValue::Float(obj.extract()?))
    } else if let Ok(text) = obj.cast::<PyString>() {
        if escaped_missing(obj)? {
            return Ok(ConfigValue::String(format!("\\{text}")));
        }
        Ok(ConfigValue::String(text.to_string()))
    } else if let Ok(dict) = obj.cast::<PyDict>() {
        let mut out = ConfigDict::new();
        for (key, value) in dict.iter() {
            let value = to_value_with(&value, objects)?;
            match key_of(&key)? {
                (name, None) => out.insert(name, value),
                (_, Some(typed)) => out.insert_typed(typed, value),
            }
        }
        Ok(ConfigValue::Dict(out))
    } else if obj.is_instance_of::<PyList>() || obj.is_instance_of::<PyTuple>() {
        let mut out = Vec::new();
        for item in obj.try_iter()? {
            out.push(to_value_with(&item?, objects)?);
        }
        Ok(ConfigValue::List(out))
    } else if let Ok((tree, id)) = view_of(obj) {
        read(py, &tree, |cfg| {
            cfg.to_container(id, false, false).map_err(to_py_err)
        })
    } else if is_vanilla_container(obj) {
        let kwargs = PyDict::new(py);
        kwargs.set_item("resolve", false)?;
        let plain = py.import("omegaconf")?.getattr("OmegaConf")?.call_method(
            "to_container",
            (obj,),
            Some(&kwargs),
        )?;
        to_value_with(&plain, objects)
    } else if objects {
        Ok(ConfigValue::Object(opaque(obj)?))
    } else {
        Err(ValidationError::new_err(format!(
            "Unsupported value type: {}",
            obj.get_type().name()?
        )))
    }
}

/// A Python object as a value that the core stores without looking inside it.
pub(crate) fn opaque(obj: &Bound<'_, PyAny>) -> PyResult<Opaque> {
    let name = obj.get_type().name()?.to_string();
    Ok(Opaque::new(&name, obj.clone().unbind()))
}

/// Whether a node accepts values of unsupported types, through its `allow_objects`
/// flag or that of an ancestor.
pub(crate) fn allows_objects(py: Python<'_>, tree: &Py<PyTree>, id: NodeId) -> PyResult<bool> {
    read(py, tree, |cfg| {
        Ok(cfg.get_flag(id, "allow_objects") == Some(true))
    })
}

/// Whether a config equals a dict, a list or another config. Interpolations are
/// compared by what they resolve to, or as written when one does not resolve.
pub(crate) fn equals(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    other: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    if other.is_none() {
        return read(py, tree, |cfg| Ok(cfg.is_none(id)));
    }
    let Ok(other) = schema::to_input_with(other, true)
        .and_then(|input| Config::from_input(&TypeSpec::any(), &input).map_err(to_py_err))
    else {
        return Ok(false);
    };
    read(py, tree, |cfg| {
        let written = |cfg: &Config, id| cfg.to_container(id, false, false).map_err(to_py_err);
        let resolved = (
            cfg.to_container(id, true, false),
            other.to_container(other.root(), true, false),
        );
        Ok(match resolved {
            (Ok(own), Ok(other)) => own == other || config_value_to_py(py, &own)?.bind(py).eq(config_value_to_py(py, &other)?)?,
            _ => written(cfg, id)? == written(&other, other.root())?,
        })
    })
}

/// Temporarily clear the struct flag of a config: `with open_dict(cfg): ...`
#[pyfunction]
fn open_dict(config: Py<PyAny>) -> PyFlagOverride {
    PyFlagOverride::single(config, "struct", Some(false))
}

/// Temporarily clear the readonly flag of a config: `with read_write(cfg): ...`
#[pyfunction]
fn read_write(config: Py<PyAny>) -> PyFlagOverride {
    PyFlagOverride::single(config, "readonly", Some(false))
}

/// Whether an object is a dataclass or attrs class, or an instance of one.
#[pyfunction]
fn is_structured_config(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    schema::is_structured(obj)
}

fn add_all(m: &Bound<PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_function(wrap_pyfunction!(is_structured_config, m)?)?;
    m.add("SCMode", schema::helper(py)?.getattr("SCMode")?)?;
    m.add_class::<PyContainer>()?;
    m.add_class::<PyDictConfig>()?;
    m.add_class::<PyListConfig>()?;
    m.add_class::<PyTupleConfig>()?;
    m.add_class::<PyOmegaConf>()?;
    m.add_class::<node::PyValueNode>()?;
    m.add_class::<PyFlagOverride>()?;
    m.add_function(wrap_pyfunction!(open_dict, m)?)?;
    m.add_function(wrap_pyfunction!(read_write, m)?)?;
    m.add("MISSING", "???")?;
    m.add(
        "OmegaConfBaseException",
        py.get_type::<OmegaConfBaseException>(),
    )?;
    m.add(
        "MissingMandatoryValue",
        py.get_type::<MissingMandatoryValue>(),
    )?;
    m.add("ValidationError", py.get_type::<ValidationError>())?;
    m.add("ReadonlyConfigError", py.get_type::<ReadonlyConfigError>())?;
    m.add("GrammarParseError", py.get_type::<GrammarParseError>())?;
    m.add(
        "InterpolationResolutionError",
        py.get_type::<InterpolationResolutionError>(),
    )?;
    m.add(
        "UnsupportedInterpolationType",
        py.get_type::<UnsupportedInterpolationType>(),
    )?;
    m.add(
        "InterpolationKeyError",
        py.get_type::<InterpolationKeyError>(),
    )?;
    m.add(
        "InterpolationToMissingValueError",
        py.get_type::<InterpolationToMissingValueError>(),
    )?;
    m.add(
        "InterpolationValidationError",
        py.get_type::<InterpolationValidationError>(),
    )?;
    Ok(())
}

/// Register the OmegaConf types and functions, in an `omegaconf` submodule and at the
/// top level of the extension module.
pub fn register(m: &Bound<PyModule>) -> PyResult<()> {
    let submodule = PyModule::new(m.py(), "omegaconf")?;
    submodule.add("_field_types", schema::helper(m.py())?.getattr("_field_types")?)?;
    let py = m.py();
    let base = py.get_type::<OmegaConfBaseException>();
    base.setattr("full_key", py.None())?;
    base.setattr("object_type", py.None())?;
    for (name, builtin) in [
        ("ConfigKeyError", "KeyError"), ("ConfigAttributeError", "AttributeError"),
        ("ConfigIndexError", "IndexError"), ("ConfigTypeError", "TypeError"),
        ("KeyValidationError", "ValueError"),
    ] {
        let builtin = py.import("builtins")?.getattr(builtin)?;
        let attrs = PyDict::new(py);
        attrs.set_item("__module__", "omegaconf.errors")?;
        let class = py.get_type::<pyo3::types::PyType>().call1((name, (&base, builtin), attrs))?;
        schema::helper(py)?.setattr(name, &class)?;
        submodule.add(name, class)?;
    }
    add_all(&submodule)?;
    submodule.add_class::<PyConfigValue>()?;
    m.add_submodule(&submodule)?;
    add_all(m)
}
