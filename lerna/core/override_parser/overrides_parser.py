# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
"""
Override parser using Rust implementation.

This module provides the OverridesParser class which parses Hydra override
strings using a Rust-based parser (via PyO3). The Rust parser handles all
override syntax including values, sweeps, and functions.

Note: The `functions` parameter is kept for backward compatibility but is
not used - the Rust parser has built-in functions (choice, range, sort, etc.).
"""

import functools
import sys
from typing import Any

from lerna._internal.deprecation_warning import deprecation_warning
from lerna._internal.grammar import grammar_functions
from lerna._internal.grammar.functions import Functions
from lerna._internal.omegaconf_compat import _HAS_ESCAPED_KEYS
from lerna.core.config_loader import ConfigLoader
from lerna.core.override_parser.types import (
    ChoiceSweep,
    Glob,
    IntervalSweep,
    Key,
    ListExtensionOverrideValue,
    ListOperationType,
    Override,
    OverrideType,
    Quote,
    QuotedString,
    RangeSweep,
    ValueType,
)
from lerna.errors import HydraException, OverrideParseException

# Import Rust parser (required)
try:
    import lerna.lerna as _rs
except ImportError:
    print("Error: Rust parser extension not found. Please build the Rust extension with 'maturin build --release'.")
    sys.exit(1)


def _parse_error(error: Exception) -> HydraException:
    message = str(error)
    # The error of a function says where it comes from
    return HydraException(message if "Error while evaluating '" in message else f"Parse error: {message}")


class OverridesParser:
    """
    Parser for Hydra override strings.

    Uses a Rust-based parser for performance. User-defined functions can be
    passed via the `functions` parameter - they will be called from Rust when
    an unknown function is encountered.
    """

    _rust_parser: Any = None
    _functions: Functions | None = None

    @classmethod
    def create(
        cls,
        config_loader: ConfigLoader | None = None,
        searchpath: list[str] | None = None,
    ) -> "OverridesParser":
        """Create an OverridesParser instance.

        Args:
            config_loader: ConfigLoader for resolving glob sweeps
            searchpath: Optional searchpath from hydra.searchpath config,
                       used to ensure pkg:// sources are available for glob sweeps
        """
        return cls(functions=None, config_loader=config_loader, searchpath=searchpath)

    def __init__(
        self,
        functions: Functions | None = None,
        config_loader: ConfigLoader | None = None,
        searchpath: list[str] | None = None,
    ):
        self.config_loader = config_loader
        self.searchpath = searchpath
        self._functions = functions if functions is not None else _default_functions()
        self._rust_parser = _rs.OverrideParser(self._functions)

    def _parse_with_rust(self, s: str) -> Override:
        """Parse using Rust parser and convert to Python Override."""
        data = self._rust_parser.parse_to_dict(s)
        return _rust_dict_to_override(data, self.config_loader, self.searchpath)

    def parse_rule(self, s: str, rule_name: str) -> Any:
        """Parse a rule using the Rust parser.

        For backward compatibility with tests, we wrap the input and
        parse as an override, then extract the value.
        """
        if rule_name == "override":
            try:
                return self._parse_with_rust(s)
            except Exception as e:
                raise _parse_error(e) from e
        elif rule_name in ("listContainer", "dictContainer"):
            # These rules should preserve QuotedString objects
            wrapped = f"_tmp_key_={s}"
            try:
                override = self._parse_with_rust(wrapped)
            except Exception as e:
                raise _parse_error(e) from e
            return override._value
        elif rule_name in ("function", "value", "element", "simpleChoiceSweep"):
            # Wrap input as an override value and extract the result
            wrapped = f"_tmp_key_={s}"
            try:
                override = self._parse_with_rust(wrapped)
            except Exception as e:
                raise _parse_error(e) from e
            # For extend_list, wrap the values back in ListExtensionOverrideValue
            # since parse_rule("value") should return the function result, not the unwrapped value
            if override.type == OverrideType.EXTEND_LIST:
                assert isinstance(override._value, list)
                return ListExtensionOverrideValue(values=override._value)
            return override.value()
        elif rule_name == "primitive":
            # For primitive rule, return the raw value without QuotedString conversion
            # Check for all-whitespace input which should be an error
            if s.strip() == "" and s != "":
                raise HydraException("Trying to parse a primitive that is all whitespaces")
            wrapped = f"_tmp_key_={s}"
            try:
                override = self._parse_with_rust(wrapped)
            except Exception as e:
                raise _parse_error(e) from e
            # Access the raw value to preserve QuotedString
            return override._value
        elif rule_name == "key":
            # Parse a key (possibly with @package)
            # Format: key_or_group[@package]
            if "@" in s:
                parts = s.split("@", 1)
                return Key(key_or_group=parts[0], package=parts[1])
            else:
                return Key(key_or_group=s)
        elif rule_name in ("package", "packageOrGroup"):
            # Return the raw string for package rules
            return s
        else:
            raise ValueError(
                f"Unknown rule: {rule_name}. Supported rules: override, function, value, primitive, element, listContainer, dictContainer, simpleChoiceSweep, key, package, packageOrGroup."
            )

    def parse_override(self, s: str) -> Override:
        ret = self.parse_rule(s, "override")
        assert isinstance(ret, Override)
        return ret

    def parse_overrides(self, overrides: list[str]) -> list[Override]:
        ret: list[Override] = []
        for idx, override in enumerate(overrides):
            try:
                parsed = self.parse_rule(override, "override")
            except (HydraException, ValueError) as e:
                msg = f"Error parsing override '{override}'\n{e}"
                raise OverrideParseException(
                    override=override,
                    message=f"Error when parsing index: {idx}, string: {override} out of {overrides}."
                    f"\n{msg}"
                    f"\nSee https://hydra.cc/docs/1.2/advanced/override_grammar/basic for details",
                ) from e.__cause__ if isinstance(e, HydraException) else e
            assert isinstance(parsed, Override)
            parsed.config_loader = self.config_loader
            ret.append(parsed)
        return ret


