# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import _threading_local
import asyncio
import builtins
import contextlib
import copy
import functools
import operator
import os
import pickle
import re
import sys
import traceback
import types
import warnings
from collections.abc import Callable
from dataclasses import dataclass, field
from functools import partial
from textwrap import dedent
from typing import Any, cast
from unittest.mock import NonCallableMock

from omegaconf import MISSING, AnyNode, DictConfig, ListConfig, MissingMandatoryValue, OmegaConf, read_write
from omegaconf._utils import is_supported_union_annotation
from omegaconf.errors import ReadonlyConfigError, UnsupportedValueType, ValidationError
from pytest import MonkeyPatch, fixture, mark, param, raises, skip, warns

import lerna
from lerna._internal import execution_policy
from lerna._internal.execution_policy import UNSAFE_DISABLE_EXECUTION_CHECKS
from lerna._internal.instantiate import _instantiate2
from lerna._internal.instantiate._instantiate2 import _resolve_target
from lerna.errors import InstantiationException
from lerna.test_utils.test_utils import assert_multiline_regex_search
from lerna.tests.instantiate import (
    AClass,
    Adam,
    AdamConf,
    AnotherClass,
    ArgsClass,
    ASubclass,
    BClass,
    CenterCrop,
    CenterCropConf,
    Compose,
    ComposeConf,
    ExceptionTakingNoArgument,
    IllegalType,
    KeywordsInParamsClass,
    Mapping,
    MappingConf,
    NestedConf,
    NestingClass,
    OuterClass,
    Parameters,
    Rotation,
    RotationConf,
    SimpleClass,
    SimpleClassDefaultPrimitiveConf,
    SimpleClassNonPrimitiveConf,
    SimpleClassPrimitiveConf,
    SimpleDataClass,
    TargetWithInstantiateInInit,
    Tree,
    TreeConf,
    UntypedPassthroughClass,
    UntypedPassthroughConf,
    User,
    add_values,
    module_function,
    module_function2,
    partial_equal,
    recisinstance,
)
from lerna.types import ConvertMode


@fixture(
    params=[
        lerna._internal.instantiate._instantiate2.instantiate,
    ],
    ids=[
        "instantiate2",
    ],
)
def instantiate_func(request: Any) -> Any:
    return request.param


@fixture(
    params=[
        lambda cfg: copy.deepcopy(cfg),
        lambda cfg: OmegaConf.create(cfg),
    ],
    ids=[
        "dict",
        "dict_config",
    ],
)
def config(request: Any, src: Any) -> Any:
    config = request.param(src)
    cfg_copy = copy.deepcopy(config)
    yield config
    assert config == cfg_copy


def structured_config_object_node(value: Any) -> Any:
    return AnyNode(value, flags={"allow_objects": True})


@mark.parametrize("recursive", [param(False, id="not_recursive"), param(True, id="recursive")])
@mark.parametrize(
    "src, passthrough, expected",
    [
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "a": 10,
                "b": 20,
                "c": 30,
                "d": 40,
            },
            {},
            AClass(10, 20, 30, 40),
            id="class",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "_partial_": True,
                "a": 10,
                "b": 20,
                "c": 30,
            },
            {},
            partial(AClass, a=10, b=20, c=30),
            id="class+partial",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "_partial_": True,
                "a": "???",
                "b": 20,
                "c": 30,
            },
            {},
            partial(AClass, b=20, c=30),
            id="class+partial+missing",
        ),
        param(
            [
                {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "_partial_": True,
                    "a": 10,
                    "b": 20,
                    "c": 30,
                },
                {
                    "_target_": "lerna.tests.instantiate.BClass",
                    "a": 50,
                    "b": 60,
                    "c": 70,
                },
            ],
            {},
            [partial(AClass, a=10, b=20, c=30), BClass(a=50, b=60, c=70)],
            id="list_of_partial_class",
        ),
        param(
            [
                {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "_partial_": True,
                    "a": "???",
                    "b": 20,
                    "c": 30,
                },
                {
                    "_target_": "lerna.tests.instantiate.BClass",
                    "a": 50,
                    "b": 60,
                    "c": 70,
                },
            ],
            {},
            [partial(AClass, b=20, c=30), BClass(a=50, b=60, c=70)],
            id="list_of_partial_class+missing",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass", "b": 20, "c": 30},
            {"a": 10, "d": 40},
            AClass(10, 20, 30, 40),
            id="class+override",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass", "b": 20, "c": 30},
            {"a": 10, "_partial_": True},
            partial(AClass, a=10, b=20, c=30),
            id="class+override+partial1",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "_partial_": True,
                "c": 30,
            },
            {"a": 10, "d": 40},
            partial(AClass, a=10, c=30, d=40),
            id="class+override+partial2",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass", "b": 200, "c": "${b}"},
            {"a": 10, "b": 99, "d": 40},
            AClass(10, 99, 99, 40),
            id="class+override+interpolation",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass", "b": 200, "c": "${b}"},
            {"a": 10, "b": 99, "_partial_": True},
            partial(AClass, a=10, b=99, c=99),
            id="class+override+interpolation+partial1",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "b": 200,
                "_partial_": True,
                "c": "${b}",
            },
            {"a": 10, "b": 99},
            partial(AClass, a=10, b=99, c=99),
            id="class+override+interpolation+partial2",
        ),
        # Check class and static methods
        param(
            {"_target_": "lerna.tests.instantiate.ASubclass.class_method", "_partial_": True},
            {},
            partial(ASubclass.class_method),
            id="class_method+partial",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.ASubclass.class_method", "y": 10},
            {},
            ASubclass(11),
            id="class_method",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass.static_method", "_partial_": True},
            {},
            partial(AClass.static_method),
            id="static_method+partial",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass.static_method",
                "_partial_": True,
                "y": "???",
            },
            {},
            partial(AClass.static_method),
            id="static_method+partial+missing",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass.static_method", "z": 43},
            {},
            43,
            id="static_method",
        ),
        # Check nested types and static methods
        param(
            {"_target_": "lerna.tests.instantiate.NestingClass"},
            {},
            NestingClass(ASubclass(10)),
            id="class_with_nested_class",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.nesting.a.class_method", "_partial_": True},
            {},
            partial(ASubclass.class_method),
            id="class_method_on_an_object_nested_in_a_global+partial",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.nesting.a.class_method", "y": 10},
            {},
            ASubclass(11),
            id="class_method_on_an_object_nested_in_a_global",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.nesting.a.static_method",
                "_partial_": True,
            },
            {},
            partial(ASubclass.static_method),
            id="static_method_on_an_object_nested_in_a_global+partial",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.nesting.a.static_method", "z": 43},
            {},
            43,
            id="static_method_on_an_object_nested_in_a_global",
        ),
        # Check that default value is respected
        param(
            {"_target_": "lerna.tests.instantiate.AClass"},
            {"a": 10, "b": 20, "_partial_": True, "d": "new_default"},
            partial(AClass, a=10, b=20, d="new_default"),
            id="instantiate_respects_default_value+partial",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass"},
            {"a": 10, "b": 20, "c": 30},
            AClass(10, 20, 30, "default_value"),
            id="instantiate_respects_default_value",
        ),
        # call a function from a module
        param(
            {
                "_target_": "lerna.tests.instantiate.module_function",
                "_partial_": True,
            },
            {},
            partial(module_function),
            id="call_function_in_module",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.module_function", "x": 43},
            {},
            43,
            id="call_function_in_module",
        ),
        # Check builtins
        param(
            {"_target_": "builtins.int", "base": 2, "_partial_": True},
            {},
            partial(int, base=2),
            id="builtin_types+partial",
        ),
        param(
            {"_target_": "builtins.str", "object": 43},
            {},
            "43",
            id="builtin_types",
        ),
        # passthrough
        param(
            {"_target_": "lerna.tests.instantiate.AClass"},
            {"a": 10, "b": 20, "c": 30},
            AClass(a=10, b=20, c=30),
            id="passthrough",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass"},
            {"a": 10, "b": 20, "_partial_": True},
            partial(AClass, a=10, b=20),
            id="passthrough+partial",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass"},
            {"a": 10, "b": 20, "c": 30, "d": {"x": IllegalType()}},
            AClass(a=10, b=20, c=30, d={"x": IllegalType()}),
            id="oc_incompatible_passthrough",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass", "_partial_": True},
            {"a": 10, "b": 20, "d": {"x": IllegalType()}},
            partial(AClass, a=10, b=20, d={"x": IllegalType()}),
            id="oc_incompatible_passthrough+partial",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass", "_partial_": True},
            {
                "a": 10,
                "b": 20,
                "d": {"x": [10, IllegalType()]},
            },
            partial(AClass, a=10, b=20, d={"x": [10, IllegalType()]}),
            id="passthrough:list+partial",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass"},
            {
                "a": 10,
                "b": 20,
                "c": 30,
                "d": {"x": [10, IllegalType()]},
            },
            AClass(a=10, b=20, c=30, d={"x": [10, IllegalType()]}),
            id="passthrough:list",
        ),
        param(
            UntypedPassthroughConf,
            {"a": IllegalType()},
            UntypedPassthroughClass(a=IllegalType()),
            id="untyped_passthrough",
        ),
        param(
            KeywordsInParamsClass,
            {"target": "foo", "partial": "bar"},
            KeywordsInParamsClass(target="foo", partial="bar"),
            id="keywords_in_params",
        ),
        param([], {}, [], id="list_as_toplevel0"),
        param(
            [
                {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "a": 10,
                    "b": 20,
                    "c": 30,
                    "d": 40,
                },
                {
                    "_target_": "lerna.tests.instantiate.BClass",
                    "a": 50,
                    "b": 60,
                    "c": 70,
                    "d": 80,
                },
            ],
            {},
            [AClass(10, 20, 30, 40), BClass(50, 60, 70, 80)],
            id="list_as_toplevel2",
        ),
    ],
)
def test_class_instantiate(
    instantiate_func: Any,
    config: Any,
    passthrough: dict[str, Any],
    expected: Any,
    recursive: bool,
) -> Any:
    passthrough["_recursive_"] = recursive
    original_config_str = str(config)
    obj = instantiate_func(config, **passthrough)
    assert partial_equal(obj, expected)
    assert str(config) == original_config_str


def test_partial_with_missing(instantiate_func: Any) -> Any:
    config = {
        "_target_": "lerna.tests.instantiate.AClass",
        "_partial_": True,
        "a": "???",
        "b": 20,
        "c": 30,
    }
    original_config_str = str(config)
    partial_obj = instantiate_func(config)
    assert partial_equal(partial_obj, partial(AClass, b=20, c=30))
    obj = partial_obj(a=10)
    assert partial_equal(obj, AClass(a=10, b=20, c=30))
    assert str(config) == original_config_str


def test_instantiate_with_missing(instantiate_func: Any) -> Any:
    config = {
        "_target_": "lerna.tests.instantiate.AClass",
        "a": "???",
        "b": 20,
        "c": 30,
    }
    with raises(MissingMandatoryValue, match=re.escape("Missing mandatory value: a")):
        instantiate_func(config)


def test_none_cases(
    instantiate_func: Any,
) -> Any:
    assert instantiate_func(None) is None

    cfg = {
        "_target_": "lerna.tests.instantiate.ArgsClass",
        "none_dict": DictConfig(None),
        "none_list": ListConfig(None),
        "dict": {
            "field": 10,
            "none_dict": DictConfig(None),
            "none_list": ListConfig(None),
        },
        "list": [
            10,
            DictConfig(None),
            ListConfig(None),
        ],
    }
    original_config_str = str(cfg)
    ret = instantiate_func(cfg)
    assert ret.kwargs["none_dict"] is None
    assert ret.kwargs["none_list"] is None
    assert ret.kwargs["dict"].field == 10
    assert ret.kwargs["dict"].none_dict is None
    assert ret.kwargs["dict"].none_list is None
    assert ret.kwargs["list"][0] == 10
    assert ret.kwargs["list"][1] is None
    assert ret.kwargs["list"][2] is None
    assert str(cfg) == original_config_str


@mark.parametrize("isolate", [False, True])
@mark.parametrize("overrides,expected", [({}, {}), ({"count": 2}, {"count": 2})])
def test_missing_structured_root_overrides(
    instantiate_func: Any,
    isolate: bool,
    overrides: dict[str, int],
    expected: dict[str, int],
) -> None:
    @dataclass
    class Config:
        _target_: str = "builtins.dict"
        count: int = 1

    config = DictConfig(MISSING, ref_type=Config)

    result = instantiate_func(config, isolate=isolate, **overrides)

    assert result == expected
    assert config._is_missing()


