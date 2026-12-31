// Copyright (c) Lerna Contributors. All Rights Reserved
//! Immutable sequence view. The storage and indexing rules are shared with ListConfig.

use std::collections::HashMap;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyIterator, PySlice, PyTuple};

use lerna::omegaconf::{Config, NodeId, Type, TypeSpec};

use super::omegaconf::PyOmegaConf;
use super::{schema, to_py_err, PyContainer, PyListConfig, PyTree};

#[pyclass(name = "TupleConfig", module = "lerna.lerna", extends = PyContainer, frozen)]
pub struct PyTupleConfig(pub PyListConfig);

impl PyTupleConfig {
    pub(crate) fn at(&self, py: Python<'_>) -> PyResult<(Py<PyTree>, NodeId)> {
        self.0.at(py)
    }

    fn raw<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let items = self.0._iter_ex(py, false)?;
        py.get_type::<PyTuple>()
            .call1((items,))?
            .cast_into()
            .map_err(Into::into)
    }

    fn immutable(py: Python<'_>) -> PyErr {
        super::config_error(py, "ConfigTypeError", "TupleConfig is immutable".into())
    }
}

#[pymethods]
impl PyTupleConfig {
    #[new]
    #[pyo3(signature = (content, *, ref_type=None, is_optional=true, flags=None))]
    fn new(
        py: Python<'_>,
        content: &Bound<'_, PyAny>,
        ref_type: Option<&Bound<'_, PyAny>>,
        is_optional: bool,
        flags: Option<HashMap<String, bool>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        let objects = flags
            .as_ref()
            .is_some_and(|f| f.get("allow_objects") == Some(&true));
        let mut spec = schema::root_spec(py, ref_type, None, is_optional, true, objects)?;
        if let Type::List(_) = spec.ty {
            spec.ty = Type::VariadicTuple(Box::new(TypeSpec::any()));
        }
        let mut cfg = Config::from_input(&spec, &schema::to_input_with(content, objects)?)
            .map_err(to_py_err)?;
        let id = cfg.root();
        for (name, value) in flags.into_iter().flatten() {
            cfg.set_flag(id, &name, Some(value));
        }
        let tree = Py::new(py, PyTree::new(cfg))?;
        Ok(PyClassInitializer::from(PyContainer {}).add_subclass(Self(PyListConfig { tree, id })))
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        self.0.__len__(py)
    }

    fn __getitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        if index.is_instance_of::<PySlice>() {
            let slice = self.raw(py)?.as_any().get_item(index)?;
            return PyOmegaConf::create(py, Some(&slice), None, None);
        }
        self.0.__getitem__(py, index.extract()?)
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyIterator>> {
        self.0.__iter__(py)
    }

    #[pyo3(signature = (index, default_value=None))]
    fn get(
        &self,
        py: Python<'_>,
        index: isize,
        default_value: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        self.0.get(py, index, default_value)
    }

    #[pyo3(signature = (value, start=0, stop=None))]
    fn index(
        &self,
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        start: usize,
        stop: Option<usize>,
    ) -> PyResult<usize> {
        self.0.index(py, value, start, stop)
    }

    fn count(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<usize> {
        self.0.count(py, value)
    }

    #[pyo3(signature = (resolve=true))]
    fn _iter_ex(&self, py: Python<'_>, resolve: bool) -> PyResult<Py<PyIterator>> {
        self.0._iter_ex(py, resolve)
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        if !other.is_instance_of::<PyTuple>() && !other.is_instance_of::<Self>() {
            return Ok(false);
        }
        self.0.__eq__(py, other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.raw(py)?.repr()?.to_string())
    }

    fn __add__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let rhs = match other.cast::<Self>() {
            Ok(node) => node.get().raw(py)?.into_any(),
            Err(_) => other.clone(),
        };
        let sum = self.raw(py)?.call_method1("__add__", (rhs,))?;
        PyOmegaConf::create(py, Some(&sum), None, None)
    }

    fn __radd__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let sum = other
            .cast::<PyTuple>()?
            .call_method1("__add__", (self.raw(py)?,))?;
        PyOmegaConf::create(py, Some(&sum), None, None)
    }

    fn __mul__(&self, py: Python<'_>, count: isize) -> PyResult<Py<PyAny>> {
        let product = self.raw(py)?.call_method1("__mul__", (count,))?;
        PyOmegaConf::create(py, Some(&product), None, None)
    }

    fn __rmul__(&self, py: Python<'_>, count: isize) -> PyResult<Py<PyAny>> {
        self.__mul__(py, count)
    }

    fn __setitem__(&self, py: Python<'_>, _key: Py<PyAny>, _value: Py<PyAny>) -> PyResult<()> {
        Err(Self::immutable(py))
    }

    fn __delitem__(&self, py: Python<'_>, _key: Py<PyAny>) -> PyResult<()> {
        Err(Self::immutable(py))
    }

    fn __iadd__(&self, py: Python<'_>, _other: Py<PyAny>) -> PyResult<()> {
        Err(Self::immutable(py))
    }

    fn __imul__(&self, py: Python<'_>, _count: Py<PyAny>) -> PyResult<()> {
        Err(Self::immutable(py))
    }

    fn copy(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.0.copy(py)
    }

    fn __copy__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.copy(py)
    }

    fn __deepcopy__(&self, py: Python<'_>, _memo: Py<PyAny>) -> PyResult<Py<PyAny>> {
        self.copy(py)
    }

    fn __reduce__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        self.0.__reduce__(py)
    }
}

macro_rules! immutable_methods {
    ($($method:ident),*) => {
        #[pymethods]
        impl PyTupleConfig {
            $(
                #[pyo3(signature = (*_args, **_kwargs))]
                fn $method(&self, py: Python<'_>, _args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<()> {
                    Err(Self::immutable(py))
                }
            )*
        }
    };
}

immutable_methods!(append, clear, extend, insert, pop, remove, reverse, sort);
super::node::node_methods!(PyTupleConfig);
super::node::container_methods!(PyTupleConfig);
