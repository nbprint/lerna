// Copyright (c) Lerna Contributors. All Rights Reserved
//! PyListConfig - Python bindings for a list node of a config

use pyo3::exceptions::PyIndexError;
use pyo3::prelude::*;
use pyo3::types::{PyIterator, PyList};

use lerna::config::ConfigValue;
use lerna::omegaconf::{Config, Input, NodeId, TypeSpec};

use super::{
    equals, read, resolved_to_py, schema::to_input, to_py_err, write, PyContainer, PyTree,
};

/// Python-facing ListConfig class
#[pyclass(name = "ListConfig", extends = PyContainer, frozen)]
pub struct PyListConfig {
    pub tree: Py<PyTree>,
    pub id: NodeId,
}

impl PyListConfig {
    /// The position of a Python index, which may be negative.
    fn position(&self, py: Python<'_>, index: isize) -> PyResult<String> {
        let len = read(py, &self.tree, |cfg| Ok(cfg.len(self.id)))? as isize;
        let position = if index < 0 { index + len } else { index };
        if (0..len).contains(&position) {
            Ok(position.to_string())
        } else {
            Err(PyIndexError::new_err("ListConfig index out of range"))
        }
    }

    fn items(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        read(py, &self.tree, |cfg| {
            cfg.keys(self.id)
                .iter()
                .map(|index| {
                    let resolved = cfg.get(self.id, index).map_err(to_py_err)?;
                    resolved_to_py(py, &self.tree, cfg, resolved)
                })
                .collect()
        })
    }
}

#[pymethods]
impl PyListConfig {
    #[new]
    #[pyo3(signature = (content=None))]
    fn new(
        py: Python<'_>,
        content: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        let value = match content {
            Some(content) => to_input(content)?,
            None => Input::Value(ConfigValue::List(Vec::new())),
        };
        let cfg = Config::from_input(&TypeSpec::any(), &value).map_err(to_py_err)?;
        let id = cfg.root();
        if !cfg.is_list(id) {
            return Err(super::ValidationError::new_err(
                "ListConfig content must be a list or a tuple",
            ));
        }
        let tree = Py::new(py, PyTree { cfg })?;
        Ok(PyClassInitializer::from(PyContainer {}).add_subclass(Self { tree, id }))
    }

    fn __getitem__(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        let position = self.position(py, index)?;
        read(py, &self.tree, |cfg| {
            let resolved = cfg.get(self.id, &position).map_err(to_py_err)?;
            resolved_to_py(py, &self.tree, cfg, resolved)
        })
    }

    fn __setitem__(&self, py: Python<'_>, index: isize, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let position = self.position(py, index)?;
        let value = to_input(value)?;
        write(py, &self.tree, |cfg| {
            cfg.set_input(self.id, &position, &value)
        })
    }

    fn __delitem__(&self, py: Python<'_>, index: isize) -> PyResult<()> {
        let position = self.position(py, index)?;
        write(py, &self.tree, |cfg| cfg.delete(self.id, &position))
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        read(py, &self.tree, |cfg| Ok(cfg.len(self.id)))
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyIterator>> {
        let items = self.items(py)?;
        Ok(PyList::new(py, items)?.try_iter()?.unbind())
    }

    fn append(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = to_input(value)?;
        write(py, &self.tree, |cfg| {
            cfg.insert_input(self.id, cfg.len(self.id), &value)
        })
    }

    /// Insert before `index`, as `list.insert` does.
    fn insert(&self, py: Python<'_>, index: isize, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = to_input(value)?;
        write(py, &self.tree, |cfg| {
            let len = cfg.len(self.id) as isize;
            let position = if index < 0 {
                (index + len).max(0)
            } else {
                index
            };
            cfg.insert_input(self.id, position as usize, &value)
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
        write(py, &self.tree, |cfg| {
            while cfg.len(self.id) > 0 {
                cfg.delete(self.id, "0")?;
            }
            Ok(())
        })
    }

    /// Equal to a list, a tuple or a config holding the same values. Interpolations
    /// are compared as written.
    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        equals(py, &self.tree, self.id, other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let plain = read(py, &self.tree, |cfg| {
            crate::config::config_value_to_py(
                py,
                &cfg.to_container(self.id, false, false).map_err(to_py_err)?,
            )
        })?;
        Ok(plain.bind(py).repr()?.to_string())
    }

    /// The value of a flag on this node or its closest ancestor that sets it.
    fn _get_flag(&self, py: Python<'_>, flag: &str) -> PyResult<Option<bool>> {
        read(py, &self.tree, |cfg| Ok(cfg.get_flag(self.id, flag)))
    }

    /// The value of a flag set on this node itself.
    fn _get_node_flag(&self, py: Python<'_>, flag: &str) -> PyResult<Option<bool>> {
        read(py, &self.tree, |cfg| Ok(cfg.node_flag(self.id, flag)))
    }

    #[pyo3(signature = (flag, value))]
    fn _set_flag(&self, py: Python<'_>, flag: &str, value: Option<bool>) -> PyResult<()> {
        write(py, &self.tree, |cfg| {
            cfg.set_flag(self.id, flag, value);
            Ok(())
        })
    }
}
