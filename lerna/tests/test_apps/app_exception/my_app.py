# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved  # ruff: noqa: B018

import lerna
from lerna.omegaconf import DictConfig


@lerna.main()
def my_app(_: DictConfig) -> None:
    1 / 0


if __name__ == "__main__":
    my_app()
