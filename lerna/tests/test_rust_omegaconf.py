# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
"""Tests for Rust OmegaConf implementation.

These tests verify that the Rust OmegaConf bindings work correctly.
Tests are adapted from omry/omegaconf test suite.
"""

import copy
import enum
import inspect
import io
import pathlib
import pickle
import sys
import typing
import warnings
from dataclasses import dataclass, field, fields, is_dataclass, make_dataclass
from typing import Any

import attr
import pytest

# Import from the Rust module
from lerna.lerna import DictConfig, ListConfig, OmegaConf, omegaconf as rust_omegaconf


class TestDictConfigBasic:
    """Basic DictConfig tests."""

    def test_create_empty(self) -> None:
        cfg = DictConfig()
        assert len(cfg) == 0
        assert cfg.keys() == {}.keys()

    def test_typed_keys(self) -> None:
        cfg = DictConfig({1: "a"}, key_type=int)
        assert cfg[True] == "a"
        for node in (cfg, copy.deepcopy(cfg), pickle.loads(pickle.dumps(cfg))):
            assert node._metadata.key_type is int
            with pytest.raises(rust_omegaconf.KeyValidationError):
                node["1"] = "b"
            assert "1" not in node
            assert node.keys() == {1: "a"}.keys()
        with pytest.raises(rust_omegaconf.KeyValidationError):
            DictConfig({"1": 1}, key_type=int)

    def test_bytes_and_enum_keys(self) -> None:
        class Color(enum.Enum):
            RED = 1
            GREEN = 2

        cfg = DictConfig({"RED": 1}, key_type=Color)
        cfg[2] = 3
        assert cfg[Color.RED] == 1 and cfg["GREEN"] == 3
        assert OmegaConf.to_container(cfg) == {Color.RED: 1, Color.GREEN: 3}
        data = {b"a": 1, b"b": 2, "a": 3, Color.RED: 4, Color.GREEN: 5}
        assert OmegaConf.to_container(OmegaConf.create(data)) == data

    def test_create_with_dict(self) -> None:
        cfg = DictConfig({"a": 1, "b": 2})
        assert len(cfg) == 2
        assert "a" in cfg
        assert "b" in cfg

    def test_getitem(self) -> None:
        cfg = DictConfig({"a": 1, "b": "hello", "c": True})
        assert cfg["a"] == 1
        assert cfg["b"] == "hello"
        assert cfg["c"] is True

    def test_setitem(self) -> None:
        cfg = DictConfig()
        cfg["x"] = 42
        assert cfg["x"] == 42
        cfg["y"] = "world"
        assert cfg["y"] == "world"

    def test_delitem(self) -> None:
        cfg = DictConfig({"a": 1, "b": 2})
        del cfg["a"]
        assert "a" not in cfg
        assert "b" in cfg

    def test_contains(self) -> None:
        cfg = DictConfig({"a": 1})
        assert "a" in cfg
        assert "b" not in cfg

    def test_len(self) -> None:
        cfg = DictConfig({"a": 1, "b": 2, "c": 3})
        assert len(cfg) == 3

    def test_keys(self) -> None:
        cfg = DictConfig({"a": 1, "b": 2})
        keys = cfg.keys()
        assert len(keys) == 2
        assert "a" in keys
        assert "b" in keys

    def test_values(self) -> None:
        cfg = DictConfig({"a": 1, "b": 2})
        values = cfg.values()
        assert len(values) == 2
        assert 1 in values
        assert 2 in values

    def test_items(self) -> None:
        cfg = DictConfig({"a": 1, "b": 2})
        items = cfg.items()
        assert len(items) == 2
        # items is list of (key, value) tuples
        keys = [k for k, v in items]
        vals = [v for k, v in items]
        assert "a" in keys
        assert "b" in keys
        assert 1 in vals
        assert 2 in vals

    def test_get_with_default(self) -> None:
        cfg = DictConfig({"a": 1})
        assert cfg.get("a") == 1
        assert cfg.get("b") is None
        assert cfg.get("b", 42) == 42

    def test_getitem_missing_raises(self) -> None:
        cfg = DictConfig({"a": 1})
        with pytest.raises(KeyError):
            _ = cfg["nonexistent"]


def test_structured_union_assignment() -> None:
    @dataclass
    class Item:
        count: int = 1

    @dataclass
    class Other:
        name: str = "other"

    @dataclass
    class Record:
        item: Item | int | None = field(default_factory=Item)
        choice: Item | Other = field(default_factory=Item)

    cfg = OmegaConf.structured(Record)
    original = cfg.item
    cfg.item = 3
    assert cfg.item == 3 and original.count == 1
    for invalid in ("3", True, Other()):
        with pytest.raises(rust_omegaconf.ValidationError):
            cfg.item = invalid
        assert cfg.item == 3
    cfg.item = None
    assert cfg.item is None
    cfg.item = {"count": 2}
    assert OmegaConf.get_type(cfg.item) is Item and cfg.item.count == 2
    cfg.choice = {"count": 3}
    assert OmegaConf.get_type(cfg.choice) is Item and cfg.choice.count == 3
    with pytest.raises(rust_omegaconf.ValidationError):
        cfg.choice = 5
    cfg.item = Item(4)
    assert OmegaConf.get_type(cfg.item) is Item and cfg.item.count == 4
    merged = OmegaConf.merge(cfg, {"choice": Other()})
    assert OmegaConf.get_type(merged.choice) is Other
    assert OmegaConf.get_type(cfg.choice) is Item
    assert OmegaConf.to_object(merged) == Record(Item(4), Other())


class TestTupleConfig:
    def test_nested_tuple(self) -> None:
        cfg = OmegaConf.create({"n": 3, "pair": ("${n}", [4])})
        pair = cfg.pair
        assert isinstance(pair, rust_omegaconf.TupleConfig)
        assert OmegaConf.is_tuple(pair) and OmegaConf.is_sequence(pair) and not OmegaConf.is_list(pair)
        assert OmegaConf.get_type(pair) is tuple
        assert pair[0] == 3 and pair[-1] == [4]
        assert OmegaConf.to_container(cfg, resolve=True) == {"n": 3, "pair": (3, [4])}
        assert OmegaConf.to_container(pickle.loads(pickle.dumps(cfg))) == {"n": 3, "pair": ("${n}", [4])}
        assert copy.deepcopy(pair)._get_parent() is cfg
        cfg.alias = "${pair}"
        OmegaConf.resolve(cfg)
        assert OmegaConf.to_container(cfg.pair) == (3, [4])
        assert OmegaConf.is_tuple(cfg.alias)

    def test_tuple_operations(self) -> None:
        pair = OmegaConf.create((1, 2))
        assert pair == (1, 2) and pair != [1, 2]
        assert not OmegaConf.structural_equality(pair, OmegaConf.create([1, 2]))
        with pytest.raises(rust_omegaconf.ValidationError):
            OmegaConf.create(("???",))
        assert OmegaConf.is_tuple(pair[::-1]) and pair[::-1] == (2, 1)
        assert pair + (3,) == (1, 2, 3)
        assert 2 * pair == (1, 2, 1, 2)
        with pytest.raises(TypeError, match="immutable"):
            pair[0] = 5
        with pytest.raises(TypeError, match="immutable"):
            pair.append(5)
        with pytest.raises(TypeError, match="immutable"):
            OmegaConf.update(pair, "0", 5)
        assert OmegaConf.merge(pair, [3, 4]) == (3, 4)

    def test_typed_tuple(self) -> None:
        @dataclass
        class Record:
            pair: tuple[int, str] = (1, "a")
            values: tuple[int, ...] | None = None

        cfg = OmegaConf.structured(Record)
        assert OmegaConf.is_tuple(cfg.pair)
        assert OmegaConf.is_tuple(cfg._get_node("values"))
        assert OmegaConf.merge(cfg, {"pair": ["2", 3]}).pair == (2, "3")
        with pytest.raises(rust_omegaconf.ValidationError):
            cfg.pair = (1,)
        with pytest.raises(rust_omegaconf.ValidationError):
            cfg.pair = ("bad", "a")


class TestListConfigBasic:
    """Basic ListConfig tests."""

    def test_create_empty(self) -> None:
        cfg = ListConfig()
        assert len(cfg) == 0

    def test_create_with_list(self) -> None:
        cfg = ListConfig([1, 2, 3])
        assert len(cfg) == 3

    def test_getitem(self) -> None:
        cfg = ListConfig([10, 20, 30])
        assert cfg[0] == 10
        assert cfg[1] == 20
        assert cfg[2] == 30

    def test_getitem_negative_index(self) -> None:
        cfg = ListConfig([10, 20, 30])
        assert cfg[-1] == 30
        assert cfg[-2] == 20

    def test_setitem(self) -> None:
        cfg = ListConfig([1, 2, 3])
        cfg[1] = 99
        assert cfg[1] == 99

    def test_delitem(self) -> None:
        cfg = ListConfig([1, 2, 3])
        del cfg[1]
        assert len(cfg) == 2
        assert cfg[0] == 1
        assert cfg[1] == 3

    def test_len(self) -> None:
        cfg = ListConfig([1, 2, 3, 4, 5])
        assert len(cfg) == 5

    def test_append(self) -> None:
        cfg = ListConfig([1, 2])
        cfg.append(3)
        assert len(cfg) == 3
        assert cfg[2] == 3

    def test_insert(self) -> None:
        cfg = ListConfig([1, 3])
        cfg.insert(1, 2)
        assert len(cfg) == 3
        assert cfg[0] == 1
        assert cfg[1] == 2
        assert cfg[2] == 3

    def test_pop(self) -> None:
        cfg = ListConfig([1, 2, 3])
        val = cfg.pop()
        assert val == 3
        assert len(cfg) == 2

    def test_clear(self) -> None:
        cfg = ListConfig([1, 2, 3])
        cfg.clear()
        assert len(cfg) == 0

    def test_getitem_out_of_range_raises(self) -> None:
        cfg = ListConfig([1, 2, 3])
        with pytest.raises(IndexError):
            _ = cfg[10]


class TestOmegaConfCreate:
    """Tests for OmegaConf.create()."""

    def test_create_empty_dict(self) -> None:
        cfg = OmegaConf.create()
        assert OmegaConf.is_dict(cfg)

    def test_create_dict(self) -> None:
        cfg = OmegaConf.create({"a": 1, "b": 2})
        assert OmegaConf.is_dict(cfg)
        assert cfg["a"] == 1

    def test_create_list(self) -> None:
        cfg = OmegaConf.create([1, 2, 3])
        assert OmegaConf.is_list(cfg)
        assert cfg[0] == 1