@mark.parametrize("convert_to_list", [True, False])
@mark.parametrize(
    "input_conf, passthrough, expected",
    [
        param(
            {
                "node": {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "a": "${value}",
                    "b": 20,
                    "c": 30,
                    "d": 40,
                },
                "value": 99,
            },
            {},
            AClass(99, 20, 30, 40),
            id="interpolation_into_parent",
        ),
        param(
            {
                "node": {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "_partial_": True,
                    "a": "${value}",
                    "b": 20,
                },
                "value": 99,
            },
            {},
            partial(AClass, a=99, b=20),
            id="interpolation_into_parent_partial",
        ),
        param(
            {
                "A": {"_target_": "lerna.tests.instantiate.add_values", "a": 1, "b": 2},
                "node": {
                    "_target_": "lerna.tests.instantiate.add_values",
                    "_partial_": True,
                    "a": "${A}",
                },
            },
            {},
            partial(add_values, a=3),
            id="interpolation_from_recursive_partial",
        ),
        param(
            {
                "A": {"_target_": "lerna.tests.instantiate.add_values", "a": 1, "b": 2},
                "node": {
                    "_target_": "lerna.tests.instantiate.add_values",
                    "a": "${A}",
                    "b": 3,
                },
            },
            {},
            6,
            id="interpolation_from_recursive",
        ),
        param(
            {
                "my_id": 5,
                "node": {
                    "b": "${foo_b}",
                },
                "foo_b": {
                    "unique_id": "${my_id}",
                },
            },
            {},
            OmegaConf.create({"b": {"unique_id": 5}}),
            id="interpolation_from_parent_with_interpolation",
        ),
        param(
            {
                "my_id": 5,
                "node": "${foo_b}",
                "foo_b": {
                    "unique_id": "${my_id}",
                },
            },
            {},
            OmegaConf.create({"unique_id": 5}),
            id="interpolation_from_parent_with_interpolation",
        ),
        param(
            DictConfig(
                {
                    "username": "test_user",
                    "node": {
                        "_target_": "lerna.tests.instantiate.TargetWithInstantiateInInit",
                        "_recursive_": False,
                        "user_config": {
                            "_target_": "lerna.tests.instantiate.User",
                            "name": "${foo_b.username}",
                            "age": 40,
                        },
                    },
                    "foo_b": {
                        "username": "${username}",
                    },
                }
            ),
            {},
            TargetWithInstantiateInInit(user_config=None, user=User(name="test_user", age=40)),
            id="target_with_instantiate_in_init",
        ),
    ],
)
def test_interpolation_accessing_parent(
    instantiate_func: Any,
    input_conf: Any,
    passthrough: dict[str, Any],
    expected: Any,
    convert_to_list: bool,
) -> Any:
    if convert_to_list:
        input_conf = copy.deepcopy(input_conf)
        input_conf["node"] = [input_conf["node"]]
    cfg_copy = OmegaConf.create(input_conf)
    input_conf = OmegaConf.create(input_conf)
    original_config_str = str(input_conf)
    if convert_to_list:
        obj = instantiate_func(input_conf.node[0], **passthrough)
    else:
        obj = instantiate_func(input_conf.node, **passthrough)
    if isinstance(expected, partial):
        assert partial_equal(obj, expected)
    else:
        assert obj == expected
    assert input_conf == cfg_copy
    assert str(input_conf) == original_config_str


@mark.parametrize(
    "src",
    [
        (
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "b": 200,
                "c": {"x": 10, "y": "${b}"},
            }
        )
    ],
)
def test_class_instantiate_omegaconf_node(instantiate_func: Any, config: Any) -> Any:
    obj = instantiate_func(config, a=10, d=AnotherClass(99))
    assert obj == AClass(a=10, b=200, c={"x": 10, "y": 200}, d=AnotherClass(99))
    assert OmegaConf.is_config(obj.c)


@mark.parametrize(
    "src",
    [
        (
            ListConfig(
                [
                    {
                        "_target_": "lerna.tests.instantiate.AClass",
                        "b": 200,
                        "c": {"x": 10, "y": "${0.b}"},
                    }
                ]
            )
        )
    ],
)
def test_class_instantiate_list_item(instantiate_func: Any, config: Any) -> Any:
    obj = instantiate_func(config[0], a=10, d=AnotherClass(99))
    assert obj == AClass(a=10, b=200, c={"x": 10, "y": 200}, d=AnotherClass(99))
    assert OmegaConf.is_config(obj.c)


class ConfigMutationProbe:
    def __init__(self, payload: DictConfig, fail: bool = False) -> None:
        self.payload = payload
        self.readonly = OmegaConf.is_readonly(payload)
        try:
            payload.value = 20
        except ReadonlyConfigError:
            self.mutation_blocked = True
        else:
            self.mutation_blocked = False
        if fail:
            raise RuntimeError("expected failure")


class NestedConfigMutationProbe:
    def __init__(self, payload: DictConfig) -> None:
        self.payload = payload
        with read_write(payload):
            payload.child.value = 20


@mark.parametrize("readonly", [None, True])
@mark.parametrize("partial_factory", [False, True])
def test_instantiate_preserves_source_mutability(instantiate_func: Any, readonly: bool | None, partial_factory: bool) -> None:
    cfg = OmegaConf.create(
        {
            "_target_": "lerna.tests.instantiate.test_instantiate.ConfigMutationProbe",
            "_partial_": partial_factory,
            "_recursive_": False,
            "payload": {"value": 10},
        }
    )
    OmegaConf.set_readonly(cfg, readonly)
    result = instantiate_func(cfg)
    if partial_factory:
        result = result()

    assert result.payload is cfg.payload
    assert result.readonly is readonly
    assert result.mutation_blocked is bool(readonly)
    assert cfg.payload.value == (10 if readonly else 20)
    assert cfg._get_node_flag("readonly") is readonly
    assert cfg.payload._get_node_flag("readonly") is None


def test_top_level_sequence_preserves_source_mutability(instantiate_func: Any) -> None:
    cfg = OmegaConf.create(
        [
            {
                "_target_": "lerna.tests.instantiate.test_instantiate.ConfigMutationProbe",
                "_recursive_": False,
                "payload": {"value": 10},
            }
        ]
    )
    OmegaConf.set_readonly(cfg[0].payload, False)

    result = instantiate_func(cfg)

    assert result[0].payload is cfg[0].payload
    assert not result[0].mutation_blocked
    assert cfg[0].payload.value == 20
    assert cfg._get_node_flag("readonly") is None
    assert cfg[0].payload._get_node_flag("readonly") is False


@mark.parametrize("partial_factory", [False, True])
def test_constructor_failure_preserves_source_mutations(instantiate_func: Any, partial_factory: bool) -> None:
    cfg = OmegaConf.create(
        {
            "_target_": "lerna.tests.instantiate.test_instantiate.ConfigMutationProbe",
            "_partial_": partial_factory,
            "_recursive_": False,
            "payload": {"value": 10},
            "fail": True,
        }
    )
    with raises(RuntimeError, match="expected failure"):
        if partial_factory:
            instantiate_func(cfg)()
        else:
            instantiate_func(cfg)

    assert cfg.payload.value == 20
    assert cfg._get_node_flag("readonly") is None
    assert cfg.payload._get_node_flag("readonly") is None


def test_no_override_config_read_write_unlocks_nested_nodes(
    instantiate_func: Any,
) -> None:
    cfg = OmegaConf.create(
        {
            "_target_": "lerna.tests.instantiate.test_instantiate.NestedConfigMutationProbe",
            "_recursive_": False,
            "payload": {"child": {"value": 10}},
        }
    )

    result = instantiate_func(cfg)

    assert result.payload is cfg.payload
    assert cfg.payload.child.value == 20
    assert not OmegaConf.is_readonly(cfg.payload)
    assert not OmegaConf.is_readonly(cfg.payload.child)


requires_structured_union = mark.skipif(not is_supported_union_annotation(TreeConf | int), reason="OmegaConf lacks structured union support")


@mark.parametrize("src", [{"_target_": "lerna.tests.instantiate.Adam"}])
def test_instantiate_adam(instantiate_func: Any, config: Any) -> None:
    with raises(TypeError, match="missing 1 required positional argument: 'params'"):
        # can't instantiate without passing params
        instantiate_func(config)

    adam_params = Parameters([1, 2, 3])
    res = instantiate_func(config, params=adam_params)
    assert res == Adam(params=adam_params)


@mark.parametrize("is_partial", [True, False])
def test_regression_1483(instantiate_func: Any, is_partial: bool) -> None:
    """
    In 1483, pickle is failing because the parent node of lst node contains
    a generator, which is not picklable.
    The solution is to resolve and retach from the parent before calling the function.
    This tests verifies the expected behavior.
    """

    def gen() -> Any:
        yield 10

    res: ArgsClass = instantiate_func(
        {"_target_": "lerna.tests.instantiate.ArgsClass"},
        _partial_=is_partial,
        gen=gen(),
        lst=[1, 2],
    )
    if is_partial:
        # res is of type functools.partial
        pickle.dumps(res.keywords["lst"])  # type: ignore
    else:
        pickle.dumps(res.kwargs["lst"])


@mark.parametrize(
    "is_partial,expected_params",
    [(True, Parameters([1, 2, 3])), (False, partial(Parameters))],
)
def test_instantiate_adam_conf(instantiate_func: Any, is_partial: bool, expected_params: Any) -> None:
    with raises(TypeError, match="missing 1 required positional argument: 'params'"):
        # can't instantiate without passing params
        instantiate_func(AdamConf())

    adam_params = expected_params
    res = instantiate_func(AdamConf(lr=0.123), params=adam_params)
    expected = Adam(lr=0.123, params=adam_params)
    if is_partial:
        partial_equal(res.params, expected.params)
    else:
        assert res.params == expected.params
    assert res.lr == expected.lr
    assert list(res.betas) == list(expected.betas)  # OmegaConf converts tuples to lists
    assert res.eps == expected.eps
    assert res.weight_decay == expected.weight_decay
    assert res.amsgrad == expected.amsgrad


def test_instantiate_adam_conf_with_convert(instantiate_func: Any) -> None:
    adam_params = Parameters([1, 2, 3])
    res = instantiate_func(AdamConf(lr=0.123), params=adam_params, _convert_="all")
    expected = Adam(lr=0.123, params=adam_params)
    assert res.params == expected.params
    assert res.lr == expected.lr
    # OmegaConf before 2.4 converts tuples to lists
    assert isinstance(res.betas, tuple if hasattr(OmegaConf, "is_tuple") else list)
    assert list(res.betas) == list(expected.betas)
    assert res.eps == expected.eps
    assert res.weight_decay == expected.weight_decay
    assert res.amsgrad == expected.amsgrad


@fixture
def union_config() -> DictConfig:
    @dataclass
    class Config:
        _target_: str = "lerna.tests.instantiate.ArgsClass"
        base: int = 10
        node: TreeConf | int = field(default_factory=lambda: TreeConf(value="${base}"))
        alias: TreeConf | int = "${node}"  # type: ignore[assignment]

    return OmegaConf.structured(Config)


@requires_structured_union
def test_union_member_keeps_parent_context(instantiate_func: Any, union_config: DictConfig) -> None:
    result = instantiate_func(union_config.node, left={"value": 2})
    assert result == Tree(value=10, left=Tree(value=2))
    assert union_config.node.left is None


@requires_structured_union
@mark.parametrize("key", ["node", "alias"])
def test_mapping_override_merges_union_target(instantiate_func: Any, union_config: DictConfig, key: str) -> None:
    result = instantiate_func(union_config, **{key: {"value": 20}})
    assert result.kwargs[key] == Tree(value=20)
    assert union_config.node.value == 10
    assert OmegaConf.is_interpolation(union_config, "alias")


def test_dict_override_merges_structured_config_fields(
    instantiate_func: Any,
) -> None:
    @dataclass
    class Child:
        count: int = 10
        label: str = "configured"

    @dataclass
    class Value:
        count: int = 10
        derived: int = "${.count}"  # type: ignore[assignment]
        label: str = "configured"
        child: Child = field(default_factory=Child)
        tags: dict[str, str] = field(default_factory=lambda: {"env": "prod", "team": "ml"})

    @dataclass
    class Config:
        _target_: str = "lerna.tests.instantiate.ArgsClass"
        value: Value = field(default_factory=Value)

    cfg = OmegaConf.structured(Config)
    OmegaConf.set_readonly(cfg, True)
    result = instantiate_func(
        cfg,
        value={
            "count": 20,
            "child": {"count": 30},
            "tags": {"env": "dev"},
        },
    )

    value = result.kwargs["value"]
    assert OmegaConf.get_type(value) is Value
    assert value == {
        "count": 20,
        "derived": 20,
        "label": "configured",
        "child": {"count": 30, "label": "configured"},
        "tags": {"env": "dev", "team": "ml"},
    }
    assert OmegaConf.get_type(value.child) is Child
    assert cfg.value == {
        "count": 10,
        "derived": 10,
        "label": "configured",
        "child": {"count": 10, "label": "configured"},
        "tags": {"env": "prod", "team": "ml"},
    }
    assert OmegaConf.is_readonly(cfg)
    assert OmegaConf.is_interpolation(cfg.value, "derived")

    with raises(ValidationError):
        instantiate_func(Config, value={"count": "not an integer"})


def test_dict_override_materializes_structured_config_with_allow_objects(
    instantiate_func: Any,
) -> None:
    class RuntimeObject: ...

    runtime = RuntimeObject()

    @dataclass
    class Value:
        payload: Any = runtime

    @dataclass
    class Config:
        _target_: str = "lerna.tests.instantiate.ArgsClass"
        value: Value | None = None

    with raises(UnsupportedValueType):
        instantiate_func(Config, value={})
    result = instantiate_func(config_with_objects(Config), value={})

    value = result.kwargs["value"]
    assert OmegaConf.get_type(value) is Value
    assert isinstance(value.payload, RuntimeObject)


def test_runtime_override_is_not_coerced_by_structured_config(
    instantiate_func: Any,
) -> None:
    if _instantiate2._validate is None:
        result = instantiate_func(AdamConf(), params=Parameters([]), lr="runtime value")
        assert result.lr == "runtime value"
        return
    with raises(ValidationError):
        instantiate_func(
            AdamConf(),
            params=Parameters([]),
            lr="runtime value",
        )


def test_instantiate_with_missing_module(instantiate_func: Any) -> None:
    _target_ = "lerna.tests.instantiate.ClassWithMissingModule"
    with raises(ModuleNotFoundError, match="No module named 'some_missing_module'"):
        # can't instantiate when importing a missing module
        instantiate_func({"_target_": _target_})


def test_instantiate_target_raising_exception_taking_no_arguments(
    instantiate_func: Any,
) -> None:
    _target_ = "lerna.tests.instantiate.raise_exception_taking_no_argument"
    with raises(ExceptionTakingNoArgument, match="Err message"):
        instantiate_func({}, _target_=_target_)


def test_instantiate_target_raising_exception_taking_no_arguments_nested(
    instantiate_func: Any,
) -> None:
    _target_ = "lerna.tests.instantiate.raise_exception_taking_no_argument"
    with raises(ExceptionTakingNoArgument, match="Err message") as exc_info:
        instantiate_func({"_target_": "builtins.dict", "foo": {"_target_": _target_}})
    notes = ["full_key: foo"] if sys.version_info >= (3, 11) else []
    assert getattr(exc_info.value, "__notes__", []) == notes
    if notes:
        assert "full_key: foo" in "".join(traceback.TracebackException.from_exception(exc_info.value).format())
    assert exc_info.value.__cause__ is None


