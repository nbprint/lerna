# Copyright (c) Lerna Contributors. All Rights Reserved
"""The names lerna uses from the ``omegaconf`` package, on the Rust implementation.

The classes come from lerna's Rust extension. The helpers that the ``omegaconf``
package keeps in private modules are written here, so that this module works where
the package is not installed.
"""

import re
from collections.abc import MutableMapping, Sequence
from types import UnionType
from typing import Any, ClassVar, Union, get_args, get_origin

from lerna.lerna import omegaconf as _rust

MISSING = _rust.MISSING
Container = _rust.Container
DictConfig = _rust.DictConfig
ListConfig = _rust.ListConfig
OmegaConf = _rust.OmegaConf
SCMode = _rust.SCMode
ValueNode = _rust.ValueNode
flag_override = _rust.flag_override
open_dict = _rust.open_dict
read_write = _rust.read_write
is_structured_config = _rust.is_structured_config

# As in omegaconf, where DictConfig is a MutableMapping and ListConfig a Sequence.
MutableMapping.register(DictConfig)
Sequence.register(ListConfig)

OmegaConfBaseException = _rust.OmegaConfBaseException
MissingMandatoryValue = _rust.MissingMandatoryValue
InterpolationKeyError = _rust.InterpolationKeyError
InterpolationResolutionError = _rust.InterpolationResolutionError
InterpolationToMissingValueError = _rust.InterpolationToMissingValueError

ReadonlyConfigError = _rust.ReadonlyConfigError
ValidationError = _rust.ValidationError

# The Rust classes raise the builtin errors where omegaconf raises these subclasses,
# and ValidationError for a value of an unsupported type.
ConfigKeyError = KeyError
ConfigAttributeError = AttributeError
UnsupportedValueType = ValidationError

# Every node of a config is one of these.
Node = (DictConfig, ListConfig, ValueNode)

# OmegaConf 2.4 validation of instantiate overrides is not implemented.
_schema_validation = _validate = None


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
    """Whether an annotation is a union of bool, int, float, str, bytes and None only."""
    if get_origin(type_) not in (Union, UnionType):
        return False
    return all(arg in (bool, int, float, str, bytes, type(None)) for arg in get_args(type_))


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
