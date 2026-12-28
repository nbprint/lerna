# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import sys

import lerna
from lerna.omegaconf import DictConfig


@lerna.main()
def my_app(_: DictConfig) -> None:
    sys.exit(42)


if __name__ == "__main__":
    my_app()