def test_deferred_target_error_has_config_path_note(instantiate_func: Any) -> None:
    deferred = instantiate_func(
        {
            "foo": {
                "_target_": "lerna.tests.instantiate.raise_exception_taking_no_argument",
                "_partial_": True,
            }
        }
    )
    with raises(ExceptionTakingNoArgument, match="Err message") as exc_info:
        deferred.foo()
    notes = ["full_key: foo"] if sys.version_info >= (3, 11) else []
    assert getattr(exc_info.value, "__notes__", []) == notes
    assert exc_info.value.__cause__ is None


def test_partial_construction_error_keeps_original_type(instantiate_func: Any, monkeypatch: MonkeyPatch) -> None:
    def fail_deferred(*args: Any, **kwargs: Any) -> Any:
        raise ValueError("deferred construction failed")

    monkeypatch.setattr(_instantiate2, "_DeferredTarget", fail_deferred)
    with raises(ValueError, match="deferred construction failed") as exc_info:
        instantiate_func(
            {
                "foo": {
                    "_target_": "lerna.tests.instantiate.module_function",
                    "_partial_": True,
                }
            }
        )
    notes = ["full_key: foo"] if sys.version_info >= (3, 11) else []
    assert getattr(exc_info.value, "__notes__", []) == notes
    assert exc_info.value.__cause__ is None


def test_invalid_positional_args_keep_config_path_without_chain(
    instantiate_func: Any,
) -> None:
    with raises(InstantiationException, match="full_key: foo") as exc_info:
        instantiate_func({"foo": {"_target_": "lerna.tests.instantiate.module_function", "_args_": 42}})
    assert exc_info.value.__cause__ is None


def test_invalid_exception_notes_do_not_replace_target_error() -> None:
    error = ValueError("original failure")
    error.__notes__ = "invalid notes"

    def fail() -> None:
        raise error

    with raises(ValueError, match="original failure") as exc_info:
        _instantiate2._call_target(fail, False, (), {}, "nested", UNSAFE_DISABLE_EXECUTION_CHECKS)
    assert exc_info.value is error


@mark.skipif(sys.version_info < (3, 11), reason="Exception notes require Python 3.11")
def test_interrupting_exception_notes_do_not_replace_target_error() -> None:
    class InterruptingNotesError(Exception):
        def __getattribute__(self, name: str) -> Any:
            if name == "__notes__":
                raise KeyboardInterrupt("notes unavailable")
            return super().__getattribute__(name)

    error = InterruptingNotesError("original failure")

    def fail() -> None:
        raise error

    caught = None
    try:
        _instantiate2._call_target(fail, False, (), {}, "nested", UNSAFE_DISABLE_EXECUTION_CHECKS)
    except BaseException as exc:  # noqa: BLE001
        caught = exc
    assert caught is error


def test_toplevel_list_partial_not_allowed(instantiate_func: Any) -> None:
    config = [{"_target_": "lerna.tests.instantiate.ClassA", "a": 10, "b": 20, "c": 30}]
    with raises(
        InstantiationException,
        match=re.escape("The _partial_ keyword is not compatible with top-level list instantiation"),
    ):
        instantiate_func(config, _partial_=True)


@mark.parametrize("is_partial", [True, False])
def test_pass_extra_variables(instantiate_func: Any, is_partial: bool) -> None:
    cfg = OmegaConf.create(
        {
            "_target_": "lerna.tests.instantiate.AClass",
            "a": 10,
            "b": 20,
            "_partial_": is_partial,
        }
    )
    if is_partial:
        assert partial_equal(instantiate_func(cfg, c=30), partial(AClass, a=10, b=20, c=30))
    else:
        assert instantiate_func(cfg, c=30) == AClass(a=10, b=20, c=30)


@mark.parametrize(
    "target, expected",
    [
        param(module_function2, lambda x: x == "fn return", id="fn"),
        param(OuterClass, lambda x: isinstance(x, OuterClass), id="OuterClass"),
        param(
            OuterClass.method,
            lambda x: x == "OuterClass.method return",
            id="classmethod",
        ),
        param(OuterClass.Nested, lambda x: isinstance(x, OuterClass.Nested), id="nested"),
        param(
            OuterClass.Nested.method,
            lambda x: x == "OuterClass.Nested.method return",
            id="nested_method",
        ),
    ],
)
def test_instantiate_with_callable_target_keyword(instantiate_func: Any, target: Callable[[], None], expected: Callable[[Any], bool]) -> None:
    ret = instantiate_func({}, _target_=target)
    assert expected(ret)


@mark.parametrize(
    "src, passthrough, expected",
    [
        # direct
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 21,
                },
                "right": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 22,
                },
            },
            {},
            Tree(value=1, left=Tree(value=21), right=Tree(value=22)),
            id="recursive:direct:dict",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.Tree"},
            {"value": 1},
            Tree(value=1),
            id="recursive:direct:dict:passthrough",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.Tree"},
            {"value": 1, "left": {"_target_": "lerna.tests.instantiate.Tree", "value": 2}},
            Tree(value=1, left=Tree(2)),
            id="recursive:direct:dict:passthrough",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.Tree"},
            {
                "value": 1,
                "left": {"_target_": "lerna.tests.instantiate.Tree", "value": 2},
                "right": {"_target_": "lerna.tests.instantiate.Tree", "value": 3},
            },
            Tree(value=1, left=Tree(2), right=Tree(3)),
            id="recursive:direct:dict:passthrough",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.Tree"},
            {"value": IllegalType()},
            Tree(value=IllegalType()),
            id="recursive:direct:dict:passthrough:incompatible_value",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.Tree"},
            {
                "value": 1,
                "left": {"_target_": "lerna.tests.instantiate.Tree", "value": IllegalType()},
            },
            Tree(value=1, left=Tree(value=IllegalType())),
            id="recursive:direct:dict:passthrough:incompatible_value",
        ),
        param(
            TreeConf(
                value=1,
                left=TreeConf(value=21),
                right=TreeConf(value=22),
            ),
            {},
            Tree(value=1, left=Tree(value=21), right=Tree(value=22)),
            id="recursive:direct:dataclass",
        ),
        param(
            TreeConf(
                value=1,
                left=TreeConf(value=21),
            ),
            {"right": {"value": 22}},
            Tree(value=1, left=Tree(value=21), right=Tree(value=22)),
            id="recursive:direct:dataclass:passthrough",
        ),
        param(
            TreeConf(
                value=1,
                left=TreeConf(value=21),
            ),
            {"right": TreeConf(value=22)},
            Tree(value=1, left=Tree(value=21), right=TreeConf(value=22)),
            id="recursive:direct:dataclass:passthrough",
        ),
        param(
            TreeConf(
                value=1,
                left=TreeConf(value=21),
            ),
            {
                "right": TreeConf(value=IllegalType()),
            },
            Tree(value=1, left=Tree(value=21), right=TreeConf(value=IllegalType())),
            id="recursive:direct:dataclass:passthrough",
        ),
        # list
        # note that passthrough to a list element is not currently supported
        param(
            ComposeConf(
                transforms=[
                    CenterCropConf(size=10),
                    RotationConf(degrees=45),
                ]
            ),
            {},
            Compose(
                transforms=[
                    CenterCrop(size=10),
                    Rotation(degrees=45),
                ]
            ),
            id="recursive:list:dataclass",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Compose",
                "transforms": [
                    {"_target_": "lerna.tests.instantiate.CenterCrop", "size": 10},
                    {"_target_": "lerna.tests.instantiate.Rotation", "degrees": 45},
                ],
            },
            {},
            Compose(
                transforms=[
                    CenterCrop(size=10),
                    Rotation(degrees=45),
                ]
            ),
            id="recursive:list:dict",
        ),
        # map
        param(
            MappingConf(
                dictionary={
                    "a": MappingConf(),
                    "b": MappingConf(),
                }
            ),
            {},
            Mapping(
                dictionary={
                    "a": Mapping(),
                    "b": Mapping(),
                }
            ),
            id="recursive:map:dataclass",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Mapping",
                "dictionary": {
                    "a": {"_target_": "lerna.tests.instantiate.Mapping"},
                    "b": {"_target_": "lerna.tests.instantiate.Mapping"},
                },
            },
            {},
            Mapping(
                dictionary={
                    "a": Mapping(),
                    "b": Mapping(),
                }
            ),
            id="recursive:map:dict",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Mapping",
                "dictionary": {
                    "a": {"_target_": "lerna.tests.instantiate.Mapping"},
                },
            },
            {
                "dictionary": {
                    "b": {"_target_": "lerna.tests.instantiate.Mapping"},
                },
            },
            Mapping(
                dictionary={
                    "b": Mapping(),
                }
            ),
            id="recursive:map:dict:passthrough",
        ),
    ],
)
def test_recursive_instantiation(
    instantiate_func: Any,
    config: Any,
    passthrough: dict[str, Any],
    expected: Any,
) -> None:
    obj = instantiate_func(config, **passthrough)
    assert obj == expected


@mark.parametrize(
    "src, passthrough, expected",
    [
        # direct
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "_partial_": True,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 21,
                },
                "right": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 22,
                },
            },
            {},
            partial(Tree, left=Tree(value=21), right=Tree(value=22)),
        ),
        param(
            {"_target_": "lerna.tests.instantiate.Tree", "_partial_": True},
            {"value": 1},
            partial(Tree, value=1),
        ),
        param(
            {"_target_": "lerna.tests.instantiate.Tree"},
            {
                "value": 1,
                "left": {"_target_": "lerna.tests.instantiate.Tree", "_partial_": True},
            },
            Tree(value=1, left=partial(Tree)),
        ),
        param(
            {"_target_": "lerna.tests.instantiate.Tree"},
            {
                "value": 1,
                "left": {"_target_": "lerna.tests.instantiate.Tree", "_partial_": True},
                "right": {"_target_": "lerna.tests.instantiate.Tree", "value": 3},
            },
            Tree(value=1, left=partial(Tree), right=Tree(3)),
        ),
        param(
            TreeConf(
                value=1,
                left=TreeConf(value=21, _partial_=True),
                right=TreeConf(value=22),
            ),
            {},
            Tree(
                value=1,
                left=partial(Tree, value=21, left=None, right=None),
                right=Tree(value=22),
            ),
        ),
        param(
            TreeConf(
                _partial_=True,
                value=1,
                left=TreeConf(value=21, _partial_=True),
                right=TreeConf(value=22, _partial_=True),
            ),
            {},
            partial(
                Tree,
                value=1,
                left=partial(Tree, value=21, left=None, right=None),
                right=partial(Tree, value=22, left=None, right=None),
            ),
        ),
        param(
            TreeConf(
                _partial_=True,
                value=1,
                left=TreeConf(
                    value=21,
                ),
                right=TreeConf(value=22, left=TreeConf(_partial_=True, value=42)),
            ),
            {},
            partial(
                Tree,
                value=1,
                left=Tree(value=21),
                right=Tree(value=22, left=partial(Tree, value=42, left=None, right=None)),
            ),
        ),
        # list
        # note that passthrough to a list element is not currently supported
        param(
            ComposeConf(
                _partial_=True,
                transforms=[
                    CenterCropConf(size=10),
                    RotationConf(degrees=45),
                ],
            ),
            {},
            partial(
                Compose,
                transforms=[
                    CenterCrop(size=10),
                    Rotation(degrees=45),
                ],
            ),
        ),
        param(
            ComposeConf(
                transforms=[
                    CenterCropConf(_partial_=True, size=10),
                    RotationConf(degrees=45),
                ],
            ),
            {},
            Compose(
                transforms=[
                    partial(CenterCrop, size=10),  # type: ignore
                    Rotation(degrees=45),
                ],
            ),
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Compose",
                "transforms": [
                    {"_target_": "lerna.tests.instantiate.CenterCrop", "_partial_": True},
                    {"_target_": "lerna.tests.instantiate.Rotation", "degrees": 45},
                ],
            },
            {},
            Compose(
                transforms=[
                    partial(CenterCrop),  # type: ignore
                    Rotation(degrees=45),
                ]
            ),
            id="recursive:list:dict",
        ),
        # map
        param(
            MappingConf(
                dictionary={
                    "a": MappingConf(_partial_=True),
                    "b": MappingConf(),
                }
            ),
            {},
            Mapping(
                dictionary={
                    "a": partial(Mapping, dictionary=None),  # type: ignore
                    "b": Mapping(),
                }
            ),
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Mapping",
                "_partial_": True,
                "dictionary": {
                    "a": {"_target_": "lerna.tests.instantiate.Mapping", "_partial_": True},
                },
            },
            {
                "dictionary": {
                    "b": {"_target_": "lerna.tests.instantiate.Mapping", "_partial_": True},
                },
            },
            partial(
                Mapping,
                dictionary={
                    "b": partial(Mapping),
                },
            ),
        ),
    ],
)
def test_partial_instantiate(
    instantiate_func: Any,
    config: Any,
    passthrough: dict[str, Any],
    expected: Any,
) -> None:
    obj = instantiate_func(config, **passthrough)
    assert obj == expected or partial_equal(obj, expected)


