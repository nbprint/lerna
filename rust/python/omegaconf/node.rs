// Copyright (c) Lerna Contributors. All Rights Reserved
//! The node API of omegaconf that works on any node of a config: its parent, its
//! key, its raw value, its metadata and its flags.

use pyo3::exceptions::{
    PyAttributeError, PyIndexError, PyKeyError, PyTypeError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use lerna::config::ConfigValue;
use lerna::omegaconf::{Config, NodeId, ObjectType, Resolved, Type, TypeSpec};

use super::{
    adopt, key_of, leaf_to_py, locate, node_of, node_view, read, schema, view_of, write,
    MissingMandatoryValue, PyTree,
};
use crate::config::config_value_to_py;

/// A node of a config that is not a dict or a list, as `_get_node` returns it.
#[pyclass(name = "ValueNode", frozen)]
pub struct PyValueNode {
    pub tree: Py<PyTree>,
    pub id: NodeId,
}

impl PyValueNode {
    pub(crate) fn at(&self, py: Python<'_>) -> PyResult<(Py<PyTree>, NodeId)> {
        locate(py, &self.tree, self.id)
    }
}

#[pymethods]
impl PyValueNode {
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let (tree, id) = self.at(py)?;
        Ok(value(py, &tree, id)?.bind(py).repr()?.to_string())
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let (tree, id) = self.at(py)?;
        let own = value(py, &tree, id)?;
        let other = match other.cast::<PyValueNode>() {
            Ok(node) => {
                let (tree, id) = node.get().at(py)?;
                value(py, &tree, id)?
            }
            Err(_) => other.clone().unbind(),
        };
        own.bind(py).eq(other)
    }
}

/// The view of any node: a DictConfig, a ListConfig or a ValueNode.
pub(crate) fn any_view(
    py: Python<'_>,
    tree: Py<PyTree>,
    cfg: &Config,
    id: NodeId,
) -> PyResult<Py<PyAny>> {
    if cfg.is_container(id) {
        node_view(py, tree, cfg, id)
    } else {
        Ok(Py::new(py, PyValueNode { tree, id })?.into_any())
    }
}

pub(crate) fn parent(py: Python<'_>, tree: &Py<PyTree>, id: NodeId) -> PyResult<Option<Py<PyAny>>> {
    read(py, tree, |cfg| {
        if id == cfg.root() && cfg.parent(id).is_none() {
            let owner = tree.bind(py).try_borrow()?;
            return Ok(owner.computed_parent.as_ref().map(|parent| parent.clone_ref(py)));
        }
        cfg.parent(id)
            .map(|parent| any_view(py, tree.clone_ref(py), cfg, parent))
            .transpose()
    })
}

pub(crate) fn root(py: Python<'_>, tree: &Py<PyTree>, id: NodeId) -> PyResult<Py<PyAny>> {
    read(py, tree, |cfg| {
        any_view(py, tree.clone_ref(py), cfg, cfg.root_of(id))
    })
}

pub(crate) fn key(py: Python<'_>, tree: &Py<PyTree>, id: NodeId) -> PyResult<Py<PyAny>> {
    read(py, tree, |cfg| match cfg.key_of(id) {
        Some(key) => config_value_to_py(py, &key),
        None => Ok(py.None()),
    })
}

/// The full key of a node, or of the item `key` would name in it.
pub(crate) fn full_key(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    key: Option<&Bound<'_, PyAny>>,
) -> PyResult<String> {
    let (base, is_list) = read(py, tree, |cfg| Ok((cfg.checked_full_key(id), cfg.is_list(id))))?;
    let base = base.ok_or_else(|| {
        let key = key.map_or_else(|| "None".to_owned(), |key| key.to_string());
        super::OmegaConfBaseException::new_err(format!("Cycle when iterating over parents of key `{key}`"))
    })?;
    Ok(match key.filter(|key| !key.is_none()) {
        None => base,
        Some(key) if is_list => format!("{base}[{}]", key.str()?),
        Some(key) if base.is_empty() => key.str()?.to_string(),
        Some(key) => format!("{base}.{}", key.str()?),
    })
}

