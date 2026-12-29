# Copyright (c) Facebook, Inc. and its affiliates. All Rights Reserved
import os

import lerna
from lerna.omegaconf import DictConfig


@lerna.main(config_path=".", config_name="config")
def my_app(_cfg: DictConfig) -> None:
    print(f"Working dir {os.getcwd()}")


if __name__ == "__main__":
    my_app()
