"""Stage final native bundles and publish one verified Desktop draft."""

import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from tempfile import TemporaryDirectory


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def gh(*args):
    return subprocess.check_output(["gh", *args])


config = json.loads(Path("client/desktop/src-tauri/tauri.conf.json").read_bytes())
version = config["version"]
tag = os.environ["RELEASE_TAG"]
repo = os.environ["GITHUB_REPOSITORY"]
draft = int(os.environ["DRAFT_ID"])
commit = os.environ["COMMIT"]
endpoint = f"repos/{repo}/releases/{draft}"
require(tag == f"desktop-v{version}" and re.fullmatch(r"\d+\.\d+\.\d+(-[a-zA-Z0-9.-]+)?", version),
        "Desktop tag/version mismatch")
require(subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == commit,
        "Desktop checkout changed")

# Build-relative glob, public filename, updater platform IDs. DMGs carry
# native signatures and notarization; the updater consumes the app archives.
prefix = f"Orqella.Desktop_{version}"
bundles = {
    "linux-x86_64": [
        ("appimage/*.AppImage", f"{prefix}_amd64.AppImage", ["linux-x86_64", "linux-x86_64-appimage"]),
        ("deb/*.deb", f"{prefix}_amd64.deb", ["linux-x86_64-deb"]),
        ("rpm/*.rpm", f"Orqella.Desktop-{version}-1.x86_64.rpm", ["linux-x86_64-rpm"]),
    ],
    "windows-x86_64": [
        ("msi/*.msi", f"{prefix}_x64_en-US.msi", ["windows-x86_64", "windows-x86_64-msi"]),
        ("nsis/*-setup.exe", f"{prefix}_x64-setup.exe", ["windows-x86_64-nsis"]),
    ],
}
targets = {"macos-arm64": "aarch64", "macos-x86_64": "x86_64"}
for platform, cpu in targets.items():
    arch = "x64" if cpu == "x86_64" else cpu
    bundles[platform] = [
        ("macos/*.app.tar.gz", f"{prefix}_{arch}.app.tar.gz", [f"darwin-{cpu}", f"darwin-{cpu}-app"]),
        ("dmg/*.dmg", f"{prefix}_{arch}.dmg", []),
    ]


def snapshot():
    release = json.loads(gh("api", endpoint))
    require(release["id"] == draft and release["draft"] is True and release["tag_name"] == tag,
            "Expected this run's unpublished Desktop draft")
    assets = {a["name"]: (a["id"], a["size"], a["state"]) for a in release["assets"]}
    require(len(assets) == len(release["assets"]), "Duplicate draft assets")
    return assets


def stage(directory, platform):
    root = Path("client/target")
    if platform in targets:
        root /= targets[platform] + "-apple-darwin"
    root /= "release/bundle"
    for pattern, name, ids in bundles[platform]:
        matches = list(root.glob(pattern))
        require(len(matches) == 1, f"Expected exactly one {pattern}")
        for suffix in ("", ".sig") if ids else ("",):
            source = Path(str(matches[0]) + suffix)
            require(source.is_file() and not source.is_symlink() and source.stat().st_size,
                    f"Missing or empty {name}{suffix}")
            shutil.copyfile(source, directory / (name + suffix))
    hashes = {file.name: digest(file) for file in directory.iterdir()}
    require(not hashes.keys() & snapshot().keys(), "Refusing to overwrite a staged platform")
    gh("release", "upload", tag, *sorted(directory.iterdir()), "--repo", repo)
    Path("receipts").mkdir(exist_ok=True)
    Path(f"receipts/{platform}.json").write_text(json.dumps(hashes))


def metadata(directory, hashes):
    platforms = {}
    updater = config["plugins"]["updater"]
    require(updater["requireSignedVersion"] is True, "Desktop must require signed versions")
    with TemporaryDirectory() as tmp:
        key, proof = Path(tmp) / "key", Path(tmp) / "proof"
        key.write_bytes(base64.b64decode(updater["pubkey"], validate=True))
        for platform, entries in bundles.items():
            receipt = json.loads(Path(f"receipts/{platform}.json").read_bytes())
            expected = {}
            for _, name, ids in entries:
                expected[name] = hashes[name]
                if not ids:
                    continue
                expected[name + ".sig"] = hashes[name + ".sig"]
                signature = (directory / (name + ".sig")).read_text("ascii").strip()
                proof.write_bytes(base64.b64decode(signature, validate=True))
                subprocess.run(["minisign", "-Vm", directory / name, "-p", key, "-x", proof],
                               check=True, stdout=subprocess.DEVNULL)
                lines = proof.read_bytes().splitlines()
                require(len(lines) == 4 and re.fullmatch(
                    rb"trusted comment: timestamp:\d+\tfile:[^\t]+\tversion:" + re.escape(version.encode()),
                    lines[2]), f"Wrong signed Desktop version: {name}")
                for identifier in ids:
                    platforms[identifier] = {
                        "signature": signature,
                        "url": f"https://github.com/{repo}/releases/download/{tag}/{name}",
                    }
            require(receipt == expected, f"Desktop build receipt mismatch: {platform}")
    manifest = {
        "version": version,
        "notes": "Orqella Desktop for Linux, macOS and Windows. Verify downloads with SHA256SUMS.txt.",
        "pub_date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": dict(sorted(platforms.items())),
    }
    latest = directory / "latest.json"
    latest.write_bytes((json.dumps(manifest, indent=2) + "\n").encode())
    hashes[latest.name] = digest(latest)
    sums = directory / "SHA256SUMS.txt"
    sums.write_bytes("".join(f"{hashes[k]}  {k}\n" for k in sorted(hashes)).encode())
    return latest, sums


def publish(directory):
    expected = set()
    for entries in bundles.values():
        for _, name, ids in entries:
            expected.add(name)
            if ids:
                expected.add(name + ".sig")
    before = snapshot()
    require(before.keys() == expected and all(size and state == "uploaded" for _, size, state in before.values()),
            "Incomplete or unexpected Desktop draft inventory")
    gh("release", "download", tag, "--dir", directory, "--repo", repo)
    hashes = {file.name: digest(file) for file in directory.iterdir()}
    require(hashes.keys() == expected, "Downloaded inventory changed")
    files = metadata(directory, hashes)
    require(snapshot() == before, "Draft changed during verification")
    gh("release", "upload", tag, *files, "--repo", repo)
    final = snapshot()
    names = {file.name for file in files}
    require(final.keys() == expected | names and all(final[k] == v for k, v in before.items()),
            "Desktop assets changed after verification")
    for file in files:
        require(final[file.name][2] == "uploaded" and
                gh("release", "download", tag, "--pattern", file.name, "--output", "-", "--repo", repo)
                == file.read_bytes(), "Desktop metadata mismatch")
    require(snapshot() == final, "Desktop draft changed before publication")
    gh("api", "--method", "PATCH", endpoint, "-F", "draft=false", "--silent")


with TemporaryDirectory() as work:
    if sys.argv[1:] == ["publish"]:
        publish(Path(work))
    elif len(sys.argv) == 3 and sys.argv[1] == "stage":
        stage(Path(work), sys.argv[2])
    else:
        raise SystemExit("Expected stage PLATFORM or publish")