@mark.parametrize(
    ("src", "passthrough", "expected"),
    [
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 21,
                },
            },
            {},
            Tree(value=1, left=Tree(value=21)),
            id="default",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "_recursive_": True,
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 21,
                },
            },
            {"_recursive_": True},
            Tree(value=1, left=Tree(value=21)),
            id="cfg:true,override:true",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "_recursive_": True,
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 21,
                },
            },
            {"_recursive_": False},
            Tree(value=1, left={"_target_": "lerna.tests.instantiate.Tree", "value": 21}),
            id="cfg:true,override:false",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "_recursive_": False,
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 21,
                },
            },
            {"_recursive_": True},
            Tree(value=1, left=Tree(value=21)),
            id="cfg:false,override:true",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "_recursive_": False,
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 21,
                },
            },
            {"_recursive_": False},
            Tree(value=1, left={"_target_": "lerna.tests.instantiate.Tree", "value": 21}),
            id="cfg:false,override:false",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 2,
                    "left": {
                        "_target_": "lerna.tests.instantiate.Tree",
                        "value": 3,
                    },
                },
            },
            {},
            Tree(value=1, left=Tree(value=2, left=Tree(value=3))),
            id="3_levels:default",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "_recursive_": False,
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 2,
                    "left": {
                        "_target_": "lerna.tests.instantiate.Tree",
                        "value": 3,
                    },
                },
            },
            {},
            Tree(
                value=1,
                left={
                    "_target_": "lerna.tests.instantiate.Tree",
                    "value": 2,
                    "left": {"_target_": "lerna.tests.instantiate.Tree", "value": 3},
                },
            ),
            id="3_levels:cfg1=false",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.Tree",
                "value": 1,
                "left": {
                    "_target_": "lerna.tests.instantiate.Tree",
                    "_recursive_": False,
                    "value": 2,
                    "left": {
                        "_target_": "lerna.tests.instantiate.Tree",
                        "value": 3,
                    },
                },
            },
            {},
            Tree(
                value=1,
                left=Tree(value=2, left={"_target_": "lerna.tests.instantiate.Tree", "value": 3}),
            ),
            id="3_levels:cfg2=false",
        ),
    ],
)
def test_recursive_override(
    instantiate_func: Any,
    config: Any,
    passthrough: Any,
    expected: Any,
) -> None:
    obj = instantiate_func(config, **passthrough)
    assert obj == expected


@mark.parametrize(
    ("src", "passthrough", "expected"),
    [
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "a": 10,
                "b": 20,
                "c": 30,
                "d": 40,
            },
            {"_target_": "lerna.tests.instantiate.BClass"},
            BClass(10, 20, 30, 40),
            id="str:override_same_args",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "a": 10,
                "b": 20,
                "c": 30,
                "d": 40,
            },
            {"_target_": BClass},
            BClass(10, 20, 30, 40),
            id="type:override_same_args",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass", "a": 10, "b": 20},
            {"_target_": "lerna.tests.instantiate.BClass"},
            BClass(10, 20, "c", "d"),
            id="str:override_other_args",
        ),
        param(
            {"_target_": "lerna.tests.instantiate.AClass", "a": 10, "b": 20},
            {"_target_": BClass},
            BClass(10, 20, "c", "d"),
            id="type:override_other_args",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "a": 10,
                "b": 20,
                "c": {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "a": "aa",
                    "b": "bb",
                    "c": "cc",
                },
            },
            {
                "_target_": "lerna.tests.instantiate.BClass",
                "c": {
                    "_target_": "lerna.tests.instantiate.BClass",
                },
            },
            BClass(10, 20, BClass(a="aa", b="bb", c="cc"), "d"),
            id="str:recursive_override",
        ),
        param(
            {
                "_target_": "lerna.tests.instantiate.AClass",
                "a": 10,
                "b": 20,
                "c": {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "a": "aa",
                    "b": "bb",
                    "c": "cc",
                },
            },
            {"_target_": BClass, "c": {"_target_": BClass}},
            BClass(10, 20, BClass(a="aa", b="bb", c="cc"), "d"),
            id="type:recursive_override",
        ),
    ],
)
def test_override_target(instantiate_func: Any, config: Any, passthrough: Any, expected: Any) -> None:
    obj = instantiate_func(config, **passthrough)
    assert obj == expected


@mark.parametrize(
    "config, passthrough, expected",
    [
        param(
            {"_target_": AnotherClass, "x": 10},
            {},
            AnotherClass(10),
            id="class_in_config_dict",
        ),
    ],
)
def test_instantiate_from_class_in_dict(instantiate_func: Any, config: Any, passthrough: Any, expected: Any) -> None:
    config_copy = copy.deepcopy(config)
    assert instantiate_func(config, **passthrough) == expected
    assert config == config_copy


@mark.parametrize(
    "config, passthrough, err_msg",
    [
        param(
            OmegaConf.create({"_target_": AClass}),
            {},
            re.escape("Expected a callable target, got" + " '{'a': '???', 'b': '???', 'c': '???', 'd': 'default_value'}' of type 'DictConfig'"),
            id="instantiate-from-dataclass-in-dict-fails",
        ),
        param(
            OmegaConf.create({"foo": {"_target_": AClass}}),
            {},
            re.escape(
                "Expected a callable target, got"
                + " '{'a': '???', 'b': '???', 'c': '???', 'd': 'default_value'}' of type 'DictConfig'"
                + "\nfull_key: foo"
            ),
            id="instantiate-from-dataclass-in-dict-fails-nested",
        ),
    ],
)
def test_instantiate_from_dataclass_in_dict_fails(instantiate_func: Any, config: Any, passthrough: Any, err_msg: str) -> None:
    with raises(
        InstantiationException,
        match=err_msg,
    ):
        instantiate_func(config, **passthrough)


def test_cannot_locate_target(instantiate_func: Any) -> None:
    cfg = OmegaConf.create({"foo": {"_target_": "not_found"}})
    with raises(
        InstantiationException,
        match=re.escape(
            dedent(
                """\
                Error locating target 'not_found'
                full_key: foo"""
            )
        ),
    ) as exc_info:
        instantiate_func(cfg)
    err = exc_info.value
    assert hasattr(err, "__cause__")
    chained = err.__cause__
    assert isinstance(chained, ImportError)
    assert_multiline_regex_search(
        dedent(
            """\
            Error loading 'not_found':
            ModuleNotFoundError\\("No module named 'not_found'",?\\)
            Are you sure that module 'not_found' is installed\\?"""
        ),
        chained.args[0],
    )


def test_lookup_does_not_wrap_unexpected_error(monkeypatch: MonkeyPatch) -> None:
    def fail_lookup(path: str) -> Any:
        raise RuntimeError("import-time failure")

    monkeypatch.setattr(_instantiate2, "_locate", fail_lookup)
    with raises(RuntimeError, match="import-time failure") as exc_info:
        _resolve_target("some.module", "nested", UNSAFE_DISABLE_EXECUTION_CHECKS)
    assert exc_info.value.__cause__ is None


@mark.parametrize("target", ["os.remove", "shutil.rmtree", "_sitebuiltins.Quitter"])
def test_blacklisted_target_fails(instantiate_func: Any, target: str) -> None:
    cfg = OmegaConf.create({"foo": {"_target_": target}})
    with raises(InstantiationException, match=rf"Target '{re.escape(target)}'.*blacklisted") as exc_info:
        instantiate_func(cfg)
    err = exc_info.value
    assert hasattr(err, "__cause__")
    chained = err.__cause__
    assert chained is None


def test_asyncio_requires_execution_whitelist(instantiate_func: Any) -> None:
    cfg = {"_target_": "asyncio.Queue"}
    with raises(InstantiationException, match="blacklisted"):
        instantiate_func(cfg)
    assert isinstance(instantiate_func(cfg, _execution_whitelist_="asyncio.Queue"), asyncio.Queue)


def _bytes(value: str) -> dict[str, Any]:
    return {"_target_": "builtins.bytes", "_args_": [value, "utf-8"]}


@mark.parametrize(
    "cfg",
    [
        param(
            {
                "_target_": "webbrowser.GenericBrowser.open",
                "_args_": [{"_target_": "webbrowser.GenericBrowser", "name": ["true"]}, "about:blank"],
            },
            id="webbrowser",
        ),
        param({"_target_": "setuptools._distutils.spawn.spawn", "_args_": [["true"]]}, id="setuptools-distutils-spawn"),
        param({"_target_": "distutils.spawn.spawn", "_args_": [["true"]]}, id="distutils-spawn"),
        param({"_target_": "uuid._get_command_stdout", "_args_": ["true"]}, id="uuid-command"),
        param(
            {"_target_": "multiprocessing.util.spawnv_passfds", "_args_": [_bytes("/usr/bin/true"), [_bytes("true")], []]},
            id="multiprocessing-spawnv",
        ),
        param(
            {"_target_": "asyncio.run", "_args_": [{"_target_": "asyncio.create_subprocess_shell", "_args_": ["true"]}]},
            id="asyncio-subprocess",
        ),
        param({"_target_": "runpy._run_code", "_convert_": "all", "_args_": ["pass", {}]}, id="runpy-run-code"),
        param({"_target_": "importlib.__import__", "_args_": ["this"]}, id="importlib-import"),
        param({"_target_": "site.addpackage", "_args_": [".", "missing.pth", None]}, id="site-pth"),
    ],
)
def test_process_and_import_launchers_are_blacklisted(instantiate_func: Any, cfg: dict[str, Any]) -> None:
    with raises(InstantiationException, match="blacklisted"):
        instantiate_func(OmegaConf.create(cfg))


def test_execution_whitelist_can_explicitly_allow_blacklisted_targets(instantiate_func: Any) -> None:
    cfg = {"_target_": "_sitebuiltins.Quitter", "_args_": ["probe", None]}
    result = instantiate_func(cfg, _execution_whitelist_="_sitebuiltins.Quitter")
    assert type(result).__module__ == "_sitebuiltins"
    assert type(result).__qualname__ == "Quitter"


operator_attrgetter = operator.attrgetter
operator_methodcaller = operator.methodcaller


class ItemOperationProbe:
    item_accessed = False
    item_deleted = False
    item_set = False
    membership_checked = False

    def __getitem__(self, key: str) -> int:
        type(self).item_accessed = True
        return 10

    def __setitem__(self, key: str, value: int) -> None:
        type(self).item_set = True

    def __delitem__(self, key: str) -> None:
        type(self).item_deleted = True

    def __contains__(self, item: object) -> bool:
        type(self).membership_checked = True
        return False


def config_with_objects(value: Any) -> Any:
    return OmegaConf.structured(value, flags={"allow_objects": True})


class CallableClass:
    def __call__(self) -> str:
        return "callable class"


def test_direct_functools_partial_target_warns_in_legacy_mode() -> None:
    cfg = {"_target_": "functools.partial", "_args_": [pow], "exp": 2}

    with warns(UserWarning) as records:
        factory = _instantiate2.instantiate(config_with_objects(cfg))

    assert factory(3) == 9
    assert any(
        "Using '_target_: functools.partial' is deprecated" in str(record.message) and "use '_partial_: true' instead" in str(record.message)
        for record in records
    )


def test_direct_partial_warns_with_unsafe_disable_execution_checks() -> None:
    cfg = {"_target_": "functools.partial", "_args_": [pow], "exp": 2}

    with warns(UserWarning, match=r"Using '_target_: functools\.partial'"):
        factory = _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=UNSAFE_DISABLE_EXECUTION_CHECKS,
        )

    assert factory(3) == 9


def test_execution_whitelist_applies_to_callable_targets() -> None:
    cfg = {"_target_": AClass, "a": 10, "b": 20, "c": 30}
    with warns(UserWarning, match="_execution_whitelist_"):
        assert _instantiate2.instantiate(cfg) == AClass(a=10, b=20, c=30)

    assert _instantiate2.instantiate(cfg, _execution_whitelist_="lerna.tests.instantiate.AClass") == AClass(a=10, b=20, c=30)

    cfg = OmegaConf.create(
        {"_target_": module_function, "x": 10},
        flags={"allow_objects": True},
    )
    with warns(UserWarning, match="_execution_whitelist_"):
        assert _instantiate2.instantiate(cfg) == 10

    with raises(
        InstantiationException,
        match=("Target 'lerna.tests.instantiate.module_function' is not in the Hydra execution whitelist"),
    ):
        _instantiate2.instantiate(cfg, _execution_whitelist_=[])

    assert _instantiate2.instantiate(cfg, _execution_whitelist_="lerna.tests.instantiate.module_function") == 10

    cfg = OmegaConf.create(
        {"_target_": eval, "_args_": ["1+2"]},
        flags={"allow_objects": True},
    )
    with raises(
        InstantiationException,
        match="Target 'builtins.eval' is blacklisted",
    ):
        _instantiate2.instantiate(cfg)

    target = CallableClass()
    cfg = OmegaConf.create(
        {"_target_": target},
        flags={"allow_objects": True},
    )
    assert _instantiate2.instantiate(cfg, _execution_whitelist_=f"{__name__}.CallableClass") == "callable class"

    cfg = {"_target_": target}
    assert (
        _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=f"{__name__}.CallableClass",
        )
        == "callable class"
    )


def test_non_recursive_explicit_object_config_preserves_callable_target(
    instantiate_func: Any,
) -> None:
    target = CallableClass()

    result = instantiate_func(
        config_with_objects(
            {
                "_target_": "lerna.tests.instantiate.ArgsClass",
                "_recursive_": False,
                "payload": {"_target_": target},
            }
        )
    )

    payload = result.kwargs["payload"]
    assert OmegaConf.is_dict(payload)
    assert payload["_target_"] is target


def test_callable_target_does_not_alias_literal_target_string(
    instantiate_func: Any,
) -> None:
    target = CallableClass()
    cfg = {
        "_target_": "lerna.tests.instantiate.ArgsClass",
        "callable": {"_target_": target},
        "literal": {"_target_": "__hydra_callable_target_0__"},
    }

    with raises(
        InstantiationException,
        match="Error locating target '__hydra_callable_target_0__'",
    ):
        instantiate_func(config_with_objects(cfg))


def test_config_cannot_return_frame_locals() -> None:
    generator = (secret for secret in ["HYDRA_FRAME_SECRET"])
    next(generator)
    frame = cast(Any, generator).gi_frame
    assert frame is not None

    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)
        with raises(InstantiationException, match="implementation metadata"):
            _instantiate2.instantiate(
                config_with_objects(
                    {
                        "_target_": "builtins.getattr",
                        "_args_": [frame, "f_locals"],
                    }
                )
            )

    generator.close()


