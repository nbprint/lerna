// Copyright (c) Lerna Contributors. All Rights Reserved
//! PyDictConfig - Python bindings for a dict node of a config

use std::collections::HashMap;

use pyo3::exceptions::PyKeyError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyIterator, PyList, PyTuple};

use lerna::omegaconf::{Config, ErrorKind, ListMergeMode, NodeId, ObjectType};
use lerna::config::ConfigValue;

use super::copy::{deep_copy, reduce};
use super::node::raw_item;
use super::omegaconf::{construct, to_config};
use super::{
    allows_objects, equals, key_of, locate, read, resolved_to_py,
    schema::to_input_with, to_py_err, write,
    MissingMandatoryValue, PyContainer, PyTree,
};

/// Python-facing DictConfig class
#[pyclass(name = "DictConfig", module = "lerna.lerna", extends = PyContainer, frozen)]
pub struct PyDictConfig {
    pub tree: Py<PyTree>,
    pub id: NodeId,
}

impl PyDictConfig {
    /// The tree that holds this node now, and its id there.
    pub(crate) fn at(&self, py: Python<'_>) -> PyResult<(Py<PyTree>, NodeId)> {
        locate(py, &self.tree, self.id)
    }

    pub(super) fn normalize(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<(String, Option<ConfigValue>)> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| Self::normalize_key(cfg, id, key))
    }

    pub(super) fn normalize_key(cfg: &Config, id: NodeId, key: &Bound<'_, PyAny>) -> PyResult<(String, Option<ConfigValue>)> {
        let py = key.py();
        let key = match cfg.key_type(id) {
            Some(ty) => super::schema::helper(py)?.call_method1("normalize_key", (crate::config::config_value_to_py(py, ty)?, key))?,
            None => key.clone(),
        };
        let (name, typed) = key_of(&key)?;
        // Python aliases False/True with integer keys 0/1.
        let alias = match typed {
            Some(ConfigValue::Bool(b)) => Some(ConfigValue::Int(i64::from(b))),
            Some(ConfigValue::Int(n @ (0 | 1))) => Some(ConfigValue::Bool(n == 1)),
            _ => None,
        };
        if let Some(alias) = alias {
            let other = alias.to_string();
            if cfg.child(id, &other).and_then(|child| cfg.typed_key(child)) == Some(&alias) {
                return Ok((other, Some(alias)));
            }
        }
        Ok((name, typed))
    }

    fn get_item(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| {
            let resolved = cfg.get(id, name).map_err(|mut err| {
                if err.kind == ErrorKind::ConfigKey {
                    if let Some(ObjectType::Struct(reference)) = cfg.object_type(id) {
                        err.message = format!("Key '{name}' not in '{}'", reference.name());
                        if let Ok(suggestion) = super::schema::helper(py)
                            .and_then(|module| module.call_method1("key_suggestion", (name, cfg.keys(id))))
                        {
                            err.message.push_str(&suggestion.to_string());
                        }
                    }
                }
                super::error_at(py, cfg, id, name, err)
            })?;
            resolved_to_py(py, &tree, cfg, id, resolved)
        })
    }

    fn set_item(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        let value = to_input_with(value, allows_objects(py, &tree, id)?)?;
        let (name, typed) = self.normalize(py, key)?;
        let mut owner = tree.bind(py).try_borrow_mut()?;
        let cfg = &mut owner.cfg;
        match typed {
            Some(typed) => cfg.set_typed_key_input(id, typed, &value),
            None => cfg.set_input(id, &name, &value),
        }.map_err(|err| super::error_at(py, cfg, id, &name, err))
    }

    /// The keys as Python objects, with the type they were given.
    fn key_list(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| Self::py_keys(py, cfg, id))
    }

    fn py_keys(py: Python<'_>, cfg: &Config, id: NodeId) -> PyResult<Vec<Py<PyAny>>> {
        cfg.keys(id)
            .iter()
            .map(|name| {
                let child = cfg
                    .child(id, name)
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
    #[pyo3(signature = (content=Python::attach(|py| PyDict::new(py).into_any().unbind()), *, ref_type=None, key_type=None, element_type=None, is_optional=true, flags=None))]
    fn new(
        py: Python<'_>,
        content: Py<PyAny>,
        ref_type: Option<&Bound<'_, PyAny>>,
        key_type: Option<&Bound<'_, PyAny>>,
        element_type: Option<&Bound<'_, PyAny>>,
        is_optional: bool,
        flags: Option<HashMap<String, bool>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        let content = match (key_type, content.bind(py).cast::<PyDict>()) {
            (Some(ty), Ok(dict)) => {
                let normalized = PyDict::new(py);
                let helper = super::schema::helper(py)?;
                for (key, value) in dict.iter() {
                    normalized.set_item(helper.call_method1("normalize_key", (ty, key))?, value)?;
                }
                normalized.into_any().unbind()
            }
            _ => content,
        };
        let mut cfg = construct(py, content.bind(py), ref_type, element_type, is_optional, flags, false)?;
        let id = cfg.root();
        if let Some(ty) = key_type {
            cfg.set_key_type(id, ConfigValue::Object(super::opaque(ty)?));
        }
        if !cfg.is_dict(id) {
            return Err(super::ValidationError::new_err(
                "DictConfig content must be a dict",
            ));
        }
        let tree = Py::new(py, PyTree::new(cfg))?;
        Ok(PyClassInitializer::from(PyContainer {}).add_subclass(Self { tree, id }))
    }

    fn __getitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.get_item(py, &self.normalize(py, key)?.0)
    }

    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        self.get_item(py, name).map_err(|error| {
            if error.is_instance_of::<PyKeyError>(py) {
                super::attribute_error(py, error)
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
                super::attribute_error(py, error)
            } else {
                error
            }
        })
    }

    fn __delitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        let (name, _) = self.normalize(py, key)?;
        let mut owner = tree.bind(py).try_borrow_mut()?;
        let cfg = &mut owner.cfg;
        cfg.delete(id, &name).map_err(|err| super::error_at(py, cfg, id, &name, err))
    }

    /// A key is in the config if it has a value that is not missing.
    fn __contains__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<bool> {
        let (tree, id) = self.at(py)?;
        let Ok((name, _)) = self.normalize(py, key) else {
            return Ok(false);
        };
        read(py, &tree, |cfg| {
            Ok(match cfg.get(id, &name) {
                Ok(_) => true,
                Err(error) => error.kind.is_interpolation_resolution(),
            })
        })
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| Ok(cfg.len(id)))
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyIterator>> {
        let keys = self.key_list(py)?;
        Ok(PyList::new(py, keys)?.try_iter()?.unbind())
    }

    fn keys(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let keys = self.key_list(py)?;
        Ok(py.get_type::<PyDict>().call_method1("fromkeys", (keys,))?.call_method0("keys")?.unbind())
    }

    fn values(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| {
            cfg.keys(id)
                .iter()
                .map(|name| {
                    let resolved = cfg.get(id, name).map_err(to_py_err)?;
                    resolved_to_py(py, &tree, cfg, id, resolved)
                })
                .collect()
        })
    }

    fn items(&self, py: Python<'_>) -> PyResult<Vec<(Py<PyAny>, Py<PyAny>)>> {
        Ok(self.key_list(py)?.into_iter().zip(self.values(py)?).collect())
    }

    /// The value at `key`, or `default` if the key is absent or its value is missing.
    #[pyo3(signature = (key, default=None))]
    fn get(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        default: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let (tree, id) = self.at(py)?;
        let (name, _) = self.normalize(py, key)?;
        read(py, &tree, |cfg| match cfg.get(id, &name) {
            Ok(resolved) => resolved_to_py(py, &tree, cfg, id, resolved),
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
    /// compared by what they resolve to, or as written when one does not resolve.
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

    fn _is_struct(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self._get_flag(py, "struct")? == Some(true))
    }

    fn _is_readonly(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self._get_flag(py, "readonly")? == Some(true))
    }
}

