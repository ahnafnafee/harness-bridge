"""Compare explicit client versions or installed executables with validation baselines."""

import argparse
import os
from pathlib import Path
import re
import subprocess
import tempfile


# Keep these in sync with the evidence in docs/native-validation.md.
BASELINES = {
    "pi": ("0.73.1", "native resume probe"),
    "omp": ("18.0.5", "native HTML export only"),
    "qwen": ("0.21.13", "native resume probe"),
    "opencode": ("2.4.5", "native resume probe"),
}
FORMAT_REFERENCES = {"pi": "0.80.6", "qwen": "0.22.1"}
VERSION = re.compile(r"v?(\d+\.\d+\.\d+(?:-[\w.-]+)?(?:\+[\w.-]+)?)")
ROOT = Path(__file__).resolve().parents[1]


def detect(client, value):
    supplied = VERSION.fullmatch(value)
    if supplied:
        return supplied[1]
    path = Path(value)
    if not path.is_absolute():
        raise ValueError("supply a version or an absolute executable path")
    path = path.resolve(strict=True)
    if path.is_relative_to(ROOT) or not path.is_file():
        raise ValueError("choose an installed executable outside this checkout")
    if os.name == "nt" and path.suffix.lower() != ".exe":
        raise ValueError("use an .exe or supply the version directly")
    with tempfile.TemporaryDirectory() as home:
        env = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR", "PATHEXT")
               if k in os.environ}
        env["PATH"] = os.pathsep.join(
            item for item in os.get_exec_path()
            if Path(item).is_absolute() and not Path(item).resolve().is_relative_to(ROOT)
        )
        env.update(HOME=home, USERPROFILE=home, APPDATA=home, LOCALAPPDATA=home,
                   TMP=home, TEMP=home, NO_COLOR="1", CI="1", OMP_OFFLINE="1",
                   OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1")
        result = subprocess.run(
            [str(path), "--version"], cwd=home, env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=15, check=True,
            encoding="utf-8", errors="replace",
        )
    for line in result.stdout.splitlines():
        prefix = "omp/" if client == "omp" else client + " "
        match = VERSION.fullmatch(line.strip().removeprefix(prefix))
        if match:
            return match[1]
    raise ValueError("unrecognized --version output")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for client in BASELINES:
        parser.add_argument("--" + client, metavar="VERSION_OR_ABSOLUTE_PATH")
    parser.add_argument("--strict", action="store_true", help="fail on untested versions")
    args = parser.parse_args(argv)
    if not any(getattr(args, key) for key in BASELINES):
        parser.error("select at least one client")
    status = 0
    for client, (expected, evidence) in BASELINES.items():
        value = getattr(args, client)
        if not value:
            continue
        try:
            version = detect(client, value)
        except (ValueError, OSError, subprocess.SubprocessError) as error:
            print(f"ERROR {client} version unavailable ({error})")
            status = 2
            continue
        if version == expected:
            print(f"MATCH {client} {version} ({evidence})")
        else:
            detail = f"{evidence} {expected}"
            if FORMAT_REFERENCES.get(client) == version:
                detail += ", matches format reference only"
            print(f"WARNING {client} {version} outside baseline ({detail})")
            if args.strict and not status:
                status = 1
    return status


if __name__ == "__main__":
    raise SystemExit(main())
