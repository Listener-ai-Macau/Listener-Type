"""Keep the latest verified Listener build in the local package archive."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tempfile


PACKAGE_NAME = re.compile(
    r"^Listener[ -]?Type[_ -]\d+\.\d+\.\d+[\w.+-]*(?:_[\w.+-]+)*\.(?:msi|zip)$",
    re.IGNORECASE,
)
PORTABLE_NAME = re.compile(
    r"^Listener[ -]?Type[_ -]\d+\.\d+\.\d+[\w.+-]*_(?:x64|arm64)_portable$",
    re.IGNORECASE,
)
PORTABLE_RESOURCES = {"models", "content-recovery", "windows-ime", "vad-runtime", "tail-events"}
STATE_NAME = "listener-retained-release.json"
LEGACY_STATE_NAME = "listener-installed-release.json"


def sha256(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def archive_for(config: dict) -> tuple[Path, Path]:
    cache = Path(config["root"]).resolve(strict=True)
    archive = Path(config["artifactsRoot"]).resolve(strict=True)
    if archive == cache or not archive.is_relative_to(cache):
        raise ValueError(f"Release archive is outside Listener's storage root: {archive}")
    return cache, archive


def archived_packages(archive: Path):
    # Package exports are files in the archive root or a named build folder.
    # Deeper trees can contain extracted tests, evidence, or third-party resources.
    for path in archive.iterdir():
        info = path.lstat()
        if info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            continue
        entries = path.iterdir() if path.is_dir() else (path,)
        for candidate in entries:
            if not PACKAGE_NAME.fullmatch(candidate.name):
                continue
            info = candidate.lstat()
            if info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                continue
            if stat.S_ISREG(info.st_mode) and candidate.resolve().is_relative_to(archive):
                yield candidate, info


def archived_portables(archive: Path, cutoff: int):
    for group in archive.iterdir():
        if not group.is_dir() or group.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            continue
        for path in group.iterdir():
            if not path.is_dir() or not PORTABLE_NAME.fullmatch(path.name):
                continue
            snapshot = portable_snapshot(path, archive)
            if snapshot and max(entry[2] for entry in snapshot.values()) <= cutoff:
                yield path, snapshot


def portable_snapshot(path: Path, archive: Path):
    """Recognize the exact exported application shape, excluding other files."""
    if path.resolve() != path or not path.is_relative_to(archive):
        return None
    if path.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        return None
    if {child.name for child in path.iterdir()} != {
        "listener-type.exe", "WebView2Loader.dll", "resources",
    }:
        return None
    if not (path / "listener-type.exe").is_file() or not (path / "WebView2Loader.dll").is_file():
        return None
    resources = path / "resources"
    if (not resources.is_dir()
        or resources.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
        or not {item.name for item in resources.iterdir()} <= PORTABLE_RESOURCES):
        return None
    snapshot = {}
    todo = [path]
    while todo:
        folder = todo.pop()
        for child in folder.iterdir():
            info = child.lstat()
            if info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                return None
            if stat.S_ISDIR(info.st_mode):
                todo.append(child)
            elif stat.S_ISREG(info.st_mode):
                snapshot[child] = (info.st_ino, info.st_size, info.st_mtime_ns)
            else:
                return None
    return snapshot


def verified_package(archive: Path, package: Path) -> Path:
    package = package.absolute()
    resolved = package.resolve(strict=True)
    if resolved != package or not resolved.is_relative_to(archive):
        raise ValueError(f"Use the real path to a Listener package inside {archive}")
    if (resolved.suffix.lower() != ".msi" or not PACKAGE_NAME.fullmatch(resolved.name)
        or resolved.parent not in (archive, archive / resolved.parent.name)):
        raise ValueError("The retained release must be an archived Listener MSI")
    return resolved


def prune(
    config: dict, installed: Path, *, apply: bool, package: Path | None = None,
    proof: dict | None = None, bundle: Path | None = None, include_portable: bool = False,
) -> dict:
    """Prune with a verified build or install receipt under the storage lock."""
    cache, archive = archive_for(config)
    state_path = cache / STATE_NAME
    if (package is None) != (proof is None and bundle is None):
        raise ValueError("An archived installer and its build or install receipt are required together")
    if package is not None:
        keep = verified_package(archive, package)
        current = {"package": str(keep), "msiSha256": sha256(keep)}
        if include_portable:
            current["portable"] = keep.name.removesuffix("_en-US.msi") + "_portable"
    if proof is not None:
        if proof.get("verified") is not True:
            raise ValueError("The install receipt does not verify that the release is active")
        if current["msiSha256"] != proof["msiSha256"]:
            raise ValueError("The installer does not match the install receipt")
        if not installed.is_file() or sha256(installed) != proof["exeSha256"]:
            raise ValueError("The installed Listener executable does not match the receipt")
        current["build"] = proof["build"]
    elif bundle is not None:
        if current["msiSha256"] != sha256(bundle):
            raise ValueError("The archived installer differs from the newly built bundle")
        current["build"] = keep.parent.name
    else:
        receipt = state_path if state_path.is_file() else cache / LEGACY_STATE_NAME
        if not receipt.is_file():
            return {"skipped": "No verified release retention receipt"}
        current = json.loads(receipt.read_text(encoding="utf8"))
        keep = verified_package(archive, Path(current["package"]))
        if sha256(keep) != current["msiSha256"]:
            raise ValueError("The retained Listener installer failed its recorded checksum")
        if receipt.name == LEGACY_STATE_NAME:
            if not installed.is_file() or sha256(installed) != current["exeSha256"]:
                return {"skipped": "The installed executable changed since the legacy receipt"}
    cutoff = keep.stat().st_mtime_ns
    portable = keep.with_name(current["portable"]) if "portable" in current else None
    portable_zip = portable.with_name(portable.name + ".zip") if portable else None
    old = [
        (path, info)
        for path, info in archived_packages(archive)
        if path not in (keep, portable_zip) and info.st_mtime_ns <= cutoff
    ]
    result = {"keep": str(keep), "build": current["build"], "candidates": [],
              "reclaimedBytes": 0, "apply": apply}
    if apply and package is not None:
        with tempfile.NamedTemporaryFile(
            "w", encoding="utf8", dir=cache, prefix=".listener-release-", delete=False
        ) as pending:
            json.dump(current, pending, indent=2)
        pending_path = Path(pending.name)
        try:
            pending_path.replace(state_path)
        finally:
            pending_path.unlink(missing_ok=True)
    for path, original in old:
        item = {"path": str(path), "bytes": original.st_size}
        result["candidates"].append(item)
        if apply:
            try:
                actual = path.lstat()
                if (path.resolve() != path or actual.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
                    or (actual.st_dev, actual.st_ino, actual.st_size, actual.st_mtime_ns)
                    != (original.st_dev, original.st_ino, original.st_size, original.st_mtime_ns)):
                    raise ValueError("Archive entry changed during cleanup")
                path.unlink()
            except (OSError, ValueError) as error:
                item["error"] = str(error)
            else:
                item["deleted"] = True
                result["reclaimedBytes"] += original.st_size
    for path, snapshot in archived_portables(archive, cutoff):
        if path == portable:
            continue
        item = {"path": str(path), "bytes": sum(entry[1] for entry in snapshot.values()),
                "kind": "portable"}
        result["candidates"].append(item)
        if apply:
            try:
                from development_cache_cleanup import assert_idle
                assert_idle([path])
                if portable_snapshot(path, archive) != snapshot:
                    raise ValueError("Portable package changed during cleanup")
                shutil.rmtree(path)
            except (OSError, ValueError, RuntimeError) as error:
                item["error"] = str(error)
            else:
                item["deleted"] = True
                result["reclaimedBytes"] += item["bytes"]
    return result


def installed_executable() -> Path:
    return Path(os.environ["ProgramFiles"]) / "Listener Type/listener-type.exe"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--keep", type=Path, help="Installer named by the verified local update")
    parser.add_argument("--proof", type=Path, help="Verified installed.json for that installer")
    parser.add_argument("--apply", action="store_true", help="Remove old local package files")
    args = parser.parse_args()
    if bool(args.keep) != bool(args.proof):
        parser.error("--keep and --proof must be passed together")
    try:
        config = json.loads(args.config.read_text(encoding="utf8"))
        cache, _ = archive_for(config)
        sys.path.insert(0, str(Path(config["sharedTools"]).resolve(strict=True)))
        from development_storage import exclusive_build
        proof = json.loads(args.proof.read_text(encoding="utf8")) if args.proof else None
        with exclusive_build(cache / ".listener-storage.lock"):
            result = prune(config, installed_executable(), apply=args.apply,
                           package=args.keep, proof=proof)
        print(json.dumps(result, indent=2, ensure_ascii=False))
    except (OSError, ValueError, KeyError, RuntimeError) as error:
        print(f"[listener-retention] {error}", file=sys.stderr)
        return 1
    return int(any("error" in item for item in result.get("candidates", ())))


if __name__ == "__main__":
    sys.exit(main())