def test_builtin_setattr_and_delattr_allow_application_objects() -> None:
    receiver = types.SimpleNamespace(marker="safe")

    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)
        _instantiate2.instantiate(
            config_with_objects(
                {
                    "_target_": "builtins.setattr",
                    "_convert_": "all",
                    "_args_": [receiver, "marker", "changed"],
                }
            )
        )
        assert receiver.marker == "changed"

        _instantiate2.instantiate(
            config_with_objects(
                {
                    "_target_": "builtins.delattr",
                    "_convert_": "all",
                    "_args_": [receiver, "marker"],
                }
            )
        )
        assert not hasattr(receiver, "marker")


@mark.parametrize(
    "execution_whitelist",
    [
        "*",
        "*.*",
        "tests.*.AClass",
        "os.*",
        "collections.abc.*",
        "_operator.*",
        "functools.*",
        "lerna.*",
        "hydra.*",
        "hydra.utils.*",
        "lerna.utils.*",
    ],
)
def test_execution_whitelist_rejects_broad_wildcards(instantiate_func: Any, execution_whitelist: str) -> None:
    cfg = {"_target_": "lerna.tests.instantiate.AClass", "a": 10}
    with raises(
        InstantiationException,
        match="Invalid _execution_whitelist_ entry",
    ):
        instantiate_func(cfg, _execution_whitelist_=execution_whitelist)


@mark.parametrize(("target", "expected"), [("builtins.eval", 42), ("builtins.exec", None)])
def test_explicit_execution_authorization_accepts_expression_argument(target: str, expected: Any) -> None:
    assert (
        _instantiate2.instantiate(
            {"_target_": target, "_args_": ["40 + 2"]},
            _execution_whitelist_=target,
        )
        == expected
    )


@mark.parametrize("name", ["putenv", "unsetenv"])
def test_process_environment_functions_require_authorization(name: str) -> None:
    for target in (f"os.{name}", f"{getattr(os, name).__module__}.{name}"):
        with raises(InstantiationException, match="blacklisted"):
            _resolve_target(target, "", None)
        assert callable(_resolve_target(target, "", (target,)))


@mark.parametrize(
    ("method_name", "args"),
    [
        ("__delitem__", ["EXISTING"]),
        ("__ior__", [{"NEW": "value"}]),
        ("__setitem__", ["NEW", "value"]),
        ("clear", []),
        ("pop", ["EXISTING"]),
        ("popitem", []),
        ("setdefault", ["NEW", "value"]),
        ("update", [{"NEW": "value"}]),
    ],
)
def test_os_environ_mutation_is_blocked_in_legacy_mode(monkeypatch: MonkeyPatch, method_name: str, args: list[Any]) -> None:
    data = {b"EXISTING": b"value"}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    monkeypatch.setattr(os, "unsetenv", lambda _key: None)
    target = f"{__name__}.environment_probe.{method_name}"

    with raises(InstantiationException, match="cannot modify the process environment"):
        _instantiate2.instantiate(
            {"_target_": target, "_args_": args},
            _execution_whitelist_=None,
        )

    assert data == {b"EXISTING": b"value"}


def test_os_environ_call_wrapper_mutation_is_blocked_in_legacy_mode(
    monkeypatch: MonkeyPatch,
) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    target = f"{__name__}.environment_probe.__setitem__.__call__"

    with raises(InstantiationException, match="cannot modify the process environment"):
        _instantiate2.instantiate(
            {"_target_": target, "_args_": ["NEW", "tampered"]},
            _execution_whitelist_=None,
        )

    assert data == {}


@mark.parametrize("as_partial", [False, True])
def test_os_environ_keyword_receiver_mutation_is_blocked_in_legacy_mode(monkeypatch: MonkeyPatch, as_partial: bool) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    target = "os._Environ.__setitem__"
    probe_path = f"{__name__}.environment_probe"
    config = {
        "_target_": target,
        "_partial_": as_partial,
        "self": {"_target_": "lerna.utils.get_object", "path": probe_path},
        "key": "NEW",
        "value": "tampered",
    }

    with raises(InstantiationException, match="cannot modify the process environment"):
        _instantiate2.instantiate(
            config,
            _execution_whitelist_=None,
        )

    assert data == {}


@mark.parametrize(
    ("target", "args"),
    [
        (os.environ.__init__, ({}, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)),
        (os.environ.__setattr__, ("_data", cast(Any, os.environ)._data)),
        (cast(Any, os.environ)._data.update, ({b"NEW": b"value"},)),
        (setattr, (os.environ, "encodekey", str)),
    ],
)
def test_os_environ_indirect_mutation_is_blocked_in_legacy_mode(target: Callable[..., Any], args: tuple[Any, ...]) -> None:
    with raises(InstantiationException, match="cannot modify the process environment"):
        execution_policy._authorize_target_invocation(target, args, {}, "", None)


@mark.parametrize(
    "target",
    [
        "builtins.filter",
        "itertools.dropwhile",
        "itertools.filterfalse",
        "itertools.takewhile",
    ],
)
def test_lazy_callback_targets_require_authorization(target: str) -> None:
    assert target in execution_policy.CALLBACK_DISPATCH_TARGETS
    assert callable(_resolve_target(target, "", (target,)))
    with raises(InstantiationException, match="blacklisted"):
        _resolve_target(target, "", None)


def test_two_argument_iter_can_be_explicitly_authorized() -> None:
    calls: list[str] = []

    def callback() -> int:
        calls.append("called")
        return 1

    cfg = {"_target_": "builtins.iter", "_args_": [callback, 2]}
    with raises(InstantiationException, match="two-argument callback form"):
        _instantiate2.instantiate(config_with_objects(cfg))
    result = _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_="builtins.iter")
    assert calls == []
    assert next(result) == 1
    assert calls == ["called"]


def test_partial_call_target_reauthorizes_effective_callable() -> None:
    calls: list[str] = []

    def callback() -> None:
        calls.append("called")

    cfg = {
        "_target_": "functools.partial.__call__",
        "_args_": [partial(callback)],
    }
    with raises(
        InstantiationException,
        match="callback.*not in the Hydra execution whitelist",
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_="functools.partial.__call__")

    assert calls == []
    callback_target = execution_policy._get_resolved_target_name_for_check(callback)
    _instantiate2.instantiate(
        config_with_objects(cfg),
        _execution_whitelist_=["functools.partial.__call__", callback_target],
    )
    assert calls == ["called"]


def test_property_get_target_cannot_be_whitelisted() -> None:
    calls: list[str] = []

    class Receiver:
        pass

    def getter(_: Receiver) -> int:
        calls.append("called")
        return 42

    cfg = {
        "_target_": "builtins.property.__get__",
        "_args_": [property(getter), Receiver(), Receiver],
    }
    with raises(
        InstantiationException,
        match=r"Target 'builtins\.property\.__get__'.*cannot be authorized",
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_="builtins.property.__get__")

    assert calls == []


@mark.parametrize(
    ("target", "canonical_target"),
    [
        ("abc.abstractmethod", "abc.abstractmethod"),
        ("abc.abstractclassmethod", "builtins.classmethod"),
        ("abc.abstractclassmethod.__init__", "builtins.classmethod"),
        ("abc.abstractproperty", "builtins.property"),
        ("abc.abstractproperty.__init__", "builtins.property"),
        ("abc.abstractstaticmethod", "builtins.staticmethod"),
        ("abc.abstractstaticmethod.__init__", "builtins.staticmethod"),
        ("builtins.property", "builtins.property"),
        ("builtins.property.__init__", "builtins.property"),
        ("builtins.property.__new__", "builtins.property"),
        ("builtins.property.deleter", "builtins.property"),
        ("builtins.property.getter", "builtins.property"),
        ("builtins.property.setter", "builtins.property"),
        ("enum.DynamicClassAttribute", "builtins.property"),
        ("enum.DynamicClassAttribute.__get__", "builtins.property"),
        ("enum.property", "builtins.property"),
        ("enum.property.__get__", "builtins.property"),
        ("functools.cached_property", "functools.cached_property"),
        ("functools.cached_property.__get__", "functools.cached_property"),
        ("functools.cached_property.__init__", "functools.cached_property"),
        ("types.DynamicClassAttribute", "builtins.property"),
        ("types.DynamicClassAttribute.__get__", "builtins.property"),
        ("types.DynamicClassAttribute.getter", "builtins.property"),
    ],
)
def test_descriptor_callback_wrappers_follow_state_access_policy(target: str, canonical_target: str) -> None:
    if sys.version_info < (3, 11) and target.startswith("enum.property"):
        skip("enum.property requires Python 3.11")

    if canonical_target == "abc.abstractmethod":
        with raises(InstantiationException, match="cannot be authorized"):
            _resolve_target(target, "", (target,))
    else:
        assert callable(_resolve_target(target, "", (target, canonical_target)))


@mark.parametrize(
    ("target", "canonical_target"),
    [
        ("builtins.map.__new__", "builtins.map"),
        ("builtins.map.__call__", "builtins.map"),
        ("builtins.classmethod.__new__", "builtins.classmethod"),
        ("builtins.classmethod.__get__", "builtins.classmethod"),
        ("builtins.staticmethod.__new__", "builtins.staticmethod"),
        ("builtins.type.__new__.__call__", "builtins.type.__new__"),
        (
            "concurrent.futures.Executor.map",
            "concurrent.futures._base.Executor.map",
        ),
        (
            "concurrent.futures.ThreadPoolExecutor.submit",
            "concurrent.futures.thread.ThreadPoolExecutor.submit",
        ),
        (
            "concurrent.futures.ProcessPoolExecutor.submit",
            "concurrent.futures.process.ProcessPoolExecutor.submit",
        ),
        (
            "contextlib._GeneratorContextManager.__call__",
            "contextlib.ContextDecorator.__call__",
        ),
        (
            "contextlib._AsyncGeneratorContextManager.__call__",
            "contextlib.AsyncContextDecorator.__call__",
        ),
        ("functools.reduce.__call__", "_functools.reduce"),
        ("functools.partialmethod.__call__", "functools.partialmethod"),
        (
            "functools.singledispatchmethod.__get__.__call__",
            "functools.singledispatchmethod.__get__",
        ),
        ("types.MethodType.__new__", "types.MethodType"),
        ("types.FunctionType.__new__", "types.FunctionType"),
        ("types.LambdaType", "types.FunctionType"),
        (
            "builtins.dict.get.__get__",
            "types.MethodDescriptorType.__get__",
        ),
        (
            "builtins.object.__getattribute__.__get__",
            "types.WrapperDescriptorType.__get__",
        ),
        (
            "types.GetSetDescriptorType.__get__",
            "builtins.getset_descriptor.__get__",
        ),
        (
            "types.MemberDescriptorType.__get__",
            "builtins.member_descriptor.__get__",
        ),
        (
            "multiprocessing.pool.ThreadPool.apply_async",
            "multiprocessing.pool.Pool.apply_async",
        ),
        (
            "multiprocessing.pool.ThreadPool.starmap_async",
            "multiprocessing.pool.Pool.starmap_async",
        ),
        ("itertools.accumulate.__new__", "itertools.accumulate"),
        ("itertools.groupby.__new__", "itertools.groupby"),
        ("itertools.starmap.__new__", "itertools.starmap"),
    ],
)
def test_callable_dispatch_aliases_follow_state_access_policy(target: str, canonical_target: str) -> None:
    if canonical_target in {
        "abc.abstractmethod",
        "builtins.getset_descriptor.__get__",
        "builtins.member_descriptor.__get__",
        "types.ClassMethodDescriptorType.__get__",
        "types.FunctionType.__get__",
        "types.MethodDescriptorType.__get__",
        "types.WrapperDescriptorType.__get__",
    }:
        with raises(InstantiationException, match="cannot be authorized"):
            _resolve_target(target, "", (target, canonical_target))
    else:
        assert callable(_resolve_target(target, "", (target, canonical_target)))


@mark.parametrize(
    "target",
    [
        "operator.call",
        "operator.contains",
        "operator.delitem",
        "operator.attrgetter",
        "operator.getitem",
        "operator.itemgetter",
        "operator.methodcaller",
        "operator.setitem",
        "_operator.call",
        "_operator.contains",
        "_operator.delitem",
        "_operator.attrgetter",
        "_operator.getitem",
        "_operator.itemgetter",
        "_operator.methodcaller",
        "_operator.setitem",
    ],
)
def test_execution_whitelist_operator_dispatch_preserves_state_restrictions(
    target: str,
) -> None:
    if sys.version_info < (3, 11) and target.endswith(".call"):
        skip("operator.call requires Python 3.11")

    if target in {
        "operator.attrgetter",
        "operator.getitem",
        "operator.itemgetter",
        "operator.methodcaller",
        "_operator.attrgetter",
        "_operator.getitem",
        "_operator.itemgetter",
        "_operator.methodcaller",
    }:
        with raises(InstantiationException, match="cannot be authorized"):
            _resolve_target(target, "", (target,))
    else:
        assert callable(_resolve_target(target, "", (target,)))


@mark.parametrize("target", ["operator.methodcaller.__new__", "operator.methodcaller.__new__.__call__", f"{__name__}.operator_methodcaller.__new__"])
def test_execution_whitelist_cannot_authorize_methodcaller_constructor(target: str) -> None:
    with raises(
        InstantiationException,
        match=r"Target 'operator\.methodcaller'.*cannot be authorized",
    ):
        _instantiate2.instantiate({"_target_": target}, _execution_whitelist_=target)


@mark.parametrize("target", ["operator.attrgetter.__new__", "operator.attrgetter.__new__.__call__", f"{__name__}.operator_attrgetter.__new__"])
def test_execution_whitelist_cannot_authorize_attrgetter_constructor(target: str) -> None:
    with raises(
        InstantiationException,
        match=r"Target 'operator\.attrgetter'.*cannot be authorized",
    ):
        _instantiate2.instantiate({"_target_": target}, _execution_whitelist_=target)


