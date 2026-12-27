# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import copy
import os
import re
import sys
import warnings
from collections.abc import MutableSequence
from textwrap import dedent
from typing import Any, NoReturn

from omegaconf import Container, DictConfig, ListConfig, OmegaConf, flag_override, open_dict
from omegaconf._utils import _get_value, split_key
from omegaconf.errors import (
    ConfigAttributeError,
    ConfigKeyError,
    MissingMandatoryValue,
    OmegaConfBaseException,
)
from omegaconf.omegaconf import _select_one

from lerna._internal.config_repository import (
    CachingConfigRepository,
    ConfigRepository,
    IConfigRepository,
)
from lerna._internal.defaults_list import DefaultsList, create_defaults_list
from lerna._internal.omegaconf_compat import _matches_deletion
from lerna._internal.override_aliases import OverrideAliases
from lerna.conf import ConfigSourceInfo
from lerna.core.config_loader import ConfigLoader
from lerna.core.config_search_path import ConfigSearchPath
from lerna.core.default_element import ConfigDefault, ResultDefault
from lerna.core.object_type import ObjectType
from lerna.core.override_parser.overrides_parser import OverridesParser
from lerna.core.override_parser.types import ListExtensionOverrideValue, ListOperationType, Override, OverrideType, ValueType
from lerna.core.utils import JobRuntime
from lerna.errors import ConfigCompositionException, HydraException, MissingConfigException, OverrideParseException
from lerna.plugins.config_source import ConfigLoadError, ConfigResult, ConfigSource
from lerna.provenance import CompositionResult, _CompositionTracker
from lerna.types import RunMode

from .deprecation_warning import deprecation_warning

# Try to import Rust bindings for accelerated compose
try:
    import lerna.lerna as _rs
    from lerna._internal.core_plugins import pkg_helper, structured_helper

    _HAS_RUST = True
    _HAS_HYBRID_REPO = hasattr(_rs, "RustHybridConfigRepository")
except ImportError:
    _HAS_RUST = False
    _HAS_HYBRID_REPO = False


