"""Run Listener's Windows packaging in the configured Denzic storage workspace."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys


def managed_path(root: Path, value: str | Path) -> Path:
    path = Path(value).resolve()
    if path == root or not path.is_relative_to(root):
        raise ValueError(f"Build path must be inside {root}: {path}")
    return path


def npm_cache(source: Path, workspace: Path, env: dict[str, str]) -> None:
    names = ("package.json", "package-lock.json")
    paths = [source / name for name in names]
    stamp = hashlib.sha256(b"\0".join(path.read_bytes() for path in paths)).hexdigest()
    marker = workspace / ".listener-npm-input-sha256"
    dependencies = workspace / "node_modules"
    if (dependencies / ".bin" / "vite.cmd").is_file() and marker.is_file():
        if marker.read_text(encoding="ascii") == stamp:
            return
    workspace.mkdir(parents=True, exist_ok=True)
    for path in paths:
        shutil.copyfile(path, workspace / path.name)
    npm = shutil.which("npm.cmd")
    if not npm:
        raise RuntimeError("npm.cmd is required to prepare Listener dependencies")
    subprocess.run([npm, "ci", "--cache", str(workspace / "npm-cache")],
                   cwd=workspace, env=env, check=True)
    marker.write_text(stamp, encoding="ascii")


def use_artifacts_path(args: list[str], root: Path, source: Path, default: Path) -> Path:
    for i, arg in enumerate(args):
        if arg.casefold() == "-artifactsroot":
            artifacts = managed_path(root, source / args[i + 1])
            args[i + 1] = str(artifacts)
            return artifacts
    args.extend(("-ArtifactsRoot", str(default)))
    return default


def run_package(config_path: Path, script: Path, forwarded: list[str]) -> int:
    config = json.loads(config_path.read_bytes())
    sys.path.insert(0, str(Path(config["sharedTools"]).resolve(strict=True)))
    from development_cache_cleanup import policy_for
    from development_storage import exclusive_build, preflight

    root = Path(config["root"]).resolve()
    target = managed_path(root, config["cargoTarget"])
    outputs = managed_path(root, config["artifactsRoot"])
    frontend = managed_path(root, config["frontendWorkspace"])
    policy = policy_for(root)
    if not policy:
        raise ValueError(f"Missing registered storage policy for {root}")

    script = script.resolve(strict=True)
    source = script.parent.parent
    args = list(forwarded)
    artifacts = use_artifacts_path(args, root, source, outputs / "windows-current")
    args_lower = {value.casefold() for value in args}
    if "-includeportable" in args_lower:
        reserve = config["packageReserveGiB"] + 2
    elif "-exportonly" in args_lower or "-reuseexistingexe" in args_lower:
        reserve = 2
    else:
        reserve = config["packageReserveGiB"]

    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target)
    env["LISTENER_DEVELOPMENT_STORAGE_LOCKED"] = str(config_path.resolve())
    env.pop("PSMODULEPATH", None)
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"

    with exclusive_build(root / ".listener-storage.lock"):
        storage = preflight(root, reserve_gib=reserve, min_free_gib=config["minimumFreeGiB"])
        print(f"[listener-storage] {json.dumps(storage)}", flush=True)

        if "-exportonly" not in args_lower:
            dependency_link = source / "node_modules"
            expected_deps = frontend / "node_modules"
            if dependency_link.resolve() != expected_deps:
                raise ValueError(f"Connect {dependency_link} to {expected_deps} before building")
            for generated in (source / "dist", source / "src-tauri" / "gen"):
                if not generated.resolve().is_relative_to(root):
                    raise ValueError(f"Connect {generated} to an E-drive build directory before building")
            npm_cache(source, frontend, env)
            if "-skipnpmci" not in args_lower:
                args.append("-SkipNpmCi")

        if artifacts.is_relative_to(target):
            raise ValueError("Put installation packages outside the compiler cache")
        code = subprocess.call([str(powershell), "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                                "-File", str(script), *args], cwd=source, env=env)
        storage = preflight(root, reserve_gib=0, min_free_gib=config["minimumFreeGiB"], auto_reclaim=False)
        print(f"[listener-storage] {json.dumps(storage)}", flush=True)
        return code


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--package-script", type=Path, required=True)
    opts, forwarded = parser.parse_known_args()
    try:
        return run_package(opts.config, opts.package_script, forwarded)
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"[listener-storage] {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())