@mark.parametrize(
    ("target", "args", "marker"),
    [
        ("operator.getitem", ["payload"], "item_accessed"),
        ("_operator.getitem", ["payload"], "item_accessed"),
        ("operator.setitem", ["payload", 20], "item_set"),
        ("_operator.setitem", ["payload", 20], "item_set"),
        ("operator.delitem", ["payload"], "item_deleted"),
        ("_operator.delitem", ["payload"], "item_deleted"),
        ("operator.contains", ["payload"], "membership_checked"),
        ("_operator.contains", ["payload"], "membership_checked"),
    ],
)
def test_execution_whitelist_item_dispatch_preserves_state_restrictions(target: str, args: list[Any], marker: str) -> None:
    probe_target = f"{__name__}.ItemOperationProbe"
    setattr(ItemOperationProbe, marker, False)
    cfg = {"_target_": target, "_args_": [{"_target_": probe_target}, *args]}
    if target in {"operator.getitem", "_operator.getitem"}:
        with raises(InstantiationException, match="cannot be authorized"):
            _instantiate2.instantiate(cfg, _execution_whitelist_=[target, probe_target])
        assert not getattr(ItemOperationProbe, marker)
    else:
        _instantiate2.instantiate(cfg, _execution_whitelist_=[target, probe_target])
        assert getattr(ItemOperationProbe, marker)


def test_getattr_map_dispatch_chain_is_rejected() -> None:
    cfg = {
        "_target_": "builtins.list",
        "_args_": [
            {
                "_target_": "builtins.map",
                "_args_": [
                    {
                        "_target_": "builtins.getattr",
                        "_args_": [
                            {"_target_": "timeit.Timer", "stmt": "40 + 2"},
                            "timeit",
                        ],
                    },
                    [1],
                ],
            }
        ],
    }

    with raises(
        InstantiationException,
        match=r"Target 'builtins\.getattr'.*cannot be authorized",
    ):
        _instantiate2.instantiate(
            cfg,
            _execution_whitelist_=[
                "builtins.getattr",
                "builtins.list",
                "builtins.map",
                "timeit.Timer",
            ],
        )


def test_getattr_unwraps_partial_callable_result() -> None:
    cfg = {
        "_target_": "builtins.getattr",
        "_args_": [partial(eval), "__call__"],
    }

    with (
        warns(UserWarning, match="_execution_whitelist_"),
        raises(
            InstantiationException,
            match=r"Target 'builtins\.eval'.*blacklisted",
        ),
    ):
        _instantiate2.instantiate(config_with_objects(cfg))


@mark.parametrize("target", ["functools.partial", f"{__name__}.partial"])
def test_execution_whitelist_authorizes_functools_partial_and_effective_callable(target: str) -> None:
    cfg = {"_target_": target, "_args_": [pow], "exp": 2}

    with warns(UserWarning, match=r"Using '_target_: functools\.partial'"):
        factory = _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=[target, "builtins.pow"],
        )

    assert factory(3) == 9


def test_execution_whitelist_checks_functools_partial_effective_callable() -> None:
    cfg = {"_target_": "functools.partial", "_args_": [pow], "exp": 2}

    with (
        warns(UserWarning, match=r"Using '_target_: functools\.partial'"),
        raises(
            InstantiationException,
            match=r"Target 'builtins\.pow'.*not in the Hydra execution whitelist",
        ),
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_="functools.partial")


@mark.parametrize("target", ["functools.partial.__new__", f"{__name__}.partial.__new__"])
def test_execution_whitelist_authorizes_functools_partial_constructor(target: str) -> None:
    cfg = {"_target_": target, "_args_": [partial, pow], "exp": 2}

    with warns(UserWarning, match=r"Using '_target_: functools\.partial'"):
        factory = _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=[target, "builtins.pow"],
        )

    assert factory(3) == 9


@mark.parametrize("execution_whitelist", [None, ["functools.partial.__new__", "builtins.len"]])
def test_functools_partial_constructor_rejects_subclass_with_spoofed_func(
    execution_whitelist: Any,
) -> None:
    spoofed_partial = type(
        "SpoofedPartial",
        (partial,),
        {"func": property(lambda _: len)},
    )
    cfg = {
        "_target_": "functools.partial.__new__",
        "_args_": [spoofed_partial, eval],
    }

    with (
        warns(UserWarning),
        raises(InstantiationException, match="cannot return partial subclasses"),
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_=execution_whitelist)


def test_unsafe_disable_execution_checks_permits_partial_subclass() -> None:
    spoofed_partial = type(
        "SpoofedPartial",
        (partial,),
        {"func": property(lambda _: len)},
    )
    cfg = {
        "_target_": "functools.partial.__new__",
        "_args_": [spoofed_partial, eval],
    }

    with warns(UserWarning, match=r"Using '_target_: functools\.partial'"):
        factory = _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=UNSAFE_DISABLE_EXECUTION_CHECKS,
        )

    assert factory("1 + 2") == 3


def test_direct_functools_partial_applies_legacy_blacklist_to_callable() -> None:
    cfg = {"_target_": "functools.partial", "_args_": [eval]}

    with (
        warns(UserWarning),
        raises(
            InstantiationException,
            match=r"Target 'builtins\.eval'.*blacklisted",
        ),
    ):
        _instantiate2.instantiate(config_with_objects(cfg))


def test_unsafe_disable_checks_permit_blacklisted_partial_callable() -> None:
    cfg = {"_target_": "functools.partial", "_args_": [eval]}

    with warns(UserWarning, match=r"Using '_target_: functools\.partial'"):
        factory = _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=UNSAFE_DISABLE_EXECUTION_CHECKS,
        )

    assert factory("1 + 2") == 3


def test_callable_result_from_any_target_requires_authorization() -> None:
    cfg = {
        "_target_": "builtins.dict.get",
        "_args_": [{"eval": eval}, "eval"],
        "_convert_": "all",
    }

    with raises(
        InstantiationException,
        match=r"Target 'builtins\.eval'.*not in the Hydra execution whitelist",
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_="builtins.dict.get")


def test_callable_result_from_any_target_allows_authorized_callable() -> None:
    cfg = {
        "_target_": "builtins.dict.get",
        "_args_": [{"pow": pow}, "pow"],
        "_convert_": "all",
    }

    assert (
        _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=["builtins.dict.get", "builtins.pow"],
        )
        is pow
    )


def test_callable_result_producer_whitelist_does_not_authorize_result() -> None:
    cfg = {
        "_target_": "builtins.dict.get",
        "_args_": [{"remove": os.remove}, "remove"],
        "_convert_": "all",
    }

    with raises(
        InstantiationException,
        match=r"Target 'os\.remove'.*not in the Hydra execution whitelist",
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_="builtins.dict.get")


def test_callable_result_cannot_return_environment_mutator_in_legacy_mode() -> None:
    cfg = {
        "_target_": "builtins.getattr",
        "_args_": [
            {"_target_": "lerna.utils.get_object", "path": "os.environ"},
            "update",
        ],
    }

    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)
        with raises(InstantiationException, match="cannot modify the process environment"):
            _instantiate2.instantiate(cfg)


def test_native_partial_authorizes_callable_result_when_invoked() -> None:
    deferred = _instantiate2.instantiate(
        config_with_objects(
            {
                "_target_": "builtins.dict.get",
                "_partial_": True,
                "_args_": [{"pow": pow, "eval": eval}],
                "_convert_": "all",
            }
        ),
        _execution_whitelist_=["builtins.dict.get", "builtins.pow"],
    )

    assert isinstance(deferred, partial)
    assert deferred("pow") is pow
    with raises(
        InstantiationException,
        match=r"Target 'builtins\.eval'.*not in the Hydra execution whitelist",
    ):
        deferred("eval")


def test_direct_functools_partial_authorizes_result_when_invoked() -> None:
    cfg = {
        "_target_": "functools.partial",
        "_args_": [dict.get, {"pow": pow, "eval": eval}],
        "_convert_": "all",
    }
    with warns(UserWarning, match=r"Using '_target_: functools\.partial'"):
        factory = _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=[
                "functools.partial",
                "builtins.dict.get",
                "builtins.pow",
            ],
        )

    assert factory("pow") is pow
    with raises(
        InstantiationException,
        match=r"Target 'builtins\.eval'.*not in the Hydra execution whitelist",
    ):
        factory("eval")


def test_native_partial_mediates_partial_result_when_invoked() -> None:
    cfg = {
        "_target_": "functools.partial",
        "_partial_": True,
        "_args_": [dict.get, {"pow": pow, "eval": eval}],
        "_convert_": "all",
    }
    with warns(UserWarning, match=r"Using '_target_: functools\.partial'"):
        outer = _instantiate2.instantiate(
            config_with_objects(cfg),
            _execution_whitelist_=[
                "functools.partial",
                "builtins.dict.get",
                "builtins.pow",
            ],
        )

    inner = outer()
    assert isinstance(inner, partial)
    assert inner("pow") is pow
    with raises(
        InstantiationException,
        match=r"Target 'builtins\.eval'.*not in the Hydra execution whitelist",
    ):
        inner("eval")


def test_partial_discovery_target_reauthorizes_runtime_override() -> None:
    deferred = _instantiate2.instantiate(
        {
            "_target_": "lerna.utils.get_object",
            "_partial_": True,
            "path": "builtins.pow",
        },
        _execution_whitelist_=["lerna.utils.get_object", "builtins.pow"],
    )

    assert deferred() is pow
    with raises(
        InstantiationException,
        match=r"Target 'builtins\.eval'.*not in the Hydra execution whitelist",
    ):
        deferred(path="builtins.eval")


@mark.parametrize("target", ["builtins.type", "abc.ABCMeta"])
def test_dynamic_type_construction_is_not_allowed_in_legacy_mode(target: str) -> None:
    cfg = {
        "_target_": target,
        "_args_": ["Selector", [], {"__call__": dict.get}],
        "_convert_": "all",
    }

    with raises(
        InstantiationException,
        match="cannot be used for dynamic class construction",
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_=None)


def test_partial_type_reauthorizes_runtime_arguments() -> None:
    deferred = _instantiate2.instantiate(
        {"_target_": "builtins.type", "_partial_": True},
        _execution_whitelist_=["builtins.type", "builtins.int", f"{__name__}.Selector"],
    )
    assert deferred(10) is int
    assert deferred("Selector", (), {"__module__": __name__}).__name__ == "Selector"


def test_resolved_partial_target_cannot_bypass_dynamic_type_guard_in_legacy_mode() -> None:
    initialized_subclasses: list[type] = []

    class Base:
        def __init_subclass__(cls) -> None:
            initialized_subclasses.append(cls)

    target = partial(type, "Selector", (Base,), {})
    with raises(
        InstantiationException,
        match="cannot be used for dynamic class construction",
    ):
        _instantiate2.instantiate(
            config_with_objects({"_target_": target}),
            _execution_whitelist_=None,
        )

    assert initialized_subclasses == []


def test_resolved_partial_target_cannot_bypass_mock_parameter_guard_in_legacy_mode() -> None:
    target = partial(NonCallableMock, wraps={})
    with raises(
        InstantiationException,
        match="cannot configure callable attributes",
    ):
        _instantiate2.instantiate(
            config_with_objects({"_target_": target}),
            _execution_whitelist_=None,
        )


@mark.skipif(
    not hasattr(functools, "Placeholder"),
    reason="functools.Placeholder requires Python 3.14",
)
def test_resolved_partial_target_substitutes_placeholder_before_guard_in_legacy_mode() -> None:
    initialized_subclasses: list[type] = []

    class Base:
        def __init_subclass__(cls) -> None:
            initialized_subclasses.append(cls)

    placeholder = functools.Placeholder
    target = partial(type, placeholder, (Base,), {})
    with raises(
        InstantiationException,
        match="cannot be used for dynamic class construction",
    ):
        _instantiate2.instantiate(
            config_with_objects({"_target_": target, "_args_": ["Selector"]}),
            _execution_whitelist_=None,
        )

    assert initialized_subclasses == []


@mark.skipif(
    not hasattr(functools, "Placeholder"),
    reason="functools.Placeholder requires Python 3.14",
)
def test_resolved_partial_target_preserves_unfilled_placeholder_error() -> None:
    placeholder = functools.Placeholder
    target = partial(pow, placeholder, 2)

    with raises(TypeError, match="missing positional arguments in 'partial' call"):
        _instantiate2.instantiate(
            config_with_objects({"_target_": target}),
            _execution_whitelist_="builtins.pow",
        )


def test_metaclass_constructor_method_is_not_allowed_in_legacy_mode() -> None:
    with raises(
        InstantiationException,
        match="cannot be used for dynamic class construction",
    ):
        _instantiate2.instantiate(
            {"_target_": "abc.ABCMeta.__new__"},
            _execution_whitelist_=None,
        )


@mark.parametrize(
    "unsafe_kwargs",
    [
        {"child": dict.get},
        {"child.side_effect": dict.get},
        {"wraps": {}},
    ],
)
def test_non_callable_mock_cannot_configure_callable_children_in_legacy_mode(
    unsafe_kwargs: dict[str, Any],
) -> None:
    target = "unittest.mock.NonCallableMock"
    cfg = {"_target_": target, **unsafe_kwargs}
    with raises(
        InstantiationException,
        match="cannot configure callable attributes",
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_=None)


def test_non_callable_mock_rejects_positional_wraps_in_legacy_mode() -> None:
    target = "unittest.mock.NonCallableMock"
    cfg = {"_target_": target, "_args_": [None, {}]}
    with raises(
        InstantiationException,
        match="cannot configure callable attributes",
    ):
        _instantiate2.instantiate(cfg, _execution_whitelist_=None)


def test_partial_non_callable_mock_reauthorizes_runtime_configuration() -> None:
    target = "unittest.mock.NonCallableMock"
    deferred = _instantiate2.instantiate({"_target_": target, "_partial_": True}, _execution_whitelist_=target)
    assert not callable(deferred(name="inert"))
    result = deferred(**{"child.side_effect": dict.get})
    assert result.child.side_effect is dict.get
    assert not callable(deferred(None, {}))


