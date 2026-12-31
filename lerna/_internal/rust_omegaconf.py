# Copyright (c) Lerna Contributors. All Rights Reserved
"""The names lerna uses from the ``omegaconf`` package, on the Rust implementation.

The classes come from lerna's Rust extension. The helpers that the ``omegaconf``
package keeps in private modules are written here, so that this module works where
the package is not installed.
"""

import re
from collections.abc import MutableMapping, MutableSequence, Sequence
from types import UnionType
from typing import Any, ClassVar, Union, get_args, get_origin

from lerna.lerna import omegaconf as _rust

MISSING = _rust.MISSING
Container = _rust.Container
DictConfig = _rust.DictConfig
ListConfig = _rust.ListConfig
TupleConfig = _rust.TupleConfig
OmegaConf = _rust.OmegaConf
SCMode = _rust.SCMode
ValueNode = _rust.ValueNode
flag_override = _rust.flag_override
open_dict = _rust.open_dict
read_write = _rust.read_write
is_structured_config = _rust.is_structured_config

# Match the container protocols of the Python implementation.
MutableMapping.register(DictConfig)
MutableSequence.register(ListConfig)
Sequence.register(TupleConfig)

OmegaConfBaseException = _rust.OmegaConfBaseException
MissingMandatoryValue = _rust.MissingMandatoryValue
InterpolationKeyError = _rust.InterpolationKeyError
InterpolationResolutionError = _rust.InterpolationResolutionError
InterpolationToMissingValueError = _rust.InterpolationToMissingValueError

ReadonlyConfigError = _rust.ReadonlyConfigError
ValidationError = _rust.ValidationError

ConfigKeyError = _rust.ConfigKeyError
ConfigAttributeError = _rust.ConfigAttributeError
UnsupportedValueType = ValidationError

# Every node of a config is one of these.
Node = (DictConfig, ListConfig, TupleConfig, ValueNode)

# Rust can inspect absent schemas without constructing a validation config.
_schema_validation = None


def _validate(config: Any, overrides: dict[str, Any], *, check_marker: Any) -> None:
    """Check supplied fields against annotations, without reading defaults or resolving nodes."""
    cls = config._metadata.object_type or config._metadata.ref_type
    fields = dict(_rust._field_types(cls)) if is_structured_config(cls) else {}
    for key, value in overrides.items():
        field = None if config._is_none() or config._is_missing() else config._get_node(key, validate_access=False)
        hint = fields.get(key, Any)
        if hint is Any and field is not None:
            hint = field._metadata.ref_type
            if hint is Any and isinstance(value, (dict, DictConfig)) and is_structured_config(field._metadata.object_type):
                hint = field._metadata.object_type
        _validate_value(value, hint, (key,), check_marker)


def _validate_value(value: Any, hint: Any, path: tuple[Any, ...], check_marker: Any) -> None:
    args = get_args(hint)
    optional = get_origin(hint) in (Union, UnionType) and type(None) in args
    if optional and len(args) == 2:
        hint = next(arg for arg in args if arg is not type(None))
        args = get_args(hint)
    if hint in (Any, object):
        return
    if isinstance(value, Node):
        if value._is_interpolation() or value._is_missing():
            return
        value = _get_value(value)
    elif isinstance(value, str):
        check_marker(value, path)

    if optional and value is None:
        return
    kind = get_origin(hint) or hint

    def reject() -> None:
        key = ".".join(map(str, path))
        error = ValidationError(f"Expected {hint}, got {type(value).__name__}\n    full_key: {key}")
        error.full_key = key
        raise error

    if kind in (Union, UnionType):
        actual = OmegaConf.get_type(value) if isinstance(value, DictConfig) else type(value)
        candidates = [arg for arg in args if is_structured_config(arg)]
        if actual is dict and len(candidates) == 1:
            actual = candidates[0]
        if actual not in args and not any(issubclass(actual, arg) for arg in candidates):
            reject()
        _validate_value(value, actual, path, check_marker)
    elif kind in (list, tuple):
        if OmegaConf.is_sequence(value):
            if OmegaConf.is_tuple(value) != (kind is tuple):
                reject()
        elif not isinstance(value, kind):
            reject()
        fixed = kind is tuple and args and args[-1] is not Ellipsis
        if fixed and len(value) != len(args):
            reject()
        for index in range(len(value)):
            element = args[index if fixed else 0] if args else Any
            item = value._get_child(index) if OmegaConf.is_sequence(value) else value[index]
            _validate_value(item, element, (*path, index), check_marker)
    elif kind is dict or is_structured_config(kind):
        if kind is not dict and isinstance(value, kind):
            for name, annotation in _rust._field_types(kind):
                _validate_value(getattr(value, name), annotation, (*path, name), check_marker)
            return
        if not isinstance(value, (dict, DictConfig)):
            reject()
        fields = dict(_rust._field_types(kind)) if kind is not dict else {}
        for name in value:
            if kind is not dict and name not in fields:
                raise ConfigKeyError(f"Key '{name}' not in '{kind.__name__}'\n    full_key: {'.'.join(map(str, (*path, name)))}")
            if args:
                _validate_value(name, args[0], (*path, name), check_marker)
            item = value._get_child(name) if isinstance(value, DictConfig) else value[name]
            annotation = args[1] if args else fields.get(name, Any)
            _validate_value(item, annotation, (*path, name), check_marker)
    elif not isinstance(value, kind) or (kind is int and isinstance(value, bool)):
        reject()


