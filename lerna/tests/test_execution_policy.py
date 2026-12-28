# SPDX-FileCopyrightText: Contributors to Hydra
# SPDX-License-Identifier: MIT

import re
import types
import warnings
from pathlib import Path
from typing import Any

from pytest import MonkeyPatch, mark, param, raises

from lerna._internal import execution_policy, logging_config
from lerna._internal.execution_policy import _capture_execution_policy, _execution_policy_digest
from lerna._internal.instantiate import _instantiate2
from lerna._internal.instantiate._instantiate2 import _resolve_target
from lerna.errors import InstantiationException
from lerna.omegaconf import OmegaConf
from lerna.utils import UNSAFE_DISABLE_EXECUTION_CHECKS, instantiate

_DIGEST_CALL = re.compile(r"_validated_execution_policy\(\s*\"([0-9a-f]{64})\"", re.MULTILINE)


@mark.parametrize("module", [param(_instantiate2, id="instantiate"), param(logging_config, id="logging_config")])
def test_embedded_policy_digest_is_current(module: Any) -> None:
    """The digest pinned at each call site must match the policy tables.

    Editing the tables in execution_policy.py changes the digest and must be
    accompanied by updating the constants these call sites pass.
    """
    embedded = _DIGEST_CALL.findall(Path(module.__file__).read_text())
    assert embedded, f"no policy digest found in {module.__name__}"
    expected = _execution_policy_digest(_capture_execution_policy())
    for digest in embedded:
        assert digest == expected


@mark.parametrize(
    "value",
    [
        param("???", id="missing"),
        param("${configured}", id="interpolation"),
        param({"nested": "???"}, id="nested_missing"),
        param({"nested": "${configured}"}, id="nested_interpolation"),
        param(["???"], id="list_missing"),
        param(("${configured}",), id="tuple_interpolation"),
    ],
)
def test_callsite_override_rejects_omegaconf_syntax(value: Any) -> None:
    config = {"_target_": "lerna.tests.instantiate.AClass", "configured": 10}
    with raises(InstantiationException, match="Call-site override"):
        instantiate(config, a=value, b=20, c=30)


@mark.parametrize("value", [param("???", id="missing"), param("${value}", id="interpolation")])
def test_callsite_positional_override_rejects_omegaconf_syntax(value: str) -> None:
    config = {"_target_": "lerna.tests.instantiate.ArgsClass"}
    with raises(InstantiationException, match=re.escape("Call-site override '_args_.0'")):
        instantiate(config, value)


def replace_execution_policy_targets() -> None:
    execution_policy.LEGACY_EXECUTION_TARGETS = frozenset()


@mark.parametrize(
    "target",
    sorted(execution_policy.LEGACY_EXECUTION_TARGETS | execution_policy.NON_WHITELISTABLE_TARGETS),
)
def test_execution_targets_follow_authorization_policy(target: str) -> None:
    assert execution_policy._is_blacklisted_target(target)
    with raises(InstantiationException, match="blacklisted"):
        execution_policy._authorize_target_name(target, target, "", None)
    if execution_policy._is_non_whitelistable_target(target):
        with raises(InstantiationException, match="cannot be authorized"):
            instantiate({"_target_": target}, _execution_whitelist_=target)
    else:
        execution_policy._authorize_target_name(target, target, "", (target,))


@mark.parametrize(
    "target",
    [
        "os.execl",
        "os.spawnl",
        "logging.config.valid_ident",
        "gc.collect",
        "doctest.OutputChecker",
        "shelve.open",
        "trace.main",
        "pydoc.cram",
        "pdb.help",
        "bdb.Bdb",
    ],
)
def test_execution_families_follow_authorization_policy(target: str) -> None:
    assert execution_policy._is_blacklisted_target(target)
    with raises(InstantiationException, match="blacklisted"):
        execution_policy._authorize_target_name(target, target, "", None)
    if execution_policy._is_non_whitelistable_target(target):
        with raises(InstantiationException, match="cannot be authorized"):
            _resolve_target(target, "", (target,))
    else:
        assert callable(_resolve_target(target, "", (target,)))


def test_ineffective_sys_modules_entries_are_not_in_policy() -> None:
    for target in (
        "sys.modules.ipdb",
        "sys.modules.joblib",
        "sys.modules.resource",
        "sys.modules.psutil",
        "sys.modules.tkinter",
    ):
        assert target not in execution_policy.DEFAULT_BLACKLISTED_MODULES
        assert target not in execution_policy.LEGACY_EXECUTION_TARGETS


def test_blacklist_policy_sections_are_disjoint() -> None:
    assert execution_policy.DEFAULT_BLACKLISTED_MODULES.isdisjoint(execution_policy.LEGACY_EXECUTION_TARGETS)


