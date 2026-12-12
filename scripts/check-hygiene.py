#!/usr/bin/env python3
import pathlib
import subprocess
import sys

MAX_LINE_LENGTH = 120
MAX_FILE_LINES = 1000
IGNORED_FILES = {"LICENSE", "Cargo.lock"}
CHECKED_SUFFIXES = {
    ".rs",
    ".toml",
    ".yml",
    ".yaml",
    ".md",
    ".py",
    ".sh",
    ".json",
}


def tracked_files() -> list[pathlib.Path]:
    result = subprocess.run(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard"],
        check=True,
        capture_output=True,
        text=True,
    )
    paths = []
    for raw in result.stdout.splitlines():
        path = pathlib.Path(raw)
        if not path.is_file():
            continue
        if path.name in IGNORED_FILES:
            continue
        if path.suffix in CHECKED_SUFFIXES or path.name == ".editorconfig":
            paths.append(path)
    return paths


def main() -> int:
    violations: list[str] = []
    for path in tracked_files():
        lines = path.read_text(encoding="utf-8").splitlines()
        if len(lines) > MAX_FILE_LINES:
            violations.append(
                f"{path}: {len(lines)} lines exceeds limit of {MAX_FILE_LINES}"
            )
        for line_no, line in enumerate(lines, start=1):
            if "\t" in line:
                violations.append(f"{path}:{line_no}: contains tab character")
            if len(line) > MAX_LINE_LENGTH:
                violations.append(
                    f"{path}:{line_no}: {len(line)} chars exceeds {MAX_LINE_LENGTH}"
                )

    if violations:
        for item in violations:
            print(item, file=sys.stderr)
        return 1

    print("Hygiene checks passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
