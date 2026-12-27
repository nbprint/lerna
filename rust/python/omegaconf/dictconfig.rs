// Copyright (c) Lerna Contributors. All Rights Reserved
//! PyDictConfig - Python bindings for a dict node of a config

use pyo3::exceptions::{PyAttributeError, PyKeyError};
use pyo3::prelude::*;
use pyo3::types::{PyIterator, PyList};

use lerna::config::{ConfigDict, ConfigValue};
use lerna::omegaconf::{Config, ErrorKind, Input, NodeId, TypeSpec};

use super::{
    equals, key_of, read, resolved_to_py, schema::to_input, to_py_err, write, PyContainer, PyTree,
};

/// Python-facing DictConfig class
#[pyclass(name = "DictConfig", extends = PyContainer, frozen)]
pub struct PyDictConfig {
    pub tree: Py<PyTree>,
    pub id: NodeId,
}

impl PyDictConfig {
    fn get_item(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        read(py, &self.tree, |cfg| {
            let resolved = cfg.get(self.id, name).map_err(to_py_err)?;
            resolved_to_py(py, &self.tree, cfg, resolved)
        })
    }

    fn set_item(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let value = to_input(value)?;
        let (name, typed) = key_of(key)?;
        write(py, &self.tree, |cfg| match typed {
            Some(typed) => cfg.set_typed_key_input(self.id, typed, &value),
            None => cfg.set_input(self.id, &name, &value),
        })
    }

    /// The keys as Python objects, with the type they were given.
    fn py_keys(&self, py: Python<'_>, cfg: &Config) -> PyResult<Vec<Py<PyAny>>> {
        cfg.keys(self.id)
            .iter()
            .map(|name| {
                let child = cfg
                    .child(self.id, name)
                    .and_then(|child| cfg.typed_key(child));
                match child {
                    Some(typed) => crate::config::config_value_to_py(py, typed),
                    None => Ok(name.into_pyobject(py)?.into_any().unbind()),
                }
            })
            .collect()
    }
}

#[pymethods]
impl PyDictConfig {
    #[new]
    #[pyo3(signature = (content=None))]
    fn new(
        py: Python<'_>,
        content: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        let value = match content {
            Some(content) => to_input(content)?,
            None => Input::Value(ConfigValue::Dict(ConfigDict::new())),
        };
        let cfg = Config::from_input(&TypeSpec::any(), &value).map_err(to_py_err)?;
        let id = cfg.root();
        if !cfg.is_dict(id) {
            return Err(super::ValidationError::new_err(
                "DictConfig content must be a dict",
            ));
        }
        let tree = Py::new(py, PyTree { cfg })?;
        Ok(PyClassInitializer::from(PyContainer {}).add_subclass(Self { tree, id }))
    }

    fn __getitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.get_item(py, &key_of(key)?.0)
    }

    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        self.get_item(py, name).map_err(|error| {
            if error.is_instance_of::<PyKeyError>(py) {
                PyAttributeError::new_err(format!("Missing key {name}"))
            } else {
                error
            }
        })
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.set_item(py, key, value)
    }

    fn __setattr__(
        &self,
        py: Python<'_>,
        name: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.set_item(py, name, value).map_err(|error| {
            if error.is_instance_of::<PyKeyError>(py) {
                let message = error.value(py).getattr("args").and_then(|args| args.get_item(0));
                match message {
                    Ok(message) => PyAttributeError::new_err(message.to_string()),
                    Err(_) => error,
                }
            } else {
                error
            }
        })
    }

    fn __delitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<()> {
        let (name, _) = key_of(key)?;
        write(py, &self.tree, |cfg| cfg.delete(self.id, &name))
    }

    /// A key is in the config if it has a value that is not missing.
    fn __contains__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok((name, _)) = key_of(key) else {
            return Ok(false);
        };
        read(py, &self.tree, |cfg| {
            Ok(match cfg.get(self.id, &name) {
                Ok(_) => true,
                Err(error) => error.kind.is_interpolation_resolution(),
            })
        })
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        read(py, &self.tree, |cfg| Ok(cfg.len(self.id)))
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyIterator>> {
        let keys = self.keys(py)?;
        Ok(PyList::new(py, keys)?.try_iter()?.unbind())
    }

    fn keys(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        read(py, &self.tree, |cfg| self.py_keys(py, cfg))
    }

    fn values(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        read(py, &self.tree, |cfg| {
            cfg.keys(self.id)
                .iter()
                .map(|name| {
                    let resolved = cfg.get(self.id, name).map_err(to_py_err)?;
                    resolved_to_py(py, &self.tree, cfg, resolved)
                })
                .collect()
        })
    }

    fn items(&self, py: Python<'_>) -> PyResult<Vec<(Py<PyAny>, Py<PyAny>)>> {
        Ok(self.keys(py)?.into_iter().zip(self.values(py)?).collect())
    }

    /// The value at `key`, or `default` if the key is absent or its value is missing.
    #[pyo3(signature = (key, default=None))]
    fn get(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        default: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let (name, _) = key_of(key)?;
        read(py, &self.tree, |cfg| match cfg.get(self.id, &name) {
            Ok(resolved) => resolved_to_py(py, &self.tree, cfg, resolved),
            Err(error)
                if matches!(
                    error.kind,
                    ErrorKind::ConfigKey | ErrorKind::MissingMandatoryValue
                ) =>
            {
                Ok(default.unwrap_or_else(|| py.None()))
            }
            Err(error) => Err(to_py_err(error)),
        })
    }

    /// Equal to a dict or a config holding the same values. Interpolations are
    /// compared as written.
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

    fn _is_struct(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self._get_flag(py, "struct")? == Some(true))
    }

    fn _is_readonly(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self._get_flag(py, "readonly")? == Some(true))
    }
}