class TestOmegaConfStatic:
    """Tests for OmegaConf static methods."""

    def test_is_config_dict(self) -> None:
        cfg = DictConfig({"a": 1})
        assert OmegaConf.is_config(cfg) is True

    def test_is_config_list(self) -> None:
        cfg = ListConfig([1, 2, 3])
        assert OmegaConf.is_config(cfg) is True

    def test_is_dict(self) -> None:
        cfg = DictConfig({"a": 1})
        assert OmegaConf.is_dict(cfg) is True
        assert OmegaConf.is_list(cfg) is False

    def test_is_list(self) -> None:
        cfg = ListConfig([1, 2, 3])
        assert OmegaConf.is_list(cfg) is True
        assert OmegaConf.is_dict(cfg) is False


class TestNestedConfigs:
    """Tests for nested DictConfig and ListConfig."""

    def test_nested_dict(self) -> None:
        cfg = DictConfig({"a": {"b": {"c": 1}}})
        # Access nested dict (should return another dict or primitive)
        inner = cfg["a"]
        assert inner is not None

    def test_nested_list(self) -> None:
        cfg = ListConfig([[1, 2], [3, 4]])
        inner = cfg[0]
        assert inner is not None

    def test_dict_with_list(self) -> None:
        cfg = DictConfig({"items": [1, 2, 3]})
        items = cfg["items"]
        assert items is not None


class TestValueTypes:
    """Tests for different value types."""

    def test_string_value(self) -> None:
        cfg = DictConfig({"s": "hello"})
        assert cfg["s"] == "hello"

    def test_int_value(self) -> None:
        cfg = DictConfig({"i": 42})
        assert cfg["i"] == 42

    def test_float_value(self) -> None:
        cfg = DictConfig({"f": 3.14})
        assert abs(cfg["f"] - 3.14) < 0.001

    def test_bool_value(self) -> None:
        cfg = DictConfig({"t": True, "f": False})
        assert cfg["t"] is True
        assert cfg["f"] is False

    def test_none_value(self) -> None:
        cfg = DictConfig({"n": None})
        assert cfg["n"] is None


class TestMissing:
    """Tests for MISSING value handling."""

    def test_structural_equality_preserves_missing_literals(self) -> None:
        cfg = OmegaConf.create({"m": r"\???", "ref": "${unknown:}"})
        assert not OmegaConf.structural_equality(cfg, OmegaConf.create({"m": "???", "ref": "${unknown:}"}))
        assert OmegaConf.structural_equality(cfg, OmegaConf.create(OmegaConf.to_container(cfg)))
        literal = pickle.loads(pickle.dumps(cfg.m))
        assert literal == "???" and not OmegaConf.is_missing(literal)

    def test_interpolate_missing_literal_as_text(self) -> None:
        cfg = OmegaConf.create({"m": r"\???", "empty": "", "s": "prefix-${m}", "ref": "${empty}${m}"})
        for node in (cfg, OmegaConf.create(OmegaConf.to_yaml(cfg, resolve=True))):
            assert node.s == "prefix-???"
            assert node.ref == "???" and not OmegaConf.is_missing(node.ref)

    def test_detached_missing(self) -> None:
        cfg = OmegaConf.create({"m": "???"})
        assert OmegaConf.is_missing("???")
        assert OmegaConf.is_missing(cfg._get_node("m"))
        assert not OmegaConf.is_missing(None)
        assert not OmegaConf.is_missing(r"\???")
        assert not OmegaConf.is_missing(cfg)

    def test_missing_check_does_not_resolve(self) -> None:
        calls = []
        OmegaConf.register_new_resolver("missing_check", lambda: calls.append(1))
        try:
            cfg = OmegaConf.create({"m": "???", "alias": "${m}", "custom": "${missing_check:}"})
            assert not OmegaConf.is_missing(cfg, "alias")
            assert not OmegaConf.is_missing(cfg, "custom")
            assert not calls
        finally:
            OmegaConf.clear_resolver("missing_check")

    def test_missing_raises(self) -> None:
        from lerna.lerna import MissingMandatoryValue

        cfg = DictConfig({"m": "???"})
        with pytest.raises(MissingMandatoryValue, match="Missing mandatory value: m"):
            _ = cfg["m"]
        assert OmegaConf.is_missing(cfg, "m")
        assert "m" not in cfg
        assert cfg.get("m", "default") == "default"
        assert OmegaConf.to_container(cfg) == {"m": "???"}


class TestInterpolation:
    """Tests for interpolation resolution."""

    def test_node_interpolation(self) -> None:
        cfg = DictConfig({"other": 5, "ref": "${other}", "nested": {"up": "${..other}", "same": "${.up}"}})
        assert cfg["ref"] == 5
        assert cfg.nested.up == 5
        assert cfg.nested.same == 5
        assert OmegaConf.is_interpolation(cfg, "ref")
        assert OmegaConf.to_container(cfg)["ref"] == "${other}"

    def test_string_interpolation(self) -> None:
        cfg = DictConfig({"host": "localhost", "port": 80, "url": "http://${host}:${port}/"})
        assert cfg.url == "http://localhost:80/"

    def test_interpolation_to_container_is_the_same_node(self) -> None:
        cfg = DictConfig({"a": {"b": 1}, "ref": "${a}"})
        assert cfg.ref is cfg.a
        cfg.ref.b = 2
        assert cfg.a.b == 2

    def test_large_integer_round_trip(self) -> None:
        value = -(2**160)
        cfg = DictConfig({"n": str(value)}, element_type=int)
        assert cfg.n == value
        assert OmegaConf.create(OmegaConf.to_yaml(cfg)).n == value

    def test_structured_merge_across_object_flags(self) -> None:
        base = OmegaConf.structured(User)
        override = OmegaConf.structured(User, flags={"allow_objects": True})
        assert OmegaConf.get_type(OmegaConf.merge(base, override)) is User

    def test_missing_key(self) -> None:
        from lerna.lerna import InterpolationKeyError, InterpolationResolutionError

        cfg = DictConfig({"ref": "${other}"})
        with pytest.raises(InterpolationKeyError, match="Interpolation key 'other' not found"):
            _ = cfg.ref
        assert issubclass(InterpolationKeyError, InterpolationResolutionError)

    def test_malformed_interpolation_is_rejected_on_assignment(self) -> None:
        from lerna.lerna import GrammarParseError

        with pytest.raises(GrammarParseError):
            DictConfig({"ref": "${a"})


class TestResolvers:
    """Tests for built-in and custom resolvers."""

    def test_env(self, monkeypatch: pytest.MonkeyPatch) -> None:
        monkeypatch.setenv("LERNA_TEST_VAR", "value")
        cfg = DictConfig({"a": "${oc.env:LERNA_TEST_VAR}", "b": "${oc.env:LERNA_TEST_UNSET,fallback}"})
        assert cfg.a == "value"
        assert cfg.b == "fallback"

    def test_custom_resolver(self) -> None:
        OmegaConf.register_new_resolver("test_rust.add", lambda *args: sum(args), replace=True)
        try:
            cfg = DictConfig({"a": 2, "total": "${test_rust.add:1,${a},3}", "text": "n=${test_rust.add:1,1}"})
            assert cfg.total == 6
            assert cfg.text == "n=2"
        finally:
            assert OmegaConf.clear_resolver("test_rust.add")
        assert not OmegaConf.has_resolver("test_rust.add")

    def test_resolver_receives_and_returns_containers(self) -> None:
        seen = []

        def resolver(value: Any) -> Any:
            seen.append(value)
            return {"items": value, "ref": "${a}"}

        OmegaConf.register_new_resolver("test_rust.wrap", resolver, replace=True)
        try:
            cfg = DictConfig({"a": 1, "out": "${test_rust.wrap:[1, {x: two}]}"})
            assert cfg.out["items"][1].x == "two"
            assert cfg.out.ref == 1
            assert seen[0] == [1, {"x": "two"}]
        finally:
            OmegaConf.clear_resolver("test_rust.wrap")

    def test_register_twice_requires_replace(self) -> None:
        OmegaConf.register_new_resolver("test_rust.twice", lambda: 1, replace=True)
        try:
            with pytest.raises(ValueError, match="already registered"):
                OmegaConf.register_new_resolver("test_rust.twice", lambda: 2)
        finally:
            OmegaConf.clear_resolver("test_rust.twice")

    def test_use_cache(self) -> None:
        calls = []
        OmegaConf.register_new_resolver("test_rust.cached", lambda x: calls.append(x) or len(calls), replace=True, use_cache=True)
        try:
            cfg = DictConfig({"a": "${test_rust.cached:x}", "b": "${test_rust.cached:x}", "c": "${test_rust.cached:y}"})
            assert (cfg.a, cfg.b, cfg.a, cfg.c) == (1, 1, 1, 2)
        finally:
            OmegaConf.clear_resolver("test_rust.cached")

    def test_resolver_error_names_the_exception(self) -> None:
        from lerna.lerna import InterpolationResolutionError

        def fail() -> None:
            raise ZeroDivisionError("boom")

        OmegaConf.register_new_resolver("test_rust.fail", fail, replace=True)
        try:
            cfg = DictConfig({"a": "${test_rust.fail:}"})
            with pytest.raises(InterpolationResolutionError, match="ZeroDivisionError raised while resolving interpolation: boom"):
                _ = cfg.a
        finally:
            OmegaConf.clear_resolver("test_rust.fail")

    def test_unknown_resolver(self) -> None:
        from lerna.lerna import UnsupportedInterpolationType

        cfg = DictConfig({"a": "${test_rust.unknown:1}"})
        with pytest.raises(UnsupportedInterpolationType):
            _ = cfg.a

    @pytest.mark.parametrize(
        "read",
        [
            pytest.param(lambda api, cfg: cfg.sub.root, id="root"),
            pytest.param(lambda api, cfg: cfg.sub.parent, id="parent"),
            pytest.param(lambda api, cfg: cfg.sub.node, id="node"),
            pytest.param(lambda api, cfg: cfg.sub.all, id="all"),
            pytest.param(lambda api, cfg: cfg.sub.chain, id="through_another_interpolation"),
            pytest.param(lambda api, cfg: cfg.seq[0], id="list_node"),
            pytest.param(lambda api, cfg: cfg.seq[1], id="list_parent"),
            pytest.param(lambda api, cfg: cfg.selected, id="select_in_resolver"),
            pytest.param(lambda api, cfg: api.OmegaConf.select(cfg, "sub.all"), id="select"),
            pytest.param(lambda api, cfg: api.OmegaConf.to_container(cfg.sub, resolve=True), id="to_container"),
            pytest.param(lambda api, cfg: api.OmegaConf.to_yaml(cfg.sub, resolve=True), id="to_yaml"),
        ],
    )
    def test_resolver_receives_the_nodes_it_asks_for(self, read: Any) -> None:
        import omegaconf

        def outcome(api: Any) -> Any:
            # OmegaConf 2.4 deprecates register_new_resolver, and 2.3 has an older register_resolver.
            register = api.OmegaConf.register_resolver
            if "annotation_validation" not in inspect.signature(register).parameters:
                register = api.OmegaConf.register_new_resolver
            register("test_rust.root", lambda key, *, _root_: _root_[key], replace=True)
            register("test_rust.parent", lambda key, *, _parent_: _parent_[key], replace=True)
            register("test_rust.node", lambda *, _node_: _node_._key(), replace=True)
            register("test_rust.all", lambda a, _parent_, _root_, _node_: f"{a}-{_parent_.y}-{_root_.x}-{_node_._key()}", replace=True)
            register("test_rust.select", lambda key, *, _root_: api.OmegaConf.select(_root_, key), replace=True)
            cfg = api.OmegaConf.create(
                {
                    "x": 1,
                    "sub": {
                        "y": 2,
                        "root": "${test_rust.root:x}",
                        "parent": "${test_rust.parent:y}",
                        "node": "${test_rust.node:}",
                        "all": "${test_rust.all:q}",
                        "chain": "${test_rust.root:via}",
                    },
                    "via": "${sub.parent}",
                    "seq": ["${test_rust.node:}", "${test_rust.parent:2}", 3],
                    "selected": "${test_rust.select:sub.y}",
                }
            )
            return read(api, cfg)

        assert outcome(rust_omegaconf) == outcome(omegaconf)

    def test_resolve_with_a_resolver_that_reads_the_config(self) -> None:
        OmegaConf.register_new_resolver("test_rust.root", lambda key, *, _root_: _root_[key], replace=True)
        cfg = OmegaConf.create({"x": 1, "sub": {"y": 2, "a": "${test_rust.root:x}"}, "b": "${test_rust.root:sub}"})
        OmegaConf.resolve(cfg)
        assert OmegaConf.to_container(cfg) == {"x": 1, "sub": {"y": 2, "a": 1}, "b": {"y": 2, "a": 1}}