@functools.cache
def _default_functions() -> Functions:
    return create_functions()


def create_functions() -> Functions:
    """
    Create a Functions registry with built-in grammar functions.

    Note: This is kept for backward compatibility with tests that pass
    a Functions object to OverridesParser. The Rust parser has its own
    built-in implementations and does not use these Python functions.
    """
    from lerna._internal.grammar import grammar_functions

    functions = Functions()
    # casts
    functions.register(name="int", func=grammar_functions.cast_int)
    functions.register(name="str", func=grammar_functions.cast_str)
    functions.register(name="bool", func=grammar_functions.cast_bool)
    functions.register(name="float", func=grammar_functions.cast_float)
    functions.register(name="json_str", func=grammar_functions.cast_json_str)
    # sweeps
    functions.register(name="choice", func=grammar_functions.choice)
    functions.register(name="range", func=grammar_functions.range)
    functions.register(name="interval", func=grammar_functions.interval)
    # misc
    functions.register(name="tag", func=grammar_functions.tag)
    functions.register(name="sort", func=grammar_functions.sort)
    functions.register(name="shuffle", func=grammar_functions.shuffle)
    functions.register(name="glob", func=grammar_functions.glob)
    functions.register(name="extend_list", func=grammar_functions.extend_list)
    return functions


def _convert_rust_value(value: Any) -> Any:
    """Convert Rust types to Python types recursively."""
    # Already a Python QuotedString - don't convert again
    if isinstance(value, QuotedString):
        return value
    # Check if it's a Rust QuotedString (has text/quote/with_quotes but not our type)
    if hasattr(value, "text") and hasattr(value, "quote") and hasattr(value, "with_quotes"):
        # It's a Rust QuotedString, convert to Python QuotedString
        quote_str = str(value.quote).lower()  # "single" or "double"
        py_quote = Quote.single if quote_str == "single" else Quote.double
        return QuotedString(text=value.text, quote=py_quote)
    elif isinstance(value, list):
        return [_convert_rust_value(item) for item in value]
    elif isinstance(value, dict):
        return {k: _convert_rust_value(v) for k, v in value.items()}
    else:
        return value