class _impl:
    """Stands in for the ``omegaconf._impl`` module, of which lerna only tests an attribute."""


_KEY_PATH_HEAD = re.compile(r"(\.)*[^.[]*")
_KEY_PATH_OTHER = re.compile(r"\.([^.[]*)|\[(.*?)\]")


def split_key(key: str) -> list[str]:
    """Split a key such as ``a.b[c].d`` into its parts, as omegaconf 2.3 does."""
    first = _KEY_PATH_HEAD.match(key)
    assert first is not None
    first_stop = first.span()[1]
    tokens = key[0:first_stop].split(".")
    if first_stop == len(key):
        return tokens
    if key[first_stop] == "[" and not tokens[-1]:
        # A key that starts with a bracket, such as [a] or ..[a], has no first part.
        tokens.pop()
    others = _KEY_PATH_OTHER.findall(key[first_stop:])
    tokens += [dot_key if dot_key else bracket_key for dot_key, bracket_key in others]
    return tokens


def is_supported_union_annotation(type_: Any) -> bool:
    """Whether the union contains only supported scalars and structured configs."""
    if get_origin(type_) not in (Union, UnionType):
        return False
    return all(arg in (bool, int, float, str, bytes, type(None)) or is_structured_config(arg) for arg in get_args(type_))


def is_dict_annotation(type_: Any) -> bool:
    return type_ is dict or get_origin(type_) is dict


def is_list_annotation(type_: Any) -> bool:
    return type_ is list or get_origin(type_) is list


def type_str(type_: Any) -> str:
    """The name of a type as it is written in an annotation."""
    if type_ is Any:
        return "Any"
    if type_ is ...:
        return "..."
    if get_origin(type_) is None and isinstance(type_, type):
        return type_.__name__
    return str(type_).replace("typing.", "")


def _get_value(value: Any) -> Any:
    """The value a node stores: a leaf as written, a container as itself."""
    if isinstance(value, ValueNode):
        return value._value()
    if isinstance(value, Container) and (value._is_none() or value._is_missing() or value._is_interpolation()):
        return value._value()
    return value


def _select_one(c: Any, key: str, throw_on_missing: bool, throw_on_type_error: bool = True) -> tuple[Any, Any]:
    """The node at one key of a container, with the key as the container indexes it."""
    assert isinstance(c, Container), f"Unexpected type: {c}"
    if c._is_none():
        return None, key
    ret_key: Any = key
    if isinstance(c, DictConfig):
        val = c._get_child(ret_key, validate_access=False)
    else:
        try:
            ret_key = int(key)
        except ValueError:
            if throw_on_type_error:
                raise TypeError(f"Index '{key}' ({type(key).__name__}) is not an int") from None
            return None, key
        val = c._get_child(ret_key) if 0 <= ret_key < len(c) else None
    if val is not None and val._is_missing() and throw_on_missing:
        raise MissingMandatoryValue(f"Missing mandatory value: {c._get_full_key(ret_key)}")
    return val, ret_key


def AnyNode(value: Any = None, flags: dict[str, bool] | None = None) -> Any:
    """A node that holds one value and has no parent."""
    return OmegaConf._any_node(value, flags)


class BaseContainer:
    """Stands in for ``omegaconf.basecontainer.BaseContainer``, of which lerna reads the resolvers."""

    _resolvers: ClassVar[dict[str, Any]] = {}
