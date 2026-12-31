// Copyright (c) Lerna Contributors. All Rights Reserved
//! PyListConfig - Python bindings for a list node of a config

use std::collections::HashMap;

use pyo3::exceptions::{PyIndexError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyIterator, PyList, PyTuple};

use lerna::omegaconf::{ListMergeMode, NodeId};

use super::copy::{deep_copy, reduce};
use super::node::raw_item;
use super::omegaconf::{construct, to_config, PyOmegaConf};
use super::{
    allows_objects, equals, locate, read, resolved_to_py,
    schema::to_input_with, to_py_err, write,
    MissingMandatoryValue, PyContainer, PyTree,
};

/// Python-facing ListConfig class
#[pyclass(name = "ListConfig", module = "lerna.lerna", extends = PyContainer, frozen)]
pub struct PyListConfig {
    pub tree: Py<PyTree>,
    pub id: NodeId,
}

impl PyListConfig {
    /// The tree that holds this node now, and its id there.
    pub(crate) fn at(&self, py: Python<'_>) -> PyResult<(Py<PyTree>, NodeId)> {
        locate(py, &self.tree, self.id)
    }

    /// The position of a Python index, which may be negative.
    fn position(&self, py: Python<'_>, index: isize) -> PyResult<String> {
        let (tree, id) = self.at(py)?;
        let len = read(py, &tree, |cfg| Ok(cfg.len(id)))? as isize;
        let position = if index < 0 { index + len } else { index };
        if (0..len).contains(&position) {
            Ok(position.to_string())
        } else {
            Err(PyIndexError::new_err("ListConfig index out of range"))
        }
    }

    fn items(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| {
            cfg.keys(id)
                .iter()
                .map(|index| {
                    let resolved = cfg.get(id, index).map_err(to_py_err)?;
                    resolved_to_py(py, &tree, cfg, resolved)
                })
                .collect()
        })
    }
}

#[pymethods]
impl PyListConfig {
    #[new]
    #[pyo3(signature = (content=Python::attach(|py| PyList::empty(py).into_any().unbind()), *, ref_type=None, element_type=None, is_optional=true, flags=None))]
    fn new(
        py: Python<'_>,
        content: Py<PyAny>,
        ref_type: Option<&Bound<'_, PyAny>>,
        element_type: Option<&Bound<'_, PyAny>>,
        is_optional: bool,
        flags: Option<HashMap<String, bool>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        let cfg = construct(py, content.bind(py), ref_type, element_type, is_optional, flags, true)?;
        let id = cfg.root();
        if !cfg.is_list(id) {
            return Err(super::ValidationError::new_err(
                "ListConfig content must be a list or a tuple",
            ));
        }
        let tree = Py::new(py, PyTree::new(cfg))?;
        Ok(PyClassInitializer::from(PyContainer {}).add_subclass(Self { tree, id }))
    }

    fn _is_tuple(&self, py: Python<'_>) -> PyResult<bool> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| Ok(cfg.object_type(id) == Some(lerna::omegaconf::ObjectType::Tuple)))
    }

    fn __getitem__(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        let (tree, id) = self.at(py)?;
        let position = self.position(py, index)?;
        read(py, &tree, |cfg| {
            let resolved = cfg.get(id, &position).map_err(to_py_err)?;
            resolved_to_py(py, &tree, cfg, resolved)
        })
    }

    fn __setitem__(&self, py: Python<'_>, index: isize, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        let position = self.position(py, index)?;
        let value = to_input_with(value, allows_objects(py, &tree, id)?)?;
        write(py, &tree, |cfg| {
            cfg.set_input(id, &position, &value)
        })
    }

    fn __delitem__(&self, py: Python<'_>, index: isize) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        let position = self.position(py, index)?;
        write(py, &tree, |cfg| cfg.delete(id, &position))
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| Ok(cfg.len(id)))
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyIterator>> {
        let items = self.items(py)?;
        Ok(PyList::new(py, items)?.try_iter()?.unbind())
    }

    fn append(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        let value = to_input_with(value, allows_objects(py, &tree, id)?)?;
        write(py, &tree, |cfg| {
            cfg.insert_input(id, cfg.len(id), &value)
        })
    }

    /// Insert before `index`, as `list.insert` does.
    fn insert(&self, py: Python<'_>, index: isize, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        let value = to_input_with(value, allows_objects(py, &tree, id)?)?;
        write(py, &tree, |cfg| {
            let len = cfg.len(id) as isize;
            let position = if index < 0 {
                (index + len).max(0)
            } else {
                index
            };
            cfg.insert_input(id, position as usize, &value)
        })
    }

    /// Remove and return the item at `index`, the last one by default.
    #[pyo3(signature = (index=-1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        let item = self.__getitem__(py, index)?;
        self.__delitem__(py, index)?;
        Ok(item)
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        write(py, &tree, |cfg| {
            while cfg.len(id) > 0 {
                cfg.delete(id, "0")?;
            }
            Ok(())
        })
    }

    /// Equal to a list, a tuple or a config holding the same values. Interpolations
    /// are compared by what they resolve to, or as written when one does not resolve.
    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let (tree, id) = self.at(py)?;
        equals(py, &tree, id, other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let (tree, id) = self.at(py)?;
        let plain = read(py, &tree, |cfg| {
            crate::config::config_value_to_py(
                py,
                &cfg.to_container(id, false, false).map_err(to_py_err)?,
            )
        })?;
        Ok(plain.bind(py).repr()?.to_string())
    }

}

