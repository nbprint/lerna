# Copyright (c) Lerna Contributors. All Rights Reserved
"""The OmegaConf implementation that lerna uses.

The environment variable ``LERNA_OMEGACONF`` selects it: ``python`` is the
``omegaconf`` package and ``rust`` is the implementation in lerna's Rust extension.
Without the variable lerna uses the ``omegaconf`` package, except on Emscripten
(Pyodide), where the package is not a dependency and the Rust implementation is used.
"""

import os
import sys
from typing import TYPE_CHECKING

BACKEND = os.environ.get("LERNA_OMEGACONF") or ("rust" if sys.platform == "emscripten" else "python")
if BACKEND not in ("python", "rust"):
    raise ValueError(f"LERNA_OMEGACONF must be 'python' or 'rust', got '{BACKEND}'")

if TYPE_CHECKING or BACKEND == "python":
    from omegaconf import MISSING, AnyNode, Container, DictConfig, ListConfig, Node, OmegaConf, SCMode, _impl, flag_override, open_dict, read_write
    from omegaconf._utils import (
        _get_value,
        is_dict_annotation,
        is_list_annotation,
        is_structured_config,
        is_supported_union_annotation,
        split_key,
        type_str,
    )
    from omegaconf.basecontainer import BaseContainer
    from omegaconf.errors import (
        ConfigAttributeError,
        ConfigKeyError,
        InterpolationKeyError,
        InterpolationResolutionError,
        InterpolationToMissingValueError,
        MissingMandatoryValue,
        OmegaConfBaseException,
        ReadonlyConfigError,
        UnsupportedValueType,
        ValidationError,
    )
    from omegaconf.omegaconf import _select_one

    if hasattr(OmegaConf, "is_tuple"):
        from omegaconf import TupleConfig  # ty: ignore[missing-module-member]

    try:
        from omegaconf._validation_context import _schema_validation  # ty: ignore[import-not-found]
        from omegaconf.experimental import _validate  # ty: ignore[import-not-found]
    except ImportError:
        _schema_validation = _validate = None
else:
    from lerna._internal.rust_omegaconf import (
        MISSING,
        AnyNode,
        BaseContainer,
        ConfigAttributeError,
        ConfigKeyError,
        Container,
        DictConfig,
        InterpolationKeyError,
        InterpolationResolutionError,
        InterpolationToMissingValueError,
        ListConfig,
        MissingMandatoryValue,
        Node,
        OmegaConf,
        OmegaConfBaseException,
        ReadonlyConfigError,
        SCMode,
        TupleConfig,
        UnsupportedValueType,
        ValidationError,
        _get_value,
        _impl,
        _schema_validation,
        _select_one,
        _validate,
        flag_override,
        is_dict_annotation,
        is_list_annotation,
        is_structured_config,
        is_supported_union_annotation,
        open_dict,
        read_write,
        split_key,
        type_str,
    )

__all__ = [
    "BACKEND",
    "MISSING",
    "AnyNode",
    "BaseContainer",
    "ConfigAttributeError",
    "ConfigKeyError",
    "Container",
    "DictConfig",
    "InterpolationKeyError",
    "InterpolationResolutionError",
    "InterpolationToMissingValueError",
    "ListConfig",
    "MissingMandatoryValue",
    "Node",
    "OmegaConf",
    "OmegaConfBaseException",
    "ReadonlyConfigError",
    "SCMode",
    "UnsupportedValueType",
    "ValidationError",
    "_get_value",
    "_impl",
    "_schema_validation",
    "_select_one",
    "_validate",
    "flag_override",
    "is_dict_annotation",
    "is_list_annotation",
    "is_structured_config",
    "is_supported_union_annotation",
    "open_dict",
    "read_write",
    "split_key",
    "type_str",
]

if hasattr(OmegaConf, "is_tuple"):
    __all__ += ["TupleConfig"]