/// The content of a node as it is stored: the value of a leaf with `???` and
/// interpolations as written, or the nodes of a container.
pub(crate) fn value(py: Python<'_>, tree: &Py<PyTree>, id: NodeId) -> PyResult<Py<PyAny>> {
    read(py, tree, |cfg| {
        if cfg.is_none(id) || cfg.is_missing(id) || cfg.is_interpolation(id) || !cfg.is_container(id)
        {
            return leaf_to_py(py, cfg, id);
        }
        let children = cfg.keys(id).into_iter().filter_map(|name| {
            let child = cfg.child(id, &name)?;
            Some((name, child))
        });
        if cfg.is_list(id) {
            let list = PyList::empty(py);
            for (_, child) in children {
                list.append(any_view(py, tree.clone_ref(py), cfg, child)?)?;
            }
            return Ok(list.into_any().unbind());
        }
        let dict = PyDict::new(py);
        for (name, child) in children {
            let view = any_view(py, tree.clone_ref(py), cfg, child)?;
            match cfg.typed_key(child) {
                Some(typed) => dict.set_item(config_value_to_py(py, typed)?, view)?,
                None => dict.set_item(name, view)?,
            }
        }
        Ok(dict.into_any().unbind())
    })
}

/// A leaf as `_value()` gives it, a container as its view.
pub(crate) fn raw_item(
    py: Python<'_>,
    tree: &Py<PyTree>,
    cfg: &Config,
    id: NodeId,
) -> PyResult<Py<PyAny>> {
    if cfg.is_container(id) {
        node_view(py, tree.clone_ref(py), cfg, id)
    } else {
        leaf_to_py(py, cfg, id)
    }
}

/// Flag names with their values. `names` is a name or a list of names, and `values`
/// a value for all of them or a list with one value per name.
pub(crate) fn flag_pairs(
    names: &Bound<'_, PyAny>,
    values: &Bound<'_, PyAny>,
) -> PyResult<Vec<(String, Option<bool>)>> {
    let names: Vec<String> = match names.cast::<PyString>() {
        Ok(name) => vec![name.to_cow()?.into_owned()],
        Err(_) => names.extract()?,
    };
    let mut values: Vec<Option<bool>> = match values.extract::<Option<bool>>() {
        Ok(value) => vec![value],
        Err(_) => values.extract()?,
    };
    if values.len() == 1 {
        values = vec![values[0]; names.len()];
    }
    if names.len() != values.len() {
        return Err(PyValueError::new_err(
            "flags and values must have the same length",
        ));
    }
    Ok(names.into_iter().zip(values).collect())
}

/// Set one flag, or several with a list of names and a list of values.
pub(crate) fn set_flag(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    flags: &Bound<'_, PyAny>,
    values: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let pairs = flag_pairs(flags, values)?;
    write(py, tree, |cfg| {
        for (name, value) in &pairs {
            cfg.set_flag(id, name, *value);
        }
        Ok(())
    })
}

/// Give a node a parent to resolve interpolations and inherit flags through. The
/// node does not become an item of the parent. A parent in another tree takes over
/// the nodes of this node's tree.
pub(crate) fn set_parent(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    parent: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let Some(parent) = parent.filter(|parent| !parent.is_none()) else {
        return write(py, tree, |cfg| {
            cfg.set_parent(id, None);
            Ok(())
        });
    };
    let (parent_tree, parent_id) = view_of(parent)?;
    if parent_tree.is(tree) {
        return write(py, tree, |cfg| {
            cfg.set_parent(id, Some(parent_id));
            Ok(())
        });
    }
    let offset = adopt(py, &parent_tree, tree)?;
    write(py, &parent_tree, |cfg| {
        cfg.set_parent(id.offset(offset), Some(parent_id));
        Ok(())
    })
}

