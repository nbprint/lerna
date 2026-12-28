# SPDX-FileCopyrightText: Contributors to Hydra
# SPDX-License-Identifier: MIT
from functools import partialmethod

import lerna
from lerna.omegaconf import DictConfig


def task(self: object, cfg: DictConfig, value: int) -> None:
    if cfg.get("fail", False):
        raise ValueError("partial callable failed")
    print(value)


class PartialCallable:
    __call__ = partialmethod(task, value=123)


my_app = lerna.main()(PartialCallable())

if __name__ == "__main__":
    my_app()