class TestResolve:
    """Tests for OmegaConf.resolve()."""

    def test_resolve_simple_interpolation(self) -> None:
        cfg = DictConfig({"name": "Alice", "greeting": "${name}"})
        OmegaConf.resolve(cfg)
        assert OmegaConf.to_container(cfg) == {"name": "Alice", "greeting": "Alice"}
        assert not OmegaConf.is_interpolation(cfg, "greeting")

    def test_resolve_nested_dict(self) -> None:
        cfg = DictConfig({"db": {"host": "localhost", "url": "${db.host}:5432"}})
        OmegaConf.resolve(cfg)
        assert OmegaConf.to_container(cfg) == {"db": {"host": "localhost", "url": "localhost:5432"}}

    def test_to_container_resolve(self) -> None:
        cfg = DictConfig({"a": 1, "b": ["${a}", "x${a}"]})
        assert OmegaConf.to_container(cfg, resolve=True) == {"a": 1, "b": [1, "x1"]}
        assert OmegaConf.to_container(cfg) == {"a": 1, "b": ["${a}", "x${a}"]}


class TestViews:
    """A nested DictConfig or ListConfig is a view on its parent config."""

    def test_attribute_access(self) -> None:
        cfg = DictConfig({"a": {"b": {"c": 1}}})
        assert cfg.a.b.c == 1
        cfg.a.b.c = 2
        cfg.a.new = [1, 2]
        assert OmegaConf.to_container(cfg) == {"a": {"b": {"c": 2}, "new": [1, 2]}}
        with pytest.raises(AttributeError):
            _ = cfg.a.missing_key

    def test_nested_view_changes_the_root(self) -> None:
        cfg = OmegaConf.create({"items": [1, {"k": "v"}]})
        items = cfg["items"]
        items.append(3)
        items[1].k = "changed"
        assert cfg == {"items": [1, {"k": "changed"}, 3]}

    def test_isinstance_container(self) -> None:
        from lerna.lerna import Container

        cfg = OmegaConf.create({"a": [1]})
        assert isinstance(cfg, Container)
        assert isinstance(cfg.a, Container)

    def test_iteration(self) -> None:
        cfg = OmegaConf.create({"b": 1, "a": [1, "${b}"]})
        assert list(cfg) == ["b", "a"]
        assert list(cfg.a) == [1, 1]
        assert [(key, value) for key, value in cfg.items() if key == "b"] == [("b", 1)]

    def test_non_string_keys(self) -> None:
        cfg = OmegaConf.create({1: "one", "x": 2})
        assert cfg[1] == "one"
        assert list(cfg.keys()) == [1, "x"]
        assert OmegaConf.to_container(cfg) == {1: "one", "x": 2}


class TestMergeSelectUpdate:
    def test_merge(self) -> None:
        base = OmegaConf.create({"a": 1, "b": {"c": 2, "d": 3}, "l": [1, 2]})
        merged = OmegaConf.merge(base, {"b": {"c": 20, "e": "???"}, "l": [3]}, {"a": "???"})
        assert OmegaConf.to_container(merged) == {"a": 1, "b": {"c": 20, "d": 3, "e": "???"}, "l": [3]}
        assert OmegaConf.to_container(base) == {"a": 1, "b": {"c": 2, "d": 3}, "l": [1, 2]}

    def test_merge_dict_with_list_fails(self) -> None:
        with pytest.raises(TypeError):
            OmegaConf.merge({"a": 1}, [1])

    def test_select(self) -> None:
        cfg = OmegaConf.create({"a": {"b": [1, {"c": 2}]}, "m": "???", "i": "${a.b}"})
        assert OmegaConf.select(cfg, "a.b[1].c") == 2
        assert OmegaConf.select(cfg, "i[0]") == 1
        assert OmegaConf.select(cfg, "a.nope") is None
        assert OmegaConf.select(cfg, "a.nope", default="d") == "d"
        assert OmegaConf.select(cfg, "m", default="d") == "d"
        assert OmegaConf.select(cfg.a, "b[0]") == 1

    def test_update(self) -> None:
        cfg = OmegaConf.create({"a": {"b": 1}})
        OmegaConf.update(cfg, "a.c.d", 2)
        OmegaConf.update(cfg, "a", {"e": 3})
        assert OmegaConf.to_container(cfg) == {"a": {"b": 1, "c": {"d": 2}, "e": 3}}
        OmegaConf.update(cfg, "a", {"e": 3}, merge=False)
        assert OmegaConf.to_container(cfg) == {"a": {"e": 3}}

    def test_struct_mode(self) -> None:
        cfg = OmegaConf.create({"a": {"b": 1}})
        OmegaConf.set_struct(cfg, True)
        cfg.a.b = 2
        with pytest.raises(KeyError):
            cfg.a["c"] = 3
        with pytest.raises(KeyError):
            OmegaConf.update(cfg, "a.c", 3)
        OmegaConf.update(cfg, "a.c", 3, force_add=True)
        assert OmegaConf.to_container(cfg) == {"a": {"b": 2, "c": 3}}

    def test_readonly(self) -> None:
        from lerna.lerna import ReadonlyConfigError

        cfg = OmegaConf.create({"a": {"b": 1}, "l": [1]})
        OmegaConf.set_readonly(cfg, True)
        with pytest.raises(ReadonlyConfigError):
            cfg.a.b = 2
        with pytest.raises(ReadonlyConfigError):
            cfg.l.append(2)
        merged = OmegaConf.merge(cfg, {"a": {"b": 3}})
        assert merged.a.b == 3
        assert OmegaConf.is_readonly(merged)

    def test_to_yaml(self) -> None:
        cfg = OmegaConf.create({"b": {"y": 1, "x": "2"}, "a": [1, "???", "${b.y}"]})
        assert OmegaConf.to_yaml(cfg) == "b:\n  'y': 1\n  x: '2'\na:\n- 1\n- ???\n- ${b.y}\n"
        assert OmegaConf.to_yaml(cfg, sort_keys=True).startswith("a:\n")


class TestVanillaOmegaConf:
    """Configs of the omegaconf package are accepted as input."""

    def test_create_from_vanilla_config(self) -> None:
        import omegaconf

        vanilla = omegaconf.OmegaConf.create({"a": 1, "b": {"c": "${a}", "m": "???"}, "l": [1, {"x": 2}]})
        cfg = OmegaConf.create(vanilla)
        assert OmegaConf.is_dict(cfg)
        assert cfg.b.c == 1
        assert OmegaConf.is_missing(cfg.b, "m")
        assert OmegaConf.to_container(cfg) == omegaconf.OmegaConf.to_container(vanilla)

    def test_merge_and_assign_vanilla_config(self) -> None:
        import omegaconf

        vanilla = omegaconf.OmegaConf.create({"b": {"c": 2}})
        cfg = OmegaConf.merge({"a": 1}, vanilla)
        cfg.copy_of_b = vanilla.b
        assert OmegaConf.to_container(cfg) == {"a": 1, "b": {"c": 2}, "copy_of_b": {"c": 2}}

    def test_back_to_vanilla(self) -> None:
        import omegaconf

        cfg = OmegaConf.create({"a": 1, "b": "${a}"})
        vanilla = omegaconf.OmegaConf.create(OmegaConf.to_container(cfg))
        assert vanilla.b == 1


class Color(enum.Enum):
    RED = 1
    GREEN = 2


@dataclass
class User:
    name: str = "???"
    age: int = 7
    color: Color = Color.RED


@dataclass
class Admin(User):
    level: int = 3


@dataclass
class Unrelated:
    name: str = "x"


@dataclass
class Team:
    owner: User = field(default_factory=User)
    backup: User | None = None
    members: dict[str, User] = field(default_factory=dict)
    queue: list[User] = field(default_factory=list)
    tags: list[str] = field(default_factory=lambda: ["a"])
    pair: tuple[int, int] = (1, 2)
    home: pathlib.Path = pathlib.Path("/tmp/x")
    anything: Any = None


@dataclass(frozen=True)
class Frozen:
    x: int = 1


@dataclass
class Node:
    value: int = 0
    next: "Node | None" = None


@attr.s(auto_attribs=True)
class AttrUser:
    name: str = "attr"
    age: int = 3


