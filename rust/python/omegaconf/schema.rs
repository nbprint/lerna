// Copyright (c) Lerna Contributors. All Rights Reserved
//! Structured configs: dataclasses, attrs classes and enums as config schemas.
//!
//! A Python class is described once to the Rust implementation and kept here, so that
//! a config node can be turned back into the class it came from.

use std::collections::HashMap;
use std::ffi::CString;
use std::sync::{LazyLock, Mutex};

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple, PyType};

use lerna::config::ConfigValue;
use lerna::omegaconf::{
    define_struct, register_enum, reserve_struct, EnumDef, EnumRef, Input, StructDef, StructRef,
    ErrorKind, OmegaConfError, Type, TypeSpec,
};

use super::{is_vanilla_container, key_of, read, to_value, to_value_with, ValidationError};

#[derive(Default)]
struct Registry {
    structs: HashMap<(usize, bool), StructRef>,
    struct_classes: HashMap<StructRef, Py<PyAny>>,
    enums: HashMap<usize, EnumRef>,
    enum_classes: HashMap<EnumRef, Py<PyAny>>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);
static HELPER: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

/// The Python module that inspects classes and type hints.
pub(crate) fn helper(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    HELPER
        .get_or_try_init(py, || {
            let code = CString::new(include_str!("schema.py"))?;
            PyModule::from_code(py, &code, c"schema.py", c"lerna._omegaconf_schema")
                .map(Bound::unbind)
        })
        .map(|module| module.bind(py))
}

/// A failure to describe a class is reported as a `ValidationError`.
fn invalid(error: PyErr) -> PyErr {
    Python::attach(|py| {
        if error.is_instance_of::<pyo3::exceptions::PyValueError>(py) {
            ValidationError::new_err(error.value(py).to_string())
        } else {
            error
        }
    })
}

pub(crate) fn is_structured(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    helper(obj.py())?
        .call_method1("is_structured", (obj,))?
        .extract()
}

pub(super) fn is_enum_member(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    let enum_class = helper(obj.py())?.getattr("enum")?.getattr("Enum")?;
    obj.is_instance(&enum_class)
}

