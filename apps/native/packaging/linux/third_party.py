#!/usr/bin/env python3
"""Collect the third-party notices and MPL sources a Linux release ships with."""

import argparse
from collections import defaultdict
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[4]
WORKSPACES = (("apps/native", "pm-native-app", "telemetry"), ("engine", "pm-glsl", None))
LICENSE_FILE = re.compile(r"^(un)?(licen[cs]e|copying|notice|copyright|ofl|third.party.notices)", re.I)
NOT_SHIPPED = re.compile(r"(^|/)(tests?|test-fixtures|fixtures|tools|bundle|gpui_apple|gpui_macos)/")


def metadata(workspace, feature):
    return json.loads(
        subprocess.run(
            [
                "cargo", "+1.96.1", "metadata", "--locked", "--format-version", "1",
                "--filter-platform", "x86_64-unknown-linux-gnu",
                "--manifest-path", ROOT / workspace / "Cargo.toml",
                *(["--features", feature] if feature else []),
            ],
            check=True, stdout=subprocess.PIPE,
        ).stdout
    )


def linked_packages(workspace, root_name, feature):
    """Every package the shipped binary's normal and build dependencies reach."""
    data = metadata(workspace, feature)
    packages = {package["id"]: package for package in data["packages"]}
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
    members = set(data["workspace_members"])
    pending = [next(i for i in members if packages[i]["name"] == root_name)]
    seen = set()
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            if any(kind["kind"] != "dev" for kind in dep["dep_kinds"]):
                pending.append(dep["pkg"])
    return [packages[i] for i in seen]


def license_texts(folder, deep=False):
    paths = folder.rglob("*") if deep else folder.iterdir()
    return [
        p for p in sorted(paths)
        if p.is_file() and LICENSE_FILE.match(p.name) and p.suffix not in (".cfg", ".py", ".sh") and p.name != "license-check"
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--version", required=True)
    args = parser.parse_args()
    texts = defaultdict(set)
    without_text = set()
    copyleft = {}

    def add(label, files):
        for path in files:
            texts[path.read_text(errors="replace").strip()].add(label)
        if not files:
            without_text.add(label)

    for workspace, root_name, feature in WORKSPACES:
        lock = tomllib.loads((ROOT / workspace / "Cargo.lock").read_text())
        checksums = {(p["name"], p["version"]): p.get("checksum") for p in lock["package"]}
        for package in linked_packages(workspace, root_name, feature):
            if package["source"] is None and not re.search("/(vendor|third_party)/", package["manifest_path"]):
                continue
            expression = package["license"] or "see text"
            folder = Path(package["manifest_path"]).parent
            files = license_texts(folder, deep=package["name"] == "v8" or package["name"].endswith("-sys"))
            if package["license_file"]:
                named = (folder / package["license_file"]).resolve()
                if named.is_file() and named not in files:
                    files.append(named)
            add(f"{package['name']} {package['version']}  ·  {expression}", files)
            if "MPL" in expression and " OR " not in expression:
                key = (package["name"], package["version"])
                copyleft[key] = checksums[key]

    tracked = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, check=True, stdout=subprocess.PIPE)
    for name in tracked.stdout.decode().split("\0"):
        path = ROOT / name
        if (
            name
            and name != "LICENSE"
            and (path.suffix in ("", ".txt", ".md") or path.name.startswith("LICENSE"))
            and "/vendor/gpui-ce/" not in name
            and (LICENSE_FILE.match(path.name) or "license" in path.name.lower())
            and not NOT_SHIPPED.search(name)
        ):
            add(f"{name}  ·  bundled component", [path])
    modules = ROOT / "apps/native/js/v4/node_modules"
    for name in json.loads((ROOT / "apps/native/js/v4/package.json").read_text())["dependencies"]:
        manifest = json.loads((modules / name / "package.json").read_text())
        add(f"{name} {manifest['version']}  ·  {manifest['license']}", license_texts(modules / name))

    notices = args.output / "notices"
    notices.mkdir(parents=True, exist_ok=True)
    rule = "\n\n" + "-" * 70 + "\n"
    parts = [
        f"Powermove for Linux {args.version}\nThird-party notices\n\n"
        "The following components retain their respective licenses. Identical texts are\n"
        "grouped by component. FFmpeg and the speech runtime have their own notices."
    ]
    for text, labels in sorted(texts.items(), key=lambda item: sorted(item[1])):
        parts.append("\n".join(sorted(labels)) + "\n\n" + text)
    if without_text:
        parts.append(
            "These packages publish a license expression without a license file.\n\n"
            + "\n".join(sorted(without_text))
        )
    (notices / "Third-party-notices.txt").write_text(rule.join(parts) + "\n")

    rust = args.output / "rust"
    rust.mkdir(exist_ok=True)
    cache = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry/cache"
    for (name, version), checksum in sorted(copyleft.items()):
        crate = next(cache.glob(f"*/{name}-{version}.crate"))
        if hashlib.sha256(crate.read_bytes()).hexdigest() != checksum:
            raise SystemExit(f"{crate.name} does not match the Cargo lockfile")
        shutil.copyfile(crate, rust / crate.name)
    print(f"{len(texts)} license texts, {len(without_text)} without a file, {len(copyleft)} MPL sources")


if __name__ == "__main__":
    main()