def _structured_cases() -> list:
    def set_item(cls: type, key: str, value: Any) -> Any:
        def run(api: Any) -> Any:
            cfg = api.OmegaConf.structured(cls)
            cfg[key] = value
            return api.OmegaConf.to_container(cfg)[key]

        return run

    def merge(*parts: Any) -> Any:
        def run(api: Any) -> Any:
            cfg = api.OmegaConf.merge(*parts)
            return api.OmegaConf.get_type(cfg).__name__, api.OmegaConf.to_container(cfg)

        return run

    def to_object(cls: type, extra: Any) -> Any:
        return lambda api: api.OmegaConf.to_object(api.OmegaConf.merge(cls, extra))

    def modes(api: Any) -> Any:
        cfg = api.OmegaConf.merge(Team, {"owner": {"name": "o"}})
        out = []
        for mode in ("DICT", "DICT_CONFIG", "INSTANTIATE"):
            got = api.OmegaConf.to_container(cfg, structured_config_mode=api.SCMode[mode])
            owner = got.owner if isinstance(got, Team) else got["owner"]
            out.append((type(got).__name__, type(owner).__name__))
        return out

    cases = {
        "class": lambda api: api.OmegaConf.to_container(api.OmegaConf.structured(User)),
        "instance": lambda api: api.OmegaConf.to_container(api.OmegaConf.structured(User(name="bo", age=3))),
        "create": lambda api: api.OmegaConf.to_container(api.OmegaConf.create({"u": User})),
        "nested": lambda api: api.OmegaConf.to_container(api.OmegaConf.structured(Team)),
        "attrs": lambda api: api.OmegaConf.to_container(api.OmegaConf.structured(AttrUser)),
        "self_reference": lambda api: api.OmegaConf.to_container(api.OmegaConf.structured(Node(1, Node(2)))),
        "enum_read": lambda api: api.OmegaConf.structured(User).color,
        "enum_to_str": lambda api: api.OmegaConf.to_container(api.OmegaConf.structured(User), enum_to_str=True),
        "path_read": lambda api: api.OmegaConf.structured(Team).home,
        "get_type": lambda api: api.OmegaConf.get_type(api.OmegaConf.structured(User)),
        "get_type_dict": lambda api: api.OmegaConf.get_type(api.OmegaConf.create({"a": 1})),
        "get_type_field": lambda api: api.OmegaConf.get_type(api.OmegaConf.structured(Team), "owner"),
        "get_type_none": lambda api: api.OmegaConf.get_type(api.OmegaConf.structured(Team), "backup"),
        "get_type_value": lambda api: api.OmegaConf.get_type(api.OmegaConf.structured(User), "age"),
        "modes": modes,
        "merge_dict": merge(User, {"name": "joe", "age": "9", "color": "GREEN"}),
        "merge_unknown_key": merge(User, {"email": "x"}),
        "merge_bad_value": merge(User, {"age": "old"}),
        "merge_bad_enum": merge(User, {"color": "BLUE"}),
        "merge_subclass": merge(User, Admin),
        "merge_base_into_subclass": merge(Admin, User),
        "merge_unrelated": merge(User, Unrelated),
        "merge_class_onto_dict": merge({"name": "a", "extra": 1}, User),
        "merge_nested": merge(Team, {"owner": {"name": "a"}, "members": {"k": {"name": "b"}}, "queue": [{"name": "c"}]}),
        "merge_into_none": merge(Team, {"backup": {"age": 1}}),
        "merge_nested_unknown_key": merge(Team, {"members": {"k": {"nope": 1}}}),
        "merge_nested_subclass": merge(Team, {"owner": Admin(name="a")}),
        "merge_nested_unrelated": merge(Team, {"owner": Unrelated()}),
        "merge_typed_list": merge(Team, {"tags": ["x", 1], "pair": ["3", 4]}),
        "merge_attrs": merge(AttrUser, {"age": "5"}),
        "to_object": to_object(User, {"name": "n"}),
        "to_object_missing": to_object(User, {}),
        "to_object_nested": to_object(Team, {"owner": {"name": "o"}, "members": {"k": {"name": "m"}}, "queue": [{"name": "q"}]}),
        "to_object_attrs": to_object(AttrUser, {}),
    }
    assignments = {
        (User, "age"): ["12", "x", 1.5, True, None, "???", "${name}"],
        (User, "name"): [3, 1.5, None],
        (User, "color"): ["GREEN", 2, "Color.GREEN", "BLUE", 9, Color.GREEN, None],
        (Team, "owner"): [User(name="z"), Admin(name="a"), Admin, Unrelated(), {"name": "d"}, None, 3],
        (Team, "backup"): [None, User(name="z"), {"name": "d"}],
        (Team, "members"): [{"a": User(name="m")}, {"a": {"name": "d"}}, {"a": Unrelated()}, {"a": 1}],
        (Team, "queue"): [[User(name="q")], [{"name": "d"}], [Unrelated()], [1]],
        (Team, "tags"): [["x", 1], "text", None],
        (Team, "pair"): [(3, 4), ["a", "b"]],
        (Team, "home"): ["/a/b", pathlib.Path("/c"), 3],
        (Team, "anything"): [1, [1], {"a": 1}, User, Color.RED],
    }
    for (cls, key), values in assignments.items():
        for index, value in enumerate(values):
            cases[f"set_{cls.__name__}_{key}_{index}"] = set_item(cls, key, value)
    return [pytest.param(case, id=name) for name, case in cases.items()]


class TestStructuredConfigs:
    """Dataclasses, attrs classes and enums as config schemas."""

    @staticmethod
    def plain(value: Any) -> Any:
        """A result without the differences between omegaconf 2.3 and 2.4.

        omegaconf 2.4 keeps tuples and gives `NoneType` as the type of None.
        """
        plain = TestStructuredConfigs.plain
        if value is type(None):
            return None
        if isinstance(value, dict):
            return {key: plain(item) for key, item in value.items()}
        if isinstance(value, (list, tuple)):
            return [plain(item) for item in value]
        if is_dataclass(value) and not isinstance(value, type):
            return type(value), {item.name: plain(getattr(value, item.name)) for item in fields(value)}
        return value

    @staticmethod
    def outcome(case: Any, api: Any) -> Any:
        try:
            with warnings.catch_warnings():
                # omegaconf 2.4 deprecates converting a value on assignment.
                warnings.simplefilter("ignore", FutureWarning)
                return TestStructuredConfigs.plain(case(api))
        except Exception as error:  # noqa: BLE001
            # omegaconf derives its key and type errors from the builtin ones raised here.
            for base in (KeyError, AttributeError, TypeError):
                if isinstance(error, base):
                    return base
            return type(error).__name__

    @pytest.mark.parametrize("case", _structured_cases())
    def test_same_as_omegaconf(self, case: Any) -> None:
        import omegaconf

        assert self.outcome(case, rust_omegaconf) == self.outcome(case, omegaconf)

    def test_enum_field_accepts_name_and_value(self) -> None:
        class Level(enum.Enum):
            LOW = "low"
            HIGH = "high"

        cfg = OmegaConf.structured(make_dataclass("Leveled", [("level", Level, Level.LOW)]))
        for value in ("HIGH", "Level.HIGH", "high", Level.HIGH):
            cfg.level = Level.LOW
            cfg.level = value
            assert cfg.level is Level.HIGH
        cfg = OmegaConf.structured(User)
        cfg.color = 2
        assert cfg.color is Color.GREEN
        with pytest.raises(rust_omegaconf.ValidationError):
            cfg.color = "2"

    def test_instance_accepts_only_its_fields(self) -> None:
        cfg = OmegaConf.structured(User)
        with pytest.raises(KeyError, match="Key 'email' not in 'User'"):
            cfg["email"] = "a@b"
        with pytest.raises(AttributeError, match="Key 'email' not in 'User'"):
            cfg.email = "a@b"
        with pytest.raises(TypeError, match="does not support deletion"):
            del cfg["age"]
        assert list(cfg.keys()) == ["name", "age", "color"]

    def test_open_dict_allows_new_fields(self) -> None:
        cfg = OmegaConf.structured(User)
        with rust_omegaconf.open_dict(cfg):
            cfg.email = "a@b"
        assert cfg.email == "a@b"

    def test_plain_parent_stays_open(self) -> None:
        cfg = OmegaConf.create({"user": User})
        cfg.other = 1
        with pytest.raises(KeyError):
            cfg.user["other"] = 1

    def test_frozen_class_is_readonly(self) -> None:
        from lerna.lerna import ReadonlyConfigError

        cfg = OmegaConf.create({"frozen": Frozen, "y": 1})
        cfg.y = 2
        assert OmegaConf.is_readonly(cfg.frozen)
        with pytest.raises(ReadonlyConfigError):
            cfg.frozen.x = 2

    def test_update_validates_and_merges(self) -> None:
        cfg = OmegaConf.structured(Team)
        OmegaConf.update(cfg, "owner.age", "3")
        OmegaConf.update(cfg, "owner", {"name": "u"})
        OmegaConf.update(cfg, "members.a", User(name="m"))
        assert cfg.owner == {"name": "u", "age": 3, "color": Color.RED}
        assert OmegaConf.get_type(cfg.members.a) is User
        OmegaConf.update(cfg, "owner", Admin(name="a"), merge=False)
        assert OmegaConf.get_type(cfg.owner) is Admin

    def test_class_follows_views_and_copies(self) -> None:
        cfg = OmegaConf.create({"users": [User, Admin]})
        assert [OmegaConf.get_type(user) for user in cfg.users] == [User, Admin]
        copy = OmegaConf.create(cfg.users[1])
        assert OmegaConf.get_type(copy) is Admin

    def test_yaml_round_trip(self) -> None:
        text = OmegaConf.to_yaml(OmegaConf.structured(User(name="bo", color=Color.GREEN)))
        assert text == "name: bo\nage: 7\ncolor: GREEN\n"
        cfg = OmegaConf.merge(User, OmegaConf.create(text))
        assert cfg.color is Color.GREEN

    def test_type_interpolation_is_checked_on_read(self) -> None:
        cfg = OmegaConf.merge(User, {"name": "x", "age": "${name}"})
        with pytest.raises(rust_omegaconf.InterpolationValidationError):
            _ = cfg.age

    def test_typing_module_hints(self) -> None:
        hints = [
            ("count", typing.Optional[int], None),  # noqa: UP045
            ("items", typing.List[int], field(default_factory=list)),  # noqa: UP006
            ("users", typing.Dict[str, User], field(default_factory=dict)),  # noqa: UP006
        ]
        cfg = OmegaConf.merge(make_dataclass("Legacy", hints), {"count": "3", "items": ["1"], "users": {"k": {"name": "z"}}})
        assert OmegaConf.to_container(cfg) == {"count": 3, "items": [1], "users": {"k": {"name": "z", "age": 7, "color": Color.RED}}}
        assert OmegaConf.get_type(cfg.users.k) is User

    @pytest.mark.parametrize("hint", [int | str, bytes])
    def test_unsupported_type_hint(self, hint: Any) -> None:
        @dataclass
        class Unsupported:
            x: hint = None  # type: ignore[valid-type]

        with pytest.raises(rust_omegaconf.ValidationError):
            OmegaConf.structured(Unsupported)

    def test_is_structured_config(self) -> None:
        assert [rust_omegaconf.is_structured_config(obj) for obj in (User, User(), AttrUser, {}, 3)] == [True, True, True, False, False]

    def test_vanilla_structured_config_keeps_enum_members(self) -> None:
        import omegaconf

        cfg = OmegaConf.create(omegaconf.OmegaConf.structured(User(name="v")))
        assert OmegaConf.to_container(cfg) == {"name": "v", "age": 7, "color": Color.RED}
        assert OmegaConf.get_type(cfg) is dict


