# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import builtins
import decimal
import fnmatch
from collections.abc import Callable, Iterator
from copy import copy
from dataclasses import dataclass, field
from enum import Enum
from random import shuffle
from typing import Any, cast

from omegaconf import OmegaConf
from omegaconf._utils import is_structured_config, split_key

from lerna._internal.grammar.utils import _ESC_QUOTED_STR, escape_special_characters
from lerna.core.config_loader import ConfigLoader
from lerna.core.object_type import ObjectType
from lerna.errors import HydraException

try:
    import lerna.lerna as _rs

    _HAS_RUST = True
except ImportError:
    _HAS_RUST = False


class Quote(Enum):
    single = 0
    double = 1


@dataclass(frozen=True)
class QuotedString:
    text: str

    quote: Quote

    def with_quotes(self) -> str:
        qc = "'" if self.quote == Quote.single else '"'
        esc_qc = rf"\{qc}"

        match = None
        if "\\" in self.text:
            text = self.text + qc  # add the closing quote
            # Are there \ preceding a quote (including the closing one)?
            pattern = _ESC_QUOTED_STR[qc]
            match = pattern.search(text)

        if match is None:
            # Simple case: we only need to escape the quotes.
            esc_text = self.text.replace(qc, esc_qc)
            return f"{qc}{esc_text}{qc}"

        # Escape the \ preceding a quote.
        tokens = []
        while match is not None:
            start, stop = match.span()
            # Add characters before the sequence to escape.
            tokens.append(text[0:start])
            # Escape the \ (we double the number of backslashes, which is equal to
            # the length of the matched pattern, minus one for the quote).
            new_n_backslashes = (stop - start - 1) * 2
            tokens.append("\\" * new_n_backslashes)
            if stop < len(text):
                # We only append the matched quote if it is not the closing quote
                # (because we will add back the closing quote in the final step).
                tokens.append(qc)
            text = text[stop:]
            match = pattern.search(text)

        if len(text) > 1:
            tokens.append(text[0:-1])  # remaining characters without the end quote

        # Concatenate all fragments and escape quotes.
        esc_text = "".join(tokens).replace(qc, esc_qc)

        # Finally add the enclosing quotes.
        return f"{qc}{esc_text}{qc}"


@dataclass
class Sweep:
    tags: set[str] = field(default_factory=set)


@dataclass
class ChoiceSweep(Sweep):
    # simple form: a,b,c
    # explicit form: choices(a,b,c)
    list: builtins.list["ParsedElementType"] = field(default_factory=list)
    simple_form: bool = False
    shuffle: bool = False