/// The id that a node has in `tree`, after moving the nodes of its own tree there
/// when it is in another one.
fn node_in(py: Python<'_>, tree: &Py<PyTree>, node: &Bound<'_, PyAny>) -> PyResult<NodeId> {
    let (node_tree, id) = node_of(node)?;
    if node_tree.is(tree) {
        return Ok(id);
    }
    Ok(id.offset(adopt(py, tree, &node_tree)?))
}

/// Make a node the item of a container under a key, as it is.
pub(crate) fn put_node(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    key: &Bound<'_, PyAny>,
    node: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let key = match key_of(key)? {
        (name, None) => ConfigValue::String(name),
        (_, Some(typed)) => typed,
    };
    let child = node_in(py, tree, node)?;
    write(py, tree, |cfg| cfg.put_node(id, &key, child))
}

/// Replace the items of a list with the given nodes, as they are.
pub(crate) fn put_nodes(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    nodes: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let mut children = Vec::new();
    for node in nodes.try_iter()? {
        children.push(node_in(py, tree, &node?)?);
    }
    write(py, tree, |cfg| cfg.put_nodes(id, &children))
}

pub(crate) fn set_key(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    key: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let key = if key.is_none() {
        None
    } else {
        Some(match key_of(key)? {
            (name, None) => ConfigValue::String(name),
            (_, Some(typed)) => typed,
        })
    };
    write(py, tree, |cfg| {
        cfg.set_key(id, key);
        Ok(())
    })
}

/// The item of a container under `key` as a node, or None when there is no such key.
pub(crate) fn get_node(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    key: &Bound<'_, PyAny>,
    validate_access: bool,
    throw_on_missing_value: bool,
    throw_on_missing_key: bool,
) -> PyResult<Option<Py<PyAny>>> {
    read(py, tree, |cfg| {
        if cfg.is_none(id) {
            return Err(PyTypeError::new_err("Cannot get a node from a None config"));
        }
        if cfg.is_missing(id) {
            return Err(MissingMandatoryValue::new_err(
                "Cannot get a node from a missing config",
            ));
        }
        let child = if cfg.is_list(id) {
            let index: isize = key.extract()?;
            let len = cfg.len(id) as isize;
            let position = if index < 0 { index + len } else { index };
            if !(0..len).contains(&position) {
                return Err(PyIndexError::new_err("ListConfig index out of range"));
            }
            cfg.child(id, &position.to_string())
        } else {
            let (name, _) = super::PyDictConfig::normalize_key(cfg, id, key)?;
            let child = cfg.child(id, &name);
            if child.is_none() {
                if throw_on_missing_key {
                    return Err(PyKeyError::new_err(format!("Missing key {name}")));
                }
                if validate_access {
                    if let Some(ObjectType::Struct(reference)) = cfg.object_type(id) {
                        return Err(PyAttributeError::new_err(format!(
                            "Key '{name}' not in '{}'",
                            reference.name()
                        )));
                    }
                    if cfg.get_flag(id, "struct") == Some(true) {
                        return Err(PyAttributeError::new_err(format!(
                            "Key '{name}' is not in struct"
                        )));
                    }
                }
            }
            child
        };
        let Some(child) = child else {
            return Ok(None);
        };
        if throw_on_missing_value && cfg.is_missing(child) {
            return Err(MissingMandatoryValue::new_err(format!(
                "Missing mandatory value: {}",
                cfg.full_key(child)
            )));
        }
        any_view(py, tree.clone_ref(py), cfg, child).map(Some)
    })
}