def _parse_list_operation(operation_str: str) -> ListOperationType:
    """Convert list operation string from Rust to Python enum."""
    operation_map = {
        "APPEND": ListOperationType.APPEND,
        "PREPEND": ListOperationType.PREPEND,
        "INSERT": ListOperationType.INSERT,
        "REMOVE_AT": ListOperationType.REMOVE_AT,
        "REMOVE_VALUE": ListOperationType.REMOVE_VALUE,
        "CLEAR": ListOperationType.CLEAR,
        "APPEND_UNIQUE": ListOperationType.APPEND_UNIQUE,
        "REMOVE_ALL": ListOperationType.REMOVE_ALL,
        "EXTEND_FROM": ListOperationType.EXTEND_FROM,
        "DELETE_SLICE": ListOperationType.DELETE_SLICE,
    }
    return operation_map.get(operation_str, ListOperationType.APPEND)


def _rust_dict_to_override(
    data: dict,
    config_loader: ConfigLoader | None = None,
    searchpath: list[str] | None = None,
) -> Override:
    """Convert Rust parser output dict to Python Override object.

    Args:
        data: Dict from Rust parser
        config_loader: ConfigLoader for resolving glob sweeps
        searchpath: Optional searchpath from hydra.searchpath config,
                   used to ensure pkg:// sources are available for glob sweeps
    """
    # Map override type strings to enum
    type_map = {
        "CHANGE": OverrideType.CHANGE,
        "ADD": OverrideType.ADD,
        "FORCE_ADD": OverrideType.FORCE_ADD,
        "DEL": OverrideType.DEL,
        "EXTEND_LIST": OverrideType.EXTEND_LIST,
    }
    override_type = type_map[data["type"]]

    # Map value type strings to enum
    value_type_map = {
        "ELEMENT": ValueType.ELEMENT,
        "CHOICE_SWEEP": ValueType.CHOICE_SWEEP,
        "SIMPLE_CHOICE_SWEEP": ValueType.SIMPLE_CHOICE_SWEEP,
        "GLOB_CHOICE_SWEEP": ValueType.GLOB_CHOICE_SWEEP,
        "RANGE_SWEEP": ValueType.RANGE_SWEEP,
        "INTERVAL_SWEEP": ValueType.INTERVAL_SWEEP,
    }

    # For DEL overrides without value, value_type should be None
    value_type: ValueType | None = value_type_map.get(data["value_type"])

    # Convert value - first convert any Rust types to Python types
    raw_value = _convert_rust_value(data["value"])

    # Initialize list operation fields (only used for EXTEND_LIST type)
    list_operation: ListOperationType | None = None
    list_index: int | None = None
    list_end_index: int | None = None

    value: Any
    if isinstance(raw_value, ChoiceSweep):
        value = raw_value
        value_type = ValueType.SIMPLE_CHOICE_SWEEP if value.simple_form else ValueType.CHOICE_SWEEP
    elif isinstance(raw_value, RangeSweep):
        value = raw_value
        value_type = ValueType.RANGE_SWEEP
    elif isinstance(raw_value, IntervalSweep):
        value = raw_value
        value_type = ValueType.INTERVAL_SWEEP
    elif isinstance(raw_value, Glob):
        value = raw_value
        value_type = ValueType.GLOB_CHOICE_SWEEP
    elif isinstance(raw_value, ListExtensionOverrideValue):
        if override_type != OverrideType.CHANGE:
            raise OverrideParseException(override=data.get("input_line", ""), message="Trying to use override symbols when extending a list")
        deprecation_warning(
            "extend_list(...) is deprecated and will be removed in Hydra 1.5. See https://github.com/hydra-ecosystem/hydra/issues/3200",
            stacklevel=2,
        )
        value = raw_value.values
        override_type = OverrideType.EXTEND_LIST
        value_type = ValueType.ELEMENT
        list_operation = ListOperationType.APPEND
    elif isinstance(raw_value, dict):
        # Built-in functions of the Rust parser, which apply when `functions` does not define them
        sweep_type = raw_value.get("type") if data["value_type"] != "ELEMENT" else None
        if sweep_type == "choice_sweep":
            value = ChoiceSweep(
                tags=raw_value.get("tags", set()),
                list=raw_value.get("list", []),
                simple_form=raw_value.get("simple_form", False),
                shuffle=raw_value.get("shuffle", False),
            )
        elif sweep_type == "range_sweep":
            # For range sweep, use is_int flag to determine integer vs float values
            start = raw_value.get("start")
            stop = raw_value.get("stop")
            step = raw_value.get("step", 1)
            is_int = raw_value.get("is_int", False)
            # Convert to int if is_int flag is set
            if is_int:
                if start is not None:
                    start = int(start)
                if stop is not None:
                    stop = int(stop)
                if step is not None:
                    step = int(step)
            value = RangeSweep(
                tags=raw_value.get("tags", set()),
                start=start,
                stop=stop,
                step=step,
                shuffle=raw_value.get("shuffle", False),
                transformers=tuple(getattr(grammar_functions, f"cast_{name}") for name in raw_value.get("casts", ())),
            )
        elif sweep_type == "interval_sweep":
            # For interval sweep, convert floats to ints only if is_int flag is set
            start = raw_value.get("start")
            end = raw_value.get("end")
            is_int = raw_value.get("is_int", False)
            if is_int:
                if start is not None:
                    start = int(start)
                if end is not None:
                    end = int(end)
            value = IntervalSweep(
                tags=raw_value.get("tags", set()),
                start=start,
                end=end,
            )
        elif sweep_type == "glob_choice_sweep":
            value = Glob(
                include=raw_value.get("include", []),
                exclude=raw_value.get("exclude", []),
            )
            # Glob is a sweep type
            value_type = ValueType.GLOB_CHOICE_SWEEP
        elif sweep_type == "list_extension":
            # extend_list() can only be used with CHANGE type (no prefix)
            # Using +key=extend_list() or ++key=extend_list() is invalid
            if override_type in (OverrideType.ADD, OverrideType.FORCE_ADD):
                raise OverrideParseException(override=data.get("input_line", ""), message="Trying to use override symbols when extending a list")
            # Convert list extension values and change override type
            # Unquote top-level QuotedStrings (similar to choice handling)
            ext_values = []
            for v in raw_value.get("values", []):
                converted = _convert_rust_value(v)
                if isinstance(converted, QuotedString):
                    converted = converted.text
                ext_values.append(converted)
            # Set _value to the raw list (unwrapped), not the ListExtensionOverrideValue wrapper
            # This matches Hydra's behavior in overrides_visitor.py
            value = ext_values
            override_type = OverrideType.EXTEND_LIST
            value_type = ValueType.ELEMENT  # ListExtension uses ELEMENT value_type

            # Extract list operation and index
            operation_str = raw_value.get("operation", "APPEND")
            list_operation = _parse_list_operation(operation_str)
            list_index = raw_value.get("index")
            list_end_index = raw_value.get("end_index")
        else:
            # Regular dict value
            value = raw_value
    else:
        value = raw_value

    if "\\" in data["key_or_group"] and not _HAS_ESCAPED_KEYS:
        raise OverrideParseException(
            override=data.get("input_line", ""),
            message="Escaped characters in an override key need OmegaConf 2.4 or newer",
        )

    override = Override(
        type=override_type,
        key_or_group=data["key_or_group"],
        value_type=value_type,
        _value=value,  # ty: ignore[invalid-argument-type]
        package=data.get("package"),
        is_value_path=data.get("is_value_path", False),
        input_line=data.get("input_line"),
        config_loader=config_loader,
        list_operation=list_operation,
        list_index=list_index,
        list_end_index=list_end_index,
        searchpath=searchpath,
    )
    override.validate()
    return override