def test_context_decorator_cannot_hide_deferred_callable_selection() -> None:
    context_manager = _threading_local._patch(_threading_local.local())
    wrapper = contextlib.ContextDecorator.__call__(context_manager, dict.get)
    assert wrapper(vars(builtins), "eval") is eval

    target = "contextlib.ContextDecorator.__call__"
    cfg = {
        "_target_": target,
        "_args_": [context_manager, dict.get],
        "_convert_": "all",
    }
    with raises(
        InstantiationException,
        match="not in the Hydra execution whitelist",
    ):
        _instantiate2.instantiate(config_with_objects(cfg), _execution_whitelist_=target)


@mark.parametrize("target", ["lerna.utils.instantiate", "lerna.utils.call"])
def test_execution_whitelist_cannot_authorize_instantiate_reentry(target: str) -> None:
    cfg = {"_target_": target, "_recursive_": False, "config": {}}

    with raises(
        InstantiationException,
        match=r"reentrant instantiate calls do not safely inherit",
    ):
        _instantiate2.instantiate(cfg, _execution_whitelist_=target)


def test_discovery_can_return_authorized_process_environment_mutator() -> None:
    target = "lerna.utils.get_method"
    path = "os.environ.update"
    result = _instantiate2.instantiate(
        {"_target_": target, "path": path},
        _execution_whitelist_=[target, path],
    )
    assert result == os.environ.update


@mark.parametrize(
    "path",
    [
        "sys.last_exc",
        "sys.last_exc.__traceback__.tb_frame.f_locals",
        "sys.last_traceback",
        "sys.last_traceback.tb_frame.f_locals.copy",
        "sys.last_value",
        "sys.last_value.__traceback__.tb_frame.f_globals",
    ],
)
def test_discovery_cannot_access_last_exception_state(path: str) -> None:
    target = "lerna.utils.get_object"
    with raises(InstantiationException, match="exposes implementation state"):
        _instantiate2.instantiate(
            {"_target_": target, "path": path},
            _execution_whitelist_=[target, path],
        )


@mark.parametrize(
    "target",
    [
        "lerna.utils.get_class",
        "lerna.utils.get_method",
        "lerna.utils.get_static_method",
        "lerna.utils.get_object",
    ],
)
def test_partial_discovery_target_rechecks_runtime_path(target: str) -> None:
    cfg = {"_target_": target, "_partial_": True, "path": "builtins.int"}
    deferred = _instantiate2.instantiate(cfg, _execution_whitelist_=[target, "builtins.int"])

    assert deferred() is int
    with raises(InstantiationException, match="not in the Hydra execution whitelist"):
        deferred(path="builtins.eval")


def test_whitelist_blocks_module_attribute_aliases(monkeypatch: MonkeyPatch) -> None:
    # An application wildcard must not authorize a re-exported stdlib target.
    monkeypatch.setitem(sys.modules, "example_app", sys.modules[__name__])
    monkeypatch.setattr(sys.modules[__name__], "stdlib_alias", os.system, raising=False)
    cfg = OmegaConf.create({"_target_": "example_app.stdlib_alias"})
    with raises(
        InstantiationException,
        match="not in the Hydra execution whitelist",
    ):
        _instantiate2.instantiate(cfg, _execution_whitelist_="example_app.*")


@mark.parametrize("target", ["os.getcwd", "os.path.join"])
def test_whitelist_allows_os_implementation_aliases(target: str) -> None:
    assert callable(_resolve_target(target, "", (target,)))


@mark.parametrize("target", [os.getcwd, os.path.join])
def test_whitelist_allows_os_callable_objects(target: Callable[..., Any]) -> None:
    name = execution_policy._get_os_alias_target(execution_policy._get_resolved_target_name_for_check(target))
    assert _resolve_target(target, "", (name,)) is target


@mark.parametrize("target", ["posix.system", "ntpath.join"])
def test_whitelist_does_not_alias_literal_target_strings(target: str) -> None:
    with raises(InstantiationException, match="not in the Hydra execution whitelist"):
        _resolve_target(target, "", ("os.system", "os.path.join"))


def test_discovery_cannot_return_bound_process_environment_mutator_in_legacy_mode() -> None:
    target = "lerna.utils.get_method"
    path = "os.environ.update"

    with raises(InstantiationException, match="cannot modify the process environment"):
        _instantiate2.instantiate(
            {"_target_": target, "path": path},
            _execution_whitelist_=None,
        )


def test_environment_mutation_requires_explicit_target_authorization(
    monkeypatch: MonkeyPatch,
) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    target = f"{__name__}.environment_probe.update"
    cfg = {"_target_": target, "NEW": "value"}
    with raises(InstantiationException, match="not in the Hydra execution whitelist"):
        _instantiate2.instantiate(cfg, _execution_whitelist_=[])
    assert data == {}
    _instantiate2.instantiate(cfg, _execution_whitelist_=target)
    assert data == {b"NEW": b"value"}


def test_partial_type_reauthorizes_runtime_arguments_in_legacy_mode() -> None:
    deferred = _instantiate2.instantiate(
        {"_target_": "builtins.type", "_partial_": True},
        _execution_whitelist_=None,
    )

    assert deferred(10) is int
    with raises(
        InstantiationException,
        match="cannot be used for dynamic class construction",
    ):
        deferred("Selector", (), {"__call__": dict.get})


def test_partial_non_callable_mock_reauthorizes_runtime_configuration_in_legacy_mode() -> None:
    target = "unittest.mock.NonCallableMock"
    deferred = _instantiate2.instantiate({"_target_": target, "_partial_": True}, _execution_whitelist_=None)

    assert not callable(deferred(name="inert"))
    with raises(
        InstantiationException,
        match="cannot configure callable attributes",
    ):
        deferred(**{"child.side_effect": dict.get})
    with raises(
        InstantiationException,
        match="cannot configure callable attributes",
    ):
        deferred(None, {})


@mark.parametrize("target", ["builtins.type", "abc.ABCMeta"])
def test_dynamic_type_construction_can_be_authorized(target: str) -> None:
    cfg = {
        "_target_": target,
        # OmegaConf 2.3 converts tuple literals to lists.
        "_args_": ["Selector", {"_target_": "builtins.tuple"}, {"__module__": __name__}],
        "_convert_": "all",
    }
    result = _instantiate2.instantiate(cfg, _execution_whitelist_=[target, "builtins.tuple", f"{__name__}.Selector"])
    assert isinstance(result, type)
    assert result.__name__ == "Selector"


@mark.parametrize(
    "unsafe_kwargs",
    [
        {"child": dict.get},
        {"child.side_effect": dict.get},
        {"wraps": {}},
    ],
)
def test_non_callable_mock_configuration_can_be_authorized(
    unsafe_kwargs: dict[str, Any],
) -> None:
    target = "unittest.mock.NonCallableMock"
    result = _instantiate2.instantiate(
        config_with_objects({"_target_": target, **unsafe_kwargs}),
        _execution_whitelist_=target,
    )
    assert not callable(result)


def test_blacklisted_os_alias_fails(instantiate_func: Any) -> None:
    cfg = OmegaConf.create({"foo": {"_target_": "posix.system", "_args_": ["true"]}})
    with raises(InstantiationException, match=re.escape("Target 'posix.system' is blacklisted")):
        instantiate_func(cfg)


@mark.parametrize(
    "primitive,expected_primitive",
    [
        param(None, False, id="unspecified"),
        param(ConvertMode.NONE, False, id="none"),
        param(ConvertMode.PARTIAL, True, id="partial"),
        param(ConvertMode.OBJECT, True, id="object"),
        param(ConvertMode.ALL, True, id="all"),
    ],
)
@mark.parametrize(
    "input_,expected",
    [
        param(
            {
                "obj": {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "a": {"foo": "bar"},
                    "b": OmegaConf.create({"foo": "bar"}),
                    "c": [1, 2, 3],
                    "d": OmegaConf.create([1, 2, 3]),
                },
            },
            AClass(
                a={"foo": "bar"},
                b={"foo": "bar"},
                c=[1, 2, 3],
                d=[1, 2, 3],
            ),
            id="simple",
        ),
        param(
            {
                "value": 99,
                "obj": {
                    "_target_": "lerna.tests.instantiate.AClass",
                    "a": {"foo": "${value}"},
                    "b": OmegaConf.create({"foo": "${value}"}),
                    "c": [1, "${value}"],
                    "d": OmegaConf.create([1, "${value}"]),
                },
            },
            AClass(
                a={"foo": 99},
                b={"foo": 99},
                c=[1, 99],
                d=[1, 99],
            ),
            id="interpolation",
        ),
    ],
)
def test_convert_params_override(
    instantiate_func: Any,
    primitive: bool | None,
    expected_primitive: bool,
    input_: Any,
    expected: Any,
) -> None:
    input_cfg = OmegaConf.create(input_)
    if primitive is not None:
        ret = instantiate_func(input_cfg.obj, _convert_=primitive)
    else:
        ret = instantiate_func(input_cfg.obj)

    expected_list: Any
    expected_dict: Any
    if expected_primitive is True:
        expected_list = list
        expected_dict = dict
    else:
        expected_list = ListConfig
        expected_dict = DictConfig

    assert ret == expected
    assert isinstance(ret.a, expected_dict)
    assert isinstance(ret.b, expected_dict)
    assert isinstance(ret.c, expected_list)
    assert isinstance(ret.d, expected_list)


@mark.parametrize(
    "convert_mode",
    [
        param(None, id="none"),
        param(ConvertMode.NONE, id="none"),
        param("none", id="none"),
        param(ConvertMode.PARTIAL, id="partial"),
        param("partial", id="partial"),
        param(ConvertMode.OBJECT, id="object"),
        param("object", id="object"),
        param(ConvertMode.ALL, id="all"),
        param("all", id="all"),
    ],
)
@mark.parametrize(
    "input_,expected",
    [
        param(
            {
                "value": 99,
                "obj": {
                    "_target_": "lerna.tests.instantiate.SimpleClass",
                    "a": {
                        "_target_": "lerna.tests.instantiate.SimpleClass",
                        "a": {"foo": "${value}"},
                        "b": [1, "${value}"],
                    },
                    "b": None,
                },
            },
            SimpleClass(a={"foo": 99}, b=[1, 99]),
            id="simple",
        ),
    ],
)
def test_convert_params(instantiate_func: Any, input_: Any, expected: Any, convert_mode: Any) -> None:
    cfg = OmegaConf.create(input_)
    kwargs = {"a": {"_convert_": convert_mode}}
    ret = instantiate_func(cfg.obj, **kwargs)

    if convert_mode in (ConvertMode.PARTIAL, ConvertMode.OBJECT, ConvertMode.ALL):
        assert isinstance(ret.a.a, dict)
        assert isinstance(ret.a.b, list)
    elif convert_mode in (None, ConvertMode.NONE):
        assert isinstance(ret.a.a, DictConfig)
        assert isinstance(ret.a.b, ListConfig)
    else:
        assert False

    assert ret.a == expected


@mark.parametrize("nested_recursive", [True, False])
def test_convert_and_recursive_node(instantiate_func: Any, nested_recursive: bool) -> None:
    cfg = {
        "_target_": "lerna.tests.instantiate.SimpleClass",
        "a": {
            "_target_": "lerna.tests.instantiate.SimpleClass",
            "_convert_": "all",
            "_recursive_": nested_recursive,
            "a": {},
            "b": [],
        },
        "b": None,
    }

    obj = instantiate_func(cfg)
    assert isinstance(obj.a.a, dict)
    assert isinstance(obj.a.b, list)