/// The Python type a declared type stands for, without its `Optional`.
fn py_type(py: Python<'_>, ty: &Type) -> PyResult<Py<PyAny>> {
    let typing = py.import("typing")?;
    let builtins = py.import("builtins")?;
    let element = |spec: &TypeSpec| -> PyResult<Py<PyAny>> {
        let inner = py_type(py, &spec.ty)?;
        if spec.optional && spec.ty != Type::Any {
            Ok(typing.getattr("Optional")?.get_item(inner)?.unbind())
        } else {
            Ok(inner)
        }
    };
    Ok(match ty {
        Type::Any => typing.getattr("Any")?.unbind(),
        Type::Bool => builtins.getattr("bool")?.unbind(),
        Type::Int => builtins.getattr("int")?.unbind(),
        Type::Float => builtins.getattr("float")?.unbind(),
        Type::Str => builtins.getattr("str")?.unbind(),
        Type::Path => py.import("pathlib")?.getattr("Path")?.unbind(),
        Type::List(spec) => typing.getattr("List")?.get_item(element(spec)?)?.unbind(),
        Type::VariadicTuple(spec) => typing.getattr("Tuple")?.get_item((element(spec)?, py.Ellipsis()))?.unbind(),
        Type::Tuple(fields) | Type::Union(fields) => {
            let args = fields.iter().map(element).collect::<PyResult<Vec<_>>>()?;
            let name = if matches!(ty, Type::Union(_)) { "Union" } else { "Tuple" };
            typing.getattr(name)?.get_item(PyTuple::new(py, args)?)?.unbind()
        }
        Type::Dict(spec) => typing
            .getattr("Dict")?
            .get_item((builtins.getattr("str")?, element(spec)?))?
            .unbind(),
        Type::Enum(reference) => {
            schema::enum_class(py, *reference).unwrap_or_else(|| py.None())
        }
        Type::Struct(reference) => {
            schema::struct_class(py, *reference).unwrap_or_else(|| py.None())
        }
    })
}

/// The metadata of a node: its declared type, the type of what it holds, and its key.
#[pyclass(name = "Metadata", frozen)]
pub struct PyMetadata {
    tree: Py<PyTree>,
    id: NodeId,
}

#[pymethods]
impl PyMetadata {
    #[getter]
    fn key_type(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (tree, id) = locate(py, &self.tree, self.id)?;
        read(py, &tree, |cfg| match cfg.key_type(id) {
            Some(ty) => config_value_to_py(py, ty),
            None => Ok(py.import("typing")?.getattr("Any")?.unbind()),
        })
    }

    #[getter]
    fn ref_type(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (tree, id) = locate(py, &self.tree, self.id)?;
        read(py, &tree, |cfg| {
            if cfg.is_tuple(id) && cfg.spec(id).ty == Type::Any {
                return py_type(py, &Type::VariadicTuple(Box::new(TypeSpec::any())));
            }
            py_type(py, &cfg.spec(id).ty)
        })
    }

    /// The class of a structured config, `dict` or `list` for a plain container, and
    /// None for a leaf and for a container that is None or missing.
    #[getter]
    fn object_type(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (tree, id) = locate(py, &self.tree, self.id)?;
        read(py, &tree, |cfg| {
            if !cfg.is_container(id) || cfg.is_none(id) || cfg.is_missing(id) {
                return Ok(py.None());
            }
            if let Some(ObjectType::Struct(reference)) = cfg.object_type(id) {
                if let Some(cls) = schema::struct_class(py, reference) {
                    return Ok(cls);
                }
            }
            let name = if cfg.is_dict(id) { "dict" } else if cfg.is_tuple(id) { "tuple" } else { "list" };
            Ok(py.import("builtins")?.getattr(name)?.unbind())
        })
    }

    #[setter]
    fn set_object_type(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let (tree, id) = locate(py, &self.tree, self.id)?;
        let object = if !value.is_none() && schema::is_structured(value)? {
            Some(ObjectType::Struct(schema::struct_ref_with(value, super::allows_objects(py, &tree, id)?)?))
        } else {
            None
        };
        write(py, &tree, |cfg| {
            cfg.set_object_type(id, object);
            Ok(())
        })
    }

    #[getter]
    fn optional(&self, py: Python<'_>) -> PyResult<bool> {
        let (tree, id) = locate(py, &self.tree, self.id)?;
        read(py, &tree, |cfg| Ok(cfg.spec(id).optional))
    }

