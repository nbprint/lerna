# Copyright (c) Lerna Contributors. All Rights Reserved
import copy
import inspect
from collections.abc import Callable
from typing import Any

from lerna.omegaconf import BACKEND, Container, OmegaConf, split_key

# OmegaConf 2.4 reads \., \[, \] and \= in a key as literal characters
_HAS_ESCAPED_KEYS = split_key(r"a\.b") == ["a.b"]
_HAS_MISSING_LITERALS = inspect.signature(OmegaConf.is_missing).parameters["key"].default is not inspect.Parameter.empty

# OmegaConf 2.4 reworked register_resolver() and deprecated register_new_resolver().
# In 2.2/2.3 register_resolver() is the deprecated legacy API.
_register_resolver: Callable[..., None] = (
    OmegaConf.register_resolver
    if "annotation_validation" in inspect.signature(OmegaConf.register_resolver).parameters
    else OmegaConf.register_new_resolver
)


def _config_attributes(config: Any) -> dict[str, Any]:
    """The dict in which lerna keeps its own values on a root config. A copy of the config does not have them."""
    return config._attributes() if BACKEND == "rust" else config.__dict__


def _put_node(parent: Any, key: Any, node: Any) -> None:
    """Make ``node`` the item of ``parent`` under ``key`` as it is, without copying or validating it."""
    if BACKEND == "rust":
        parent._put_node(key, node)
    else:
        parent.__dict__["_content"][key] = node


def _put_nodes(parent: Any, nodes: list[Any]) -> None:
    """Replace the items of a list config with ``nodes`` as they are."""
    if BACKEND == "rust":
        parent._put_nodes(nodes)
    else:
        parent.__dict__["_content"] = nodes


def _is_missing_value(value: Any) -> bool:
    if _HAS_MISSING_LITERALS:
        return OmegaConf.is_missing(value)  # ty: ignore[missing-argument]
    return isinstance(value, str) and value == "???"


def _matches_deletion(current: Any, expected: Any) -> bool:
    structural_equality = getattr(OmegaConf, "structural_equality", None)
    if structural_equality is None:
        return expected == current
    if isinstance(current, Container):
        # Resolve a copy so a failed match leaves the original interpolations intact.
        current = copy.deepcopy(current)
        OmegaConf.resolve(current)
    return structural_equality(OmegaConf.create({"value": current}), OmegaConf.create({"value": expected}))
