// Copyright (c) Lerna Contributors. All Rights Reserved
//! Copies of configs and their pickled form.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use lerna::config::ConfigValue;
use lerna::omegaconf::{Config, Input, NodeId, ObjectType, TypeSpec};

use super::omegaconf::PyOmegaConf;
use super::schema::{self, to_input};
use super::{key_of, leaf_to_py, new_config, node_view, read, to_py_err, write, PyTree};
use crate::config::config_value_to_py;

/// A copy of a node and everything below it. The copy of an item of a container has
/// the same parent and key as the item, so its interpolations still resolve, and the
/// parent does not list it.
pub(crate) fn deep_copy(py: Python<'_>, tree: &Py<PyTree>, id: NodeId) -> PyResult<Py<PyAny>> {
    if read(py, tree, |cfg| Ok(cfg.parent(id).is_none()))? {
        let copy = read(py, tree, |cfg| Ok(cfg.extract(id)))?;
        return new_config(py, copy);
    }
    // A resolver may copy a child while the tree is borrowed for interpolation.
    if tree.bind(py).try_borrow_mut().is_err() {
        let copy = read(py, tree, |cfg| Ok(cfg.clone()))?;
        let private = Py::new(py, PyTree::new(copy))?;
        return read(py, &private, |cfg| node_view(py, private.clone_ref(py), cfg, id));
    }
    let copy = write(py, tree, |cfg| Ok(cfg.duplicate(id)))?;
    read(py, tree, |cfg| node_view(py, tree.clone_ref(py), cfg, copy))
}

/// A node and everything below it as tuples that pickle: `("v", value)` for a leaf,
/// `("l", items, flags)` for a list and `("d", items, flags, class)` for a dict.
fn state(py: Python<'_>, cfg: &Config, id: NodeId) -> PyResult<Py<PyAny>> {
    let leaf = cfg.is_none(id) || cfg.is_missing(id) || cfg.is_interpolation(id);
    if leaf || !cfg.is_container(id) {
        return Ok(("v", leaf_to_py(py, cfg, id)?)
            .into_pyobject(py)?
            .into_any()
            .unbind());
    }
    let flags = PyDict::new(py);
    for (name, value) in cfg.flags(id) {
        flags.set_item(name, value)?;
    }
    let children = cfg
        .keys(id)
        .into_iter()
        .filter_map(|name| Some((cfg.child(id, &name)?, name)));
    if cfg.is_list(id) {
        let items = PyList::empty(py);
        for (child, _) in children {
            items.append(state(py, cfg, child)?)?;
        }
        let kind = if cfg.is_tuple(id) { "t" } else { "l" };
        return Ok((kind, items, flags).into_pyobject(py)?.into_any().unbind());
    }
    let items = PyList::empty(py);
    for (child, name) in children {
        let key = match cfg.typed_key(child) {
            Some(typed) => config_value_to_py(py, typed)?,
            None => name.into_pyobject(py)?.into_any().unbind(),
        };
        items.append((key, state(py, cfg, child)?))?;
    }
    let class = match cfg.object_type(id) {
        Some(ObjectType::Struct(reference)) => schema::struct_class(py, reference),
        _ => None,
    };
    let key_type = cfg.key_type(id).map(|ty| config_value_to_py(py, ty)).transpose()?;
    Ok(("d", items, flags, class, key_type)
        .into_pyobject(py)?
        .into_any()
        .unbind())
}

fn kind(state: &Bound<'_, PyAny>) -> PyResult<String> {
    state.get_item(0)?.extract()
}

/// The value a pickled state stands for.
fn input_of(state: &Bound<'_, PyAny>) -> PyResult<Input> {
    match kind(state)?.as_str() {
        "v" => to_input(&state.get_item(1)?),
        sequence @ ("l" | "t") => {
            let mut items = Vec::new();
            for item in state.get_item(1)?.try_iter()? {
                items.push(input_of(&item?)?);
            }
            Ok(if sequence == "t" { Input::Tuple(items) } else { Input::List(items) })
        }
        "d" => {
            let class = state.get_item(3)?;
            let mut named = Vec::new();
            let mut keyed = Vec::new();
            for item in state.get_item(1)?.try_iter()? {
                let item = item?;
                let (name, typed) = key_of(&item.get_item(0)?)?;
                let value = input_of(&item.get_item(1)?)?;
                keyed.push((
                    typed.unwrap_or_else(|| ConfigValue::String(name.clone())),
                    value.clone(),
                ));
                named.push((name, value));
            }
            if class.is_none() {
                Ok(Input::Dict(keyed))
            } else {
                Ok(Input::Struct(schema::struct_ref(&class)?, named))
            }
        }
        other => Err(PyValueError::new_err(format!(
            "Unknown config state '{other}'"
        ))),
    }
}

