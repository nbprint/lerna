# Copyright (c) Lerna Contributors. All Rights Reserved
"""Config files are read with the YAML rules of ``OmegaConf.load``, which Hydra uses."""

from pathlib import Path
from typing import Any

from pytest import MonkeyPatch, fixture, mark, param, raises
from yaml import YAMLError

from lerna import compose, initialize_config_dir, initialize_config_module
from lerna.omegaconf import BACKEND, OmegaConf


@fixture(params=["file", "pkg"])
def compose_yaml(request: Any, tmp_path: Path, monkeypatch: MonkeyPatch, hydra_restore_singletons: Any) -> Any:
    """Compose a primary config and a config group option with the given text."""

    def run(text: str) -> tuple[Any, Any]:
        name = f"yaml_rules_{request.node.name.encode().hex()[-40:]}"
        package = tmp_path / name
        (package / "group").mkdir(parents=True)
        (package / "__init__.py").touch()
        (package / "group" / "__init__.py").touch()
        (package / "primary.yaml").write_text(text, encoding="utf-8")
        (package / "group" / "option.yaml").write_text(text, encoding="utf-8")
        (package / "with_group.yaml").write_text("defaults:\n  - group: option\n", encoding="utf-8")
        if request.param == "file":
            context = initialize_config_dir(str(package))
        else:
            monkeypatch.syspath_prepend(str(tmp_path))
            context = initialize_config_module(name)
        with context:
            return compose("primary"), compose("with_group").group

    return run


@mark.parametrize(
    "text",
    [
        param("a: off\nb: yes\nc: No\nd: 'off'\n", id="booleans"),
        param("a: True\nb: FALSE\nc: 'True'\nd: [on, 'on']\n", id="capitalized_booleans"),
        param("a: y\nb: n\n", id="single_letters_are_strings"),
        param("a: 017\nb: 0x1F\nc: 0b11\nd: 0o17\ne: 09\n", id="integer_bases"),
        param("a: 1_000\nb: 1_000.5\n", id="underscores"),
        param("a: 1:30\nb: 1:30.5\nc: '1:30'\n", id="sexagesimal"),
        param("a: 1e3\nb: 1.5e-3\nc: .inf\n", id="floats"),
        param("a: 2016-01-01\nb: 2016-01-01 10:00:00\n", id="timestamps_are_strings"),
        param("off: 1\n017: 2\n-99: 3\n", id="keys"),
        param("base: &base {a: 1, b: 2}\nc:\n  <<: *base\n  b: off\n", id="merge_key"),
        param("a: ???\nb: ${a}\nc: '???'\n", id="markers"),
        param("a: # comment\n  - off\nb: 'x # y'\nc: |\n  off: 017\n", id="comments_and_blocks"),
        param("", id="empty"),
        param("# only a comment\n", id="comment"),
        param("abc\n", id="lone_string"),
    ],
)
def test_reads_like_omegaconf(compose_yaml: Any, tmp_path: Path, text: str) -> None:
    path = tmp_path / "expected.yaml"
    path.write_text(text, encoding="utf-8")
    expected = OmegaConf.to_container(OmegaConf.load(path))

    for config in compose_yaml(text):
        actual = OmegaConf.to_container(config)
        assert actual == expected
        # 1 == True in Python, so compare the types as well
        assert repr(actual) == repr(expected)


@mark.skipif(BACKEND == "rust", reason="integers outside 64 bits are not supported by the Rust OmegaConf")
@mark.parametrize("value", [18446744073709551615, -123456789012345678901234567890])
def test_integers_outside_64_bits(compose_yaml: Any, value: int) -> None:
    for config in compose_yaml(f"a: {value}\n"):
        assert config.a == value


@mark.parametrize(
    "text",
    [
        param("a: 1\na: 2\n", id="duplicate_key"),
        param("a: !custom 1\n", id="unknown_tag"),
        param("a: [1, 2\n", id="syntax"),
    ],
)
def test_rejects_like_omegaconf(compose_yaml: Any, text: str) -> None:
    with raises(YAMLError):
        compose_yaml(text)
