# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import logging
import sys

import lerna
from lerna.omegaconf import DictConfig, OmegaConf

log = logging.getLogger(__name__)


@lerna.main(config_path="conf", config_name="config")
def experiment(cfg: DictConfig) -> None:
    print(OmegaConf.to_yaml(cfg))


if __name__ == "__main__":
    sys.exit(experiment())