NODE_CONFIG = {
    "x": 7,
    "a": {"b": "${x}", "m": "???", "n": None, "l": [3, 1, 2, {"k": "${x}"}], "rel": "${.b}"},
    "u": User,
    "t": Team,
    "e": Color.GREEN,
}


SELECT_CONFIG = {"x": 1, "a": {"b": "${x}", "m": "???", "l": [1, {"k": "${x}"}], "bad": "${nope}", "n": None, "to_l": "${a.l}"}, "s": "str"}


class StrKey(str, enum.Enum):
    B = "b"


def _node_cases() -> list:
    def on(path: list, case: Any) -> Any:
        def run(api: Any) -> Any:
            cfg = api.OmegaConf.create(NODE_CONFIG)
            node = cfg
            for key in path:
                node = node[key]
            return case(api.OmegaConf, cfg, node)

        return run

    def reparented(api: Any) -> Any:
        full = api.OmegaConf.create({"x": 1, "hydra": {"y": "${x}"}})
        masked = api.OmegaConf.masked_copy(full, "hydra")
        masked.hydra._set_parent(full)
        full.x = 5
        return (
            masked.hydra.y,
            list(masked.keys()),
            masked.hydra._get_parent() == full,
            masked.hydra._get_root() == full,
            masked.hydra._get_full_key(None),
        )

    def detached(api: Any) -> Any:
        full = api.OmegaConf.create({"x": 1, "sub": {"z": 2}})
        node = api.OmegaConf.create({"v": "${x}", "w": "${sub.z}", "r": "${.v}"})
        node._set_parent(full.sub)
        node._set_key("extra")
        return node.v, node.w, node.r, node._get_full_key(None), node._key(), "extra" in full.sub, api.OmegaConf.to_container(node, resolve=True)

    def inherits_flags(api: Any) -> Any:
        full = api.OmegaConf.create({"x": 1})
        api.OmegaConf.set_readonly(full, True)
        node = api.OmegaConf.create({"v": 1})
        node._set_parent(full)
        node.v = 2

    def copied_child(api: Any) -> Any:
        cfg = api.OmegaConf.create(NODE_CONFIG)
        child = copy.deepcopy(cfg.a)
        child.own = 1
        cfg.x = 50
        return child.b, child.rel, "own" in cfg.a, child._get_parent() == cfg, child._key()

    def copied_root(api: Any) -> Any:
        cfg = api.OmegaConf.create(NODE_CONFIG)
        api.OmegaConf.set_readonly(cfg.a, True)
        api.OmegaConf.set_struct(cfg, True)
        other = copy.deepcopy(cfg)
        other.x = 100
        return cfg.x, other.x, api.OmegaConf.get_type(other.u), api.OmegaConf.is_readonly(other.a), api.OmegaConf.is_struct(other), other.e

    def pickled(path: list) -> Any:
        def run(api: Any) -> Any:
            cfg = api.OmegaConf.create(NODE_CONFIG)
            api.OmegaConf.set_readonly(cfg.u, True)
            api.OmegaConf.set_struct(cfg.a, True)
            node = cfg
            for key in path:
                node = node[key]
            loaded = pickle.loads(pickle.dumps(node))
            root = loaded._get_root()
            flags = [
                api.OmegaConf.is_readonly(root.u),
                api.OmegaConf.is_readonly(root),
                api.OmegaConf.is_struct(root.a),
                api.OmegaConf.is_struct(root),
            ]
            return loaded == node, api.OmegaConf.get_type(root.u), root.u.color, root.e, flags, root.a.b, root.a.rel, loaded._get_full_key(None)

        return run

    def several_flags(api: Any) -> Any:
        cfg = api.OmegaConf.create({"a": 1})
        same = cfg._set_flag(["readonly", "struct"], True) == cfg
        with api.flag_override(cfg, ["readonly", "struct"], False):
            inside = cfg._get_flag("readonly"), cfg._get_flag("struct")
        return same, inside, cfg._get_flag("readonly"), cfg._get_flag("struct")

    def select_impl(key: str, throw_on_missing: bool, throw_on_resolution_failure: bool) -> Any:
        def run(api: Any) -> Any:
            cfg = api.OmegaConf.create(SELECT_CONFIG)
            return cfg._select_impl(key, throw_on_missing=throw_on_missing, throw_on_resolution_failure=throw_on_resolution_failure)

        return run

    def select(key: str, **options: Any) -> Any:
        return lambda api: api.OmegaConf.select(api.OmegaConf.create(SELECT_CONFIG), key, **options)

    selections = {
        f"select_impl[{key}-{throw_on_missing}-{throw_on_resolution_failure}]": select_impl(key, throw_on_missing, throw_on_resolution_failure)
        for key in ["", "x", "a.b", "a.m", "a.zz", "zz.b", "a.l[0]", "a.l.1.k", "a.l[9]", "a.l.x", "s.b", "a.bad", "a.bad.c", "a.n.b", "a.to_l[1].k"]
        for throw_on_missing in (False, True)
        for throw_on_resolution_failure in (False, True)
    }
    selections.update(
        {
            f"select[{key}-{index}]": select(key, **options)
            for key in ["a.bad", "a.b", "a.zz", "a.m", "a.bad.c"]
            for index, options in enumerate([{}, {"throw_on_resolution_failure": False}, {"throw_on_resolution_failure": False, "default": 7}])
        }
    )

    cases = {
        **selections,
        "leaf_value": on(["a"], lambda oc, cfg, node: node._get_node("b")._value()),
        "leaf_state": on(
            ["a"],
            lambda oc, cfg, node: [
                (node._get_node(k)._is_interpolation(), node._get_node(k)._is_missing(), node._get_node(k)._is_none()) for k in "bmn"
            ],
        ),
        "absent": on(["a"], lambda oc, cfg, node: node._get_node("zz")),
        "absent_in_class": on(["u"], lambda oc, cfg, node: node._get_node("zz")),
        "absent_in_class_unchecked": on(["u"], lambda oc, cfg, node: node._get_node("zz", validate_access=False)),
        "absent_in_struct": on(["a"], lambda oc, cfg, node: (oc.set_struct(cfg, True), node._get_node("zz"))),
        "absent_required": on(["a"], lambda oc, cfg, node: node._get_node("zz", throw_on_missing_key=True)),
        "missing_required": on(["a"], lambda oc, cfg, node: node._get_node("m", throw_on_missing_value=True)),
        "container_node": on(["a"], lambda oc, cfg, node: node._get_node("l")),
        "list_node": on(["a", "l"], lambda oc, cfg, node: (node._get_node(0)._value(), node._get_node(-1))),
        "equal_in_another_order": lambda oc: [
            oc.OmegaConf.create({"a": 1, "b": {"c": 2, "d": 3}}) == other
            for other in [{"b": {"d": 3, "c": 2}, "a": 1}, oc.OmegaConf.create({"b": {"d": 3, "c": 2}, "a": 1}), {"b": {"d": 3}, "a": 1}]
        ],
        "list_node_out_of_range": on(["a", "l"], lambda oc, cfg, node: node._get_node(9)),
        "parent_container": on(["a", "l"], lambda oc, cfg, node: (node._get_parent_container(), cfg._get_parent_container())),
        "typed_leaf": on(
            ["u"], lambda oc, cfg, node: (node._get_node("age")._value(), node._get_node("color")._value(), node._get_node("name")._is_missing())
        ),
        "get_child": on(["a"], lambda oc, cfg, node: (node._get_child("b")._value(), node._get_child("zz"))),
        "key": on(["a", "l"], lambda oc, cfg, node: (cfg._key(), cfg.a._key(), node._key(), node[3]._key(), cfg.a._get_node("b")._key())),
        "full_key": on(
            ["a", "l"],
            lambda oc, cfg, node: (
                cfg._get_full_key(None),
                node._get_full_key(None),
                cfg.a._get_full_key("b"),
                node._get_full_key(1),
                node[3]._get_full_key("k"),
            ),
        ),
        "parent": on(["a", "l"], lambda oc, cfg, node: (node._get_parent() == cfg.a, cfg._get_parent(), cfg.a._get_node("b")._get_parent() == cfg.a)),
        "root": on(["a", "l"], lambda oc, cfg, node: (node[3]._get_root() == cfg, cfg.a._get_node("b")._get_root() == cfg)),
        "raw_dict": on(["a"], lambda oc, cfg, node: (sorted(node._value()), node._value()["b"]._value(), node._value()["l"] == node.l)),
        "metadata": on(
            ["u"],
            lambda oc, cfg, node: [(m.ref_type, m.object_type, m.optional, m.key) for m in (cfg.a._metadata, cfg.a.l._metadata, node._metadata)],
        ),
        "field_metadata": on(
            ["t"],
            lambda oc, cfg, node: [
                (node._get_node(k)._metadata.ref_type, node._get_node(k)._metadata.optional) for k in ("owner", "backup", "tags", "home", "anything")
            ],
        ),
        "is_typed": on(["u"], lambda oc, cfg, node: (node._is_typed(), cfg.a._is_typed())),
        "flags": on(
            ["a"],
            lambda oc, cfg, node: (
                node._set_flag("readonly", True) == node,
                node.l._get_flag("readonly"),
                node.l._get_node_flag("readonly"),
                node._set_flag(["readonly", "struct"], [None, True]) == node,
                node._get_flag("readonly"),
                node.l._get_flag("struct"),
            ),
        ),
        "one_value_for_several_flags": several_flags,
        "string_enum_key": on(["a"], lambda oc, cfg, node: (StrKey.B in node, node[StrKey.B], node.get(StrKey.B), node._get_node(StrKey.B)._value())),
        "reparented": reparented,
        "detached": detached,
        "inherits_flags": inherits_flags,
        "pop": on(["a"], lambda oc, cfg, node: (node.pop("b"), node.pop("zz", 5), node.pop("m", "d"), sorted(node.keys()))),
        "pop_missing": on(["a"], lambda oc, cfg, node: node.pop("m")),
        "pop_absent": on(["a"], lambda oc, cfg, node: node.pop("zz")),
        "pop_in_struct": on(["a"], lambda oc, cfg, node: (oc.set_struct(cfg, True), node.pop("b"))),
        "pop_in_class": on(["u"], lambda oc, cfg, node: node.pop("age")),
        "pop_readonly": on(["a"], lambda oc, cfg, node: (oc.set_readonly(cfg, True), node.pop("b"))),
        "setdefault": on(["a"], lambda oc, cfg, node: (node.setdefault("q", 4), node.setdefault("q", 9), node.setdefault("b", 0))),
        "update": on(
            ["a"], lambda oc, cfg, node: (node.update({"p": 1, "b": 2}), node.update(q=3), node.update([("r", 4)]), node.p, node.b, node.q, node.r)
        ),
        "copies": on(["a"], lambda oc, cfg, node: (node.copy() == node, copy.copy(node) == node, copy.deepcopy(cfg) == cfg, node.l.copy() == node.l)),
        "items_ex": on([], lambda oc, cfg, node: [key for key, _ in cfg.items_ex(resolve=False, keys=["x", "e"])]),
        "merge_with": on(["a"], lambda oc, cfg, node: (node.merge_with({"b": 1, "new": {"z": 1}}), oc.to_container(node))),
        "merge_with_class": on(["u"], lambda oc, cfg, node: (node.merge_with({"age": "9"}), node.age)),
        "merge_with_unknown_key": on(["u"], lambda oc, cfg, node: node.merge_with({"nope": 1})),
        "merge_with_readonly": on(["a"], lambda oc, cfg, node: (oc.set_readonly(cfg, True), node.merge_with({"b": 1}))),
        "extend": on(["a", "l"], lambda oc, cfg, node: (node.extend([9, {"z": 1}]), oc.to_container(node))),
        "index_count": on(["a", "l"], lambda oc, cfg, node: (node.index(1), node.count(3), node.index({"k": 7}))),
        "index_absent": on(["a", "l"], lambda oc, cfg, node: node.index(99)),
        "remove": on(["a", "l"], lambda oc, cfg, node: (node.remove(1), oc.to_container(node))),
        "sort": lambda api: [
            (items.sort(), list(items), items.sort(reverse=True), list(items), items.sort(key=lambda v: -v), items.reverse(), list(items))
            for items in [api.OmegaConf.create([3, 1, 2])]
        ],
        "sort_readonly": lambda api: [(api.OmegaConf.set_readonly(items, True), items.sort()) for items in [api.OmegaConf.create([3, 1])]],
        "list_get": lambda api: (api.OmegaConf.create([1, "???"]).get(0), api.OmegaConf.create([1, "???"]).get(1, "d")),
        "list_get_out_of_range": on(["a", "l"], lambda oc, cfg, node: node.get(9, "d")),
        "list_add": on(
            ["a", "l"], lambda oc, cfg, node: (oc.to_container(node + [0]), oc.to_container([0] + node), type(node + [0]).__name__, len(node))
        ),
        "list_iadd": on(["a", "l"], lambda oc, cfg, node: (node.__iadd__([5]), len(cfg.a.l))[1]),
        "iter_ex": lambda api: [
            list(api.OmegaConf.create({"x": 1, "l": ["${x}", [1], "???", None]}).l._iter_ex(resolve=False)),
            list(api.OmegaConf.create({"x": 1, "l": ["${x}", 2]}).l._iter_ex(resolve=True)),
        ],
        "list_merge_with": on(["a", "l"], lambda oc, cfg, node: (node.merge_with([7, 8]), oc.to_container(node))),
        "copied_child": copied_child,
        "copied_root": copied_root,
        "pickled_root": pickled([]),
        "pickled_child": pickled(["a"]),
        "pickled_list": pickled(["a", "l"]),
        "pickled_class": pickled(["u"]),
        "from_dotlist": lambda api: api.OmegaConf.from_dotlist(
            ["a.b=1", "c=[1,2]", "d", "e.f=x: y", "g=null", "h=1.5", "i=true", "j=a=b", "k=", "a.b=3"]
        ),
        "masked_copy": lambda api: [
            (api.OmegaConf.masked_copy(cfg, ["a", "x", "zz"]), api.OmegaConf.get_type(api.OmegaConf.masked_copy(cfg, "u").u))
            for cfg in [api.OmegaConf.create(NODE_CONFIG)]
        ],
        "masked_copy_flags": lambda api: [
            (api.OmegaConf.set_readonly(cfg, True), api.OmegaConf.is_readonly(api.OmegaConf.masked_copy(cfg, "x")))
            for cfg in [api.OmegaConf.create({"x": 1})]
        ],
        "masked_copy_list": lambda api: api.OmegaConf.masked_copy(api.OmegaConf.create([1]), "a"),
        "missing_keys": lambda api: sorted(api.OmegaConf.missing_keys(api.OmegaConf.create({"a": "???", "b": {"c": ["???", 1]}}))),
        "create_flags": lambda api: (
            api.OmegaConf.is_readonly(api.OmegaConf.create({"a": 1}, flags={"readonly": True})),
            api.OmegaConf.structured(User, flags={"allow_objects": True})._get_flag("allow_objects"),
        ),
        "create_parent": lambda api: api.OmegaConf.create({"v": "${x}"}, parent=api.OmegaConf.create({"x": 3})).v,
        "equal_when_resolved": lambda api: (
            api.OmegaConf.create({"x": 1, "a": "${x}"}) == {"x": 1, "a": 1},
            api.OmegaConf.create({"a": "${x}"}) == {"a": "${x}"},
        ),
    }
    return [pytest.param(case, id=name) for name, case in cases.items()]


