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

pub use context::PyFlagOverride;
pub use dictconfig::PyDictConfig;
pub use listconfig::PyListConfig;
pub use omegaconf::{PyConfigValue, PyOmegaConf};

use std::cell::RefCell;

use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyIndexError, PyKeyError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};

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

/// Raise the Python exception that matches an error of the Rust implementation.
///
/// OmegaConf's key, index, type and value errors also derive from the built-in
/// exception of the same kind. Only the built-in one is raised here.
pub(crate) fn to_py_err(error: OmegaConfError) -> PyErr {
    let message = error.message;
    match error.kind {
        ErrorKind::MissingMandatoryValue => MissingMandatoryValue::new_err(message),
        ErrorKind::Validation => ValidationError::new_err(message),
        ErrorKind::Readonly => ReadonlyConfigError::new_err(message),
        ErrorKind::ConfigKey => PyKeyError::new_err(message),
        ErrorKind::ConfigType | ErrorKind::Type => PyTypeError::new_err(message),
        ErrorKind::ConfigIndex => PyIndexError::new_err(message),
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
#[pyclass(name = "Container", subclass, frozen)]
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
    let base = PyClassInitializer::from(PyContainer {});
    if cfg.is_dict(id) {
        Ok(Py::new(py, base.add_subclass(PyDictConfig { tree, id }))?.into_any())
    } else {
        Ok(Py::new(py, base.add_subclass(PyListConfig { tree, id }))?.into_any())
    }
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
            new_config(py, computed)
        }
        Resolved::Value(value) => config_value_to_py(py, &value),
    }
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
    config_value_to_py(py, &value)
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
    } else {
        return Err(PyKeyError::new_err(format!(
            "Unsupported key type {}",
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
        Ok(ConfigValue::Int(obj.extract()?))
    } else if obj.is_instance_of::<PyFloat>() {
        Ok(ConfigValue::Float(obj.extract()?))
    } else if let Ok(text) = obj.cast::<PyString>() {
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
    let Ok(other) = schema::to_input(other)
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
            (Ok(own), Ok(other)) => own == other,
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
    add_all(&submodule)?;
    submodule.add_class::<PyConfigValue>()?;
    m.add_submodule(&submodule)?;
    add_all(m)
}
