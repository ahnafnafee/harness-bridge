"""Bump the app version for changes since its last version commit on main."""

import argparse
from pathlib import Path
import re
import subprocess
import tomllib


APP_PATHS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src",
    "ui",
    "assets/icon.png",
    "assets/icon.ico",
    "assets/fonts/*.woff2",
)
VERSION_LINE = r'^version = "[0-9]+\.[0-9]+\.[0-9]+"$'
BREAKING_HEADER = re.compile(r"^[a-z]+(?:\([^\n]+\))?!: ")
FEATURE_HEADER = re.compile(r"^feat(?:\([^\n]+\))?: ")
BREAKING_FOOTER = re.compile(r"(?m)^BREAKING[ -]CHANGE: ")


def git(*args):
    return subprocess.check_output(
        ["git", *args], encoding="utf-8", errors="replace"
    ).strip()


def severity(message):
    subject, _, body = message.partition("\n")
    if subject.startswith("Merge pull request #"):
        # GitHub's default merge message puts the PR title after a blank line.
        subject = next(iter(body.strip().splitlines()), "")
    if BREAKING_HEADER.match(subject) or BREAKING_FOOTER.search(body):
        return 2
    if FEATURE_HEADER.match(subject):
        return 1
    return 0


def next_version():
    current = tomllib.loads(git("show", "HEAD:Cargo.toml"))["package"]["version"]
    base = git(
        "log", "--first-parent", "-1", "--format=%H", "-G", VERSION_LINE,
        "--", "Cargo.toml",
    )
    if not base:
        raise SystemExit("Cannot locate the previous app version commit")
    if not git("diff", "--name-only", base, "HEAD", "--", *APP_PATHS):
        return current, None

    bump = 0
    for commit in git("rev-list", f"{base}..HEAD").splitlines():
        # Compare merge commits with their first parent, and also inspect the
        # individual commits so a default merge subject cannot hide a feature.
        if git("diff", "--name-only", f"{commit}^", commit, "--", *APP_PATHS):
            bump = max(bump, severity(git("show", "-s", "--format=%B", commit)))

    version = list(map(int, current.split(".")))
    index = 2 - bump
    version[index] += 1
    version[index + 1:] = [0] * bump
    return current, ".".join(map(str, version))


def apply_version(current, version):
    manifest = Path("Cargo.toml")
    lock = Path("Cargo.lock")
    manifest_text = manifest.read_text(encoding="utf-8")
    lock_text = lock.read_text(encoding="utf-8")
    old_line = f'version = "{current}"'
    new_line = f'version = "{version}"'
    package = '[[package]]\nname = "harness-bridge"\n'
    if manifest_text.splitlines().count(old_line) != 1 or lock_text.count(package + old_line) != 1:
        raise SystemExit("Cargo.toml and Cargo.lock must agree on the app version")
    manifest.write_text(manifest_text.replace(old_line, new_line, 1), encoding="utf-8", newline="\n")
    lock.write_text(
        lock_text.replace(package + old_line, package + new_line, 1),
        encoding="utf-8",
        newline="\n",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apply", action="store_true", help="update Cargo.toml and Cargo.lock")
    args = parser.parse_args()
    current, version = next_version()
    if version:
        if args.apply:
            apply_version(current, version)
        print(version)


if __name__ == "__main__":
    main()
