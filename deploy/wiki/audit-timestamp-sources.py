"""Verify and audit upstream registry code whose timestamp dependency we retarget."""

import hashlib
import io
import json
import os
from pathlib import Path
import re
import tarfile
import tomllib
import urllib.request


ROOT = Path(__file__).resolve().parents[2]
VENDOR = ROOT / "vendor/timestamp-dependents"
# SHA-256 of the original crates.io archives, recorded in the pre-migration lockfile.
UPSTREAM = {
    "async_zip": ("0.0.17", "00b9f7252833d5ed4b00aa9604b563529dd5e11de9c23615de2dcdf91eb87b52"),
    "sqlx-core": ("0.8.5", "f743f2a3cea30a58cd479013f75550e879009e3a02f616f18ca699335aa248c3"),
    "sqlx-mysql": ("0.8.5", "0afdd3aa7a629683c2d750c2df343025545087081ab5942593a5288855b1b7a7"),
    "sqlx-postgres": ("0.8.5", "a0bedbe1bbb5e2615ef347a5e9d8cd7680fb63e77d9dafc0f29be15e53f1ebe6"),
    "sqlx-sqlite": ("0.8.5", "c26083e9a520e8eb87a06b12347679b142dc2ea29e6e409f805644a7a979a5bc"),
}
OMITTED = {"Cargo.lock", ".cargo_vcs_info.json", "Cargo.toml.orig", ".gitattributes", ".gitignore"}


def verify_source(archive_bytes, package, checksum):
    if hashlib.sha256(archive_bytes).hexdigest() != checksum:
        raise ValueError(f"{package}: original registry checksum changed")
    directory = VENDOR / package
    files = {p.relative_to(directory).as_posix() for p in directory.rglob("*") if p.is_file()}
    with tarfile.open(fileobj=io.BytesIO(archive_bytes)) as archive:
        for member in archive:
            name = Path(member.name).relative_to(package).as_posix()
            if not member.isfile() or name in OMITTED:
                continue
            original = archive.extractfile(member).read()
            if name == "Cargo.toml":
                original, count = re.subn(
                    rb'(\[dependencies\.chrono\]\n)version = "[^"]+"',
                    rb'\1package = "sad-chrono"\nversion = "=0.4.48"',
                    original,
                )
                if count != 1:
                    raise ValueError(f"{package}: upstream dependency declaration changed")
            if name not in files or (directory / name).read_bytes() != original:
                raise ValueError(f"{package}/{name} differs from the expected upstream source")
            files.remove(name)
    if files:
        raise ValueError(f"{package}: unexpected files {sorted(files)}")


def main():
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    locked = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    queries = []
    for name, (version, checksum) in UPSTREAM.items():
        package = f"{name}-{version}"
        if not any(p["name"] == name and p["version"] == version and "source" not in p for p in locked):
            raise ValueError(f"{package}: expected an actively locked path override")
        cached = next((cargo_home / "registry/cache").glob(f"*/{package}.crate"), None)
        if cached:
            archive_bytes = cached.read_bytes()
        else:
            url = f"https://static.crates.io/crates/{name}/{package}.crate"
            with urllib.request.urlopen(url, timeout=45) as response:
                archive_bytes = response.read()
        verify_source(archive_bytes, package, checksum)
        queries.append({"package": {"ecosystem": "crates.io", "name": name}, "version": version})

    # cargo-deny scans the real release graph. OSV checks the additional
    # registry identities for these five otherwise workspace-local sources.
    request = urllib.request.Request("https://api.osv.dev/v1/querybatch",
                                     data=json.dumps({"queries": queries}).encode(),
                                     headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=45) as response:
        results = json.load(response)["results"]
    if len(results) != len(queries):
        raise ValueError("OSV returned an incomplete advisory result")
    findings = [f"{query['package']['name']} {query['version']}: {finding['id']}"
                for query, result in zip(queries, results)
                for finding in result.get("vulns", [])]
    if findings:
        raise SystemExit("\n".join(findings))
    print(f"Verified upstream source and advisory status for {len(queries)} timestamp consumers.")


if __name__ == "__main__":
    main()
