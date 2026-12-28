# Copyright (c) Lerna Contributors. All Rights Reserved
import importlib
import os
import subprocess
import sys
from typing import Any, Optional, Union

import omegaconf
import pytest
from omegaconf import _utils as omegaconf_utils
from omegaconf.omegaconf import _select_one

import lerna.omegaconf
from lerna._internal import rust_omegaconf
from lerna.lerna import omegaconf as rust_classes

BACKENDS = {"python": omegaconf.OmegaConf, "rust": rust_classes.OmegaConf}


def test_backend_in_this_process() -> None:
    expected = os.environ.get("LERNA_OMEGACONF") or "python"
    assert lerna.omegaconf.BACKEND == expected
    assert lerna.omegaconf.OmegaConf is BACKENDS[expected]


@pytest.mark.parametrize(
    "variable,platform,expected",
    [
        (None, sys.platform, "python"),
        ("python", sys.platform, "python"),
        ("rust", sys.platform, "rust"),
        (None, "emscripten", "rust"),
        ("python", "emscripten", "python"),
        ("", "emscripten", "rust"),
    ],
)
def test_backend_selection(monkeypatch: pytest.MonkeyPatch, variable: str | None, platform: str, expected: str) -> None:
    if variable is None:
        monkeypatch.delenv("LERNA_OMEGACONF", raising=False)
    else:
        monkeypatch.setenv("LERNA_OMEGACONF", variable)
    monkeypatch.setattr(sys, "platform", platform)
    try:
        module = importlib.reload(lerna.omegaconf)
        assert module.BACKEND == expected
        assert module.OmegaConf is BACKENDS[expected]
        assert module.split_key is (rust_omegaconf.split_key if expected == "rust" else omegaconf_utils.split_key)
    finally:
        monkeypatch.undo()
        importlib.reload(lerna.omegaconf)


def test_unknown_backend_is_rejected(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("LERNA_OMEGACONF", "yaml")
    try:
        with pytest.raises(ValueError, match="LERNA_OMEGACONF must be 'python' or 'rust', got 'yaml'"):
            importlib.reload(lerna.omegaconf)
    finally:
        monkeypatch.undo()
        importlib.reload(lerna.omegaconf)


def test_rust_backend_without_the_omegaconf_package() -> None:
    env = {**os.environ, "LERNA_OMEGACONF": "rust"}
    code = """
import sys
sys.modules["omegaconf"] = None
from lerna import compose, initialize
from lerna.omegaconf import OmegaConf
from lerna.utils import instantiate
with initialize(config_path=None, version_base=None):
    cfg = compose(overrides=["+name=x", "+count=3", "+ref=${name}"])
print(OmegaConf.to_container(cfg, resolve=True), instantiate({"_target_": "builtins.dict", "a": 1}, _execution_whitelist_=["builtins.dict"]))
"""
    result = subprocess.run([sys.executable, "-c", code], env=env, capture_output=True, text=True, check=True)
    assert result.stdout.strip() == "{'name': 'x', 'count': 3, 'ref': 'x'} {'a': 1}"


@pytest.mark.parametrize("key", ["", "a", "a.b", ".a", "..a.b", "a[b]", "a[b].c", "[a]", "..[a][b]", "a.b[c].d", "a[0][1]", "a."])
def test_split_key(key: str) -> None:
    assert rust_omegaconf.split_key(key) == omegaconf_utils.split_key(key)


@pytest.mark.parametrize("type_", [int, str, Any, ..., dict, list[int], dict[str, int], Optional[int], Union[int, str], type(None)])  # noqa: UP045, UP007
def test_type_str(type_: Any) -> None:
    assert rust_omegaconf.type_str(type_) == omegaconf_utils.type_str(type_)


@pytest.mark.parametrize("type_", [dict, list, dict[str, int], list[int], Optional[dict[str, int]], int, Any, tuple[int, ...]])  # noqa: UP045
def test_container_annotations(type_: Any) -> None:
    assert rust_omegaconf.is_dict_annotation(type_) == omegaconf_utils.is_dict_annotation(type_)
    assert rust_omegaconf.is_list_annotation(type_) == omegaconf_utils.is_list_annotation(type_)


@pytest.mark.parametrize("type_", [int, Optional[int], Union[int, str], int | None, dict[str, int], Any])  # noqa: UP045, UP007
def test_supported_union_annotation(type_: Any) -> None:
    assert rust_omegaconf.is_supported_union_annotation(type_) == omegaconf_utils.is_supported_union_annotation(type_)


def _node_helpers(api: Any, select_one: Any, get_value: Any) -> list:
    cfg = api.OmegaConf.create({"x": 1, "d": {"a": "${x}", "m": "???", "n": None}, "l": [1, {"k": 2}], "i": "${d}"})

    def selected(container: Any, key: str, **options: Any) -> Any:
        try:
            node, ret_key = select_one(container, key, **options)
        except Exception as error:  # noqa: BLE001
            return type(error).__name__
        return None if node is None else get_value(node), ret_key

    return [
        selected(cfg.d, "a", throw_on_missing=False),
        selected(cfg.d, "zz", throw_on_missing=False),
        selected(cfg.d, "m", throw_on_missing=False),
        selected(cfg.d, "m", throw_on_missing=True),
        selected(cfg.l, "0", throw_on_missing=False),
        selected(cfg.l, "9", throw_on_missing=False),
        selected(cfg.l, "x", throw_on_missing=False),
        selected(cfg.l, "x", throw_on_missing=False, throw_on_type_error=False),
        get_value(cfg._get_node("i")),
        get_value(cfg._get_node("d")) == cfg.d,
        get_value(3),
    ]


def test_select_one_and_get_value() -> None:
    assert _node_helpers(rust_omegaconf, rust_omegaconf._select_one, rust_omegaconf._get_value) == _node_helpers(
        omegaconf, _select_one, omegaconf_utils._get_value
    )


def _any_node(api: Any) -> list:
    full = api.OmegaConf.create({"x": 1})
    node = api.AnyNode("${x}")
    plain = api.AnyNode("text", flags={"readonly": True})
    states = [
        node._is_interpolation(),
        plain._is_interpolation(),
        plain._value(),
        plain._get_flag("readonly"),
        isinstance(node, api.Node),
        isinstance(full, api.Node),
    ]
    node._set_parent(full)
    return [*states, node._dereference_node()._value() if hasattr(node, "_dereference_node") else 1]


def test_any_node() -> None:
    assert _any_node(rust_omegaconf) == _any_node(omegaconf)


@pytest.mark.parametrize("backend", ["python", "rust"])
def test_helpers_that_edit_a_config_in_place(backend: str, monkeypatch: pytest.MonkeyPatch) -> None:
    from lerna._internal import omegaconf_compat

    api: Any = omegaconf if backend == "python" else rust_omegaconf
    monkeypatch.setattr(omegaconf_compat, "BACKEND", backend)
    cfg = api.OmegaConf.create({"a": {"b": 1}, "items": [1, 2, 3]})

    omegaconf_compat._config_attributes(cfg)["kept"] = 1
    assert omegaconf_compat._config_attributes(cfg)["kept"] == 1

    node = api.AnyNode("x")
    node._set_parent(cfg.a)
    node._set_key("b")
    omegaconf_compat._put_node(cfg.a, "b", node)
    assert cfg.a.b == "x"

    nodes = [api.AnyNode(7), api.AnyNode(8)]
    for index, item in enumerate(nodes):
        item._set_parent(cfg["items"])
        item._set_key(index)
    omegaconf_compat._put_nodes(cfg["items"], nodes)
    assert cfg["items"] == [7, 8]