    #[getter]
    fn key(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (tree, id) = locate(py, &self.tree, self.id)?;
        key(py, &tree, id)
    }

    /// The flags set on the node itself.
    #[getter]
    fn flags(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let (tree, id) = locate(py, &self.tree, self.id)?;
        let flags = PyDict::new(py);
        for (name, value) in read(py, &tree, |cfg| Ok(cfg.flags(id)))? {
            flags.set_item(name, value)?;
        }
        Ok(flags.unbind())
    }
}

pub(crate) fn metadata(py: Python<'_>, tree: Py<PyTree>, id: NodeId) -> PyResult<Py<PyMetadata>> {
    Py::new(py, PyMetadata { tree, id })
}

/// The methods every node has. The class must have `at(py)`.
macro_rules! node_methods {
    ($class:ty) => {
        #[pymethods]
        impl $class {
            #[getter]
            fn _parent(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
                self._get_parent(py)
            }

            fn _get_parent(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::parent(py, &tree, id)
            }

            /// The same as `_get_parent`, because the parent of a node is a container.
            fn _get_parent_container(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
                self._get_parent(py)
            }

            fn _get_root(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::root(py, &tree, id)
            }

            fn _key(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::key(py, &tree, id)
            }

            #[pyo3(signature = (key=None))]
            fn _get_full_key(
                &self,
                py: Python<'_>,
                key: Option<&Bound<'_, PyAny>>,
            ) -> PyResult<String> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::full_key(py, &tree, id, key)
            }

            fn _is_none(&self, py: Python<'_>) -> PyResult<bool> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::read(py, &tree, |cfg| Ok(cfg.is_none(id)))
            }

            fn _is_missing(&self, py: Python<'_>) -> PyResult<bool> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::read(py, &tree, |cfg| Ok(cfg.is_missing(id)))
            }

            fn _is_interpolation(&self, py: Python<'_>) -> PyResult<bool> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::read(py, &tree, |cfg| Ok(cfg.is_interpolation(id)))
            }

            fn _is_optional(&self, py: Python<'_>) -> PyResult<bool> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::read(py, &tree, |cfg| Ok(cfg.spec(id).optional))
            }

            /// The content as it is stored: the value of a leaf with `???` and
            /// interpolations as written, or the nodes of a container.
            fn _value(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::value(py, &tree, id)
            }

            #[getter]
            fn _metadata(
                &self,
                py: Python<'_>,
            ) -> PyResult<Py<$crate::omegaconf::node::PyMetadata>> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::metadata(py, tree, id)
            }

            /// The value of a flag on this node or its closest ancestor that sets it.
            fn _get_flag(&self, py: Python<'_>, flag: &str) -> PyResult<Option<bool>> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::read(py, &tree, |cfg| Ok(cfg.get_flag(id, flag)))
            }

            /// Whether the node ignores the flags of its ancestors.
            fn _is_flags_root(&self, py: Python<'_>) -> PyResult<bool> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::read(py, &tree, |cfg| Ok(cfg.is_flags_root(id)))
            }

            fn _set_flags_root(&self, py: Python<'_>, flags_root: bool) -> PyResult<()> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::write(py, &tree, |cfg| {
                    cfg.set_flags_root(id, flags_root);
                    Ok(())
                })
            }

            /// The value of a flag set on this node itself.
            fn _get_node_flag(&self, py: Python<'_>, flag: &str) -> PyResult<Option<bool>> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::read(py, &tree, |cfg| Ok(cfg.node_flag(id, flag)))
            }

            /// Set one flag, or several with a list of names and a list of values.
            /// Returns the node.
            #[pyo3(signature = (flags, values))]
            fn _set_flag<'py>(
                slf: &Bound<'py, Self>,
                flags: &Bound<'py, PyAny>,
                values: &Bound<'py, PyAny>,
            ) -> PyResult<Bound<'py, Self>> {
                let py = slf.py();
                let (tree, id) = slf.get().at(py)?;
                $crate::omegaconf::node::set_flag(py, &tree, id, flags, values)?;
                Ok(slf.clone())
            }

            #[pyo3(signature = (parent))]
            fn _set_parent(&self, py: Python<'_>, parent: Option<&Bound<'_, PyAny>>) -> PyResult<()> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::set_parent(py, &tree, id, parent)
            }

            fn _set_key(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<()> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::set_key(py, &tree, id, key)
            }
        }
    };
}

