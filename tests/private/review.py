"""Compare two local Linux builds. Never import or run files from an inventory."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[2]
LICENSES = {
    "Apache-2.0.txt": "074e6e32c86a4c0ef8b3ed25b721ca23aca83df277cd88106ef7177c354615ff",
    "GPL-3.0-only.txt": "fb981668c18a279e285fc4d83fba1e836cc84dd4daa73c9697d3cfd2d8aca6e0",
    "LGPL-3.0-only.txt": "996af0513df21f7496288951c41428a03c174e9e4a9d63665c57d670f845ccb1",
}
OPERATOR = set(LICENSES) | set("""
    COMPILED.json LICENSE nginx.conf.example NOTICE-REVIEW.txt oq-mailbox
    orqella-freenet prepare-phone register.wasm REVISION SOURCE-MANIFEST.sha256
    TOOLCHAIN WIRE.md""".split())
RELAY = {"LICENSE", "NOTICES.txt", "oq-relay", "README.md"}
REGISTER = "25f1455ec2c94cb61f3295dfbbebf6032dcc13bc92930f05f5fc3f8c327ce94f"
LGPL = {"freenet-macros-0.3.2", "freenet-stdlib-0.12.4"}


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def inventory(root, expected=None):
    # Generate the list from disk: never follow a path supplied in SHA256SUMS.
    require(root.is_dir() and not root.is_symlink(), "invalid root")
    files = {}
    for path in root.rglob("*"):
        require(not path.is_symlink(), "link in review material")
        if path.is_dir():
            require(expected is None, "unexpected package directory")
            continue
        require(path.is_file(), "nonregular file")
        name = path.relative_to(root).as_posix()
        if name != "SHA256SUMS":
            files[name] = digest(path)
    if expected is not None:
        require(files.keys() == expected, "unexpected package inventory")
    prefix = "./" if expected is None else ""
    manifest = root / "SHA256SUMS"
    lines = [f"{files[name]}  {prefix}{name}\n" for name in sorted(files)]
    require(files and sorted(manifest.read_bytes().splitlines(keepends=True)) ==
            sorted(line.encode() for line in lines), "manifest mismatch")
    return files, digest(manifest)


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def client_pins(raw):
    pins = json.loads(raw)
    require(isinstance(pins, dict) and set(pins) == {"mobile", "website"} and
            all(isinstance(ref, str) and re.fullmatch("[0-9a-f]{40}", ref) for ref in pins.values()),
            "invalid client pins")
    return pins


def check(stage, suffix):
    source = stage / ("src-" + suffix)
    op = stage / ("build-" + suffix) / "operator-review"
    relay = stage / ("relay-" + suffix)
    src, source_id = inventory(source)
    files, package_id = inventory(op, OPERATOR)
    relay_files, relay_id = inventory(relay, RELAY)
    revision = command("git", "rev-parse", "HEAD")
    require((source / "REVISION").read_text() == revision + "\n", "wrong revision")
    require((op / "SOURCE-MANIFEST.sha256").read_text() == source_id + "\n", "wrong source")
    require(files["register.wasm"] == REGISTER, "register cutover requires review")
    for name, sha in LICENSES.items():
        require(files[name] == src["licenses/" + name] == sha, "SPDX text changed")
    for name in ["REVISION", "TOOLCHAIN", "LICENSE"]:
        require(files[name] == src[name], "mixed build")
    for name in ["WIRE.md", "prepare-phone", "nginx.conf.example"]:
        require(files[name] == src["rendezvous/mailbox/" + name], "mixed mailbox")
    require(relay_files["LICENSE"] == files["LICENSE"], "relay license")
    require(relay_files["README.md"] == digest(ROOT / "rendezvous/relay/README.md"), "relay docs")
    for root, name in [(op, "orqella-freenet"), (op, "oq-mailbox"), (relay, "oq-relay")]:
        data = (root / name).read_bytes()
        require(data.startswith(b"\x7fELF") and os.access(root / name, os.X_OK), "Linux executable")
        for path in [ROOT, stage.resolve(), Path.home()]:
            require(os.fsencode(str(path) + "/") not in data, "embedded local directory")

    packages = json.loads((source / "REVIEW.json").read_bytes())
    compiled = json.loads((op / "COMPILED.json").read_bytes())
    notices = (op / "NOTICE-REVIEW.txt").read_bytes()
    require(notices.startswith(b"Local operator review only (release)."), "wrong profile")
    require(not re.search(rb"^REVIEW:", notices, re.M), "unresolved notice reference")
    targets = {}
    copyleft = set()
    for key, meta in compiled.items():
        built = meta.pop("compiled")
        if not built:
            continue
        for target in built:
            targets[target] = targets.get(target, 0) + 1
        if "LGPL" in meta["license"]:
            copyleft.add(key)
            require(set(built) == {"helper", "contract"}, "LGPL component boundary")
        require(f"\n=== {key} / ".encode() in notices, "missing package heading")
        paths = meta["notices"] + [s["file"] for s in meta.get("supplements", [])]
        require(paths, "missing notice")
        for path in paths:
            require(path in src and (source / path).read_bytes() in notices, "missing notice bytes")
    require(packages == compiled and copyleft == LGPL, "review dependency changes")
    require(set(targets) == {"helper", "contract", "mailbox"}, "incomplete build")
    for path in ["Cargo.lock", "client/Cargo.lock", "rendezvous/mailbox/Cargo.lock"]:
        deps = tomllib.loads((ROOT / path).read_text())["package"]
        require(not any(d["name"].startswith("freenet-") for d in deps), "unexpected Freenet dependency")

    go = command("go", "version", "-m", str(relay / "oq-relay"))
    sums = (ROOT / "rendezvous/relay/go.sum").read_text().splitlines()
    licenses = (relay / "NOTICES.txt").read_text().splitlines()
    modules = {}
    require("\t=>" not in go and "CGO_ENABLED=0" in go, "relay build settings")
    for line in go.splitlines():
        if line.startswith("\tdep\t"):
            _, name, version, checksum = line.split()
            require(f"{name} {version} {checksum}" in sums, "relay dependency mismatch")
            require(licenses.count(f"{name} {version}") == 1, "missing relay notice")
            modules[name] = version
    require(modules, "missing relay modules")
    return {
        "scope": "private-linux-review-v1", "distribution": "hold",
        "core": revision, "shell": command("git", "rev-parse", "HEAD:web"),
        "clients": client_pins(command("git", "show", "HEAD:tests/private/clients.json")),
        "source": source_id, "source_files": len(src), "operator": package_id,
        "relay": relay_id, "register": REGISTER, "locked": len(packages),
        "compiled": targets, "lgpl": sorted(copyleft), "relay_modules": modules,
    }


if __name__ == "__main__":
    stage = Path(sys.argv[1]).resolve()
    for folder in ["src-", "build-", "relay-"]:
        require(not (stage / (folder + "a")).samefile(stage / (folder + "b")), "reused build")
    a = check(stage, "a")
    require(a == check(stage, "b"), "non-reproducible build")
    print(json.dumps(a, sort_keys=True, indent=2))
