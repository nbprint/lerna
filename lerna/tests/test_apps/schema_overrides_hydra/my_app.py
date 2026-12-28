# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
from dataclasses import dataclass

import lerna
from lerna.core.config_store import ConfigStore
from lerna.core.hydra_config import HydraConfig
from lerna.omegaconf import MISSING


@dataclass
class Config:
    age: int = MISSING
    name: str = MISSING
    group: dict[str, str] = MISSING


ConfigStore.instance().store(name="config_schema", node=Config)


@lerna.main(config_path=".", config_name="config")
def my_app(cfg: Config) -> None:
    print(f"job_name: {HydraConfig().get().job.name}, name: {cfg.name}, age: {cfg.age}, group: {cfg.group['name']}")


if __name__ == "__main__":
    my_app()
