# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import re
from pathlib import Path
from typing import Any

from pytest import fixture, mark, param, raises

from lerna import compose, initialize, initialize_config_dir
from lerna._internal.defaults_list import create_defaults_list
from lerna.core.plugins import Plugins
from lerna.errors import ConfigCompositionException
from lerna.tests.defaults_list import create_repo

Plugins.instance()


def test_slash_normalization_success() -> None:
    repo = create_repo()
    config_name = "slash_normalization/config"

    # We expect defaults list to contain:
    # GroupDefault(group="slash_normalization/group_a/sub_group", value="item")
    defaults_list = create_defaults_list(
        repo=repo,
        config_name=config_name,
        overrides_list=[],
        prepend_hydra=False,
        skip_missing=False,
    )

    # Let's verify the defaults list
    result_defaults = defaults_list.defaults
    assert len(result_defaults) == 3

    # We verify that it resolved the config_path correctly:
    # "slash_normalization/group_a/sub_group/item"
    assert result_defaults[1].config_path == "slash_normalization/group_a/sub_group/item"


def test_slash_normalization_old_behavior_error() -> None:
    repo = create_repo()
    config_name = "slash_normalization/old_behavior_trigger"

    # Since the nested default 'nested_config' is placed in
    # 'slash_normalization/group_b/nested_config.yaml' (old behavior)
    # instead of 'slash_normalization/group_b/sub_group/nested_config.yaml' (new behavior),
    # this must trigger our migration error.
    expected_msg = (
        r"Could not load 'slash_normalization/group_b/sub_group/nested_config'\.\n"
        r"However, a config was found at 'slash_normalization/group_b/nested_config', "
        r"which indicates this application\n"
        r"relies on the deprecated slash-containing default option shorthand behavior\.\n"
        r"In Hydra 1.4, defaults list items like 'group_b: sub_group/\.\.\.' are\n"
        r"normalized early to 'group_b/sub_group: \.\.\.'\."
    )

    with raises(ConfigCompositionException, match=expected_msg):
        create_defaults_list(
            repo=repo,
            config_name=config_name,
            overrides_list=[],
            prepend_hydra=False,
            skip_missing=False,
        )


def test_slash_normalization_compose_equivalence() -> None:
    # Verify that shorthand "foo: bar/baz" and canonical "foo/bar: baz"
    # compose to identical output configs and resolve nested relative defaults
    with initialize(config_path="data/slash_normalization"):
        cfg_shorthand = compose(config_name="shorthand")
        cfg_canonical = compose(config_name="canonical")

        assert cfg_shorthand == cfg_canonical
        assert cfg_shorthand.group_a.sub_group.x == 42
        assert cfg_shorthand.group_a.sub_group.y == 100


def test_slash_normalization_compose_migration_error() -> None:
    # Verify the migration error is caught and raised normally during standard composition
    with initialize(config_path="data/slash_normalization"), raises(ConfigCompositionException, match="deprecated slash-containing default"):
        compose(config_name="old_behavior_trigger")


def test_slash_normalization_compose_override_key() -> None:
    # Verify command-line override key is normalized to 'group_a/sub_group'
    # and affects the composed config as expected
    with initialize(config_path="data/slash_normalization"):
        cfg = compose(config_name="shorthand", overrides=["group_a/sub_group=item"])
        assert cfg.group_a.sub_group.x == 42

        # Overriding a normalized shorthand with command line key group_a/sub_group
        cfg_override = compose(config_name="shorthand", overrides=["~group_a/sub_group"])
        assert "group_a" not in cfg_override or "sub_group" not in cfg_override.group_a


def test_slash_normalization_compose_legal_substring() -> None:
    # Verify values containing ".." but not as a segment (e.g. sub..group) are normalized
    with initialize(config_path="data/slash_normalization"):
        cfg = compose(config_name="legal_substring")
        assert cfg.group_a.sub[""].group.val == 999


def test_slash_normalization_compose_deferred_interpolation() -> None:
    # Verify that a deferred Defaults List interpolation (e.g. group_a: ${prefix}/item)
    # is normalized early after its interpolation has been resolved
    with initialize(config_path="data/slash_normalization"):
        cfg = compose(config_name="deferred_interpolation")
        assert cfg.group_a.sub_group.x == 42
        assert cfg.group_a.sub_group.y == 100


@fixture
def compose_app(tmp_path: Path, hydra_restore_singletons: Any) -> Any:
    """Compose a config with the given Defaults List. The options of ``out`` come from two providers."""

    def run(defaults: str, overrides: list[str]) -> Any:
        for option in ("plain", "one/a", "one/b", "two/a"):
            path = tmp_path / "out" / f"{option}.yaml"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"option: {option}\n", encoding="utf-8")
        (tmp_path / "nested.yaml").write_text("defaults:\n  - out: one/a\n", encoding="utf-8")
        (tmp_path / "config.yaml").write_text(f"defaults: {defaults}\n", encoding="utf-8")
        with initialize_config_dir(str(tmp_path)):
            return compose("config", overrides)

    return run


@mark.parametrize(
    "defaults,overrides,expected",
    [
        param("[out: one/a]", ["out/one=b"], {"out": {"one": {"option": "one/b"}}}, id="normalized_key"),
        param("[out: one/a]", ["out=one/b"], {"out": {"one": {"option": "one/b"}}}, id="written_key"),
        param("[out: one/a]", ["out=two/a"], {"out": {"two": {"option": "two/a"}}}, id="other_provider"),
        param("[out: one/a]", ["out=plain"], {"out": {"option": "plain"}}, id="option_without_slash"),
        param("[out@x: one/a]", ["out@x=two/a"], {"x": {"option": "two/a"}}, id="package"),
        param("[nested]", ["out=two/a"], {"out": {"two": {"option": "two/a"}}}, id="nested"),
        param("[out: one/missing]", ["out=one/b"], {"out": {"one": {"option": "one/b"}}}, id="missing_default"),
        param("[out: one/a]", ["~out"], {}, id="delete"),
        param("[out: one/a]", ["~out=one/a"], {}, id="delete_choice"),
        param("[out: one/a, override out: two/a]", [], {"out": {"two": {"option": "two/a"}}}, id="defaults_list_override"),
        param("[out: one/a, override out: two/a]", ["out=plain"], {"out": {"option": "plain"}}, id="command_line_first"),
        # Hydra composes this one: the key belongs to the default without a slash
        param(
            "[out: plain, out: one/a]",
            ["out=two/a"],
            {"out": {"option": "two/a", "one": {"option": "one/a"}}},
            id="exact_key_first",
        ),
    ],
)
def test_override_by_written_group(compose_app: Any, defaults: str, overrides: list[str], expected: Any) -> None:
    assert compose_app(defaults, overrides) == expected


@mark.parametrize(
    "defaults,overrides,message",
    [
        param("[out: one/a]", ["out=one/missing"], "Could not find 'out/one/missing'", id="missing_option"),
        param("[out: one/a]", ["other=one/a"], "Could not override 'other'", id="unknown_group"),
        param("[out: one/a]", ["~out=two/a"], "Could not delete 'out=two/a'", id="delete_other_choice"),
        param("[override out: two/a]", ["+out=one/a"], "Invalid Defaults List override", id="override_without_target"),
    ],
)
def test_override_by_written_group_errors(compose_app: Any, defaults: str, overrides: list[str], message: str) -> None:
    with raises(ConfigCompositionException, match=re.escape(message)):
        compose_app(defaults, overrides)