def test_execution_policy_collections_are_immutable() -> None:
    for collection in (
        execution_policy.DEFAULT_BLACKLISTED_MODULES,
        execution_policy.CALLBACK_DISPATCH_TARGETS,
        execution_policy.CALLABLE_WRAPPER_TARGETS,
        execution_policy._NON_CALLABLE_MOCK_TARGETS,
        execution_policy._NON_CALLABLE_MOCK_SAFE_PARAMETERS,
        execution_policy.LEGACY_EXECUTION_TARGETS,
        execution_policy.NON_WHITELISTABLE_TARGETS,
        execution_policy.LEGACY_EXECUTION_TARGET_PREFIX_EXCEPTIONS,
        execution_policy.LEGACY_COMPATIBLE_NON_WHITELISTABLE_TARGETS,
        execution_policy.DISCOVERY_TARGETS,
    ):
        assert isinstance(collection, frozenset)

    assert isinstance(execution_policy._CALLABLE_DESCRIPTOR_BINDING_TARGETS, types.MappingProxyType)


def test_policy_mutation_via_instantiate_is_blocked() -> None:
    target = "builtins.eval"
    assert target in execution_policy.LEGACY_EXECUTION_TARGETS

    cfg = {
        "disarm": {
            "_target_": "lerna._internal.execution_policy.LEGACY_EXECUTION_TARGETS.discard",
            "_args_": [target],
        },
        "proof": {"_target_": target, "_args_": ["40 + 2"]},
    }

    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)
        with raises(InstantiationException, match="implementation state"):
            instantiate(cfg)

    assert target in execution_policy.LEGACY_EXECUTION_TARGETS


@mark.parametrize(
    "execution_whitelist",
    [None, "lerna._internal.execution_policy.__dict__.update"],
)
def test_policy_namespace_cannot_be_rebound_from_config(
    execution_whitelist: Any,
) -> None:
    original = execution_policy.LEGACY_EXECUTION_TARGETS
    config = {
        "_target_": "lerna._internal.execution_policy.__dict__.update",
        "_args_": [{"LEGACY_EXECUTION_TARGETS": frozenset()}],
    }

    with raises(InstantiationException, match="implementation state"):
        instantiate(OmegaConf.create(config, flags={"allow_objects": True}), _execution_whitelist_=execution_whitelist)

    assert execution_policy.LEGACY_EXECUTION_TARGETS is original


def test_current_operation_uses_captured_policy() -> None:
    original = execution_policy.LEGACY_EXECUTION_TARGETS
    config = {
        "replace": {"_target_": f"{__name__}.replace_execution_policy_targets"},
        "proof": {"_target_": "builtins.eval", "_args_": ["40 + 2"]},
    }

    try:
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", UserWarning)
            with raises(InstantiationException, match="blacklisted"):
                instantiate(config)
    finally:
        execution_policy.LEGACY_EXECUTION_TARGETS = original


@mark.parametrize(
    "table", ["LEGACY_EXECUTION_TARGETS", "NON_WHITELISTABLE_TARGETS", "LEGACY_EXECUTION_TARGET_PREFIXES", "NON_WHITELISTABLE_TARGET_PREFIXES"]
)
def test_execution_policy_integrity_mismatch_fails_closed(monkeypatch: MonkeyPatch, table: str) -> None:
    monkeypatch.setattr(execution_policy, table, () if table.endswith("_PREFIXES") else frozenset())

    with raises(InstantiationException, match="integrity"):
        instantiate({"_target_": "lerna.tests.instantiate.AClass", "a": 10})


def test_unsafe_disable_bypasses_policy_integrity(monkeypatch: MonkeyPatch) -> None:
    monkeypatch.setattr(execution_policy, "LEGACY_EXECUTION_TARGETS", frozenset())

    assert (
        instantiate(
            {"_target_": "builtins.eval", "_args_": ["40 + 2"]},
            _execution_whitelist_=UNSAFE_DISABLE_EXECUTION_CHECKS,
        )
        == 42
    )


def test_generic_call_slots_are_not_permanently_blocked() -> None:
    assert execution_policy.LEGACY_EXECUTION_TARGETS.isdisjoint(
        {
            "builtins.builtin_function_or_method.__call__",
            "builtins.classmethod_descriptor.__call__",
            "builtins.method-wrapper.__call__",
            "builtins.method_descriptor.__call__",
            "builtins.type.__call__",
            "builtins.wrapper_descriptor.__call__",
        }
    )


def test_exact_blacklist_takes_precedence_over_prefix_exception(
    monkeypatch: Any,
) -> None:
    monkeypatch.setattr(
        execution_policy,
        "DEFAULT_BLACKLISTED_MODULES",
        frozenset({*execution_policy.DEFAULT_BLACKLISTED_MODULES, "trace.CoverageResults"}),
    )
    monkeypatch.setattr(
        execution_policy,
        "LEGACY_EXECUTION_TARGET_PREFIX_EXCEPTIONS",
        frozenset(
            {
                *execution_policy.LEGACY_EXECUTION_TARGET_PREFIX_EXCEPTIONS,
                "trace.CoverageResults",
            }
        ),
    )
    assert execution_policy._is_blacklisted_target("trace.CoverageResults")
