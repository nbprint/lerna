# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import lerna
from lerna.omegaconf import DictConfig


@lerna.main(config_path=".", config_name="config")
def my_app(cfg: DictConfig) -> None:
    print(cfg.c)


if __name__ == "__main__":
    my_app()
