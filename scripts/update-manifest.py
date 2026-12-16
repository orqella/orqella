"""Generate or verify the signed inventory from final daemon archives."""
import hashlib
import json
from pathlib import Path
import re
import sys
from datetime import datetime, timezone


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise SystemExit("duplicate manifest field")
    return fields


def inventory(directory, version):
    archives = []
    for suffix in ("linux-x86_64.tar.gz", "macos-x86_64.tar.gz",
                   "macos-arm64.tar.gz", "windows-x86_64.zip"):
        path = directory / f"orqella-{version}-{suffix}"
        if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size <= 512 * 1024**2:
            raise SystemExit(f"missing or invalid archive: {path.name}")
        digest = hashlib.sha256()
        with path.open("rb") as stream:
            while block := stream.read(1024 * 1024):
                digest.update(block)
        archives.append({"name": path.name, "sha256": digest.hexdigest()})
    return archives


def main(action, directory, version, commit, channel):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][\w.+-]+)?", version):
        raise SystemExit("invalid update version")
    if not re.fullmatch("[0-9a-f]{40}", commit):
        raise SystemExit("invalid release commit")
    path = Path(directory) / "ORQELLA_UPDATE.json"
    expected = dict(schema=2, version=version, commit=commit, channel=channel,
                    archives=inventory(path.parent, version))
    if action == "create":
        expected["published_at"] = datetime.now(timezone.utc).isoformat(timespec="seconds")
        with path.open("x", encoding="utf-8") as handle:
            json.dump(expected, handle, indent=2, sort_keys=True)
            handle.write("\n")
    elif action == "verify":
        manifest = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
        if (not isinstance(manifest, dict) or type(manifest.get("schema")) is not int
                or not isinstance(manifest.get("published_at"), str)
                or not isinstance(manifest.get("notes", ""), str)
                or any(manifest.get(key) != value for key, value in expected.items())):
            raise SystemExit("signed release metadata or archive hashes do not match")
    else:
        raise SystemExit("expected create or verify")


if __name__ == "__main__":
    main(*sys.argv[1:])