/// The methods of a node that has items. The class must have `at(py)`.
/// One step of a key path, as `_select_one` of omegaconf takes it: the item of a
/// container under a key, without resolving it. `None` when there is no such item.
fn select_one(
    cfg: &Config,
    id: NodeId,
    key: &str,
    throw_on_missing: bool,
    throw_on_type_error: bool,
) -> PyResult<Option<NodeId>> {
    if cfg.is_none(id) {
        return Ok(None);
    }
    let child = if cfg.is_list(id) {
        match key.parse::<usize>() {
            Ok(index) if index < cfg.len(id) => cfg.child(id, key),
            Ok(_) => None,
            Err(_) if key.parse::<i64>().is_ok() => None,
            Err(_) if throw_on_type_error => {
                return Err(PyTypeError::new_err(format!(
                    "Index '{key}' (str) is not an int"
                )));
            }
            Err(_) => None,
        }
    } else {
        cfg.child(id, key)
    };
    match child {
        Some(child) if throw_on_missing && cfg.is_missing(child) => Err(
            MissingMandatoryValue::new_err(format!(
                "Missing mandatory value: {}",
                cfg.full_key(child)
            )),
        ),
        other => Ok(other),
    }
}

/// The node an interpolation node resolves to, or the node itself when it is not an
/// interpolation. A computed value is put in a new node with the same parent and
/// key. `None` when the interpolation fails and `throw` is off.
fn dereference(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    throw: bool,
) -> PyResult<Option<NodeId>> {
    let resolved = read(py, tree, |cfg| {
        if !cfg.is_interpolation(id) {
            return Ok(Some(Resolved::Node(id)));
        }
        match cfg.deref(id) {
            Ok(resolved) => Ok(Some(resolved)),
            Err(error) if !throw && error.kind.is_interpolation_resolution() => Ok(None),
            Err(error) => Err(super::to_py_err(error)),
        }
    })?;
    match resolved {
        None => Ok(None),
        Some(Resolved::Node(node)) => Ok(Some(node)),
        Some(Resolved::Value(value)) => write(py, tree, |cfg| cfg.wrap_like(id, &value)).map(Some),
    }
}

/// `_select_impl` of omegaconf: follow a key path such as `a.b[0]` from a container
/// and give the container that holds the last key, the last key, and the node under
/// it with its interpolation resolved. All three are `None` when the path leaves the
/// config before its last key, and the node is `None` when the last key is absent.
pub(crate) fn select_impl(
    py: Python<'_>,
    tree: &Py<PyTree>,
    id: NodeId,
    key: &str,
    throw_on_missing: bool,
    throw_on_resolution_failure: bool,
) -> PyResult<(Py<PyAny>, Py<PyAny>, Py<PyAny>)> {
    let view = |node: NodeId| read(py, tree, |cfg| any_view(py, tree.clone_ref(py), cfg, node));
    let text = |text: &str| -> PyResult<Py<PyAny>> {
        Ok(text.into_pyobject(py)?.into_any().unbind())
    };
    if key.is_empty() {
        return Ok((view(id)?, text("")?, view(id)?));
    }
    let nothing = || (py.None(), py.None(), py.None());
    let split = lerna::omegaconf::split_key(key);
    let (last_key, parents) = split.split_last().expect("a key has at least one part");
    let mut root = id;
    for (position, part) in parents.iter().enumerate() {
        let child = read(py, tree, |cfg| {
            select_one(cfg, root, part, throw_on_missing, throw_on_resolution_failure)
        })?;
        let Some(child) = child else {
            return Ok(nothing());
        };
        let Some(node) = dereference(py, tree, child, throw_on_resolution_failure)? else {
            return Ok(nothing());
        };
        if !read(py, tree, |cfg| Ok(cfg.is_container(node)))? {
            return Err(PyTypeError::new_err(format!(
                "Error trying to access {key}: node `{}` is not a container and thus cannot contain `{}`",
                split[..=position].join("."),
                split[position + 1]
            )));
        }
        root = node;
    }
    let child = read(py, tree, |cfg| {
        select_one(cfg, root, last_key, throw_on_missing, throw_on_resolution_failure)
    })?;
    let node = match child {
        Some(child) => dereference(py, tree, child, throw_on_resolution_failure)?,
        None => None,
    };
    let node = match node {
        Some(node) => view(node)?,
        None => py.None(),
    };
    Ok((view(root)?, text(last_key)?, node))
}

