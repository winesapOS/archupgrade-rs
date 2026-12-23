#!/usr/bin/env python3
import hashlib
import json
import pathlib
import sys


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    if len(sys.argv) != 5:
        print(
            "Usage: generate-release-manifest.py <tag> <repo> <dist-dir> <output-json>",
            file=sys.stderr,
        )
        return 2

    tag = sys.argv[1]
    repo = sys.argv[2]
    dist_dir = pathlib.Path(sys.argv[3])
    output_path = pathlib.Path(sys.argv[4])

    version = tag.lstrip("v")
    assets: dict[str, dict[str, str]] = {}
    prefix = "archupgrade-"

    for path in sorted(dist_dir.iterdir()):
        if not path.is_file() or not path.name.startswith(prefix):
            continue
        if path.name.startswith("archupgrade-bundle-"):
            continue
        target = path.name[len(prefix) :]
        assets[target] = {
            "url": f"https://github.com/{repo}/releases/download/{tag}/{path.name}",
            "sha256": sha256_file(path),
        }

    if not assets:
        print(f"ERROR: no {prefix}* binaries found in {dist_dir}", file=sys.stderr)
        return 1

    manifest = {
        "version": version,
        "assets": assets,
    }
    output_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote release manifest for {version} ({len(assets)} target(s)) to {output_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