class Opaque:
    """A value of a type that a config does not support."""


def _object_cases() -> list:
    def create(oc: Any, value: Any) -> Any:
        return oc.OmegaConf.create({"a": {"b": 1}, "items": [1]}, flags={"allow_objects": True})

    def stored(read: Any) -> Any:
        def run(oc: Any) -> Any:
            value = Opaque()
            return read(oc, create(oc, value), value)

        return run

    def set_item(oc: Any, cfg: Any, value: Any) -> Any:
        cfg.a.b = value
        return cfg.a.b is value

    def append(oc: Any, cfg: Any, value: Any) -> Any:
        cfg["items"].append(value)
        cfg["items"].insert(0, value)
        cfg["items"][1] = value
        return [item is value for item in cfg["items"]]

    def nested(oc: Any, cfg: Any, value: Any) -> Any:
        cfg.a.c = {"deep": [value]}
        return cfg.a.c.deep[0] is value

    def to_container(oc: Any, cfg: Any, value: Any) -> Any:
        cfg.a.b = value
        return oc.OmegaConf.to_container(cfg)["a"]["b"] is value

    def through_interpolation(oc: Any, cfg: Any, value: Any) -> Any:
        cfg.a.b = value
        cfg.ref = "${a.b}"
        return cfg.ref is value

    def node_value(oc: Any, cfg: Any, value: Any) -> Any:
        cfg.a.b = value
        return cfg.a._get_node("b")._value() is value

    def copied(oc: Any, cfg: Any, value: Any) -> Any:
        cfg.a.b = value
        return oc.OmegaConf.is_config(copy.copy(cfg).a)

    def without_flag(oc: Any) -> Any:
        with pytest.raises(oc.ValidationError):
            oc.OmegaConf.create({"a": 1}).a = Opaque()

    def create_without_flag(oc: Any) -> Any:
        with pytest.raises(oc.ValidationError):
            oc.OmegaConf.create({"a": Opaque()})

    def create_with_flag(oc: Any) -> Any:
        value = Opaque()
        cfg = oc.OmegaConf.create({"a": value, "items": [value]}, flags={"allow_objects": True})
        return cfg.a is value, cfg["items"][0] is value

    def flag_on_parent(oc: Any) -> Any:
        value = Opaque()
        cfg = oc.OmegaConf.create({"a": {"b": 1}})
        cfg._set_flag("allow_objects", True)
        cfg.a.b = value
        return cfg.a.b is value

    cases = {
        "set_item": stored(set_item),
        "list_items": stored(append),
        "nested": stored(nested),
        "to_container": stored(to_container),
        "through_interpolation": stored(through_interpolation),
        "node_value": stored(node_value),
        "copied": stored(copied),
        "without_flag": without_flag,
        "create_without_flag": create_without_flag,
        "create_with_flag": create_with_flag,
        "flag_on_parent": flag_on_parent,
    }
    return [pytest.param(case, id=name) for name, case in cases.items()]


class TestObjects:
    """Values of unsupported types, which a node with the allow_objects flag keeps as they are."""

    @pytest.mark.parametrize("case", _object_cases())
    def test_same_as_omegaconf(self, case: Any) -> None:
        import omegaconf

        assert TestNodeApi.outcome(case, rust_omegaconf) == TestNodeApi.outcome(case, omegaconf)

    def test_resolver_returns_an_object(self) -> None:
        value = Opaque()
        OmegaConf.register_new_resolver("test_rust.object", lambda: value, replace=True)
        cfg = OmegaConf.create({"a": "${test_rust.object:}"})
        assert cfg.a is value
        assert OmegaConf.to_container(cfg, resolve=True) == {"a": value}

    def test_any_node_keeps_a_structured_config_instance(self) -> None:
        user = User(name="n")
        node = OmegaConf._any_node(user, {"allow_objects": True})
        assert node._value() is user
        assert node._get_parent() is None
        assert node._key() is None
        assert node._get_flag("allow_objects") is True
        with pytest.raises(rust_omegaconf.ValidationError, match="Unsupported value type"):
            OmegaConf._any_node(Opaque())
        assert OmegaConf._any_node(3)._value() == 3
        assert OmegaConf._any_node()._is_none()


class TestRawNodes:
    """What lerna's instantiate uses to build a config from nodes it already has."""

    def test_put_node(self) -> None:
        cfg = OmegaConf.create({"a": {"b": 1}, "items": [1, 2]})
        cfg._set_flag("readonly", True)
        node = OmegaConf._any_node(User(name="n"), {"allow_objects": True})
        cfg.a._put_node("b", node)
        assert isinstance(cfg.a.b, User)
        assert cfg.a._get_node("b")._get_full_key(None) == "a.b"

        other = OmegaConf.create({"x": {"y": 2}})
        cfg["items"]._put_node(2, other.x)
        assert OmegaConf.to_container(cfg["items"]) == [1, 2, {"y": 2}]
        assert other.x._get_full_key(None) == "items[2]"
        with pytest.raises(IndexError):
            cfg["items"]._put_node(9, OmegaConf._any_node(1))

    def test_put_nodes(self) -> None:
        cfg = OmegaConf.create({"items": [1, 2, 3]})
        first, second = OmegaConf._any_node("a"), OmegaConf._any_node("${items.0}")
        cfg["items"]._put_nodes([first, second])
        assert cfg["items"] == ["a", "a"]
        assert second._get_full_key(None) == "items[1]"
        with pytest.raises(TypeError):
            cfg._put_nodes([first])

    def test_flags_root(self) -> None:
        cfg = OmegaConf.create({"a": {"b": 1}})
        cfg._set_flag("readonly", True)
        assert cfg.a._get_flag("readonly") is True
        assert not cfg.a._is_flags_root()
        cfg.a._set_flags_root(True)
        assert cfg.a._is_flags_root()
        assert cfg.a._get_flag("readonly") is None
        cfg.a.b = 2
        assert cfg.a.b == 2

    def test_attributes_are_kept_with_the_config_and_not_copied(self) -> None:
        cfg = OmegaConf.create({"a": {"b": "${test_rust.attribute:}"}})
        cfg._attributes()["value"] = 7
        assert cfg.a._attributes() == {"value": 7}
        assert copy.deepcopy(cfg)._attributes() == {}
        OmegaConf.register_new_resolver("test_rust.attribute", lambda *, _root_: _root_._attributes()["value"], replace=True)
        assert cfg.a.b == 7

    def test_private_merge_with(self) -> None:
        cfg = OmegaConf.create({"a": 1, "items": [1]})
        cfg._merge_with({"b": 2})
        cfg["items"]._merge_with([3, 4])
        assert cfg == {"a": 1, "b": 2, "items": [3, 4]}


