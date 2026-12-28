# Copyright (c) Lerna Contributors. All Rights Reserved

import logging
import os
import sys
from collections.abc import Generator
from functools import partial
from pathlib import Path
from typing import Any, cast

from pytest import MonkeyPatch, fixture, mark, raises

from lerna._internal import execution_policy
from lerna.core.utils import configure_log
from lerna.errors import InstantiationException
from lerna.omegaconf import DictConfig, OmegaConf
from lerna.utils import execution_whitelist


@fixture(autouse=True)
def restore_root_logger() -> Generator[None, None, None]:
    root = logging.getLogger()
    handlers = root.handlers[:]
    filters = root.filters[:]
    level = root.level
    disabled = root.disabled
    try:
        yield
    finally:
        for handler in root.handlers:
            if handler not in handlers:
                handler.close()
        root.handlers = handlers
        root.filters = filters
        root.setLevel(level)
        root.disabled = disabled


def _logging_config(handler: dict[str, Any]) -> DictConfig:
    return OmegaConf.create(
        {
            "version": 1,
            "handlers": {"test": handler},
            "root": {"handlers": ["test"]},
            "disable_existing_loggers": False,
        }
    )


def _root_cause(error: BaseException) -> BaseException:
    while error.__cause__ is not None:
        error = error.__cause__
    return error


def test_logging_rejects_unsafe_factory() -> None:
    cfg = OmegaConf.create(
        {
            "version": 1,
            "handlers": {
                "blocked": {
                    "()": "posix.system",
                    "command": "true",
                }
            },
            "root": {"level": "INFO", "handlers": ["blocked"]},
        }
    )
    with raises(ValueError, match="Unable to configure handler") as exc_info:
        configure_log(cfg)

    cause: BaseException = exc_info.value
    while cause.__cause__ is not None:
        cause = cause.__cause__
    assert isinstance(cause, InstantiationException)
    assert "posix.system" in str(cause)
    assert "blacklisted" in str(cause)


def test_logging_policy_integrity_mismatch_fails_closed(
    monkeypatch: MonkeyPatch,
) -> None:
    monkeypatch.setattr(execution_policy, "LEGACY_EXECUTION_TARGETS", frozenset())

    with raises(InstantiationException, match="integrity"):
        configure_log(_logging_config({"class": "logging.StreamHandler"}))


@mark.parametrize("key", ["()", "class"])
def test_logging_authorized_factory_must_return_handler(key: str) -> None:
    config = _logging_config({key: "unittest.mock.NonCallableMock", "return_value": "unsafe"})

    with execution_whitelist("unittest.mock.NonCallableMock"), raises(ValueError, match="Unable to configure handler") as exc_info:
        configure_log(config)

    cause = _root_cause(exc_info.value)
    assert isinstance(cause, TypeError)
    assert "must return a logging.Handler" in str(cause)


def test_logging_str_format_style_factory_is_permanently_blocked() -> None:
    config = OmegaConf.create(
        {
            "version": 1,
            "formatters": {
                "test": {
                    "()": "logging.StrFormatStyle",
                    "fmt": "{message.__class__}",
                }
            },
            "handlers": {"test": {"class": "logging.StreamHandler", "formatter": "test"}},
            "root": {"handlers": ["test"]},
            "disable_existing_loggers": False,
        }
    )

    with execution_whitelist("logging.StrFormatStyle"), raises(ValueError, match="Unable to configure formatter") as exc_info:
        configure_log(config)

    cause = _root_cause(exc_info.value)
    assert isinstance(cause, InstantiationException)
    assert "logging.StrFormatStyle" in str(cause)
    assert "cannot be authorized" in str(cause)


def test_logging_resolved_alias_cannot_hide_unlisted_target(
    monkeypatch: MonkeyPatch,
) -> None:
    monkeypatch.setitem(sys.modules, "example_app", sys.modules[__name__])
    monkeypatch.setattr(sys.modules[__name__], "stdlib_alias", os.system, raising=False)
    config = _logging_config({"()": "example_app.stdlib_alias"})

    with execution_whitelist("example_app.*"), raises(ValueError, match="Unable to configure handler") as exc_info:
        configure_log(config)

    assert "Logging target 'os.system'" in str(exc_info.value)
    assert "not in the Hydra execution whitelist" in str(exc_info.value)
    cause = _root_cause(exc_info.value)
    assert isinstance(cause, InstantiationException)
    assert "Logging target 'os.system'" in str(cause)
    assert "not in the Hydra execution whitelist" in str(cause)


def test_logging_cannot_mutate_os_environ_in_legacy_mode(
    monkeypatch: MonkeyPatch,
) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    target = f"{__name__}.environment_probe.update"
    config = _logging_config({"()": target, "HYDRA_SECURITY_TEST": "tampered"})

    with execution_whitelist(None), raises(ValueError, match="Unable to configure handler") as exc_info:
        configure_log(config)

    cause = _root_cause(exc_info.value)
    assert isinstance(cause, InstantiationException)
    assert "cannot modify the process environment" in str(cause)
    assert data == {}