#[pymethods]
impl PyDictConfig {
    /// Remove a key and return its value, or `default` when the key is absent or its
    /// value is missing.
    #[pyo3(signature = (key, *default))]
    fn pop(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        default: &Bound<'_, PyTuple>,
    ) -> PyResult<Py<PyAny>> {
        let (tree, id) = self.at(py)?;
        if self._get_flag(py, "struct")? == Some(true) {
            return Err(super::config_error(py, "ConfigTypeError", "DictConfig in struct mode does not support pop".into()));
        }
        let (name, _) = self.normalize(py, key)?;
        let exists = read(py, &tree, |cfg| Ok(cfg.child(id, &name).is_some()))?;
        let fallback = || match default.get_item(0) {
            Ok(default) => Ok(default.unbind()),
            Err(_) => Err(super::config_error(py, "ConfigKeyError", format!("Key not found: '{name}'"))),
        };
        if !exists {
            return fallback();
        }
        let value = match self.get_item(py, &name) {
            Err(error) if error.is_instance_of::<MissingMandatoryValue>(py) && !default.is_empty() => {
                fallback()?
            }
            other => other?,
        };
        write(py, &tree, |cfg| cfg.delete(id, &name))?;
        Ok(value)
    }

    /// The value at `key`, after setting it to `default` when the key is not in the config.
    #[pyo3(signature = (key, default=None))]
    fn setdefault(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        default: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if !self.__contains__(py, key)? {
            let none = py.None();
            self.set_item(py, key, default.unwrap_or(none.bind(py)))?;
        }
        self.__getitem__(py, key)
    }

