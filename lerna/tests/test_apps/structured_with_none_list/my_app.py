# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import builtins
from dataclasses import dataclass

import lerna
from lerna.core.config_store import ConfigStore
from lerna.omegaconf import DictConfig


@dataclass
class Config:
    list: builtins.list[int] | None = None


cs = ConfigStore.instance()
cs.store(name="config", node=Config)


@lerna.main(config_name="config")
def main(cfg: DictConfig) -> None:
    print(cfg)


if __name__ == "__main__":
    main()