def _constructor_cases() -> list:
    def saved(oc: Any, obj: Any) -> str:
        out = io.StringIO()
        oc.OmegaConf.save(obj, out)
        return out.getvalue()

    def flag_on_value_node(oc: Any) -> Any:
        cfg = oc.OmegaConf.create({"a": {"b": 1}})
        node = cfg.a._get_node("b")
        oc.OmegaConf.set_readonly(node, True)
        return oc.OmegaConf.is_readonly(node), oc.OmegaConf.is_readonly(cfg.a), node._get_flag("readonly")

    def described(cfg: Any) -> Any:
        return cfg._is_none(), cfg._is_missing(), cfg._metadata.ref_type is User, cfg._metadata.optional

    cases = {
        "none_of_a_class": lambda oc: described(oc.DictConfig(None, ref_type=User)),
        "missing_of_a_class": lambda oc: described(oc.DictConfig("???", ref_type=User)),
        "none_with_flags": lambda oc: oc.DictConfig(None, ref_type=User, flags={"allow_objects": True})._get_flag("allow_objects"),
        "instance_of_the_class": lambda oc: oc.DictConfig(User(name="t"), ref_type=User),
        "dict_for_the_class": lambda oc: oc.DictConfig({"name": "t"}, ref_type=User),
        "wrong_field_type": lambda oc: oc.DictConfig({"age": "x"}, ref_type=User),
        "none_when_not_optional": lambda oc: oc.DictConfig(None, ref_type=User, is_optional=False),
        "dict_element_type": lambda oc: oc.DictConfig({"a": "1"}, element_type=int),
        "dict_element_type_mismatch": lambda oc: oc.DictConfig({"a": "x"}, element_type=int),
        "ref_type_any": lambda oc: oc.DictConfig({"a": 1}, ref_type=Any),
        "list_element_type": lambda oc: oc.ListConfig(["1", 2], element_type=int),
        "list_element_type_mismatch": lambda oc: oc.ListConfig(["x"], element_type=int),
        "none_list": lambda oc: oc.ListConfig(None, element_type=int)._is_none(),
        "dict_flags": lambda oc: oc.DictConfig({"a": 1}, flags={"readonly": True})._get_flag("readonly"),
        "to_yaml_of_a_dict": lambda oc: oc.OmegaConf.to_yaml({"a": [1, {"b": "x"}]}),
        "to_yaml_of_a_list": lambda oc: oc.OmegaConf.to_yaml([1, 2]),
        "to_yaml_of_a_class": lambda oc: oc.OmegaConf.to_yaml(User),
        "save_a_dict": lambda oc: saved(oc, {"x": {"y": True}}),
        "save_an_instance": lambda oc: saved(oc, User(name="t")),
        "flag_on_value_node": flag_on_value_node,
    }
    return [pytest.param(case, id=name) for name, case in cases.items()]


class TestConstructors:
    """DictConfig and ListConfig created with a type, and functions that take a plain dict."""

    @pytest.mark.parametrize("case", _constructor_cases())
    def test_same_as_omegaconf(self, case: Any) -> None:
        import omegaconf

        assert TestNodeApi.outcome(case, rust_omegaconf) == TestNodeApi.outcome(case, omegaconf)


class TestNodeApi:
    """The node API, container methods, copies and pickles that lerna uses on configs."""

    @staticmethod
    def plain(value: Any) -> Any:
        """A result that compares equal for both implementations."""
        plain = TestNodeApi.plain
        if isinstance(value, dict):
            return {key: plain(item) for key, item in value.items()}
        if isinstance(value, (list, tuple)):
            return [plain(item) for item in value]
        if type(value).__name__ in ("DictConfig", "ListConfig"):
            api = rust_omegaconf if isinstance(value, (DictConfig, ListConfig)) else sys.modules["omegaconf"]
            return plain(api.OmegaConf.to_container(value, resolve=False))
        if hasattr(value, "_value") and not isinstance(value, type):
            return plain(value._value())
        if isinstance(value, type) or value is Any or typing.get_origin(value) is not None:
            return str(value).replace("typing.", "")
        return value

    @staticmethod
    def outcome(case: Any, api: Any) -> Any:
        try:
            return TestNodeApi.plain(case(api))
        except Exception as error:  # noqa: BLE001
            # omegaconf raises ConfigKeyError where the Rust classes raise KeyError, and so on.
            return type(error).__name__.removeprefix("Config")

    @pytest.mark.parametrize("case", _node_cases())
    def test_same_as_omegaconf(self, case: Any) -> None:
        import omegaconf

        assert self.outcome(case, rust_omegaconf) == self.outcome(case, omegaconf)

    def test_nodes_move_to_the_tree_of_their_new_parent(self) -> None:
        full = OmegaConf.create({"x": 1})
        other = OmegaConf.create({"a": {"v": "${x}"}, "b": [1]})
        items = other.b
        other.a._set_parent(full)
        # Views made before the move still reach their nodes.
        items.append(2)
        assert OmegaConf.to_container(other) == {"a": {"v": "${x}"}, "b": [1, 2]}
        assert other.a.v == 1
        other.a._set_parent(None)
        with pytest.raises(rust_omegaconf.InterpolationKeyError):
            _ = other.a.v

    def test_pickle_of_detached_node_keeps_its_interpolation_context(self) -> None:
        full = OmegaConf.create({"x": 1})
        node = OmegaConf.create({"v": "${x}", "w": 2})
        node._set_parent(full)
        loaded = pickle.loads(pickle.dumps(node))
        assert OmegaConf.to_container(loaded) == {"v": "${x}", "w": 2}
        assert loaded._get_parent() == full
        assert loaded.v == 1

    @pytest.mark.parametrize("protocol", range(2, pickle.HIGHEST_PROTOCOL + 1))
    def test_pickle_protocols(self, protocol: int) -> None:
        cfg = OmegaConf.create(NODE_CONFIG)
        loaded = pickle.loads(pickle.dumps(cfg, protocol=protocol))
        assert loaded == cfg
        assert OmegaConf.get_type(loaded.u) is User

    def test_register_resolver_has_the_omegaconf_2_4_signature(self) -> None:
        OmegaConf.register_resolver("lerna_test_double", lambda value: value * 2, replace=True, annotation_validation="off")
        assert OmegaConf.create({"v": "${lerna_test_double:2}"}).v == 4

    def test_set_object_type(self) -> None:
        cfg = OmegaConf.create({"u": {"name": "n", "age": 1, "color": "RED"}})
        cfg.u._metadata.object_type = User
        assert OmegaConf.get_type(cfg.u) is User
        cfg.u._metadata.object_type = dict
        assert OmegaConf.get_type(cfg.u) is dict


class TestLoad:
    """Tests for OmegaConf.load() and from_yaml() methods."""

    def test_from_yaml_simple(self) -> None:
        yaml_str = "key: value\nnum: 42"
        cfg = OmegaConf.from_yaml(yaml_str)
        assert cfg["key"] == "value"
        assert cfg["num"] == 42

    def test_from_yaml_nested(self) -> None:
        yaml_str = """
db:
  host: localhost
  port: 5432
"""
        cfg = OmegaConf.from_yaml(yaml_str)
        assert "db" in cfg
        db = cfg["db"]
        assert db["host"] == "localhost"
        assert db["port"] == 5432

    def test_from_yaml_list(self) -> None:
        yaml_str = "items:\n  - a\n  - b\n  - c"
        cfg = OmegaConf.from_yaml(yaml_str)
        assert "items" in cfg
        items = cfg["items"]
        # Items come back as ListConfig, not plain list
        assert len(items) == 3
        assert items[0] == "a"
        assert items[1] == "b"
        assert items[2] == "c"

    def test_from_yaml_missing_value(self) -> None:
        yaml_str = "required: ???"
        cfg = OmegaConf.from_yaml(yaml_str)
        assert OmegaConf.is_missing(cfg, "required")

    def test_from_yaml_interpolation(self) -> None:
        yaml_str = "name: Alice\ngreeting: ${name}"
        cfg = OmegaConf.from_yaml(yaml_str)
        assert cfg["name"] == "Alice"
        assert cfg["greeting"] == "Alice"