@dataclass
class FloatRange:
    start: decimal.Decimal | float | int
    stop: decimal.Decimal | float | int
    step: decimal.Decimal | float | int
    _idx: int = field(default=0, init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        self.start = decimal.Decimal(str(self.start))
        self.stop = decimal.Decimal(str(self.stop))
        self.step = decimal.Decimal(str(self.step))

    def __iter__(self) -> Any:
        return self

    def __next__(self) -> float:
        assert isinstance(self.start, decimal.Decimal)
        assert isinstance(self.stop, decimal.Decimal)
        assert isinstance(self.step, decimal.Decimal)
        current = self.start + self.step * self._idx
        if self.step > 0:
            if current < self.stop:
                self._idx += 1
                return float(current)
            else:
                raise StopIteration
        elif self.step < 0:
            if current > self.stop:
                self._idx += 1
                return float(current)
            else:
                raise StopIteration
        else:
            raise HydraException(f"Invalid range values (start:{self.start}, stop:{self.stop}, step:{self.step})")


@dataclass
class RangeSweep(Sweep):
    """
    Discrete range of numbers
    """

    start: int | float | decimal.Decimal | None = None
    stop: int | float | decimal.Decimal | None = None
    step: int | float | decimal.Decimal = 1

    shuffle: bool = False

    transformers: tuple[Callable[[Any], Any], ...] = ()

    def __iter__(self) -> Iterator[int | float]:
        for value in self.range():
            for transformer in self.transformers:
                value = transformer(value)
            yield value

    def range(self) -> range | FloatRange:
        assert self.start is not None
        assert self.stop is not None

        start = self.start
        stop = self.stop
        step = self.step
        if isinstance(start, int) and isinstance(stop, int) and (step is None or isinstance(step, int)):
            return range(start, stop, step)
        else:
            return FloatRange(start, stop, step)


@dataclass
class IntervalSweep(Sweep):
    start: float | None = None
    end: float | None = None

    def __eq__(self, other: object) -> Any:
        if isinstance(other, IntervalSweep):
            eq = self.start == other.start and self.end == other.end and self.tags == other.tags

            st = type(self.start)
            ost = type(other.start)
            et = type(self.end)
            ose = type(other.end)
            eq = eq and st == ost and et is ose
            return eq
        else:
            return NotImplemented


# Ideally we would use list[ElementType] and dict[str, ElementType] but Python does not seem
# to support recursive type definitions.
ElementType = str | int | float | bool | list[Any] | dict[str, Any]
ParsedElementType = ElementType | QuotedString | None
TransformerType = Callable[[ParsedElementType], Any]


class OverrideType(Enum):
    CHANGE = 1
    ADD = 2
    FORCE_ADD = 3
    DEL = 4
    EXTEND_LIST = 5


class ValueType(Enum):
    ELEMENT = 1
    CHOICE_SWEEP = 2
    GLOB_CHOICE_SWEEP = 3
    SIMPLE_CHOICE_SWEEP = 4
    RANGE_SWEEP = 5
    INTERVAL_SWEEP = 6


class ListOperationType(Enum):
    """Type of list operation for EXTEND_LIST overrides"""

    APPEND = 1  # Append items to end (default)
    PREPEND = 2  # Prepend items to beginning
    INSERT = 3  # Insert item at index
    POP = 4  # Remove item at index
    REMOVE_AT = POP  # Compatibility alias for POP
    REMOVE = 5  # Remove first matching value
    REMOVE_VALUE = REMOVE  # Compatibility alias for REMOVE
    CLEAR = 6  # Clear the list
    APPEND_UNIQUE = 7  # Append values not already present
    REMOVE_ALL = 8  # Remove every occurrence of each value
    EXTEND = 9  # Extend from a list selected by interpolation
    EXTEND_FROM = EXTEND  # Compatibility alias for EXTEND
    DELETE_SLICE = 10  # Delete items selected by Python slice bounds


@dataclass
class Key:
    # the config-group or config dot-path
    key_or_group: str
    package: str | None = None
    is_value_path: bool = False


@dataclass
class Glob:
    include: list[str] = field(default_factory=list)
    exclude: list[str] = field(default_factory=list)

    def filter(self, names: list[str]) -> list[str]:
        """Filter names based on include and exclude patterns."""
        if _HAS_RUST:
            # Use Rust implementation for performance
            rust_glob = _rs.Glob(self.include, self.exclude)
            return rust_glob.filter(names)

        # Fallback to Python implementation
        def match(s: str, globs: list[str]) -> bool:
            for g in globs:
                if fnmatch.fnmatch(s, g):
                    return True
            return False

        res = []
        for name in names:
            if match(name, self.include) and not match(name, self.exclude):
                res.append(name)

        return res


@dataclass
class ListExtensionOverrideValue:
    values: list["ParsedElementType"]


class Transformer:
    @staticmethod
    def identity(x: ParsedElementType) -> ParsedElementType:
        return x

    @staticmethod
    def str(x: ParsedElementType) -> str:
        return Override._get_value_element_as_str(x)

    @staticmethod
    def encode(x: ParsedElementType) -> ParsedElementType:
        # use identity transformation for the primitive types
        # and str transformation for others
        if isinstance(x, (str, int, float, bool)):
            return x
        return Transformer.str(x)


@dataclass
class Override:
    # The type of the override (Change, Add or Remove config option or config group choice)
    type: OverrideType

    # the config-group or config dot-path
    key_or_group: str

    # The type of the value, None if there is no value
    value_type: ValueType | None

    # The parsed value (component after the =).
    _value: ParsedElementType | ChoiceSweep | RangeSweep | IntervalSweep

    # Optional qualifying package
    package: str | None = None

    # Input line used to construct this
    input_line: str | None = None

    # Configs repo
    config_loader: ConfigLoader | None = None

    # For EXTEND_LIST type: the specific list operation (defaults to APPEND)
    list_operation: ListOperationType | None = None

    # For INSERT and REMOVE_AT operations: the index
    list_index: int | None = None

    # Optional stop index for DELETE_SLICE operations
    list_end_index: int | None = None

    # Optional searchpath for glob sweeps (from hydra.searchpath config)
    # Used to ensure pkg:// sources are available when enumerating group options
    searchpath: list[str] | None = None

    # Config containing this override when it came from a defaults-list patch.
    source_config_path: str | None = None

    # Package relative to which a defaults-list patch was authored.
    source_package: str | None = None

    # Explicit value-path syntax cannot select a config group.
    is_value_path: bool = False

    # Original spelling before override alias expansion, for diagnostics.
    original_input_line: str | None = None

    def is_delete(self) -> bool:
        """
        :return: True if this override represents a deletion of a config value or config group option
        """
        return self.type == OverrideType.DEL

    def is_add(self) -> bool:
        """
        :return: True if this override represents an addition of a config value or config group option
        """
        return self.type == OverrideType.ADD

    def is_force_add(self) -> bool:
        """
        :return: True if this override represents a forced addition of a config value
        """
        return self.type == OverrideType.FORCE_ADD

    def is_list_extend(self) -> bool:
        """
        :return: True if this override represents appending to a list config value
        """
        return self.type == OverrideType.EXTEND_LIST

    @staticmethod
    def _convert_value(value: ParsedElementType) -> ElementType | None:
        if isinstance(value, list):
            return [Override._convert_value(x) for x in value]
        elif isinstance(value, dict):
            return {  # ty: ignore[invalid-explicit-return]
                # We ignore potential type mismatch here so as to let OmegaConf
                # raise an explicit error in case of invalid type.
                Override._convert_value(k): Override._convert_value(v)
                for k, v in value.items()
            }
        elif isinstance(value, QuotedString):
            return value.text
        else:
            return value

    def value(
        self,
    ) -> ElementType | ChoiceSweep | RangeSweep | IntervalSweep | None:
        """
        :return: the value. replaces Quoted strings by regular strings
        """
        if isinstance(self._value, Sweep):
            return cast(ChoiceSweep | RangeSweep | IntervalSweep, self._value)
        else:
            return Override._convert_value(self._value)

    def sweep_iterator(self, transformer: TransformerType = Transformer.identity) -> Iterator[ElementType]:
        """
        Converts CHOICE_SWEEP, SIMPLE_CHOICE_SWEEP, GLOB_CHOICE_SWEEP and
        RANGE_SWEEP to a list[Elements] that can be used in the value component
        of overrides (the part after the =). A transformer may be provided for
        converting each element to support the needs of different sweepers
        """
        if self.value_type not in (
            ValueType.CHOICE_SWEEP,
            ValueType.SIMPLE_CHOICE_SWEEP,
            ValueType.GLOB_CHOICE_SWEEP,
            ValueType.RANGE_SWEEP,
        ):
            raise HydraException(f"Can only enumerate CHOICE and RANGE sweeps, type is {self.value_type}")

        lst: Any
        if isinstance(self._value, list):
            lst = self._value
        elif isinstance(self._value, ChoiceSweep):
            if self._value.shuffle:
                lst = copy(self._value.list)
                shuffle(lst)
            else:
                lst = self._value.list
        elif isinstance(self._value, RangeSweep):
            if self._value.shuffle:
                lst = list(self._value)
                shuffle(lst)
                lst = iter(lst)
            else:
                lst = self._value
        elif isinstance(self._value, Glob):
            if self.config_loader is None:
                raise HydraException("ConfigLoader is not set")

            # Build searchpath override list if searchpath is set
            # This ensures pkg:// sources from hydra.searchpath are available for glob sweeps
            overrides: list[str] | None = None
            if self.searchpath:
                # Format as hydra.searchpath override
                import json

                overrides = [f"hydra.searchpath={json.dumps(self.searchpath)}"]

            ret = self.config_loader.get_group_options(self.key_or_group, results_filter=ObjectType.CONFIG, overrides=overrides)
            return iter(self._value.filter(ret))
        else:
            assert False

        return map(transformer, lst)

    def sweep_string_iterator(self) -> Iterator[str]:
        """
        Converts CHOICE_SWEEP, SIMPLE_CHOICE_SWEEP, GLOB_CHOICE_SWEEP and RANGE_SWEEP
        to a List of strings that can be used in the value component of overrides (the
        part after the =)
        """
        iterator = cast(Iterator[str], self.sweep_iterator(transformer=Transformer.str))
        return iterator

    def is_sweep_override(self) -> bool:
        return self.value_type is not None and self.value_type != ValueType.ELEMENT

    def is_choice_sweep(self) -> bool:
        return self.value_type in (
            ValueType.SIMPLE_CHOICE_SWEEP,
            ValueType.CHOICE_SWEEP,
            ValueType.GLOB_CHOICE_SWEEP,
        )

    def is_discrete_sweep(self) -> bool:
        """
        :return: true if this sweep can be enumerated
        """
        return self.is_choice_sweep() or self.is_range_sweep()

    def is_range_sweep(self) -> bool:
        return self.value_type == ValueType.RANGE_SWEEP

    def is_interval_sweep(self) -> bool:
        return self.value_type == ValueType.INTERVAL_SWEEP

    def is_hydra_override(self) -> bool:
        kog = self.key_or_group
        if self.is_value_path:
            return split_key(kog)[0] == "hydra"
        return kog.startswith(("hydra.", "hydra/"))

    def get_key_element(self) -> str:
        def get_key() -> str:
            if self.package is None:
                return self.key_or_group
            else:
                return f"{self.key_or_group}@{self.package}"

        def get_prefix() -> str:
            if self.is_delete():
                return "~"
            elif self.is_add():
                return "+"
            elif self.is_force_add():
                return "++"
            else:
                return ""

        return f"{get_prefix()}{get_key()}"

    @staticmethod
    def _get_value_element_as_str(value: ParsedElementType, space_after_sep: bool = False) -> str:
        # str, QuotedString, int, bool, float, list[Any], dict[str, Any]
        comma = ", " if space_after_sep else ","
        colon = ": " if space_after_sep else ":"
        if value is None:
            return "null"
        elif isinstance(value, QuotedString):
            return value.with_quotes()
        elif isinstance(value, list):
            s = comma.join([Override._get_value_element_as_str(x, space_after_sep=space_after_sep) for x in value])
            return "[" + s + "]"
        elif isinstance(value, dict):
            str_items = []
            for k, v in value.items():
                str_key = Override._get_value_element_as_str(k)
                str_value = Override._get_value_element_as_str(v, space_after_sep=space_after_sep)
                str_items.append(f"{str_key}{colon}{str_value}")
            return "{" + comma.join(str_items) + "}"
        elif isinstance(value, str):
            return escape_special_characters(value)
        elif isinstance(value, (int, bool, float)):
            return str(value)
        elif is_structured_config(value):
            return Override._get_value_element_as_str(OmegaConf.to_container(OmegaConf.structured(value)))
        else:
            assert False

    def get_value_string(self) -> str:
        """
        return the value component from the input as is (the part after the separator).
        """
        assert self.input_line is not None
        if self.is_value_path:
            # The key can contain an escaped =, so the separator is the character after the key
            idx = len(self.get_key_element())
            if self.input_line[idx : idx + 1] != "=":
                idx = -1
        else:
            idx = self.input_line.find("=")
        if idx == -1:
            raise ValueError(f"No value component in {self.input_line}")
        else:
            return self.input_line[idx + 1 :]

    def get_value_element_as_str(self, space_after_sep: bool = False) -> str:
        """
        Returns a string representation of the value in this override
        (similar to the part after the = in the input string)
        :param space_after_sep: True to append space after commas and colons
        :return:
        """
        if isinstance(self._value, Sweep):
            # This should not be called for sweeps
            raise HydraException("Cannot convert sweep to str")
        return Override._get_value_element_as_str(self._value, space_after_sep=space_after_sep)

    def validate(self) -> None:
        return