/// Set the flags a pickled state recorded on a node and on the nodes below it.
fn restore_flags(cfg: &mut Config, id: NodeId, state: &Bound<'_, PyAny>) -> PyResult<()> {
    let kind = kind(state)?;
    if kind == "v" {
        return Ok(());
    }
    if kind == "d" && state.len()? > 4 {
        let ty = state.get_item(4)?;
        if !ty.is_none() {
            cfg.set_key_type(id, ConfigValue::Object(super::opaque(&ty)?));
        }
    }
    for (index, item) in state.get_item(1)?.try_iter()?.enumerate() {
        let item = item?;
        let (name, child_state) = if kind == "l" || kind == "t" {
            (index.to_string(), item)
        } else {
            (key_of(&item.get_item(0)?)?.0, item.get_item(1)?)
        };
        if let Some(child) = cfg.child(id, &name) {
            restore_flags(cfg, child, &child_state)?;
        }
    }
    let flags: Vec<(String, bool)> = state
        .get_item(2)?
        .cast::<PyDict>()?
        .iter()
        .map(|(name, value)| Ok((name.extract()?, value.extract()?)))
        .collect::<PyResult<_>>()?;
    for (name, value) in flags {
        cfg.set_flag(id, &name, Some(value));
    }
    Ok(())
}

/// The config a pickled state stands for, and in it the node at `path`.
pub(crate) fn from_state(
    py: Python<'_>,
    state: &Bound<'_, PyAny>,
    path: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let mut cfg = Config::from_input(&TypeSpec::any(), &input_of(state)?).map_err(to_py_err)?;
    let root = cfg.root();
    restore_flags(&mut cfg, root, state)?;
    let mut id = root;
    for key in path.try_iter()? {
        let (name, _) = key_of(&key?)?;
        id = cfg
            .child(id, &name)
            .ok_or_else(|| PyValueError::new_err(format!("No item '{name}' in the config")))?;
    }
    let tree = Py::new(py, PyTree::new(cfg))?;
    read(py, &tree.clone_ref(py), |cfg| node_view(py, tree, cfg, id))
}

/// What `pickle` stores for a node: its whole config and the keys that lead to it, so
/// that its interpolations still resolve. A detached node can still inherit
/// interpolation context from a parent that does not list it.
pub(crate) fn reduce<'py>(
    py: Python<'py>,
    tree: &Py<PyTree>,
    id: NodeId,
) -> PyResult<Bound<'py, PyTuple>> {
    read(py, tree, |cfg| {
        let mut path = Vec::new();
        let mut top = id;
        while let Some(parent) = cfg.parent(top) {
            let Some(key) = cfg.key_of(top) else {
                break;
            };
            let name = match &key {
                ConfigValue::String(name) => name.clone(),
                other => other.to_string(),
            };
            if cfg.child(parent, &name) != Some(top) {
                break;
            }
            path.push(config_value_to_py(py, &key)?);
            top = parent;
        }
        let context = cfg.parent(top).map(|parent| -> PyResult<_> {
            let parent = node_view(py, tree.clone_ref(py), cfg, parent)?;
            let key = cfg.key_of(top).map(|key| config_value_to_py(py, &key)).transpose()?;
            Ok((parent, key))
        }).transpose()?;
        path.reverse();
        let rebuild = py.get_type::<PyOmegaConf>().getattr("_from_state")?;
        PyTuple::new(
            py,
            [
                rebuild.into_any().unbind(),
                (state(py, cfg, top)?, path, context).into_pyobject(py)?.into_any().unbind(),
            ],
        )
    })
}
