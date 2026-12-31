# Copyright (c) Lerna Contributors. All Rights Reserved
"""Bind the public API to Rust after collection. Upstream-only internals still use Python."""

import dataclasses
import sys
from pathlib import Path

import omegaconf as oc
import omegaconf._utils
import pytest

from lerna._internal import rust_omegaconf as api
from lerna.lerna import omegaconf as rust

BASELINE = Path(__file__).with_name("xfails.txt")
CRASHES = set(BASELINE.with_name("crashes.txt").read_text().splitlines())
# These 2.3 tests require mutable lists or ignore the declared tuple length.
LEGACY_TUPLES = {
    "tests/structured_conf/test_structured_config.py::TestConfigs::test_list_examples[dataclasses-TupleExamples]",
    "tests/structured_conf/test_structured_config.py::TestConfigs::test_list_examples[attr_classes-TupleExamples]",
    "tests/structured_conf/test_structured_config.py::TestConfigs::test_set_list_correct_type[dataclasses]",
    "tests/structured_conf/test_structured_config.py::TestConfigs::test_set_list_correct_type[attr_classes]",
    "tests/test_basic_ops_list.py::test_list_config_with_tuple",
    "tests/test_create.py::test_create_value[input_7-expected7]",
    "tests/test_merge.py::test_merge_no_eq_verify[a_0-b_0-expected0-merge]",
}
PythonOmegaConf = oc.OmegaConf
PythonContainer = oc.Container
replacements = {}


def convert(value):
    """Convert upstream parameters after collection so pytest keeps the original IDs."""
    if id(value) in replacements:
        return replacements[id(value)]
    if isinstance(value, PythonContainer):
        data = PythonOmegaConf.to_container(value, resolve=False)
        cls = rust.DictConfig if PythonOmegaConf.is_dict(value) else rust.ListConfig
        meta = value._metadata
        return cls(data, ref_type=meta.ref_type, element_type=meta.element_type, is_optional=meta.optional, flags=meta.flags)
    if type(value) is dict:
        return {k: convert(v) for k, v in value.items()}
    if type(value) in (tuple, list):
        return type(value)(convert(v) for v in value)
    if dataclasses.is_dataclass(value) and not isinstance(value, type) and type(value).__module__ == "tests.test_errors":
        return dataclasses.replace(value, **{field.name: convert(getattr(value, field.name)) for field in dataclasses.fields(value)})
    return value


def ensure_container(value, flags=None):
    return value if rust.OmegaConf.is_config(value) else rust.OmegaConf.create(value, flags=flags)


def missing_method(name):
    def missing(*args, **kwargs):
        raise AttributeError(f"Rust OmegaConf lacks {name}")

    return missing


def pytest_collection_modifyitems(config, items):
    if config.option.runxfail:
        raise pytest.UsageError("--runxfail would execute cases that crash the interpreter")
    replacements[id(omegaconf._utils._ensure_container)] = ensure_container
    replacements[id(omegaconf._utils._get_value)] = api._get_value
    for module in (oc, oc.errors):
        for name, original in vars(module).copy().items():
            if not name.startswith("_") and hasattr(rust, name):
                replacements[id(original)] = getattr(rust, name)
    for name, original in vars(PythonOmegaConf).items():
        if isinstance(original, staticmethod):
            replacements[id(original.__func__)] = getattr(rust.OmegaConf, name, missing_method(name))
    for name, module in list(sys.modules.items()):
        if name == "tests" or name.startswith("tests."):
            for attr, value in vars(module).copy().items():
                if id(value) in replacements:
                    setattr(module, attr, replacements[id(value)])
                elif isinstance(value, PythonContainer):
                    # The grammar fixture contains bytes, which require allow_objects.
                    data = PythonOmegaConf.to_container(value, resolve=False)
                    setattr(module, attr, rust.OmegaConf.create(data, flags={"allow_objects": True}))
    known = set(BASELINE.read_text(encoding="utf-8").splitlines()) - {""}
    stale = (known | CRASHES | LEGACY_TUPLES) - {item.nodeid for item in items}
    if stale and config.args == ["tests"]:
        raise pytest.UsageError(f"Unknown upstream cases: {sorted(stale)[:5]}")
    for item in items:
        if item.nodeid in CRASHES:
            item.add_marker(pytest.mark.xfail(run=False, reason="Native crash or parent cycle"))
        elif item.nodeid in LEGACY_TUPLES:
            item.add_marker(pytest.mark.xfail(strict=True, reason="OmegaConf 2.4 preserves tuples"))
        elif item.nodeid in known:
            item.add_marker(pytest.mark.xfail(strict=True, reason="Rust OmegaConf compatibility"))


@pytest.fixture(autouse=True)
def rust_parameters(request):
    rust.OmegaConf.clear_resolvers()
    if hasattr(request.node, "callspec"):
        for key, value in request.node.callspec.params.items():
            request.node.callspec.params[key] = convert(value)
