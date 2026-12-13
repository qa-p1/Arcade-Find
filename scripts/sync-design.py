#!/usr/bin/env python3
"""Copy the Arcade design kit files Find ships from Arcade Link at the pinned tag.

    python3 scripts/sync-design.py --link ../Arcade-Link   # an existing checkout
    python3 scripts/sync-design.py                         # clones the tag

The tag (or, before a Link release is tagged, the commit `rev`) is the one
crates/arcade-find/Cargo.toml pins arcade-link to; the checkout's HEAD must be
that commit. Colours, sizes, the icon table,
Inter and the format helpers come from the arcade-link crate itself (features
`design` and `design-egui`), so only files the build or the packages read
from disk are copied: the app glyphs (assets/glyphs/) and Find's launcher icon
set (assets/app-icon/). Their hashes go into the "Arcade design kit" section
of VENDORED.md, which scripts/check-vendored.py checks.
"""
from __future__ import annotations

import argparse
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
LINK_URL = "https://github.com/qa-p1/Arcade-Link"
HEADER = "Arcade design kit"
ICONS = "design/app-icons/find/"
# (source in Link, destination here); a trailing slash copies the folder's files.
FILES = [
    ("design/fonts/OFL.txt", "assets/design-licenses/Inter-OFL.txt"),
    ("design/glyphs/", "assets/glyphs/"),
    (ICONS + "icon.svg", "assets/app-icon/icon.svg"),
    (ICONS + "find.ico", "assets/app-icon/arcade-find.ico"),
    (ICONS + "macos/icon.icns", "assets/app-icon/arcade-find.icns"),
    (ICONS + "png/", "assets/app-icon/png/"),
    # The identity icons Link's conformance (ID-3) looks for in the repository: the app icon and the symbolic
    # (tray) icon, under the desktop id. The AppImage exports its own from the binary (--export-icon).
    (ICONS + "icon.svg", "packaging/linux/dev.arcade.Find.svg"),
    ("design/glyphs/arcade.find.svg", "packaging/linux/dev.arcade.Find-symbolic.svg"),
]
# Folders that hold only synced files, emptied first so removed files go too.
OWNED = ["assets/glyphs", "assets/app-icon", "assets/design-licenses"]


def pinned_tag() -> str:
    """The pinned tag, or the pinned commit (`rev`) before a Link release is tagged."""
    match = re.search(r'arcade-link = \{[^}]*(?:tag|rev) = "([^"]+)"', (ROOT / "crates/arcade-find/Cargo.toml").read_text())
    if not match:
        raise SystemExit("crates/arcade-find/Cargo.toml doesn't pin arcade-link to a tag or rev")
    return match.group(1)


def is_rev(pin: str) -> bool:
    return re.fullmatch(r"[0-9a-f]{40}", pin) is not None


def git(link: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(link), *args], check=True, capture_output=True, text=True).stdout.strip()


def pairs(link: Path) -> list[tuple[Path, str]]:
    out = []
    for source, target in FILES:
        if source.endswith("/"):
            files = sorted(p for p in (link / source).iterdir() if p.is_file())
            if not files:
                raise SystemExit(f"{source} is empty in the Link checkout")
            out += [(p, f"{target}{p.name}") for p in files]
        else:
            out.append((link / source, target))
    return out


def sync(link: Path, tag: str) -> None:
    commit = git(link, "rev-parse", "HEAD")
    tagged = git(link, "rev-parse", f"{tag}^{{commit}}")
    if commit != tagged:
        raise SystemExit(f"{link} is at {commit[:12]}, not {tag} ({tagged[:12]})")
    for folder in OWNED:
        shutil.rmtree(ROOT / folder, ignore_errors=True)
    lines = []
    for path, target in pairs(link):
        destination = ROOT / target
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, destination)
        lines.append(f"{hashlib.sha256(destination.read_bytes()).hexdigest()}  {target}")
    if is_rev(tag):
        # The crate's version, or the workspace's when the crate inherits it.
        manifests = [link / "crates/arcade-link/Cargo.toml", link / "Cargo.toml"]
        version = next(m.group(1) for p in manifests if (m := re.search(r'^version = "([^"]+)"', p.read_text(), re.M)))
        origin = [f"Copied unchanged from [Arcade Link]({LINK_URL}/tree/{commit}) version `{version}` (commit",
                  f"`{commit}`, before its tag) by `scripts/sync-design`; never edit these files here."]
    else:
        origin = [f"Copied unchanged from [Arcade Link]({LINK_URL}/tree/{tag}) tag `{tag}` (commit",
                  f"`{commit}`) by `scripts/sync-design`; never edit these files here."]
    section = "\n".join([
        f"## {HEADER}",
        "",
        *origin,
        "License: MIT OR Apache-2.0.",
        "",
        "```text",
        *lines,
        "```",
    ])
    vendored = ROOT / "VENDORED.md"
    text = vendored.read_text()
    marker = f"## {HEADER}\n"
    if marker in text:
        start = text.index(marker)
        end = text.index("```\n", text.index("```text", start)) + len("```\n")
        text = text[:start] + section + "\n" + text[end:]
    else:
        text = text.rstrip("\n") + "\n\n" + section + "\n"
    vendored.write_text(text)
    print(f"Synced {len(lines)} design kit files from Link {tag} ({commit[:12]})")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--link", type=Path, help="an Arcade Link checkout at the pinned tag")
    args = parser.parse_args(argv)
    tag = pinned_tag()
    if args.link:
        sync(args.link.resolve(), tag)
        return 0
    with tempfile.TemporaryDirectory() as temp:
        checkout = Path(temp) / "Arcade-Link"
        if is_rev(tag):
            subprocess.run(["git", "clone", "--quiet", "--filter=blob:none", LINK_URL, str(checkout)], check=True)
            subprocess.run(["git", "-C", str(checkout), "checkout", "--quiet", tag], check=True)
        else:
            subprocess.run(["git", "clone", "--quiet", "--depth", "1", "--branch", tag, LINK_URL, str(checkout)], check=True)
        sync(checkout, tag)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
