# SPDX-FileCopyrightText: Contributors to Hydra
# SPDX-License-Identifier: MIT
from functools import partialmethod

from omegaconf import DictConfig

import lerna


class Inner:
    def __call__(self, outer: object, cfg: DictConfig) -> None:
        raise ValueError("nested partial failed")


class App:
    __call__ = partialmethod(Inner())


my_app = lerna.main()(App())

if __name__ == "__main__":
    my_app()
