# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved

import lerna
from lerna.omegaconf import DictConfig


@lerna.main()
def my_app(cfg: DictConfig) -> None:
    val = 1 / cfg.divisor
    print(f"val={val}")


if __name__ == "__main__":
    my_app()
