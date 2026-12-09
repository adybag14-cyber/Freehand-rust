"""Package the release binary, then run the exact copy extracted from the archive."""

import argparse
import json
import shutil
import struct
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path


def check_architecture(data, system, architecture):
    arm = architecture == "arm64"
    if system == "windows":
        offset = struct.unpack_from("<I", data, 60)[0]
        correct = (
            data[:2] == b"MZ"
            and data[offset : offset + 4] == b"PE\0\0"
            and struct.unpack_from("<H", data, offset + 4)[0]
            == (0xAA64 if arm else 0x8664)
        )
    elif system == "linux":
        correct = data[:6] == b"\x7fELF\x02\x01" and struct.unpack_from("<H", data, 18)[
            0
        ] == (183 if arm else 62)
    else:
        correct = data[:4] == b"\xcf\xfa\xed\xfe" and struct.unpack_from("<I", data, 4)[
            0
        ] == (0x0100000C if arm else 0x01000007)
    if not correct:
        raise ValueError(f"Executable header does not match {system}-{architecture}")


def main():
    parser = argparse.ArgumentParser(__doc__)
    parser.add_argument("system", choices=("linux", "macos", "windows"))
    parser.add_argument("architecture", choices=("x64", "arm64"))
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    meta = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--locked", "--format-version=1"]
        )
    )
    version = next(
        p["version"] for p in meta["packages"] if p["name"] == "freehand-rust"
    )
    binary_name = "freehand.exe" if args.system == "windows" else "freehand"
    files = {
        binary_name: args.binary,
        "LICENSE": Path("LICENSE"),
        "THIRD_PARTY_NOTICES.md": Path("THIRD_PARTY_NOTICES.md"),
    }
    check_architecture(args.binary.read_bytes(), args.system, args.architecture)
    args.output.mkdir(parents=True, exist_ok=True)
    stem = f"freehand-v{version}-{args.system}-{args.architecture}"
    with tempfile.TemporaryDirectory() as tmp:
        extracted = Path(tmp)
        if args.system == "windows":
            path = args.output / (stem + ".zip")
            with zipfile.ZipFile(
                path, "w", compression=zipfile.ZIP_DEFLATED
            ) as archive:
                for name, src in files.items():
                    archive.write(src, name)
            with zipfile.ZipFile(path) as archive:
                if sorted(archive.namelist()) != sorted(files):
                    raise ValueError("Unexpected ZIP contents")
                archive.extractall(extracted)
        else:
            path = args.output / (stem + ".tar.gz")
            with tarfile.open(path, "w:gz") as archive:
                for name, src in files.items():
                    info = archive.gettarinfo(str(src), arcname=name)
                    info.mode = 0o755 if name == binary_name else 0o644
                    info.uid = info.gid = 0
                    info.uname = info.gname = ""
                    with src.open("rb") as stream:
                        archive.addfile(info, stream)
            with tarfile.open(path) as archive:
                if sorted(archive.getnames()) != sorted(files):
                    raise ValueError("Unexpected tar contents")
                for member in archive:
                    if not member.isfile():
                        raise ValueError(f"Expected regular file: {member.name}")
                    dest = extracted / member.name
                    with archive.extractfile(member) as stream, dest.open("wb") as out:
                        shutil.copyfileobj(stream, out)
                    dest.chmod(member.mode)
        for name, src in files.items():
            if (extracted / name).read_bytes() != src.read_bytes():
                raise ValueError(f"Archive content mismatch: {name}")
        exe = str(extracted / binary_name)
        if (
            subprocess.check_output([exe, "--version"], text=True).strip()
            != f"freehand {version}"
        ):
            raise ValueError("Packaged version differs from Cargo metadata")
        subprocess.run([exe, "--help"], stdout=subprocess.DEVNULL, check=True)
    print(f"Verified {path}")


if __name__ == "__main__":
    main()
