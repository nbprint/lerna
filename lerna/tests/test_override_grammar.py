# Copyright (c) Lerna Contributors. All Rights Reserved
"""The override parser accepts what Hydra's grammar accepts and reads it as the same value."""

import random
import warnings
from math import isnan
from typing import Any

from pytest import importorskip, mark, param, raises, warns

from lerna.core.override_parser.overrides_parser import OverridesParser
from lerna.core.override_parser.types import Override, QuotedString, ValueType
from lerna.errors import OverrideParseException


def parse(line: str) -> Override:
    return OverridesParser.create().parse_overrides([line])[0]


@mark.parametrize("name", ["json_str", "extend_list"])
def test_deprecated_override_function(name: str) -> None:
    with warns(UserWarning, match=rf"{name}\(\.\.\.\) is deprecated and will be removed in Hydra 1\.5") as caught:
        parse(f"key={name}(1)")
    assert len(caught) == 1


@mark.parametrize(
    "key,expected_key,package",
    [
        param("a-1", "a-1", None, id="dash"),
        param("a.b-c", "a.b-c", None, id="dash_in_path"),
        param("a-b/c-d", "a-b/c-d", None, id="dash_in_group"),
        param("a@p-1.q", "a", "p-1.q", id="dash_in_package"),
        param("$a.b$", "$a.b$", None, id="dollar"),
        param("a@", "a", "", id="global_package"),
    ],
)
def test_keys(key: str, expected_key: str, package: str | None) -> None:
    for prefix in ("", "+", "++", "~"):
        override = parse(f"{prefix}{key}=1")
        assert (override.key_or_group, override.package, override.value()) == (expected_key, package, 1)
    assert parse(f"~{key}").key_or_group == expected_key


@mark.parametrize("line", ["-a=1", "a.-b=1", "1-a=1", "$a/b=1"])
def test_invalid_keys(line: str) -> None:
    with raises(OverrideParseException):
        parse(line)


@mark.parametrize(
    "text,expected",
    [
        ("-", "-"),
        ("+", "+"),
        ("--", "--"),
        ("1e", "1e"),
        (".5", 0.5),
        ("5.", 5.0),
        ("-.5", -0.5),
        ("01", "01"),
        ("007", "007"),
        ("0_1", "0_1"),
        ("1_000", 1000),
        ("1__0", "1__0"),
        ("1.2.3", "1.2.3"),
        ("18446744073709551616", 18446744073709551616),
        ("-9223372036854775809", -9223372036854775809),
        ("on", "on"),
        ("yes", "yes"),
        ("Off", "Off"),
        ("tRuE", True),
        ("NULL", None),
        (r"C:\temp\new", r"C:\temp\new"),
        (r"a\ b\:", "a b:"),
        ("${a}y", "${a}y"),
        ("${a}${b}", "${a}${b}"),
        ("${a:${b}}", "${a:${b}}"),
        ("a@b", "a@b"),
        ("é", "é"),
        ("{1: a, b-c : .5, 01: x, null: 2}", {1: "a", "b-c": 0.5, "01": "x", None: 2}),
        ("[-, +1, 1-1]", ["-", 1, "1-1"]),
        ("int(1.9)", 1),
        ("str(.5)", "0.5"),
        ("str(1e-5)", "1e-05"),
        param("""json_str('a"b')""", '"a\\"b"', marks=mark.filterwarnings("ignore:json_str")),
        ("{type: range_sweep}", {"type": "range_sweep"}),
    ],
)
def test_values(text: str, expected: Any) -> None:
    override = parse(f"key={text}")
    actual = override.value()
    assert repr(actual) == repr(expected)
    assert override.value_type == ValueType.ELEMENT


