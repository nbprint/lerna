# Copyright (c) Lerna Contributors. All Rights Reserved
"""Python-side inspection of structured configs for the Rust OmegaConf bindings.

The bindings compile this file into a private module. It describes dataclasses, attrs
classes, enums and type hints with plain tuples that the Rust side turns into schemas.
"""

import dataclasses
import difflib
import enum
import pathlib
import sys
import types
import typing

# Registered by the extension after loading this module.
KeyValidationError: type[ValueError]


class _EscapedMissing(str):
    """A decoded literal that must not be parsed again on assignment."""


def normalize_key(key_type, key):
    if key_type is typing.Any or isinstance(key, key_type):
        return key
    if key_type is bool and key in (0, 1):
        return bool(key)
    if issubclass(key_type, enum.Enum):
        try:
            if type(key) is str:
                return key_type[key.removeprefix(key_type.__name__ + ".")]
            if type(key) is int:
                return key_type(key)
        except (ValueError, KeyError):
            pass
    raise KeyValidationError(f"Key {key} ({type(key).__name__}) is incompatible with ({key_type.__name__})")


def key_suggestion(key, keys):
    matches = difflib.get_close_matches(key, keys)
    if not matches:
        return ""
    label = "Did you mean" if len(matches) == 1 else "Did you mean one of"
    return f". {label}: {', '.join(map(repr, matches))}?"


class SCMode(enum.Enum):
    DICT = 1
    DICT_CONFIG = 2
    INSTANTIATE = 3


def _attr():
    return sys.modules.get("attr")


def _is_attr_class(cls):
    attr = _attr()
    return attr is not None and attr.has(cls)


def is_structured(obj):
    """Whether obj is a dataclass or attrs class, or an instance of one."""
    cls = obj if isinstance(obj, type) else type(obj)
    return dataclasses.is_dataclass(cls) or _is_attr_class(cls)


def _field_types(cls):
    if dataclasses.is_dataclass(cls):
        hints = typing.get_type_hints(cls)
        return [(field.name, hints[field.name]) for field in dataclasses.fields(cls)]
    attr = _attr()
    attr.resolve_types(cls)
    return [(name, attrib.type) for name, attrib in attr.fields_dict(cls).items()]


def _is_frozen(cls):
    if dataclasses.is_dataclass(cls):
        return cls.__dataclass_params__.frozen
    return cls.__setattr__ == _attr()._make._frozen_setattrs


def hint(tp):
    """Describe a type hint as a tuple: its kind, then what the kind needs."""
    if tp is typing.Any or tp is None:
        return ("any",)
    origin = typing.get_origin(tp)
    args = typing.get_args(tp)
    if origin is typing.Union or origin is types.UnionType:
        rest = [arg for arg in args if arg is not type(None)]
        inner = hint(rest[0]) if len(rest) == 1 else ("union", tuple(hint(arg) for arg in rest))
        return inner if len(rest) == len(args) or inner == ("any",) else ("optional", inner)
    if origin is tuple or tp is tuple:
        if tp in (tuple, typing.Tuple) or (args and args[-1] is Ellipsis):
            return ("variadic_tuple", hint(args[0]) if args else ("any",))
        return ("tuple", tuple(hint(arg) for arg in args))
    if origin is list or tp is list:
        return ("list", hint(args[0]) if args else ("any",))
    if origin is dict or tp is dict:
        return ("dict", hint(args[1]) if args else ("any",))
    if tp is bool:
        return ("bool",)
    if tp is int:
        return ("int",)
    if tp is float:
        return ("float",)
    if tp is str:
        return ("str",)
    if isinstance(tp, type):
        if issubclass(tp, pathlib.PurePath):
            return ("path",)
        if issubclass(tp, enum.Enum):
            return ("enum", tp)
        if is_structured(tp):
            return ("struct", tp)
    raise ValueError(f"Unsupported value type: {tp}")


def describe(cls, objects):
    """The name of a class, the structured classes it derives from, whether its
    instances are frozen, and its fields as (name, hint) pairs."""
    bases = [base for base in cls.__mro__[1:] if is_structured(base)]
    fields = []
    for name, tp in _field_types(cls):
        if tp is object:
            if not objects:
                raise ValueError("Unexpected type annotation: object")
            tp = typing.Any
        fields.append((name, hint(tp)))
    return cls.__name__, bases, _is_frozen(cls), fields


def values(obj):
    """The fields of a class or an instance as (name, value) pairs. A field without
    a value is '???'."""
    is_type = isinstance(obj, type)
    out = []
    if dataclasses.is_dataclass(obj):
        for field in dataclasses.fields(obj):
            if not is_type:
                value = getattr(obj, field.name)
            elif field.default is not dataclasses.MISSING:
                value = field.default
            elif field.default_factory is not dataclasses.MISSING:
                value = field.default_factory()
            else:
                value = "???"
            out.append((field.name, "???" if value is dataclasses.MISSING else value))
        return out
    attr = _attr()
    for name, attrib in attr.fields_dict(obj if is_type else type(obj)).items():
        if not is_type:
            value = getattr(obj, name)
        else:
            value = attrib.default
            if isinstance(value, attr.Factory):
                value = value.factory()
        out.append((name, "???" if value is attr.NOTHING else value))
    return out


def members(cls):
    """The name of an enum and its members as (name, value) pairs."""
    return cls.__name__, [(member.name, member.value) for member in cls]


def instantiate(cls, items):
    """An instance of a dataclass or attrs class from the items of its config."""
    if dataclasses.is_dataclass(cls):
        init = {field.name for field in dataclasses.fields(cls) if field.init}
    else:
        init = {name for name, attrib in _attr().fields_dict(cls).items() if attrib.init}
    try:
        result = cls(**{key: value for key, value in items.items() if key in init})
    except TypeError as exc:
        raise TypeError(f"Could not create instance of `{cls.__name__}`: {exc}") from exc
    for key, value in items.items():
        if key not in init:
            setattr(result, key, value)
    return result