class TestYaml:
    """YAML is read and written the way omegaconf does it with PyYAML."""

    def test_yaml_11_scalars(self) -> None:
        cfg = OmegaConf.create("a: yes\nb: off\nc: 017\nd: 1_000\ne: 1:30\nf: 1e3\ng: 0x1F\nh: ~\ni: .inf")
        assert OmegaConf.to_container(cfg) == {
            "a": True,
            "b": False,
            "c": 15,
            "d": 1000,
            "e": 90,
            "f": 1000.0,
            "g": 31,
            "h": None,
            "i": float("inf"),
        }
        assert isinstance(cfg.f, float)

    def test_strings_stay_strings(self) -> None:
        cfg = OmegaConf.create("a: y\nb: 09\nc: 0o17\nd: 2001-01-01\ne: 'yes'\nf: \"1\"")
        assert OmegaConf.to_container(cfg) == {"a": "y", "b": "09", "c": "0o17", "d": "2001-01-01", "e": "yes", "f": "1"}

    def test_merge_keys(self) -> None:
        cfg = OmegaConf.create("base: &base {a: 1, b: 2}\nchild:\n  <<: *base\n  b: 3\n")
        assert OmegaConf.to_container(cfg.child) == {"a": 1, "b": 3}

    def test_document_root(self) -> None:
        assert OmegaConf.to_container(OmegaConf.create("")) == {}
        assert OmegaConf.to_container(OmegaConf.create("abc")) == {"abc": None}
        assert OmegaConf.to_container(OmegaConf.create("- a\n- 1")) == ["a", 1]

    @pytest.mark.parametrize(
        "text, message",
        [
            ("a: 1\na: 2", "found duplicate key a"),
            ("a: [1, 2", None),
            ("a: 1\n---\nb: 2", "expected a single document"),
            ("a: !custom 1", "could not determine a constructor for the tag '!custom'"),
            ("[1, 2]: 3", "found unhashable key"),
        ],
    )
    def test_invalid_yaml(self, text: str, message: Any) -> None:
        import yaml

        with pytest.raises(yaml.YAMLError, match=message):
            OmegaConf.create(text)

    @pytest.mark.parametrize(
        "data",
        [
            {"n": None, "t": True, "i": -3, "f": 1.5, "big": 1e20, "small": 1.5e-05, "inf": float("inf"), "s": "text"},
            ["yes", "y", "1", "1e3", "1_0", "", "null", "~", "2001-01-01", "a: b", " lead", "#c", "- x", "a:b", "é"],
            ["a\tb", "bell\x07", "trail \n", "one\ntwo", "it's", 'say "hi"', "\U0001f600"],
            {"a": [1, [2, 3], {"b": [], "c": {}}], "d": {"e": [{"f": 1, "g": [2]}]}},
            {2: "a", True: "b", 1.5: "c", "": "d", "multi\nline": "e", "k" * 123: "f", "k" * 122: "g"},
            {"a": "word " * 30, "b": ["word " * 30 + "it's"], "c": {"d": "word " * 30 + "\ttab"}},
            {},
            [],
        ],
    )
    @pytest.mark.parametrize("sort_keys", [False, True])
    def test_to_yaml_matches_omegaconf(self, data: Any, sort_keys: bool) -> None:
        import omegaconf
        import yaml

        c_dumper = getattr(yaml, "CDumper", None)
        if c_dumper is not None and issubclass(omegaconf._utils.get_omega_conf_dumper(), c_dumper):
            pytest.skip("omegaconf 2.4 writes YAML with libyaml, which formats some scalars differently")
        vanilla = omegaconf.OmegaConf
        expected = vanilla.to_yaml(vanilla.create(data), sort_keys=sort_keys)
        assert OmegaConf.to_yaml(OmegaConf.create(data), sort_keys=sort_keys) == expected
        assert OmegaConf.to_container(OmegaConf.create(expected)) == vanilla.to_container(vanilla.create(expected))

    def test_save_and_load_path(self, tmp_path: Any) -> None:
        cfg = OmegaConf.create({"a": 1, "b": {"c": "${a}"}, "l": ["yes", 2.5]})
        path = tmp_path / "cfg.yaml"
        OmegaConf.save(cfg, path)
        assert path.read_text() == "a: 1\nb:\n  c: ${a}\nl:\n- 'yes'\n- 2.5\n"
        assert OmegaConf.to_container(OmegaConf.load(path)) == OmegaConf.to_container(cfg)
        assert OmegaConf.to_container(OmegaConf.load(str(path))) == OmegaConf.to_container(cfg)
        OmegaConf.save(cfg, str(path), resolve=True)
        assert OmegaConf.load(path).b.c == 1

    def test_save_and_load_file_object(self) -> None:
        import io

        cfg = OmegaConf.create({"a": [1, 2]})
        buffer = io.StringIO()
        OmegaConf.save(cfg, buffer)
        assert buffer.getvalue() == "a:\n- 1\n- 2\n"
        buffer.seek(0)
        assert OmegaConf.to_container(OmegaConf.load(buffer)) == {"a": [1, 2]}
        assert OmegaConf.to_container(OmegaConf.load(io.BytesIO(b"a: yes"))) == {"a": True}
        with pytest.raises(TypeError, match="Unexpected file type"):
            OmegaConf.load(5)
        with pytest.raises(TypeError, match="Unexpected file type"):
            OmegaConf.save(cfg, 5)


class TestFlags:
    """Tests for DictConfig flag methods."""

    def test_get_flag_default_none(self) -> None:
        cfg = DictConfig({"a": 1})
        # Flags not set should return None
        assert cfg._get_flag("struct") is None
        assert cfg._get_flag("readonly") is None

    def test_set_flag(self) -> None:
        cfg = DictConfig({"a": 1})
        cfg._set_flag("struct", True)
        assert cfg._get_flag("struct") is True
        cfg._set_flag("struct", False)
        assert cfg._get_flag("struct") is False

    def test_is_struct(self) -> None:
        cfg = DictConfig({"a": 1})
        assert cfg._is_struct() is False
        cfg._set_flag("struct", True)
        assert cfg._is_struct() is True

    def test_is_readonly(self) -> None:
        cfg = DictConfig({"a": 1})
        assert cfg._is_readonly() is False
        cfg._set_flag("readonly", True)
        assert cfg._is_readonly() is True


class TestExports:
    """Tests for module exports - Container, MissingMandatoryValue, etc."""

    def test_container_import(self) -> None:
        from lerna.lerna import Container

        assert Container is not None

    def test_container_instance(self) -> None:
        from lerna.lerna import Container

        c = Container()
        assert isinstance(c, Container)

    def test_missing_mandatory_value_import(self) -> None:
        from lerna.lerna import MissingMandatoryValue

        assert MissingMandatoryValue is not None

    def test_missing_mandatory_value_raise(self) -> None:
        from lerna.lerna import MissingMandatoryValue

        try:
            raise MissingMandatoryValue("test missing value")
        except MissingMandatoryValue as e:
            assert "test missing value" in str(e)

    def test_missing_constant(self) -> None:
        from lerna.lerna import MISSING

        assert MISSING == "???"


class TestContextManagers:
    """Tests for open_dict and read_write context managers."""

    def test_open_dict_import(self) -> None:
        from lerna.lerna import open_dict

        assert open_dict is not None

    def test_read_write_import(self) -> None:
        from lerna.lerna import read_write

        assert read_write is not None

    def test_flag_override_import(self) -> None:
        from lerna.lerna import flag_override

        assert flag_override is not None

    def test_open_dict_basic(self) -> None:
        from lerna.lerna import open_dict

        cfg = DictConfig({"a": 1})
        cfg._set_flag("struct", True)
        assert cfg._is_struct() is True

        with open_dict(cfg) as c:
            assert c._is_struct() is False
            c["new_key"] = 42

        # After context, struct should be restored
        assert cfg._is_struct() is True
        # But new_key should persist
        assert cfg["new_key"] == 42

    def test_read_write_basic(self) -> None:
        from lerna.lerna import read_write

        cfg = DictConfig({"a": 1})
        cfg._set_flag("readonly", True)
        assert cfg._is_readonly() is True

        with read_write(cfg) as c:
            assert c._is_readonly() is False

        # After context, readonly should be restored
        assert cfg._is_readonly() is True

    def test_open_dict_restores_on_exception(self) -> None:
        from lerna.lerna import open_dict

        cfg = DictConfig({"a": 1})
        cfg._set_flag("struct", True)

        try:
            with open_dict(cfg):
                assert cfg._is_struct() is False
                raise ValueError("test error")
        except ValueError:
            pass

        # Should still restore
        assert cfg._is_struct() is True

    def test_flag_override_basic(self) -> None:
        from lerna.lerna import flag_override

        cfg = DictConfig({"a": 1})
        assert cfg._get_flag("custom") is None

        with flag_override(cfg, "custom", True) as c:
            assert c._get_flag("custom") is True

        # After context, flag should be restored to None
        assert cfg._get_flag("custom") is None


class TestRustConfigRepository:
    """Tests for Rust config repository implementation."""

    @pytest.fixture
    def test_configs_path(self) -> str:
        """Path to test configs."""
        import os

        base = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        return f"file://{base}/test_utils/configs"

    @pytest.fixture
    def repo(self, test_configs_path: str) -> Any:
        """Create a RustCachingConfigRepository."""
        import lerna.lerna as rs

        return rs.RustCachingConfigRepository([("test", test_configs_path)])

    def test_group_exists(self, repo: Any) -> None:
        """Test group_exists method."""
        assert repo.group_exists("db") is True
        assert repo.group_exists("nonexistent") is False

    def test_config_exists(self, repo: Any) -> None:
        """Test config_exists method."""
        assert repo.config_exists("db/mysql") is True
        assert repo.config_exists("db/postgresql") is True
        assert repo.config_exists("db/nonexistent") is False

    def test_load_config(self, repo: Any) -> None:
        """Test load_config method."""
        cfg = repo.load_config("db/mysql")
        assert cfg is not None
        assert cfg["driver"] == "mysql"
        assert cfg["user"] == "omry"
        assert cfg["password"] == "secret"

    def test_load_config_nonexistent(self, repo: Any) -> None:
        """Test load_config with nonexistent config."""
        cfg = repo.load_config("nonexistent/config")
        assert cfg is None

    def test_get_group_options(self, repo: Any) -> None:
        """Test get_group_options method."""
        options = repo.get_group_options("db")
        assert "mysql" in options
        assert "postgresql" in options

    def test_load_and_compose_simple(self, repo: Any) -> None:
        """Test load_and_compose with no overrides."""
        result = repo.load_and_compose("compose", [])
        assert result is not None
        assert "config" in result
        assert "defaults" in result
        config = result["config"]
        # compose.yaml has defaults: [group1: file1, group2: file2]
        assert "group1" in config
        assert "group2" in config

    def test_load_and_compose_with_overrides(self, repo: Any) -> None:
        """Test load_and_compose with config overrides."""
        result = repo.load_and_compose("compose", ["group1.foo=999"])
        assert result is not None
        config = result["config"]
        assert config["group1"]["foo"] == 999

    def test_clear_cache(self, repo: Any) -> None:
        """Test clear_cache method."""
        # First load should cache
        repo.load_config("db/mysql")
        # Clear cache
        repo.clear_cache()
        # Should still work after clear
        cfg = repo.load_config("db/mysql")
        assert cfg is not None
        assert cfg["driver"] == "mysql"

    def test_multiple_sources(self, test_configs_path: str) -> None:
        """Test repository with multiple config sources."""
        import lerna.lerna as rs

        repo = rs.RustCachingConfigRepository(
            [
                ("source1", test_configs_path),
                ("source2", test_configs_path),
            ]
        )
        assert repo.group_exists("db") is True
        cfg = repo.load_config("db/mysql")
        assert cfg is not None


class TestRustConfigRepositoryNonCaching:
    """Tests for non-caching Rust config repository."""

    @pytest.fixture
    def test_configs_path(self) -> str:
        """Path to test configs."""
        import os

        base = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        return f"file://{base}/test_utils/configs"

    @pytest.fixture
    def repo(self, test_configs_path: str) -> Any:
        """Create a RustConfigRepository."""
        import lerna.lerna as rs

        return rs.RustConfigRepository([("test", test_configs_path)])

    def test_load_config(self, repo: Any) -> None:
        """Test load_config method."""
        cfg = repo.load_config("db/mysql")
        assert cfg is not None
        assert cfg["driver"] == "mysql"

    def test_group_exists(self, repo: Any) -> None:
        """Test group_exists method."""
        assert repo.group_exists("db") is True
        assert repo.group_exists("nonexistent") is False

    def test_config_exists(self, repo: Any) -> None:
        """Test config_exists method."""
        assert repo.config_exists("db/mysql") is True
        assert repo.config_exists("db/nonexistent") is False

    def test_get_group_options(self, repo: Any) -> None:
        """Test get_group_options method."""
        options = repo.get_group_options("db")
        assert "mysql" in options
        assert "postgresql" in options

    def test_num_sources(self, repo: Any) -> None:
        """Test num_sources method."""
        assert repo.num_sources() == 1


if __name__ == "__main__":
    pytest.main([__file__, "-v"])