@mark.parametrize(
    "text,expected",
    [
        ("int(1),int(2)", ["1", "2"]),
        ("a-1,-,.5", ["a-1", "-", "0.5"]),
        # A quoted choice stays quoted, so that the job reads it as a string too
        ("'1',2", ["'1'", "2"]),
        ("range(9007199254740992,9007199254740994)", ["9007199254740992", "9007199254740993"]),
        ("tag(t,int(choice(1.5,2.5)))", ["1", "2"]),
    ],
)
def test_sweeps(text: str, expected: list[str]) -> None:
    assert list(parse(f"key={text}").sweep_string_iterator()) == expected


ATOMS = [
    "a",
    "abc",
    "a-1",
    "_x",
    "a_",
    "True",
    "null",
    "inf",
    "nan",
    "on",
    "off",
    "yes",
    "no",
    "e3",
    "a-",
    "0",
    "1",
    "-20",
    "+5",
    "1_000",
    "1__0",
    "01",
    "007",
    "-",
    "--",
    "+",
    "3.14",
    "1e-1",
    "-10e3",
    ".5",
    "5.",
    "1e3",
    "1_0.0_1",
    "1._1",
    "-inf",
    "+Inf",
    "-nan",
    "1e",
    "1e-",
    "1-1",
    "1.2.3",
    "10_",
    "0_1",
    "9223372036854775808",
    "1e400",
    "${a}",
    "${a.b}",
    "${oc.env:X,y}",
    "${a:b:c}",
    "$",
    "$a",
    "/",
    "\\",
    ".",
    "%",
    "*",
    "@",
    "?",
    "|",
    ":",
    "\\\\",
    "\\(",
    "\\]",
    "\\:",
    "\\=",
    "\\,",
    "C:\\temp",
    "\\n",
    "a\\tb",
    "http://a/b?c",
    "10:30",
    "2016-01-01",
]


def random_value(rng: random.Random, depth: int = 0) -> str:
    def space() -> str:
        return rng.choice(["", "", " ", "  "])

    def join(items: list[str]) -> str:
        return space() + f"{space()},{space()}".join(items) + space()

    kind = rng.random()
    if depth > 2 or kind < 0.7:
        return "".join(rng.choice([*ATOMS, " "]) for _ in range(rng.randint(1, 3))) if kind < 0.6 else rng.choice(["'a'", '"a b"', r"'a\'b'", "'1'"])
    items = [random_value(rng, depth + 1) for _ in range(rng.randint(0, 3))]
    if kind < 0.85:
        return f"[{join(items)}]"
    return "{" + join([f"{rng.choice(ATOMS)}{space()}:{space()}{item}" for item in items]) + "}"


def comparable(value: Any) -> Any:
    if type(value).__name__ in ("QuotedString", "ChoiceSweep"):
        value = {**vars(value), "class": type(value).__name__}
    if isinstance(value, dict):
        return [(comparable(k), comparable(v)) for k, v in value.items()]
    if isinstance(value, list):
        return [comparable(item) for item in value]
    if isinstance(value, float) and isnan(value):
        return "nan"
    return type(value).__name__, str(value)


def test_random_values_match_hydra() -> None:
    try:
        hydra_parser = importorskip("hydra.core.override_parser.overrides_parser").OverridesParser.create()
        hydra_parser.parse_override("a=1")
    except Exception as e:  # noqa: BLE001
        importorskip("hydra_grammar", reason=f"the parser of hydra-core does not work here: {e}")

    lerna_parser = OverridesParser.create()
    rng = random.Random(0)
    accepted = 0
    for _ in range(4000):
        line = "key=" + ",".join(random_value(rng) for _ in range(rng.choice([1, 1, 1, 2])))
        try:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                expected = hydra_parser.parse_override(line)
        except Exception:  # noqa: BLE001, S112
            # Lerna accepts more than Hydra, such as nested interpolations
            continue
        accepted += 1
        actual = lerna_parser.parse_override(line)
        assert comparable(actual._value) == comparable(expected._value), line
    assert accepted > 1000


def test_quoted_values_keep_their_quotes() -> None:
    assert isinstance(parse("key='1'")._value, QuotedString)