fn enum_ref(cls: &Bound<'_, PyAny>) -> PyResult<EnumRef> {
    let key = cls.as_ptr() as usize;
    if let Some(reference) = REGISTRY.lock().unwrap().enums.get(&key) {
        return Ok(*reference);
    }
    let (name, members): (String, Vec<(String, Bound<'_, PyAny>)>) = helper(cls.py())?
        .call_method1("members", (cls,))?
        .extract()?;
    let members = members
        .into_iter()
        .map(|(member, value)| {
            let value = if value.is_exact_instance_of::<PyInt>() {
                value.extract().map_or(ConfigValue::Null, ConfigValue::Int)
            } else if let Ok(text) = value.cast::<PyString>() {
                ConfigValue::String(text.to_string())
            } else {
                ConfigValue::Null
            };
            (member, value)
        })
        .collect();
    let reference = register_enum(EnumDef { name, members });
    let mut registry = REGISTRY.lock().unwrap();
    registry.enums.insert(key, reference);
    registry
        .enum_classes
        .insert(reference, cls.clone().unbind());
    Ok(reference)
}

/// The schema of a dataclass or attrs class, described on first use.
pub(crate) fn struct_ref(cls: &Bound<'_, PyAny>) -> PyResult<StructRef> {
    struct_ref_with(cls, false)
}

pub(crate) fn struct_ref_with(cls: &Bound<'_, PyAny>, objects: bool) -> PyResult<StructRef> {
    let key = (cls.as_ptr() as usize, objects);
    if let Some(reference) = REGISTRY.lock().unwrap().structs.get(&key) {
        return Ok(*reference);
    }
    // The reference is known before the fields are described, so that a class may
    // name itself in the type of a field.
    let reference = reserve_struct();
    {
        let mut registry = REGISTRY.lock().unwrap();
        if let Some(&original) = registry.structs.get(&(key.0, !objects)) {
            reference.set_identity(original);
        }
        registry.structs.insert(key, reference);
        registry
            .struct_classes
            .insert(reference, cls.clone().unbind());
    }
    let described = describe(cls, objects).map_err(invalid);
    match described {
        Ok(def) => {
            define_struct(reference, def);
            let cls = cls.clone().unbind();
            reference.set_factory(move || Python::attach(|py| {
                field_values(cls.bind(py), objects)
                    .map(|fields| Input::Struct(reference, fields))
                    .map_err(|err| OmegaConfError::new(ErrorKind::Validation, err.to_string()))
            }));
            Ok(reference)
        }
        Err(error) => {
            let mut registry = REGISTRY.lock().unwrap();
            registry.structs.remove(&key);
            registry.struct_classes.remove(&reference);
            Err(error)
        }
    }
}

fn describe(cls: &Bound<'_, PyAny>, objects: bool) -> PyResult<StructDef> {
    let helper = helper(cls.py())?;
    type Described<'py> = (
        String,
        Vec<Bound<'py, PyAny>>,
        bool,
        Vec<(String, Bound<'py, PyAny>)>,
    );
    let (name, bases, frozen, fields): Described<'_> =
        helper.call_method1("describe", (cls, objects))?.extract()?;
    let bases = bases.iter().map(|base| struct_ref_with(base, objects)).collect::<PyResult<_>>()?;
    let fields = fields
        .iter()
        .map(|(field, hint)| Ok((field.clone(), type_spec(hint, objects)?)))
        .collect::<PyResult<_>>()?;
    Ok(StructDef {
        name,
        bases,
        fields,
        defaults: Vec::new(),
        frozen,
    })
}

/// The type that a described type hint stands for.
fn type_spec(hint: &Bound<'_, PyAny>, objects: bool) -> PyResult<TypeSpec> {
    let kind: String = hint.get_item(0)?.extract()?;
    let inner = || type_spec(&hint.get_item(1)?, objects);
    Ok(match kind.as_str() {
        "optional" => TypeSpec {
            optional: true,
            ..inner()?
        },
        "bool" => TypeSpec::required(Type::Bool),
        "int" => TypeSpec::required(Type::Int),
        "float" => TypeSpec::required(Type::Float),
        "str" => TypeSpec::required(Type::Str),
        "path" => TypeSpec::required(Type::Path),
        "list" => TypeSpec::required(Type::List(Box::new(inner()?))),
        "variadic_tuple" => TypeSpec::required(Type::VariadicTuple(Box::new(inner()?))),
        "tuple" | "union" => {
            let fields = hint.get_item(1)?.try_iter()?
                .map(|field| type_spec(&field?, objects)).collect::<PyResult<Vec<_>>>()?;
            if kind == "tuple" {
                TypeSpec::required(Type::Tuple(fields))
            } else {
                if fields.iter().any(|field| !matches!(field.ty, Type::Struct(_) | Type::Bool | Type::Int | Type::Float | Type::Str)) {
                    return Err(super::ValidationError::new_err("Unsupported union member"));
                }
                TypeSpec::required(Type::Union(fields))
            }
        }
        "dict" => TypeSpec::required(Type::Dict(Box::new(inner()?))),
        "enum" => TypeSpec::required(Type::Enum(enum_ref(&hint.get_item(1)?)?)),
        "struct" => TypeSpec::required(Type::Struct(struct_ref_with(&hint.get_item(1)?, objects)?)),
        _ => TypeSpec::any(),
    })
}

/// The type of the root of a config created with `ref_type`, `element_type` and
/// `is_optional`, for a dict or a list.
pub(crate) fn root_spec(
    py: Python<'_>,
    ref_type: Option<&Bound<'_, PyAny>>,
    element_type: Option<&Bound<'_, PyAny>>,
    is_optional: bool,
    list: bool,
    objects: bool,
) -> PyResult<TypeSpec> {
    let described = |tp: &Bound<'_, PyAny>| {
        type_spec(&helper(py)?.call_method1("hint", (tp,)).map_err(invalid)?, objects)
    };
    let container = |element: TypeSpec| {
        let element = Box::new(element);
        TypeSpec::required(if list {
            Type::List(element)
        } else {
            Type::Dict(element)
        })
    };
    let mut spec = match ref_type.map(described).transpose()? {
        Some(spec) if !matches!(spec.ty, Type::Any) => spec,
        _ => container(match element_type {
            Some(element) => described(element)?,
            None => TypeSpec::any(),
        }),
    };
    spec.optional = is_optional;
    Ok(spec)
}

/// The value of each field of a class or an instance.
fn field_values(obj: &Bound<'_, PyAny>, objects: bool) -> PyResult<Vec<(String, Input)>> {
    let values: Vec<(String, Bound<'_, PyAny>)> = helper(obj.py())?
        .call_method1("values", (obj,))?
        .extract()?;
    values
        .iter()
        .map(|(name, value)| Ok((name.clone(), to_input_with(value, objects)?)))
        .collect()
}

/// Convert a Python object to a value for a config, keeping dataclasses, attrs classes
/// and enum members as what they are.
pub(crate) fn to_input(obj: &Bound<'_, PyAny>) -> PyResult<Input> {
    to_input_with(obj, false)
}

/// [`to_input`] that, with `objects`, keeps a value of an unsupported type as it is.
pub(crate) fn to_input_with(obj: &Bound<'_, PyAny>, objects: bool) -> PyResult<Input> {
    let py = obj.py();
    if obj.is_none()
        || obj.is_exact_instance_of::<PyBool>()
        || obj.is_exact_instance_of::<PyInt>()
        || obj.is_exact_instance_of::<PyFloat>()
        || obj.is_exact_instance_of::<PyString>()
    {
        return Ok(Input::Value(to_value(obj)?));
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut items = Vec::with_capacity(dict.len());
        for (key, value) in dict.iter() {
            let key = match key_of(&key)? {
                (name, None) => ConfigValue::String(name),
                (_, Some(typed)) => typed,
            };
            items.push((key, to_input_with(&value, objects)?));
        }
        return Ok(Input::Dict(items));
    }
    if obj.is_instance_of::<PyList>() || obj.is_instance_of::<PyTuple>() {
        let mut items = Vec::new();
        for item in obj.try_iter()? {
            items.push(to_input_with(&item?, objects)?);
        }
        return Ok(if obj.is_exact_instance_of::<PyTuple>() {
            Input::Tuple(items)
        } else {
            Input::List(items)
        });
    }
    if let Ok((tree, id)) = super::node_of(obj) {
        return read(py, &tree, |cfg| {
            if cfg.is_container(id) {
                Ok(Input::Config(Box::new(cfg.extract(id))))
            } else {
                Ok(cfg.to_input(id))
            }
        });
    }
    if is_vanilla_container(obj) {
        // A config of the omegaconf package keeps its enum members and loses its classes.
        let plain = py
            .import("omegaconf")?
            .getattr("OmegaConf")?
            .call_method1("to_container", (obj,))?;
        return to_input_with(&plain, objects);
    }
    if is_enum_member(obj)? {
        let name: String = obj.getattr("name")?.extract()?;
        return Ok(Input::Enum(enum_ref(&obj.get_type())?, name));
    }
    if is_structured(obj)? {
        let cls = if obj.is_instance_of::<PyType>() {
            obj.clone()
        } else {
            obj.get_type().into_any()
        };
        return Ok(Input::Struct(struct_ref_with(&cls, objects)?, field_values(obj, objects)?));
    }
    if let Ok(path) = obj.call_method0("__fspath__") {
        return Ok(Input::Value(to_value(&path)?));
    }
    Ok(Input::Value(to_value_with(obj, objects)?))
}

/// The Python class a struct was described from.
pub(crate) fn struct_class(py: Python<'_>, reference: StructRef) -> Option<Py<PyAny>> {
    let registry = REGISTRY.lock().unwrap();
    registry
        .struct_classes
        .get(&reference)
        .map(|cls| cls.clone_ref(py))
}

/// The Python class an enum was described from.
pub(crate) fn enum_class(py: Python<'_>, reference: EnumRef) -> Option<Py<PyAny>> {
    let registry = REGISTRY.lock().unwrap();
    registry
        .enum_classes
        .get(&reference)
        .map(|cls| cls.clone_ref(py))
}

/// The member of a Python enum with this name.
pub(crate) fn enum_member(py: Python<'_>, reference: EnumRef, name: &str) -> PyResult<Py<PyAny>> {
    match enum_class(py, reference) {
        Some(cls) => Ok(cls.bind(py).get_item(name)?.unbind()),
        None => Ok(name.into_pyobject(py)?.into_any().unbind()),
    }
}