class ConfigLoaderImpl(ConfigLoader):
    """
    Configuration loader
    """

    def __init__(
        self,
        config_search_path: ConfigSearchPath,
    ) -> None:
        self.config_search_path = config_search_path
        self.repository = ConfigRepository(config_search_path=config_search_path)
        self._active_repository: IConfigRepository | None = None

    def get_override_aliases(self, config_name: str | None) -> OverrideAliases:
        if config_name is None:
            return OverrideAliases()
        loaded = self.repository.load_config(config_name)
        if loaded is None:
            return OverrideAliases()
        if not isinstance(loaded.config, DictConfig):
            raise ConfigCompositionException(f"primary config '{config_name}' must be a DictConfig, got {type(loaded.config).__name__}")
        primary = ConfigDefault(path=config_name, primary=True)
        primary.update_parent(parent_base_dir="", parent_package="")
        primary.set_package_header(loaded.header["package"])
        if primary.get_final_package() != "":
            return OverrideAliases()
        return OverrideAliases.from_config(loaded.config)

    def parse_overrides(self, config_name: str | None, overrides: list[str], alias_start: int = 0) -> list[Override]:
        aliases = self.get_override_aliases(config_name)
        expanded = overrides[:alias_start] + [aliases.expand(value) for value in overrides[alias_start:]]
        try:
            parsed = OverridesParser.create().parse_overrides(expanded)
        except OverrideParseException as e:
            index = expanded.index(e.override)
            if expanded[index] != overrides[index]:
                raise OverrideParseException(
                    override=overrides[index],
                    message=f"{e}\nAlias expansion: {overrides[index]!r} -> {expanded[index]!r}",
                ) from e
            raise
        for original, override in zip(overrides, parsed):
            if original != override.input_line:
                override.original_input_line = original
        return parsed

    @staticmethod
    def _alias_error_context(parsed_overrides: list[Override]) -> str:
        changes = [f"  {v.original_input_line!r} -> {v.input_line!r}" for v in parsed_overrides if v.original_input_line is not None]
        return "\nAlias expansion:\n" + "\n".join(changes) if changes else ""

    def get_mode(
        self,
        config_name: str | None,
        overrides: list[str],
        parsed_overrides: list[Override] | None = None,
    ) -> Any:
        mode: Any = None
        mode_override_found = False
        assert parsed_overrides is not None, "parsed_overrides must be provided"
        for override in parsed_overrides:
            key = split_key(override.key_or_group)
            if override.package is not None or key not in (
                ["hydra"],
                ["hydra", "mode"],
            ):
                continue

            if override.is_sweep_override():
                raise ConfigCompositionException("Sweeping over Hydra's configuration is not supported")

            value = override.value()
            if key == ["hydra"]:
                if not isinstance(value, dict) or "mode" not in value:
                    continue
                value = value["mode"]

            mode = value
            mode_override_found = True

        if mode_override_found:
            try:
                return OmegaConf.create({"mode": mode}).mode
            except OmegaConfBaseException as e:
                raise ConfigCompositionException("hydra.mode command-line override must be resolvable without config composition") from e

        return self._get_primary_mode(config_name)

    def _get_primary_mode(self, config_name: str | None) -> Any:
        if config_name is None:
            return None

        loaded = self.repository.load_config(config_name)
        if loaded is None:
            return None

        primary = ConfigDefault(path=config_name, primary=True)
        primary.update_parent(parent_base_dir="", parent_package="")
        primary.set_package_header(loaded.header["package"])
        if primary.get_final_package() != "":
            return None

        try:
            mode = OmegaConf.select(
                loaded.config,
                "hydra.mode",
                throw_on_resolution_failure=True,
            )
        except OmegaConfBaseException as e:
            raise ConfigCompositionException("hydra.mode must be resolvable from the primary config without composing its defaults list") from e
        return mode

    @staticmethod
    def validate_sweep_overrides_legal(
        overrides: list[Override],
        run_mode: RunMode,
        from_shell: bool,
    ) -> None:
        for x in overrides:
            if x.is_sweep_override():
                if run_mode == RunMode.MULTIRUN:
                    if x.is_hydra_override():
                        raise ConfigCompositionException(f"Sweeping over Hydra's configuration is not supported : '{x.input_line}'")
                elif run_mode == RunMode.RUN:
                    if x.value_type == ValueType.SIMPLE_CHOICE_SWEEP:
                        vals = "value1,value2"
                        if from_shell:
                            example_override = f"key=\\'{vals}\\'"
                        else:
                            example_override = f"key='{vals}'"

                        msg = dedent(
                            f"""\
                            Ambiguous value for argument '{x.input_line}'
                            1. To use it as a list, use key=[value1,value2]
                            2. To use it as string, quote the value: {example_override}
                            3. To sweep over it, add --multirun to your command line"""
                        )
                        raise ConfigCompositionException(msg)
                    else:
                        raise ConfigCompositionException(f"Sweep parameters '{x.input_line}' requires --multirun")
                else:
                    assert False

    def _missing_config_error(self, config_name: str | None, msg: str, with_search_path: bool) -> None:
        def add_search_path() -> str:
            descs = []
            for src in self.repository.get_sources():
                if src.provider != "schema":
                    descs.append(f"\t{src!r}")
            lines = "\n".join(descs)

            if with_search_path:
                return msg + "\nSearch path:" + f"\n{lines}"
            else:
                return msg

        raise MissingConfigException(missing_cfg_file=config_name, message=add_search_path())

    def ensure_main_config_source_available(self) -> None:
        for source in self.get_sources():
            # if specified, make sure main config search path exists
            if source.provider == "main" and not source.available():
                if source.scheme() == "pkg":
                    if source.path == "":
                        msg = "Primary config module is empty.\nSpecify an importable regular Python package containing configs."
                    else:
                        msg = f"Primary config module '{source.path}' not found.\nCheck that it's an importable regular Python package containing configs."
                else:
                    msg = f"Primary config directory not found.\nCheck that the config directory '{source.path}' exists and readable"

                self._missing_config_error(config_name=None, msg=msg, with_search_path=False)

    def load_configuration(
        self,
        config_name: str | None,
        overrides: list[str],
        run_mode: RunMode,
        from_shell: bool = True,
        validate_sweep_overrides: bool = True,
        skip_missing_defaults: bool = False,
    ) -> DictConfig:
        return self._load_configuration(
            config_name=config_name,
            overrides=overrides,
            run_mode=run_mode,
            from_shell=from_shell,
            validate_sweep_overrides=validate_sweep_overrides,
            skip_missing_defaults=skip_missing_defaults,
            activate_config_repository=False,
        )

    def load_configuration_with_provenance(
        self,
        config_name: str | None,
        overrides: list[str],
        run_mode: RunMode,
        from_shell: bool = True,
        validate_sweep_overrides: bool = True,
    ) -> tuple[DictConfig, CompositionResult]:
        tracker = _CompositionTracker()
        cfg = self._load_configuration(
            config_name=config_name,
            overrides=overrides,
            run_mode=run_mode,
            from_shell=from_shell,
            validate_sweep_overrides=validate_sweep_overrides,
            skip_missing_defaults=False,
            activate_config_repository=False,
            provenance_tracker=tracker,
        )
        return cfg, tracker.result(cfg)

    def _load_configuration(
        self,
        config_name: str | None,
        overrides: list[str],
        run_mode: RunMode,
        from_shell: bool,
        validate_sweep_overrides: bool,
        skip_missing_defaults: bool,
        activate_config_repository: bool,
        provenance_tracker: _CompositionTracker | None = None,
        parsed_overrides: list[Override] | None = None,
    ) -> DictConfig:
        if parsed_overrides is None:
            self.ensure_main_config_source_available()
            parsed_overrides = self.parse_overrides(config_name, overrides)
        try:
            return self._load_configuration_impl(
                config_name=config_name,
                overrides=overrides,
                run_mode=run_mode,
                from_shell=from_shell,
                validate_sweep_overrides=validate_sweep_overrides,
                skip_missing_defaults=skip_missing_defaults,
                activate_config_repository=activate_config_repository,
                provenance_tracker=provenance_tracker,
                parsed_overrides=parsed_overrides,
            )
        except (HydraException, ValueError) as e:
            context = self._alias_error_context(parsed_overrides)
            if context:
                message = f"{e}{context}"
                e.args = (message,)
                if isinstance(e, OverrideParseException):
                    e.message = message
            raise
        except OmegaConfBaseException as e:
            context = self._alias_error_context(parsed_overrides)
            if context:
                raise ConfigCompositionException(f"{e}{context}") from e
            raise ConfigCompositionException().with_traceback(sys.exc_info()[2]) from e

    def _process_config_searchpath(
        self,
        config_name: str | None,
        parsed_overrides: list[Override],
        repo: CachingConfigRepository,
    ) -> None:
        if config_name is not None:
            loaded = repo.load_config(config_path=config_name)
            primary_config: Container
            if loaded is None:
                primary_config = OmegaConf.create()
            else:
                primary_config = loaded.config
        else:
            primary_config = OmegaConf.create()

        if not OmegaConf.is_dict(primary_config):
            raise ConfigCompositionException(f"primary config '{config_name}' must be a DictConfig, got {type(primary_config).__name__}")

        def is_searchpath_override(v: Override) -> bool:
            return (
                v.type in (OverrideType.CHANGE, OverrideType.EXTEND_LIST)
                and v.package is None
                and split_key(v.key_or_group) == ["hydra", "searchpath"]
            )

        override = None
        for v in parsed_overrides:
            if is_searchpath_override(v):
                override = v.value()
                break

        searchpath = OmegaConf.select(primary_config, "hydra.searchpath")
        if override is not None:
            provider = "hydra.searchpath in command-line"
            searchpath = override
        else:
            provider = "hydra.searchpath in main"

        def _err() -> NoReturn:
            raise ConfigCompositionException(f"hydra.searchpath must be a list of strings. Got: {searchpath}")

        if searchpath is None:
            return

        # validate hydra.searchpath.
        # Note that we cannot rely on OmegaConf validation here because we did not yet merge with the Hydra schema node
        if not isinstance(searchpath, MutableSequence):
            _err()
        for v in searchpath:
            if not isinstance(v, str):
                _err()

        new_csp = copy.deepcopy(self.config_search_path)
        schema = new_csp.get_path().pop(-1)
        assert schema.provider == "schema"
        for sp in searchpath:
            new_csp.append(provider=provider, path=sp)
        new_csp.append("schema", "structured://")
        repo.initialize_sources(new_csp)

        for source in repo.get_sources():
            if not source.available():
                warnings.warn(
                    category=UserWarning,
                    message=(f"provider={source.provider}, path={source.path} is not available."),
                )

    def _parse_overrides_and_create_caching_repo(
        self,
        config_name: str | None,
        overrides: list[str],
        parsed_overrides: list[Override] | None = None,
    ) -> tuple[list[Override], CachingConfigRepository]:
        if parsed_overrides is None:
            parsed_overrides = self.parse_overrides(config_name, overrides)
        caching_repo = CachingConfigRepository(self.repository)
        self._process_config_searchpath(config_name, parsed_overrides, caching_repo)
        return parsed_overrides, caching_repo

    def _load_configuration_impl(
        self,
        config_name: str | None,
        overrides: list[str],
        run_mode: RunMode,
        from_shell: bool = True,
        validate_sweep_overrides: bool = True,
        skip_missing_defaults: bool = False,
        activate_config_repository: bool = False,
        provenance_tracker: _CompositionTracker | None = None,
        parsed_overrides: list[Override] | None = None,
    ) -> DictConfig:
        from lerna import __version__, version

        self.ensure_main_config_source_available()
        parsed_overrides, caching_repo = self._parse_overrides_and_create_caching_repo(config_name, overrides, parsed_overrides)

        if validate_sweep_overrides:
            self.validate_sweep_overrides_legal(overrides=parsed_overrides, run_mode=run_mode, from_shell=from_shell)

        defaults_list = create_defaults_list(
            repo=caching_repo,
            config_name=config_name,
            overrides_list=parsed_overrides,
            prepend_hydra=True,
            skip_missing=skip_missing_defaults or run_mode == RunMode.MULTIRUN,
        )

        config_overrides = defaults_list.config_overrides

        if provenance_tracker is not None:
            for default in defaults_list.defaults:
                if default.override_key is not None:
                    group = default.override_key.split("@", 1)[0]
                    provenance_tracker.set_available_options(group, caching_repo.get_group_options(group))

        cfg = self._compose_config_from_defaults_list(
            defaults=defaults_list.defaults,
            repo=caching_repo,
            provenance_tracker=provenance_tracker,
        )

        # Set config root to struct mode.
        # Note that this will close any dictionaries (including dicts annotated as dict[K, V].
        # One must use + to add new fields to them.
        OmegaConf.set_struct(cfg, True)

        # The Hydra node should not be read-only even if the root config is read-only.
        OmegaConf.set_readonly(cfg.hydra, False)

        # Apply defaults-list _patch_ operations before user CLI overrides.
        ConfigLoaderImpl._apply_overrides_to_config(
            defaults_list.config_patch_overrides,
            cfg,
            provenance_tracker=provenance_tracker,
            origin="patch",
        )

        # Apply command line overrides after enabling strict flag
        alias_definitions = OmegaConf.to_container(cfg.hydra.aliases, resolve=False)
        with flag_override(cfg.hydra.aliases, "readonly", True):
            try:
                ConfigLoaderImpl._apply_overrides_to_config(
                    config_overrides,
                    cfg,
                    provenance_tracker=provenance_tracker,
                    origin="cli",
                )
            except ConfigCompositionException as e:
                if isinstance(e.__cause__, OmegaConfBaseException) and split_key(e.__cause__.full_key or "")[:2] == ["hydra", "aliases"]:
                    raise ConfigCompositionException(
                        "hydra.aliases can only be defined in the primary config; command-line overrides cannot change them"
                    ) from e
                raise
        definitions = OmegaConf.select(cfg, "hydra.aliases")
        if definitions is None or OmegaConf.to_container(definitions, resolve=False) != alias_definitions:
            raise ConfigCompositionException("hydra.aliases can only be defined in the primary config; command-line overrides cannot change them")
        app_overrides = []
        for override in parsed_overrides:
            if override.is_hydra_override():
                cfg.hydra.overrides.hydra.append(override.input_line)
            else:
                cfg.hydra.overrides.task.append(override.input_line)
                app_overrides.append(override)

        with open_dict(cfg.hydra):
            cfg.hydra.runtime.choices.update(defaults_list.overrides.known_choices)
            for key in cfg.hydra.job.env_copy:
                cfg.hydra.job.env_set[key] = os.environ[key]

        cfg.hydra.runtime.version = __version__
        version_base = version.getbase()
        # Convert Version object to string for OmegaConf compatibility
        if version_base is not None and not isinstance(version_base, str):
            version_base = str(version_base)
        cfg.hydra.runtime.version_base = version_base
        cfg.hydra.runtime.cwd = os.getcwd()

        cfg.hydra.runtime.config_sources = [ConfigSourceInfo(path=x.path, schema=x.scheme(), provider=x.provider) for x in caching_repo.get_sources()]

        if "name" not in cfg.hydra.job:
            cfg.hydra.job.name = JobRuntime().get("name")

        cfg.hydra.job.override_dirname = get_overrides_dirname(
            overrides=app_overrides,
            kv_sep=cfg.hydra.job.config.override_dirname.kv_sep,
            item_sep=cfg.hydra.job.config.override_dirname.item_sep,
            exclude_keys=cfg.hydra.job.config.override_dirname.exclude_keys,
        )
        cfg.hydra.job.config_name = config_name

        if activate_config_repository:
            self._active_repository = caching_repo

        return cfg

    def load_sweep_config(self, master_config: DictConfig, sweep_overrides: list[str]) -> DictConfig:
        # Recreate the config for this sweep instance with the appropriate overrides
        overrides = OmegaConf.to_container(master_config.hydra.overrides.hydra)
        assert isinstance(overrides, list)
        overrides = overrides + sweep_overrides
        # Sweep overrides are already expanded in the master config. Do not
        # expand again: a target may also happen to be another alias name.
        sweep_config = self._load_configuration(
            config_name=master_config.hydra.job.config_name,
            overrides=overrides,
            run_mode=RunMode.RUN,
            from_shell=True,
            validate_sweep_overrides=True,
            skip_missing_defaults=False,
            activate_config_repository=False,
            parsed_overrides=OverridesParser.create().parse_overrides(overrides),
        )
        # Copy old config cache to ensure we get the same resolved values (for things
        # like timestamps etc). Since `oc.env` does not cache environment variables
        # (but the deprecated `env` resolver did), the entire config should be copied
        OmegaConf.copy_cache(from_config=master_config, to_config=sweep_config)

        ConfigLoaderImpl._ensure_sweep_config_controller_unchanged(
            master_config=master_config,
            sweep_config=sweep_config,
        )

        return sweep_config

    @staticmethod
    def _ensure_sweep_config_controller_unchanged(master_config: DictConfig, sweep_config: DictConfig) -> None:
        controller_groups = (
            ("hydra/launcher", "launcher"),
            ("hydra/sweeper", "sweeper"),
        )
        master_choices = master_config.hydra.runtime.choices
        sweep_choices = sweep_config.hydra.runtime.choices
        for group, node in controller_groups:
            master_choice = master_choices.get(group)
            sweep_choice = sweep_choices.get(group)
            if master_choice != sweep_choice:
                raise ConfigCompositionException(
                    f"'{group}' must be selected before the sweep starts, "
                    f"but a swept job config changed it from "
                    f"'{master_choice}' to '{sweep_choice}'. Select it in "
                    "the primary config or from the command line."
                )

            structural_equality = getattr(OmegaConf, "structural_equality", None)
            unchanged = (
                structural_equality(master_config.hydra[node], sweep_config.hydra[node])
                if structural_equality is not None
                else OmegaConf.to_container(master_config.hydra[node], resolve=False)
                == OmegaConf.to_container(sweep_config.hydra[node], resolve=False)
            )
            if not unchanged:
                raise ConfigCompositionException(
                    f"'hydra.{node}' must be configured before the sweep starts, "
                    "but a swept job config changed it. Configure it in the "
                    "primary config or from the command line."
                )

    def get_search_path(self) -> ConfigSearchPath:
        return self.config_search_path

    @staticmethod
    def _resolved_list_value(cfg: DictConfig, key: str, value: Any) -> Any:
        comparison_cfg = copy.deepcopy(cfg)
        comparison_list = OmegaConf.select(comparison_cfg, key, throw_on_missing=True)
        assert isinstance(comparison_list, ListConfig)
        comparison_list.append(value)
        resolved = comparison_list[-1]
        if OmegaConf.is_config(resolved):
            return OmegaConf.to_container(resolved, resolve=True)
        return resolved

    @staticmethod
    def _absolute_interpolation_path(destination: str, interpolation: str) -> str:
        path = interpolation[2:-1]
        if not path.startswith("."):
            return path

        relative = len(path) - len(path.lstrip("."))
        suffix = path[relative:]
        parent_parts = destination.split(".")[:-1]
        keep = len(parent_parts) - relative + 1
        keep = max(keep, 0)
        return ".".join(parent_parts[:keep] + ([suffix] if suffix else []))

    @staticmethod
    def _copy_with_source_interpolations(value: Any, source_path: str) -> Any:
        relative_pattern = re.compile(r"\$\{(\.+)([^{}]+)\}")

        def copy_value(item: Any, item_path: str) -> Any:
            if isinstance(item, DictConfig):
                return {key: copy_value(node, f"{item_path}.{key}") for key, node in item.items_ex(resolve=False)}
            if isinstance(item, ListConfig):
                return [copy_value(node, f"{item_path}.{index}") for index, node in enumerate(item._iter_ex(resolve=False))]
            raw = item._value() if hasattr(item, "_value") else item
            if not isinstance(raw, str):
                return copy.deepcopy(raw)

            def replace(match: re.Match[str]) -> str:
                return "${" + ConfigLoaderImpl._absolute_interpolation_path(item_path, "${" + match.group(1) + match.group(2) + "}") + "}"

            return relative_pattern.sub(replace, raw)

        return copy_value(value, source_path)

    @staticmethod
    def _apply_overrides_to_config(
        overrides: list[Override],
        cfg: DictConfig,
        provenance_tracker: _CompositionTracker | None = None,
        origin: str = "cli",
    ) -> None:
        for override in overrides:
            if override.package is not None:
                raise ConfigCompositionException(
                    f"Override {override.input_line} looks like a config group override, but config group '{override.key_or_group}' does not exist."
                )

            key = override.key_or_group
            value = override.value()
            provenance_state = provenance_tracker.before_override(override, cfg) if provenance_tracker is not None else None
            try:
                if override.is_delete():
                    try:
                        parent, node_key, node = cfg._select_impl(
                            key,
                            throw_on_missing=False,
                            throw_on_resolution_failure=True,
                        )
                    except TypeError:
                        # A scalar parent or non-integer list index cannot
                        # contain the target (ConfigTypeError is a TypeError).
                        parent, node_key, node = None, None, None

                    if parent is None or node is None:
                        raise ConfigCompositionException(f"Could not delete from config. '{override.key_or_group}' does not exist.")
                    config_val_for_match = "???" if node._is_missing() else _get_value(node)
                    if override.value_type is not None and not _matches_deletion(config_val_for_match, value):
                        raise ConfigCompositionException(
                            f"Could not delete from config. The value of '{override.key_or_group}' is {config_val_for_match} and not {value}."
                        )

                    with open_dict(cfg):
                        assert node_key is not None
                        _, delete_key = _select_one(parent, node_key, throw_on_missing=False)
                        del parent[delete_key]

                elif override.is_add():
                    if OmegaConf.select(cfg, key, throw_on_missing=False) is None or isinstance(value, (dict, list)):
                        OmegaConf.update(cfg, key, value, merge=True, force_add=True)
                    else:
                        assert override.input_line is not None
                        raise ConfigCompositionException(
                            dedent(
                                f"""\
                        Could not append to config. An item is already at '{override.key_or_group}'.
                        Either remove + prefix: '{override.input_line[1:]}'
                        Or add a second + to add or override '{override.key_or_group}': '+{override.input_line}'
                        """
                            )
                        )
                elif override.is_force_add():
                    OmegaConf.update(cfg, key, value, merge=True, force_add=True)
                elif override.is_list_extend():
                    # Extract value from ListExtensionOverrideValue if needed
                    extend_value = value.values if isinstance(value, ListExtensionOverrideValue) else value
                    assert isinstance(extend_value, list)
                    config_val = OmegaConf.select(cfg, key, throw_on_missing=True)
                    if not OmegaConf.is_list(config_val):
                        if override.list_operation == ListOperationType.EXTEND_FROM:
                            source_expression = extend_value[0]
                            assert isinstance(source_expression, str)
                            source_path = ConfigLoaderImpl._absolute_interpolation_path(key, source_expression)
                            raise ConfigCompositionException(f"Cannot extend list from source '{source_path}': destination '{key}' is not a list.")
                        raise ConfigCompositionException(
                            f"Could not append to config list. The existing value of '{override.key_or_group}' is {config_val} which is not a list."
                        )
                    # Apply the appropriate list operation based on override.list_operation
                    list_op = override.list_operation
                    if list_op is None or list_op == ListOperationType.APPEND:
                        # Default behavior: append items to end
                        config_val.extend(extend_value)
                    elif list_op == ListOperationType.PREPEND:
                        # Insert items at beginning
                        for i, item in enumerate(extend_value):
                            config_val.insert(i, item)
                    elif list_op == ListOperationType.INSERT:
                        # Insert item at specified index
                        idx = override.list_index if override.list_index is not None else 0
                        if idx < 0:
                            idx = len(config_val) + idx + 1
                        for i, item in enumerate(extend_value):
                            config_val.insert(idx + i, item)
                    elif list_op == ListOperationType.REMOVE_AT:
                        # Remove item at specified index
                        idx = override.list_index if override.list_index is not None else 0
                        if idx < 0:
                            idx = len(config_val) + idx
                        if 0 <= idx < len(config_val):
                            del config_val[idx]
                        else:
                            raise ConfigCompositionException(
                                f"Cannot remove item at index {idx} from list '{override.key_or_group}' (length={len(config_val)})"
                            )
                    elif list_op == ListOperationType.DELETE_SLICE:
                        start = override.list_index if override.list_index is not None else 0
                        stop = override.list_end_index
                        normalized_start, normalized_stop, _ = slice(start, stop).indices(len(config_val))
                        for index in range(normalized_stop - 1, normalized_start - 1, -1):
                            del config_val[index]
                    elif list_op == ListOperationType.REMOVE_VALUE:
                        # Remove first occurrence of value
                        for val in extend_value:
                            try:
                                # Find and remove the value
                                for i, item in enumerate(config_val):
                                    if item == val:
                                        del config_val[i]
                                        break
                            except ValueError:
                                raise ConfigCompositionException(f"Cannot remove value {val!r} from list '{override.key_or_group}': value not found")
                    elif list_op == ListOperationType.CLEAR:
                        # Clear all items from the list
                        config_val.clear()
                    elif list_op == ListOperationType.APPEND_UNIQUE:
                        resolved_existing = [OmegaConf.to_container(item, resolve=True) if OmegaConf.is_config(item) else item for item in config_val]
                        for item in extend_value:
                            resolved_item = ConfigLoaderImpl._resolved_list_value(cfg, key, item)
                            if resolved_item not in resolved_existing:
                                config_val.append(item)
                                resolved_existing.append(resolved_item)
                    elif list_op == ListOperationType.REMOVE_ALL:
                        for value_to_remove in extend_value:
                            resolved_value = ConfigLoaderImpl._resolved_list_value(cfg, key, value_to_remove)
                            for index in range(len(config_val) - 1, -1, -1):
                                item = config_val[index]
                                resolved_item = OmegaConf.to_container(item, resolve=True) if OmegaConf.is_config(item) else item
                                if resolved_item == resolved_value:
                                    del config_val[index]
                    elif list_op == ListOperationType.EXTEND_FROM:
                        source_expression = extend_value[0]
                        assert isinstance(source_expression, str)
                        source_path = ConfigLoaderImpl._absolute_interpolation_path(key, source_expression)
                        source_missing = object()
                        try:
                            source = OmegaConf.select(cfg, source_path, default=source_missing, throw_on_missing=True)
                        except MissingMandatoryValue as ex:
                            raise ConfigCompositionException(
                                f"Cannot extend list at destination '{key}': source '{source_path}' is a mandatory missing value."
                            ) from ex
                        if source is source_missing:
                            raise ConfigCompositionException(f"Cannot extend list: source '{source_path}' for destination '{key}' does not exist.")
                        if not isinstance(source, ListConfig):
                            raise ConfigCompositionException(f"Cannot extend list: source '{source_path}' for destination '{key}' is not a list.")
                        snapshot = [
                            ConfigLoaderImpl._copy_with_source_interpolations(source._get_node(index), f"{source_path}.{index}")
                            for index in range(len(source))
                        ]
                        config_val.extend(snapshot)
                else:
                    try:
                        OmegaConf.update(cfg, key, value, merge=True)
                    except (ConfigAttributeError, ConfigKeyError) as ex:
                        raise ConfigCompositionException(
                            f"Could not override '{override.key_or_group}'.\nTo append to your config use +{override.input_line}"
                        ) from ex
                if provenance_tracker is not None and provenance_state is not None:
                    provenance_tracker.after_override(override, cfg, origin, provenance_state)
            except OmegaConfBaseException as ex:
                raise ConfigCompositionException(f"Error merging override {override.input_line}").with_traceback(sys.exc_info()[2]) from ex

    def _load_single_config(self, default: ResultDefault, repo: IConfigRepository) -> ConfigResult:
        config_path = default.config_path

        assert config_path is not None
        ret = repo.load_config(config_path=config_path)
        assert ret is not None

        if not OmegaConf.is_config(ret.config):
            raise ValueError(f"Config {config_path} must be an OmegaConf config, got {type(ret.config).__name__}")

        if not ret.is_schema_source:
            schema = None
            try:
                schema_source = repo.get_schema_source()
                cname = ConfigSource._normalize_file_name(filename=config_path)
                schema = schema_source.load_config(cname)
            except ConfigLoadError:
                # schema not found, ignore
                pass

            if schema is not None:
                try:
                    url = "https://hydra.cc/docs/1.2/upgrades/1.0_to_1.1/automatic_schema_matching"
                    if "defaults" in schema.config:
                        raise ConfigCompositionException(
                            dedent(
                                f"""\
                            '{config_path}' is validated against ConfigStore schema with the same name.
                            This behavior is deprecated in Hydra 1.1 and will be removed in Hydra 1.2.
                            In addition, the automatically matched schema contains a defaults list.
                            This combination is no longer supported.
                            See {url} for migration instructions."""
                            )
                        )
                    else:
                        deprecation_warning(
                            dedent(
                                f"""\

                                '{config_path}' is validated against ConfigStore schema with the same name.
                                This behavior is deprecated in Hydra 1.1 and will be removed in Hydra 1.2.
                                See {url} for migration instructions."""
                            ),
                            stacklevel=11,
                        )

                    # if primary config has a hydra node, remove it during validation and add it back.
                    # This allows overriding Hydra's configuration without declaring it's node
                    # in the schema of every primary config
                    hydra = None
                    hydra_config_group = default.config_path is not None and default.config_path.startswith("hydra/")
                    config = ret.config
                    if default.primary and isinstance(config, DictConfig) and "hydra" in config and not hydra_config_group:
                        hydra = config.pop("hydra")

                    merged = OmegaConf.merge(schema.config, config)
                    assert isinstance(merged, DictConfig)

                    if hydra is not None:
                        with open_dict(merged):
                            merged.hydra = hydra
                    ret.config = merged
                except OmegaConfBaseException as e:
                    raise ConfigCompositionException(f"Error merging '{config_path}' with schema") from e

                assert isinstance(merged, DictConfig)

        res = self._embed_result_config(ret, default.package)
        if (
            not default.primary
            and config_path != "hydra/config"
            and isinstance(res.config, DictConfig)
            and OmegaConf.select(res.config, "hydra.searchpath") is not None
        ):
            raise ConfigCompositionException(f"In '{config_path}': Overriding hydra.searchpath is only supported from the primary config")

        if (
            not default.primary
            and config_path != "hydra/config"
            and isinstance(res.config, DictConfig)
            and OmegaConf.select(res.config, "hydra.aliases") is not None
        ):
            raise ConfigCompositionException(f"In '{config_path}': hydra.aliases can only be defined in the primary config")

        return res

    @staticmethod
    def _embed_result_config(ret: ConfigResult, package_override: str | None) -> ConfigResult:
        package = ret.header["package"]
        if package_override is not None:
            package = package_override

        if package is not None and package != "":
            cfg = OmegaConf.create()
            OmegaConf.update(cfg, package, ret.config, merge=False)
            ret = copy.copy(ret)
            ret.config = cfg

        return ret

    def list_groups(self, parent_name: str) -> list[str]:
        return self.get_group_options(group_name=parent_name, results_filter=ObjectType.GROUP)

    def get_group_options(
        self,
        group_name: str,
        results_filter: ObjectType | None = ObjectType.CONFIG,
        config_name: str | None = None,
        overrides: list[str] | None = None,
    ) -> list[str]:
        if config_name is None and overrides is None and self._active_repository is not None:
            return self._active_repository.get_group_options(group_name, results_filter)
        if overrides is None:
            overrides = []
        _, caching_repo = self._parse_overrides_and_create_caching_repo(config_name, overrides)
        return caching_repo.get_group_options(group_name, results_filter)

    def _try_rust_compose(
        self,
        defaults: list[ResultDefault],
        repo: IConfigRepository,
    ) -> DictConfig | None:
        """
        Compose config using Rust for performance.

        This is the primary code path. Returns None only if Rust bindings
        are not available, otherwise raises on errors.

        Returns None to fall back to Python when:
        - Rust bindings are not available
        - Structured configs with schema validation are detected
        """
        if not _HAS_RUST:
            return None

        if not _HAS_HYBRID_REPO:
            return None

        # Check if any defaults come from structured source (ConfigStore)
        # Structured configs need Python path for proper schema validation
        for default in defaults:
            if default.config_path is not None:
                # Check if this config exists in ConfigStore
                from lerna.core.config_store import ConfigStore

                cs = ConfigStore.instance()
                path = default.config_path
                if not path.endswith(".yaml"):
                    path = f"{path}.yaml"
                # Use _open to check if path exists in ConfigStore
                if cs._open(path) is not None:
                    # Fall back to Python for proper OmegaConf merge with schema
                    return None

        # Check source types
        sources = repo.get_sources()
        has_pkg_sources = False
        has_structured_sources = False
        for src in sources:
            scheme = src.scheme()
            if scheme == "pkg":
                has_pkg_sources = True
            if scheme == "structured":
                has_structured_sources = True

        # Build source tuples for Rust repo
        source_tuples = []
        for src in sources:
            scheme = src.scheme()
            path = src.path
            if scheme == "file":
                source_tuples.append((src.provider, f"file://{path}"))
            elif scheme == "pkg":
                source_tuples.append((src.provider, f"pkg://{path}"))
            elif scheme == "structured":
                source_tuples.append((src.provider, "structured://"))

        if not source_tuples:
            raise ConfigCompositionException("No config sources available")

        # Create Rust hybrid repo with all callbacks
        rust_repo = _rs.RustHybridConfigRepository(
            source_tuples,
            pkg_loader=pkg_helper.load_pkg_config if has_pkg_sources else None,
            pkg_config_exists=pkg_helper.pkg_config_exists if has_pkg_sources else None,
            pkg_group_exists=pkg_helper.pkg_group_exists if has_pkg_sources else None,
            pkg_list_options=pkg_helper.pkg_list_options if has_pkg_sources else None,
            structured_loader=structured_helper.load_structured_config if has_structured_sources else None,
            structured_config_exists=structured_helper.structured_config_exists if has_structured_sources else None,
            structured_group_exists=structured_helper.structured_group_exists if has_structured_sources else None,
            structured_list_options=structured_helper.structured_list_options if has_structured_sources else None,
        )

        # Compose each default using Rust repo's load_config
        result: Any = {}
        for default in defaults:
            if default.config_path is None:
                continue

            loaded = rust_repo.load_config(default.config_path)
            if loaded is None:
                raise MissingConfigException(
                    missing_cfg_file=default.config_path,
                    message=f"Config not found: {default.config_path}",
                    options=None,
                )

            # Handle string configs like "abc=cde" which OmegaConf treats as {key: None}
            # This matches OmegaConf.create() behavior where a bare string becomes a dict key
            if isinstance(loaded, str):
                loaded = {loaded: None}

            # Remove defaults key if it's a dict
            if isinstance(loaded, dict) and "defaults" in loaded:
                del loaded["defaults"]

            # Merge at package path
            package = default.package
            if package is None or package == "" or package == "_global_":
                # Direct merge or replace
                if isinstance(loaded, dict) and isinstance(result, dict):
                    self._deep_merge_dicts(result, loaded)
                else:
                    # Non-dict configs (lists) replace the result
                    result = loaded
            else:
                # Create nested structure for package
                if not isinstance(result, dict):
                    result = {}
                nested: dict[str, Any] = result
                parts = package.split(".")
                for part in parts[:-1]:
                    if part not in nested:
                        nested[part] = {}
                    nested = nested[part]
                # Set the final key
                if isinstance(loaded, dict) and parts[-1] in nested and isinstance(nested[parts[-1]], dict):
                    self._deep_merge_dicts(nested[parts[-1]], loaded)
                else:
                    nested[parts[-1]] = loaded

        # Convert to OmegaConf DictConfig
        return OmegaConf.create(result)

    @staticmethod
    def _deep_merge_dicts(target: dict, source: dict) -> None:
        """Deep merge source dict into target dict."""
        if not isinstance(source, dict):
            # If source is not a dict, we can't merge - just return
            return
        for key, value in source.items():
            if key in target and isinstance(target[key], dict) and isinstance(value, dict):
                ConfigLoaderImpl._deep_merge_dicts(target[key], value)
            else:
                target[key] = value

    @staticmethod
    def _strip_defaults(cfg: Any) -> None:
        """Remove defaults lists from all nodes in a config."""
        if isinstance(cfg, DictConfig):
            if cfg._is_missing() or cfg._is_none():
                return
            with flag_override(cfg, ["readonly", "struct"], False):
                if cfg._get_flag("HYDRA_REMOVE_TOP_LEVEL_DEFAULTS"):
                    cfg._set_flag("HYDRA_REMOVE_TOP_LEVEL_DEFAULTS", None)
                    cfg.pop("defaults", None)
            for _key, value in cfg.items_ex(resolve=False):
                ConfigLoaderImpl._strip_defaults(value)

    def _compose_config_from_defaults_list(
        self,
        defaults: list[ResultDefault],
        repo: IConfigRepository,
        provenance_tracker: _CompositionTracker | None = None,
    ) -> DictConfig:
        # Try Rust-accelerated compose first
        rust_result = self._try_rust_compose(defaults, repo)
        if rust_result is not None:
            if provenance_tracker is not None:
                for default in defaults:
                    assert default.config_path is not None
                    loaded = repo.load_config(default.config_path)
                    assert loaded is not None
                    provenance_tracker.record_default(default, self._embed_result_config(copy.copy(loaded), default.package))
            self._strip_defaults(rust_result)
            return rust_result

        # Fall back to Python implementation
        cfg = OmegaConf.create()
        with flag_override(cfg, "no_deepcopy_set_nodes", True):
            for default in defaults:
                loaded = self._load_single_config(default=default, repo=repo)
                if provenance_tracker is not None:
                    provenance_tracker.record_default(default, loaded)
                try:
                    cfg.merge_with(loaded.config)
                except OmegaConfBaseException as e:
                    raise ConfigCompositionException(
                        f"In '{default.config_path}': {type(e).__name__} raised while composing config:\n{e}"
                    ).with_traceback(sys.exc_info()[2])

        self._strip_defaults(cfg)

        return cfg

    def get_sources(self) -> list[ConfigSource]:
        if self._active_repository is not None:
            return self._active_repository.get_sources()
        return self.repository.get_sources()

    def compute_defaults_list(
        self,
        config_name: str | None,
        overrides: list[str],
        run_mode: RunMode,
    ) -> DefaultsList:
        return self._compute_defaults_list(config_name, overrides, run_mode)

    def _compute_defaults_list(
        self,
        config_name: str | None,
        overrides: list[str],
        run_mode: RunMode,
        parsed_overrides: list[Override] | None = None,
    ) -> DefaultsList:
        parsed_overrides, caching_repo = self._parse_overrides_and_create_caching_repo(config_name, overrides, parsed_overrides)
        defaults_list = create_defaults_list(
            repo=caching_repo,
            config_name=config_name,
            overrides_list=parsed_overrides,
            prepend_hydra=True,
            skip_missing=run_mode == RunMode.MULTIRUN,
        )
        return defaults_list


def get_overrides_dirname(overrides: list[Override], exclude_keys: list[str], item_sep: str, kv_sep: str) -> str:
    lines = []
    for override in overrides:
        if override.key_or_group not in exclude_keys:
            line = override.input_line
            assert line is not None
            lines.append(line)

    lines.sort()
    ret = re.sub(pattern="[=]", repl=kv_sep, string=item_sep.join(lines))
    return ret
