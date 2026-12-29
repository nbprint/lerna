# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import logging

import lerna
from lerna.omegaconf import DictConfig

log = logging.getLogger(__name__)


@lerna.main(config_path="conf", config_name="config")
def my_app(_cfg: DictConfig) -> None:
    log.info("Info level message")


if __name__ == "__main__":
    my_app()
