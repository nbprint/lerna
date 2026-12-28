# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import logging
import os

import lerna
from lerna.omegaconf import DictConfig

log = logging.getLogger(__name__)


@lerna.main()
def my_app(_: DictConfig) -> None:
    assert os.getenv("FOO") == "bar"


if __name__ == "__main__":
    my_app()
