"""Extract an already downloaded, lockfile-verified crate without tar timestamps.

Some crates carry dates before exFAT's supported range. File content is unchanged;
only archive timestamps are omitted. Never downloads or executes archive content.
"""
import argparse
import hashlib
import json
import pathlib
import tarfile
import tomllib

parser = argparse.ArgumentParser()
parser.add_argument("package")
parser.add_argument("version")
parser.add_argument("--manifest-dir", default="server")
args = parser.parse_args()
root = pathlib.Path(__file__).resolve().parent.parent
manifest = (root / args.manifest_dir / "Cargo.lock").resolve()
if not manifest.is_relative_to(root):
    raise ValueError("Lockfile must be within the D project")
packages = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]
entry = next(p for p in packages if p["name"] == args.package and p["version"] == args.version)
if entry.get("source") != "registry+https://github.com/rust-lang/crates.io-index":
    raise ValueError("Only locked crates.io packages are accepted")
stem = f"{args.package}-{args.version}"
registry = root / ".tools/cargo/registry"
archives = list((registry / "cache").glob(f"*/{stem}.crate"))
if len(archives) != 1:
    raise ValueError("Expected one downloaded registry archive")
archive = archives[0]
if hashlib.sha256(archive.read_bytes()).hexdigest() != entry["checksum"]:
    raise ValueError("Archive does not match Cargo.lock checksum")
destination = registry / "src" / archive.parent.name / stem
if (destination / ".cargo-ok").exists():
    raise ValueError("Package is already unpacked; no repair needed")
files = 0
with tarfile.open(archive, "r:gz") as bundle:
    members = bundle.getmembers()
    if sum(member.size for member in members) > 64 * 1024 * 1024:
        raise ValueError("Archive exceeds repair size limit")
    checked = []
    for member in members:
        relative = pathlib.PurePosixPath(member.name)
        if relative.is_absolute() or ".." in relative.parts or relative.parts[0] != stem:
            raise ValueError("Unexpected archive path")
        if not (member.isdir() or member.isfile()):
            raise ValueError("Links and special files are not accepted")
        target = destination.joinpath(*relative.parts[1:])
        if not target.resolve().is_relative_to(destination.resolve()):
            raise ValueError("Archive path escapes package directory")
        checked.append((member, target))
    for member, target in checked:
        if member.isdir():
            target.mkdir(parents=True, exist_ok=True)
        else:
            target.parent.mkdir(parents=True, exist_ok=True)
            with bundle.extractfile(member) as source, target.open("wb") as output:
                while chunk := source.read(1024 * 1024):
                    output.write(chunk)
            files += 1
(destination / ".cargo-ok").write_text('{"v":1}', encoding="utf-8")
print(json.dumps({"package": stem, "files": files, "archive_checksum_verified": True,
                  "timestamps": "filesystem defaults", "destination": str(destination)}))
