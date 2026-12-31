# Copyright (c) Lerna Contributors. All Rights Reserved
"""Run the upstream tests in isolation with a local CPython 3.11 extension."""

import os
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
REVISION = "ddfcbbf5b11e4856b7c30e6ed123dafa9b0f15fb"  # v2.3.1


def main():
    if sys.version_info[:2] != (3, 11):
        raise SystemExit("Build Lerna with Python 3.11 to run the pinned upstream suite")
    with TemporaryDirectory() as directory:
        work = Path(directory)
        source = work / "source"
        subprocess.run(["git", "clone", "-q", "--depth=1", "--branch=v2.3.1", "https://github.com/omry/omegaconf.git", source], check=True)
        if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip() != REVISION:
            raise SystemExit("Unexpected OmegaConf revision")
        # Use the installed package with generated grammar files, not the source checkout.
        (source / "tests").rename(work / "tests")
        deps = work / "deps"
        subprocess.run(
            [
                "uv",
                "pip",
                "install",
                "--python",
                sys.executable,
                "--target",
                deps,
                "omegaconf==2.3.1",
                "pytest==8.3.5",
                "pytest-mock==3.17.0",
                "pydevd==4.0.0",
                "attrs",
            ],
            check=True,
        )
        env = dict(
            os.environ,
            PYTHONPATH=os.pathsep.join(map(str, (deps, ROOT, ROOT / "tests"))),
            PYTEST_DISABLE_PLUGIN_AUTOLOAD="1",
            LERNA_OMEGACONF="rust",
            PYTHONHASHSEED="0",
        )
        pytest = [sys.executable, "-m", "pytest", "-q", "--tb=short", "-p", "pytest_mock"]
        subprocess.run([*pytest, "tests"], env=env, cwd=work, check=True)
        subprocess.run([*pytest, "-p", "omegaconf_upstream.backend", "tests", *sys.argv[1:]], env=env, cwd=work, check=True)


if __name__ == "__main__":
    main()