    /// Set the items of a mapping or of an iterable of pairs, then the keyword arguments.
    #[pyo3(signature = (other=None, **kwargs))]
    fn update(
        &self,
        py: Python<'_>,
        other: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        if let Some(other) = other {
            if other.hasattr("keys")? {
                for key in other.call_method0("keys")?.try_iter()? {
                    let key = key?;
                    self.set_item(py, &key, &other.get_item(&key)?)?;
                }
            } else {
                for pair in other.try_iter()? {
                    let pair = pair?;
                    self.set_item(py, &pair.get_item(0)?, &pair.get_item(1)?)?;
                }
            }
        }
        for (key, value) in kwargs.into_iter().flat_map(|kwargs| kwargs.iter()) {
            self.set_item(py, &key, &value)?;
        }
        Ok(())
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        let (tree, id) = self.at(py)?;
        write(py, &tree, |cfg| {
            for name in cfg.keys(id) {
                cfg.delete(id, &name)?;
            }
            Ok(())
        })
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

    /// Merge dicts, structured configs or other configs into this one.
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

    /// The items, of all keys or of `keys`. Without `resolve` a value is given as it
    /// is stored: `???` and interpolations as written, a container as its node.
    #[pyo3(signature = (resolve=true, keys=None))]
    fn items_ex(
        &self,
        py: Python<'_>,
        resolve: bool,
        keys: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<(Py<PyAny>, Py<PyAny>)>> {
        let (tree, id) = self.at(py)?;
        let mut items = Vec::new();
        for key in self.key_list(py)? {
            if let Some(keys) = keys {
                if !keys.contains(&key)? {
                    continue;
                }
            }
            let (name, _) = key_of(key.bind(py))?;
            let value = if resolve {
                self.get_item(py, &name)?
            } else {
                read(py, &tree, |cfg| match cfg.child(id, &name) {
                    Some(child) => raw_item(py, &tree, cfg, child),
                    None => Ok(py.None()),
                })?
            };
            items.push((key, value));
        }
        Ok(items)
    }

    /// Whether this config is an instance of a dataclass or attrs class.
    fn _is_typed(&self, py: Python<'_>) -> PyResult<bool> {
        let (tree, id) = self.at(py)?;
        read(py, &tree, |cfg| {
            Ok(matches!(cfg.object_type(id), Some(ObjectType::Struct(_))))
        })
    }
}

super::node::node_methods!(PyDictConfig);
super::node::container_methods!(PyDictConfig);