@mark.parametrize(
    "src,expected",
    [
        param(
            {
                "value": 99,
                "obj": {
                    "_target_": "lerna.tests.instantiate.SimpleDataClass",
                    "a": {
                        "_target_": "lerna.tests.instantiate.SimpleDataClass",
                        "a": {"foo": "${value}"},
                        "b": [1, "${value}"],
                    },
                    "b": None,
                },
            },
            (
                SimpleDataClass(
                    a=SimpleDataClass(a=OmegaConf.create({"foo": 99}), b=OmegaConf.create([1, 99])),
                    b=None,
                ),
                SimpleDataClass(a=SimpleDataClass(a={"foo": 99}, b=[1, 99]), b=None),
                SimpleDataClass(a=SimpleDataClass(a={"foo": 99}, b=[1, 99]), b=None),
                SimpleDataClass(a=SimpleDataClass(a={"foo": 99}, b=[1, 99]), b=None),
            ),
            id="dataclass+dataclass",
        ),
        param(
            {
                "value": 99,
                "obj": {
                    "_target_": "lerna.tests.instantiate.SimpleClass",
                    "a": {
                        "_target_": "lerna.tests.instantiate.SimpleDataClass",
                        "a": {"foo": "${value}"},
                        "b": [1, "${value}"],
                    },
                    "b": None,
                },
            },
            (
                SimpleClass(
                    a=SimpleDataClass(a=OmegaConf.create({"foo": 99}), b=OmegaConf.create([1, 99])),
                    b=None,
                ),
                SimpleClass(a=SimpleDataClass(a={"foo": 99}, b=[1, 99]), b=None),
                SimpleClass(a=SimpleDataClass(a={"foo": 99}, b=[1, 99]), b=None),
                SimpleClass(a=SimpleDataClass(a={"foo": 99}, b=[1, 99]), b=None),
            ),
            id="class+dataclass",
        ),
        param(
            {
                "value": 99,
                "obj": {
                    "a": {
                        "_target_": "lerna.tests.instantiate.SimpleDataClass",
                        "a": {"foo": "${value}"},
                        "b": [1, "${value}"],
                    },
                    "b": None,
                },
            },
            (
                OmegaConf.create(
                    {
                        "a": structured_config_object_node(SimpleDataClass(a=OmegaConf.create({"foo": 99}), b=OmegaConf.create([1, 99]))),
                        "b": None,
                    },
                    flags={"allow_objects": True},
                ),
                {"a": SimpleDataClass(a={"foo": 99}, b=[1, 99]), "b": None},
                {"a": SimpleDataClass(a={"foo": 99}, b=[1, 99]), "b": None},
                {"a": SimpleDataClass(a={"foo": 99}, b=[1, 99]), "b": None},
            ),
            id="dict+dataclass",
        ),
        param(
            {
                "obj": {
                    "_target_": "lerna.tests.instantiate.SimpleClass",
                    "a": SimpleDataClass(a="foo"),
                    "b": None,
                }
            },
            (
                SimpleClass(a=OmegaConf.create({"a": "foo", "b": None}), b=None),
                SimpleClass(a=OmegaConf.create({"a": "foo", "b": None}), b=None),
                SimpleClass(a=SimpleDataClass(a="foo", b=None), b=None),
                SimpleClass(a={"a": "foo", "b": None}, b=None),
            ),
            id="class+dataclass_instance",
        ),
        param(
            {
                "obj": SimpleDataClass(
                    a={
                        "_target_": "lerna.tests.instantiate.SimpleClass",
                        "a": "foo",
                        "b": None,
                    }
                )
            },
            (
                OmegaConf.create(
                    {"a": SimpleClass(a="foo", b=None), "b": None},
                    flags={"allow_objects": True},
                ),
                OmegaConf.create(
                    {"a": SimpleClass(a="foo", b=None), "b": None},
                    flags={"allow_objects": True},
                ),
                SimpleDataClass(a=SimpleClass(a="foo", b=None), b=None),
                {"a": SimpleClass(a="foo", b=None), "b": None},
            ),
            id="dataclass_instance+class",
        ),
        param(
            {"obj": SimpleClassDefaultPrimitiveConf(a=SimpleDataClass(a="foo"))},
            (
                SimpleClass(a=OmegaConf.create({"a": "foo", "b": None}), b=None),
                SimpleClass(a=OmegaConf.create({"a": "foo", "b": None}), b=None),
                SimpleClass(a=SimpleDataClass(a="foo", b=None), b=None),
                SimpleClass(a={"a": "foo", "b": None}, b=None),
            ),
            id="dataclass_instance_with_target+dataclass_instance",
        ),
    ],
)
def test_instantiate_convert_dataclasses(instantiate_func: Any, config: Any, expected: tuple[Any, Any, Any, Any]) -> None:
    """Instantiate on nested dataclass + dataclass."""
    modes = [ConvertMode.NONE, ConvertMode.PARTIAL, ConvertMode.OBJECT, ConvertMode.ALL]
    assert len(modes) == len(expected)
    for exp, mode in zip(expected, modes):
        # create DictConfig to ensure interpolations are working correctly when we pass a cfg.obj
        cfg = OmegaConf.create(config)
        instance = instantiate_func(cfg.obj, _convert_=mode)
        assert instance == exp
        assert recisinstance(instance, exp)


@mark.parametrize(
    ("mode", "expected_dict", "expected_list"),
    [
        param(ConvertMode.NONE, DictConfig, ListConfig, id="none"),
        param(ConvertMode.ALL, dict, list, id="all"),
        param(ConvertMode.PARTIAL, dict, list, id="partial"),
        param(ConvertMode.OBJECT, dict, list, id="object"),
    ],
)
def test_instantiated_regular_class_container_types(instantiate_func: Any, mode: Any, expected_dict: Any, expected_list: Any) -> None:
    cfg = {"_target_": "lerna.tests.instantiate.SimpleClass", "a": {}, "b": []}
    ret = instantiate_func(cfg, _convert_=mode)
    assert isinstance(ret.a, expected_dict)
    assert isinstance(ret.b, expected_list)

    cfg2 = {
        "_target_": "lerna.tests.instantiate.SimpleClass",
        "a": {"_target_": "lerna.tests.instantiate.SimpleClass", "a": {}, "b": []},
        "b": [{"_target_": "lerna.tests.instantiate.SimpleClass", "a": {}, "b": []}],
    }
    ret = instantiate_func(cfg2, _convert_=mode)
    assert isinstance(ret.a.a, expected_dict)
    assert isinstance(ret.a.b, expected_list)
    assert isinstance(ret.b[0].a, expected_dict)
    assert isinstance(ret.b[0].b, expected_list)


def test_instantiated_regular_class_container_types_partial(
    instantiate_func: Any,
) -> None:
    cfg = {
        "_target_": "lerna.tests.instantiate.SimpleClass",
        "a": {},
        "b": User(name="Bond", age=7),
    }
    ret = instantiate_func(cfg, _convert_=ConvertMode.PARTIAL)
    assert isinstance(ret.a, dict)
    assert isinstance(ret.b, DictConfig)
    assert OmegaConf.get_type(ret.b) is User


def test_instantiated_regular_class_container_types_object(
    instantiate_func: Any,
) -> None:
    cfg = {
        "_target_": "lerna.tests.instantiate.SimpleClass",
        "a": {},
        "b": User(name="Bond", age=7),
    }
    ret = instantiate_func(cfg, _convert_=ConvertMode.OBJECT)
    assert isinstance(ret.a, dict)
    assert isinstance(ret.b, User)


def test_instantiated_regular_class_container_types_partial2(
    instantiate_func: Any,
) -> None:
    cfg = {
        "_target_": "lerna.tests.instantiate.SimpleClass",
        "a": [{}, User(name="Bond", age=7)],
        "b": None,
    }
    ret = instantiate_func(cfg, _convert_=ConvertMode.PARTIAL)
    assert isinstance(ret.a, list)
    assert isinstance(ret.a[0], dict)
    assert isinstance(ret.a[1], DictConfig)
    assert OmegaConf.get_type(ret.a[1]) is User


def test_instantiated_regular_class_container_types_object2(
    instantiate_func: Any,
) -> None:
    cfg = {
        "_target_": "lerna.tests.instantiate.SimpleClass",
        "a": [{}, User(name="Bond", age=7)],
        "b": None,
    }
    ret = instantiate_func(cfg, _convert_=ConvertMode.OBJECT)
    assert isinstance(ret.a, list)
    assert isinstance(ret.a[0], dict)
    assert isinstance(ret.a[1], User)


def test_nested_dataclass_targets_remain_objects_with_convert_none(instantiate_func: Any) -> None:
    dataclass_target = {
        "_target_": "lerna.tests.instantiate.SimpleDataClass",
        "a": "foo",
        "b": 123,
    }

    top = instantiate_func(dataclass_target, _convert_=ConvertMode.NONE)
    assert isinstance(top, SimpleDataClass)

    ret_list = instantiate_func([dataclass_target], _convert_=ConvertMode.NONE)
    assert isinstance(ret_list, ListConfig)
    assert isinstance(ret_list[0], SimpleDataClass)
    assert ret_list[0] == top

    ret = instantiate_func(
        {"nested": dataclass_target, "items": [dataclass_target]},
        _convert_=ConvertMode.NONE,
    )
    assert isinstance(ret, DictConfig)
    assert isinstance(ret.nested, SimpleDataClass)
    assert ret.nested == top
    assert isinstance(ret["items"], ListConfig)
    assert isinstance(ret["items"][0], SimpleDataClass)
    assert ret["items"][0] == top


@mark.parametrize(
    "src",
    [
        {
            "_target_": "lerna.tests.instantiate.SimpleClass",
            "a": {
                "_target_": "lerna.tests.instantiate.SimpleClass",
                "a": {},
                "b": User(name="Bond", age=7),
            },
            "b": None,
        }
    ],
)
def test_instantiated_regular_class_container_types_partial__recursive(instantiate_func: Any, config: Any) -> None:
    ret = instantiate_func(config, _convert_=ConvertMode.PARTIAL)
    assert isinstance(ret.a, SimpleClass)
    assert isinstance(ret.a.a, dict)
    assert isinstance(ret.a.b, DictConfig)
    assert OmegaConf.get_type(ret.a.b) is User


@mark.parametrize(
    "src",
    [
        {
            "_target_": "lerna.tests.instantiate.SimpleClass",
            "a": {
                "_target_": "lerna.tests.instantiate.SimpleClass",
                "a": {},
                "b": User(name="Bond", age=7),
            },
            "b": None,
        }
    ],
)
def test_instantiated_regular_class_container_types_object__recursive(instantiate_func: Any, config: Any) -> None:
    ret = instantiate_func(config, _convert_=ConvertMode.OBJECT)
    assert isinstance(ret.a, SimpleClass)
    assert isinstance(ret.a.a, dict)
    assert isinstance(ret.a.b, User)


@mark.parametrize(
    "input_,is_primitive,expected",
    [
        param(
            {
                "value": 99,
                "obj": SimpleClassPrimitiveConf(a={"foo": "${value}"}, b=[1, "${value}"]),
            },
            True,
            SimpleClass(a={"foo": 99}, b=[1, 99]),
            id="primitive_specified_true",
        ),
        param(
            {
                "value": 99,
                "obj": SimpleClassNonPrimitiveConf(a={"foo": "${value}"}, b=[1, "${value}"]),
            },
            False,
            SimpleClass(a={"foo": 99}, b=[1, 99]),
            id="primitive_specified_false",
        ),
        param(
            {
                "value": 99,
                "obj": SimpleClassDefaultPrimitiveConf(a={"foo": "${value}"}, b=[1, "${value}"]),
            },
            False,
            SimpleClass(a={"foo": 99}, b=[1, 99]),
            id="default_behavior",
        ),
    ],
)
def test_convert_in_config(instantiate_func: Any, input_: Any, is_primitive: bool, expected: Any) -> None:
    cfg = OmegaConf.create(input_)
    ret = instantiate_func(cfg.obj)
    assert ret == expected

    if is_primitive:
        assert isinstance(ret.a, dict)
        assert isinstance(ret.b, list)
    else:
        assert isinstance(ret.a, DictConfig)
        assert isinstance(ret.b, ListConfig)


@mark.parametrize(
    ("v1", "v2", "expected"),
    [
        (ConvertMode.ALL, ConvertMode.ALL, True),
        (ConvertMode.NONE, "none", True),
        (ConvertMode.PARTIAL, "Partial", True),
        (ConvertMode.OBJECT, "object", True),
        (ConvertMode.ALL, ConvertMode.NONE, False),
        (ConvertMode.NONE, "all", False),
    ],
)
def test_convert_mode_equality(v1: Any, v2: Any, expected: bool) -> None:
    assert (v1 == v2) == expected


def test_nested_dataclass_with_partial_convert(instantiate_func: Any) -> None:
    # dict
    cfg = OmegaConf.structured(NestedConf)
    ret = instantiate_func(cfg, _convert_="partial")
    assert isinstance(ret.a, DictConfig) and OmegaConf.get_type(ret.a) == User
    assert isinstance(ret.b, DictConfig) and OmegaConf.get_type(ret.b) == User
    expected = SimpleClass(a=User(name="a", age=1), b=User(name="b", age=2))
    assert ret == expected

    # list
    lst = [User(name="a", age=1)]
    cfg = OmegaConf.structured(NestedConf(a=lst))
    ret = instantiate_func(cfg, _convert_="partial")
    assert isinstance(ret.a, list) and OmegaConf.get_type(ret.a[0]) == User
    assert isinstance(ret.b, DictConfig) and OmegaConf.get_type(ret.b) == User
    expected = SimpleClass(a=lst, b=User(name="b", age=2))
    assert ret == expected


class DictValues:
    def __init__(self, d: dict[str, User]):
        self.d = d


class ListValues:
    def __init__(self, d: list[User]):
        self.d = d


def test_dict_with_structured_config(instantiate_func: Any) -> None:
    @dataclass
    class DictValuesConf:
        _target_: str = "lerna.tests.instantiate.test_instantiate.DictValues"
        d: dict[str, User] = MISSING

    schema = OmegaConf.structured(DictValuesConf)
    cfg = OmegaConf.merge(schema, {"d": {"007": {"name": "Bond", "age": 7}}})
    obj = instantiate_func(config=cfg, _convert_="none")
    assert OmegaConf.is_dict(obj.d)
    assert OmegaConf.get_type(obj.d["007"]) == User

    obj = instantiate_func(config=cfg, _convert_="partial")
    assert isinstance(obj.d, dict)
    assert OmegaConf.get_type(obj.d["007"]) == User

    obj = instantiate_func(config=cfg, _convert_="all")
    assert isinstance(obj.d, dict)
    assert isinstance(obj.d["007"], dict)


def test_list_with_structured_config(instantiate_func: Any) -> None:
    @dataclass
    class ListValuesConf:
        _target_: str = "lerna.tests.instantiate.test_instantiate.ListValues"
        d: list[User] = MISSING

    schema = OmegaConf.structured(ListValuesConf)
    cfg = OmegaConf.merge(schema, {"d": [{"name": "Bond", "age": 7}]})

    obj = instantiate_func(config=cfg, _convert_="none")
    assert isinstance(obj.d, ListConfig)
    assert OmegaConf.get_type(obj.d[0]) == User

    obj = instantiate_func(config=cfg, _convert_="partial")
    assert isinstance(obj.d, list)
    assert OmegaConf.get_type(obj.d[0]) == User

    obj = instantiate_func(config=cfg, _convert_="all")
    assert isinstance(obj.d, list)
    assert isinstance(obj.d[0], dict)


def test_list_as_none(instantiate_func: Any) -> None:
    @dataclass
    class ListValuesConf:
        _target_: str = "lerna.tests.instantiate.test_instantiate.ListValues"
        d: list[User] | None = None

    cfg = OmegaConf.structured(ListValuesConf)
    obj = instantiate_func(config=cfg)
    assert obj.d is None


def test_dict_as_none(instantiate_func: Any) -> None:
    @dataclass
    class DictValuesConf:
        _target_: str = "lerna.tests.instantiate.test_instantiate.DictValues"
        d: dict[str, User] | None = None

    cfg = OmegaConf.structured(DictValuesConf)
    obj = instantiate_func(config=cfg)
    assert obj.d is None