#[pymethods]
impl PyListConfig {
    fn extend(&self, py: Python<'_>, items: &Bound<'_, PyAny>) -> PyResult<()> {
        let items: Vec<Bound<'_, PyAny>> = items.try_iter()?.collect::<PyResult<_>>()?;
        for item in items {
            self.append(py, &item)?;
        }
        Ok(())
    }

    /// The position of the first item equal to `value`.
    #[pyo3(signature = (value, start=0, stop=None))]
    fn index(
        &self,
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        start: usize,
        stop: Option<usize>,
    ) -> PyResult<usize> {
        let items = self.items(py)?;
        let stop = stop.unwrap_or(items.len()).min(items.len());
        for (position, item) in items.iter().enumerate().take(stop).skip(start) {
            if item.bind(py).eq(value)? {
                return Ok(position);
            }
        }
        Err(PyValueError::new_err("Item not found in ListConfig"))
    }

    fn count(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<usize> {
        let mut count = 0;
        for item in self.items(py)? {
            if item.bind(py).eq(value)? {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Remove the first item equal to `value`.
    fn remove(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let position = self.index(py, value, 0, None)?;
        self.__delitem__(py, position as isize)
    }

    /// Sort the items by their resolved values, or by `key` of them.
    #[pyo3(signature = (key=None, reverse=false))]
    fn sort(&self, py: Python<'_>, key: Option<&Bound<'_, PyAny>>, reverse: bool) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        let mut keys = Vec::new();
        for item in self.items(py)? {
            keys.push(match key.filter(|key| !key.is_none()) {
                Some(key) => key.call1((item,))?.unbind(),
                None => item,
            });
        }
        let positions = PyList::new(py, 0..keys.len())?;
        let options = PyDict::new(py);
        options.set_item("key", PyList::new(py, keys)?.getattr("__getitem__")?)?;
        options.set_item("reverse", reverse)?;
        let order: Vec<usize> = py
            .import("builtins")?
            .getattr("sorted")?
            .call((positions,), Some(&options))?
            .extract()?;
        write(py, &tree, |cfg| cfg.reorder(id, &order))
    }

    fn reverse(&self, py: Python<'_>) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        write(py, &tree, |cfg| {
            let order: Vec<usize> = (0..cfg.len(id)).rev().collect();
            cfg.reorder(id, &order)
        })
    }

    /// The item at `index`, or `default` when its value is missing.
    #[pyo3(signature = (index, default=None))]
    fn get(&self, py: Python<'_>, index: isize, default: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
        match self.__getitem__(py, index) {
            Err(error) if error.is_instance_of::<MissingMandatoryValue>(py) => {
                Ok(default.unwrap_or_else(|| py.None()))
            }
            other => other,
        }
    }

    /// A copy of this config and everything below it.
    fn copy(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (tree, id) = self.at(py)?;
        deep_copy(py, &tree, id)
    }

    fn __copy__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.copy(py)
    }

    fn __deepcopy__(&self, py: Python<'_>, _memo: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.copy(py)
    }

    fn __reduce__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let (tree, id) = self.at(py)?;
        reduce(py, &tree, id)
    }

    /// Merge lists or other configs into this one. The last one replaces the items.
    #[pyo3(signature = (*others))]
    fn merge_with(&self, py: Python<'_>, others: &Bound<'_, PyTuple>) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        for other in others.iter() {
            let other = to_config(&other)?;
            write(py, &tree, |cfg| {
                cfg.merge_node_with(id, &other, ListMergeMode::Replace)
            })?;
        }
        Ok(())
    }

    /// `merge_with` under the name OmegaConf uses internally.
    #[pyo3(signature = (*others))]
    fn _merge_with(&self, py: Python<'_>, others: &Bound<'_, PyTuple>) -> PyResult<()> {
        self.merge_with(py, others)
    }

    /// A new list config with the items of this one followed by those of `other`.
    fn __add__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let sum = self.copy(py)?;
        sum.bind(py).call_method1("extend", (other,))?;
        Ok(sum)
    }

    fn __radd__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let items = PyList::empty(py);
        items.call_method1("extend", (other,))?;
        let sum = PyOmegaConf::create(py, Some(items.as_any()), None, None)?;
        sum.bind(py).call_method1("extend", (slf,))?;
        Ok(sum)
    }

    fn __iadd__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<()> {
        self.extend(py, other)
    }

    /// The items. Without `resolve` an item is given as it is stored: an
    /// interpolation as written, a container as its node.
    #[pyo3(signature = (resolve=true))]
    fn _iter_ex(&self, py: Python<'_>, resolve: bool) -> PyResult<Py<PyIterator>> {
        let (tree, id) = self.at(py)?;
        let items = if resolve {
            self.items(py)?
        } else {
            read(py, &tree, |cfg| {
                let mut items = Vec::new();
                for name in cfg.keys(id) {
                    if let Some(child) = cfg.child(id, &name) {
                        items.push(raw_item(py, &tree, cfg, child)?);
                    }
                }
                Ok(items)
            })?
        };
        Ok(PyList::new(py, items)?.try_iter()?.unbind())
    }
}

super::node::node_methods!(PyListConfig);
super::node::container_methods!(PyListConfig);