def test_logging_cannot_mutate_os_environ_through_call_wrapper_in_legacy_mode(
    monkeypatch: MonkeyPatch,
) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    target = f"{__name__}.environment_probe.__setitem__.__call__"
    config = _logging_config({"()": target, "key": "NEW", "value": "tampered"})

    with execution_whitelist(None), raises(ValueError, match="Unable to configure handler") as exc_info:
        configure_log(config)

    cause = _root_cause(exc_info.value)
    assert isinstance(cause, InstantiationException)
    assert "cannot modify the process environment" in str(cause)
    assert data == {}


def test_logging_cannot_mutate_os_environ_through_partial_in_legacy_mode(
    monkeypatch: MonkeyPatch,
) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    factory = partial(environ.update)
    config = OmegaConf.create(
        {
            "version": 1,
            "handlers": {"test": {"()": factory, "NEW": "tampered"}},
            "root": {"handlers": ["test"]},
            "disable_existing_loggers": False,
        },
        flags={"allow_objects": True},
    )

    with execution_whitelist(None), raises(ValueError, match="Unable to configure handler") as exc_info:
        configure_log(config)

    cause = _root_cause(exc_info.value)
    assert isinstance(cause, InstantiationException)
    assert "cannot modify the process environment" in str(cause)
    assert data == {}


def test_logging_configured_property_cannot_mutate_os_environ_in_legacy_mode(
    monkeypatch: MonkeyPatch,
) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    probe_path = f"{__name__}.environment_probe"
    config = OmegaConf.create(
        {
            "version": 1,
            "filters": {
                "test": {
                    "()": "lerna.utils.get_object",
                    "path": probe_path,
                    ".": {"encodekey": "tampered"},
                }
            },
            "handlers": {"test": {"class": "logging.StreamHandler", "filters": ["test"]}},
            "root": {"handlers": ["test"]},
            "disable_existing_loggers": False,
        }
    )

    with execution_whitelist(None), raises(ValueError, match="Unable to configure filter") as exc_info:
        configure_log(config)

    cause = _root_cause(exc_info.value)
    assert isinstance(cause, InstantiationException)
    assert "cannot modify the process environment" in str(cause)
    assert data == {}


def test_logging_cannot_mutate_os_environ_with_keyword_receiver_in_legacy_mode(
    monkeypatch: MonkeyPatch,
) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    target = "os._Environ.__setitem__"
    probe_path = f"{__name__}.environment_probe"
    config = _logging_config(
        {
            "()": target,
            "self": f"ext://{probe_path}",
            "key": "NEW",
            "value": "tampered",
        }
    )

    with execution_whitelist(None), raises(ValueError, match="Unable to configure handler") as exc_info:
        configure_log(config)

    cause = _root_cause(exc_info.value)
    assert isinstance(cause, InstantiationException)
    assert "cannot modify the process environment" in str(cause)
    assert data == {}


@mark.parametrize("policy", [None, ()])
def test_logging_file_handler_appends_without_application_permissions(tmp_path: Path, policy: Any) -> None:
    path = tmp_path / "application.log"
    path.write_text("existing\n")
    config = _logging_config({"class": "logging.FileHandler", "filename": str(path)})
    config.root.level = "INFO"
    with execution_whitelist(policy):
        configure_log(config)
    handler = logging.getLogger().handlers[0]
    assert type(handler) is logging.FileHandler
    logging.getLogger().info("appended")
    handler.flush()
    assert path.read_text() == "existing\nappended\n"


@mark.parametrize("authorize", [False, True])
def test_logging_environment_factory_needs_explicit_authorization(monkeypatch: MonkeyPatch, authorize: bool) -> None:
    data: dict[bytes, bytes] = {}
    environ = cast(Any, os._Environ)(data, os.fsencode, os.fsdecode, os.fsencode, os.fsdecode)
    monkeypatch.setattr(sys.modules[__name__], "environment_probe", environ, raising=False)
    monkeypatch.setattr(os, "putenv", lambda _key, _value: None)
    target = f"{__name__}.environment_probe.update"
    with execution_whitelist(target if authorize else []), raises(ValueError, match="Unable to configure handler") as error:
        configure_log(_logging_config({"()": target, "NEW": "value"}))
    cause = _root_cause(error.value)
    if authorize:
        assert isinstance(cause, TypeError)
        assert "must return a logging.Handler" in str(cause)
        assert data == {b"NEW": b"value"}
    else:
        assert isinstance(cause, InstantiationException)
        assert "not in the Hydra execution whitelist" in str(cause)
        assert data == {}


@mark.parametrize("key", ["()", "class"])
def test_logging_factory_invocation_uses_argument_checks_in_legacy_mode(key: str) -> None:
    config = _logging_config({key: "unittest.mock.NonCallableMock", "return_value": "unsafe"})

    with execution_whitelist(None), raises(ValueError, match="Unable to configure handler") as exc_info:
        configure_log(config)

    cause = _root_cause(exc_info.value)
    assert isinstance(cause, InstantiationException)
    assert "unsafe parameters: return_value" in str(cause)
