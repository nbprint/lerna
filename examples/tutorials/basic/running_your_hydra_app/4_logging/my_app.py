# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import logging

import lerna
from lerna.omegaconf import DictConfig

# A logger for this file
log = logging.getLogger(__name__)


@lerna.main()
def my_app(_cfg: DictConfig) -> None:
    log.info("Info level message")
    log.debug("Debug level message")


if __name__ == "__main__":
    my_app()
