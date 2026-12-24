// Copyright (c) Lerna Contributors. All Rights Reserved
//! Context managers that change the flags of a config for the length of a block.

use pyo3::prelude::*;
use pyo3::types::PyString;

/// Temporarily set flags on a config: `with flag_override(cfg, "struct", False): ...`
///
/// `names` is a flag name or a list of names, `values` a value or a list of values.
/// The flags are restored on exit.
#[pyclass(name = "flag_override")]
pub struct PyFlagOverride {
    config: Py<PyAny>,
    flags: Vec<(String, Option<bool>)>,
    previous: Vec<Option<bool>>,
}

impl PyFlagOverride {
    pub fn single(config: Py<PyAny>, name: &str, value: Option<bool>) -> Self {
        Self {
            config,
            flags: vec![(name.to_string(), value)],
            previous: Vec::new(),
        }
    }
}

#[pymethods]
impl PyFlagOverride {
    #[new]
    fn new(
        config: Py<PyAny>,
        names: &Bound<'_, PyAny>,
        values: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let flags = if names.is_instance_of::<PyString>() {
            vec![(names.extract()?, values.extract()?)]
        } else {
            let names: Vec<String> = names.extract()?;
            let values: Vec<Option<bool>> = values.extract()?;
            names.into_iter().zip(values).collect()
        };
        Ok(Self {
            config,
            flags,
            previous: Vec::new(),
        })
    }

    fn __enter__(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let config = self.config.bind(py);
        self.previous.clear();
        for (name, value) in &self.flags {
            let previous = config.call_method1("_get_node_flag", (name,))?.extract()?;
            self.previous.push(previous);
            config.call_method1("_set_flag", (name, *value))?;
        }
        Ok(self.config.clone_ref(py))
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&mut self, py: Python<'_>, _args: &Bound<'_, PyAny>) -> PyResult<bool> {
        let config = self.config.bind(py);
        for ((name, _), previous) in self.flags.iter().zip(self.previous.drain(..)) {
            config.call_method1("_set_flag", (name, previous))?;
        }
        Ok(false)
    }
}