macro_rules! container_methods {
    ($class:ty) => {
        #[pymethods]
        impl $class {
            /// The item under `key` as a node, or None when there is no such key.
            #[pyo3(signature = (key, validate_access=true, validate_key=true, throw_on_missing_value=false, throw_on_missing_key=false))]
            fn _get_node(
                &self,
                py: Python<'_>,
                key: &Bound<'_, PyAny>,
                validate_access: bool,
                validate_key: bool,
                throw_on_missing_value: bool,
                throw_on_missing_key: bool,
            ) -> PyResult<Option<Py<PyAny>>> {
                let _ = validate_key;
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::get_node(
                    py,
                    &tree,
                    id,
                    key,
                    validate_access,
                    throw_on_missing_value,
                    throw_on_missing_key,
                )
            }

            /// Make a node the item under `key`, as it is: the node is not copied and
            /// not checked against the type of this container.
            fn _put_node(
                &self,
                py: Python<'_>,
                key: &Bound<'_, PyAny>,
                node: &Bound<'_, PyAny>,
            ) -> PyResult<()> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::put_node(py, &tree, id, key, node)
            }

            /// Replace the items of a list with the given nodes, as they are.
            fn _put_nodes(&self, py: Python<'_>, nodes: &Bound<'_, PyAny>) -> PyResult<()> {
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::put_nodes(py, &tree, id, nodes)
            }

            /// A dict of Python values kept with the config that this container is
            /// in. A copy of the config does not have them.
            fn _attributes(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
                let (tree, _) = self.at(py)?;
                $crate::omegaconf::attributes(py, &tree)
            }

            #[pyo3(signature = (key, throw_on_missing, throw_on_resolution_failure, memo=None))]
            fn _select_impl(
                &self,
                py: Python<'_>,
                key: &str,
                throw_on_missing: bool,
                throw_on_resolution_failure: bool,
                memo: Option<&Bound<'_, PyAny>>,
            ) -> PyResult<(Py<PyAny>, Py<PyAny>, Py<PyAny>)> {
                let _ = memo;
                let (tree, id) = self.at(py)?;
                $crate::omegaconf::node::select_impl(
                    py,
                    &tree,
                    id,
                    key,
                    throw_on_missing,
                    throw_on_resolution_failure,
                )
            }

            #[pyo3(signature = (key, validate_access=true, validate_key=true, throw_on_missing_value=false, throw_on_missing_key=false))]
            fn _get_child(
                &self,
                py: Python<'_>,
                key: &Bound<'_, PyAny>,
                validate_access: bool,
                validate_key: bool,
                throw_on_missing_value: bool,
                throw_on_missing_key: bool,
            ) -> PyResult<Option<Py<PyAny>>> {
                self._get_node(
                    py,
                    key,
                    validate_access,
                    validate_key,
                    throw_on_missing_value,
                    throw_on_missing_key,
                )
            }
        }
    };
}

pub(crate) use container_methods;
pub(crate) use node_methods;

node_methods!(PyValueNode);
