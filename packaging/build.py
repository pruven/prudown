"""Build and smoke-test the installers for the current desktop platform."""

import argparse
import gzip
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
from importlib.metadata import distributions
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]
APP_ID = "io.prudown.Prudown"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
ARCH = {"AMD64": "x86_64", "aarch64": "arm64"}.get(platform.machine(), platform.machine())
SYSTEM = platform.system()
EXE = ".exe" if SYSTEM == "Windows" else ""
WORKER = "prudown-mirage" + EXE


def run(*args, **kwargs):
    return subprocess.run(args, cwd=ROOT, check=True, **kwargs)


def bundle_worker(work):
    from cactus.agent import fetch

    run(sys.executable, "-m", "PyInstaller", "--noconfirm", "--onedir",
        "--name", "mirage-worker", "--distpath", work, "--workpath", work / "pyi",
        "--specpath", work, "--collect-binaries", "pypdfium2_raw",
        "--collect-data", "pypdfium2_raw", ROOT / "src/mirage.py")
    worker = work / "mirage-worker"
    (worker / ("mirage-worker" + EXE)).rename(worker / WORKER)
    assets = worker / "assets"
    assets.mkdir()
    library = fetch.fetch_library(dest_dir=assets)
    if SYSTEM == "Darwin":
        run("codesign", "--force", "--sign", "-", library)
    weights = Path(fetch.fetch_weights(fetch.MIRAGE))
    if fetch._sha256(weights) != fetch.MODEL_SHA256[fetch.MIRAGE]:
        raise RuntimeError("The Mirage weights do not match the pinned model checksum")
    shutil.copy2(weights, assets / "mirage.cact")

    notices = worker / "licenses"
    notices.mkdir()
    shutil.copy2(fetch._artifact("LICENSE"), notices / "Cactus-and-Mirage.txt")
    python_version = platform.python_version()
    with urlopen(f"https://raw.githubusercontent.com/python/cpython/v{python_version}/LICENSE", timeout=30) as source:
        (notices / "CPython.txt").write_bytes(source.read())
    for distribution in distributions():
        for entry in distribution.files or ():
            if not entry.parts[0].endswith(".dist-info"):
                continue
            if "licenses" not in entry.parts and not entry.name.upper().startswith(("LICENSE", "COPYING", "NOTICE")):
                continue
            original = Path(distribution.locate_file(entry))
            if original.is_file():
                target = notices / distribution.metadata["Name"] / Path(*entry.parts[1:])
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(original, target)
    rust_notices(notices)
    return worker


def rust_notices(notices, target=None):
    if target is None:
        version = run("rustc", "-vV", capture_output=True, text=True).stdout
        target = next(line.removeprefix("host: ") for line in version.splitlines()
                      if line.startswith("host: "))
    metadata = run("cargo", "metadata", "--locked", "--format-version", "1",
                   "--filter-platform", target, capture_output=True, text=True)
    for package in json.loads(metadata.stdout)["packages"]:
        if package["source"] is None:
            continue
        directory = Path(package["manifest_path"]).parent
        files = {path for path in directory.iterdir()
                 if path.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "THIRD_PARTY"))
                 and path.is_file()}
        if package["source"].startswith("git+https://github.com/anomalyco/rune"):
            files.add(directory.parents[1] / "LICENSE")
        if package["license_file"]:
            files.add(directory / package["license_file"])
        for path in files:
            if path.is_file():
                target = notices / "Rust" / f'{package["name"]}-{package["version"]}' / path.name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(path, target)


def test_worker(worker, work):
    from PIL import Image, ImageDraw, ImageFont

    image = Image.new("RGB", (800, 450), "white")
    draw = ImageDraw.Draw(image)
    draw.text((35, 35), "BICYCLE REPAIR INVOICE", fill="black", font=ImageFont.load_default(size=53))
    draw.text((35, 145), "Wheel replacement", fill="black", font=ImageFont.load_default(size=40))
    env = {key: value for key, value in os.environ.items()
           if key not in {"PRUDOWN_PYTHON", "CACTUS_LIB_PATH", "CACTUS_MIRAGE_WEIGHTS", "PYTHONHOME", "PYTHONPATH"}}
    env.update(HF_HUB_OFFLINE="1", HF_HOME=str(work / "empty-hf-cache"),
               XDG_CACHE_HOME=str(work / "empty-runtime-cache"), PATH="")
    for extension in ("png", "pdf"):
        sample = work / f"sample.{extension}"
        image.save(sample)
        result = run(worker / WORKER, sample, env=env, capture_output=True, text=True, timeout=180)
        response = json.loads(result.stdout)
        if not response.get("name"):
            raise RuntimeError(f"Bundled Mirage could not name {extension}: {response}")


def icon(size):
    from PIL import Image, ImageDraw

    image = Image.new("RGBA", (256, 256))
    draw = ImageDraw.Draw(image)
    draw.rounded_rectangle((10, 10, 245, 245), radius=58, fill="#a9efc7")
    draw.line([(128, 57), (128, 169)], fill="#101814", width=16)
    draw.line([(85, 126), (128, 169), (171, 126)], fill="#101814", width=16, joint="curve")
    draw.rounded_rectangle((80, 188, 176, 203), radius=7, fill="#101814")
    return image.resize((size, size), Image.Resampling.LANCZOS)


def copy_app(binary, worker, directory):
    directory.mkdir(parents=True, exist_ok=True)
    shutil.copy2(binary, directory / ("prudown" + EXE))
    shutil.copytree(worker, directory / worker.name, symlinks=True)


def linux_glibc_min(directory):
    versions = set()
    for path in directory.rglob("*"):
        if not path.is_file() or path.is_symlink():
            continue
        with path.open("rb") as source:
            if source.read(4) != b"\x7fELF":
                continue
        result = run("readelf", "--version-info", path, capture_output=True, text=True)
        versions.update(re.findall(r"\bGLIBC_(\d+\.\d+(?:\.\d+)?)\b", result.stdout))
    if not versions:
        raise RuntimeError("Could not determine the Linux runtime compatibility")
    return max(versions, key=lambda version: tuple(map(int, version.split("."))))


def root_owned(info):
    if info.isfile() and not info.mode & stat.S_IROTH:
        raise RuntimeError(f"Users cannot read this root-owned package file: {info.name}")
    info.uid = info.gid = 0
    info.uname = info.gname = "root"
    return info


def archive(path, mode, root, entries):
    with tarfile.open(path, mode, format=tarfile.PAX_FORMAT) as tar:
        for entry in entries:
            tar.add(root / entry, arcname=entry, filter=root_owned)


def package_linux(binary, worker, work, output, selected):
    root = work / "linux"
    app = root / "usr/lib/prudown"
    copy_app(binary, worker, app)
    bundled_worker = app / worker.name
    # Cactus downloads can have owner-only permissions. Both Linux packages
    # install these files as root, and the worker runs as the desktop user.
    for asset in (bundled_worker / "assets").iterdir():
        asset.chmod(0o644)
    test_worker(bundled_worker, work)
    launcher = root / "usr/bin/prudown"
    launcher.parent.mkdir(parents=True)
    launcher.symlink_to("../lib/prudown/prudown")
    desktop = root / f"usr/share/applications/{APP_ID}.desktop"
    desktop.parent.mkdir(parents=True)
    shutil.copy2(ROOT / "packaging" / desktop.name, desktop)
    image = root / f"usr/share/icons/hicolor/256x256/apps/{APP_ID}.png"
    image.parent.mkdir(parents=True)
    icon(256).save(image)
    minimum = linux_glibc_min(app)
    if selected in ("all", "deb"):
        deb_arch = {"x86_64": "amd64", "arm64": "arm64"}[ARCH]
        deb = work / "debian"
        deb.mkdir()
        (deb / "debian-binary").write_bytes(b"2.0\n")
        (deb / "control").write_text(
            f"Package: prudown\nVersion: {VERSION}\nArchitecture: {deb_arch}\n"
            "Maintainer: Prudown project <pruven@users.noreply.github.com>\n"
            f"Depends: libc6 (>= {minimum}), libgcc-s1, libstdc++6, libxkbcommon0, libfontconfig1, libvulkan1\n"
            "Section: utils\nPriority: optional\n"
            "Description: Rename new images and PDFs with on-device Mirage\n",
            encoding="utf-8",
        )
        archive(deb / "control.tar.gz", "w:gz", deb, ["control"])
        archive(deb / "data.tar.xz", "w:xz", root, ["usr"])
        result = output / f"prudown_{VERSION}_{deb_arch}.deb"
        run("ar", "rcs", result, *(deb / entry for entry in ("debian-binary", "control.tar.gz", "data.tar.xz")))
        if shutil.which("dpkg-deb"):
            run("dpkg-deb", "--info", result)
    if selected in ("all", "arch") and ARCH == "x86_64":
        # Pacman reads package metadata and the gzip-compressed file integrity manifest.
        (root / ".PKGINFO").write_text(
            f"pkgname = prudown\npkgbase = prudown\npkgver = {VERSION}-1\n"
            "pkgdesc = Rename new images and PDFs with on-device Mirage\n"
            "url = https://github.com/pruven/prudown\n"
            f"builddate = {os.environ.get('SOURCE_DATE_EPOCH', int(time.time()))}\n"
            f"size = {sum(path.stat().st_size for path in root.rglob('*') if path.is_file())}\n"
            f"arch = x86_64\ndepend = glibc>={minimum}\ndepend = gcc-libs\n"
            "depend = libxkbcommon\ndepend = fontconfig\ndepend = vulkan-icd-loader\n",
            encoding="utf-8",
        )
        mtree = run("bsdtar", "--format=mtree", "--options=!all,type,uid,gid,mode,time,size,sha256,link",
                    "--uid", "0", "--gid", "0", "-cf", "-", "-C", root, ".PKGINFO", "usr", capture_output=True)
        (root / ".MTREE").write_bytes(gzip.compress(mtree.stdout))
        arch_tar = work / "arch.tar"
        archive(arch_tar, "w", root, [".PKGINFO", ".MTREE", "usr"])
        result = output / f"prudown-{VERSION}-1-x86_64.pkg.tar.zst"
        run("zstd", "-q", "-f", "-10", arch_tar, "-o", result)
        result.chmod(0o644)
        if shutil.which("pacman"):
            run("pacman", "-Qip", result)
    elif selected == "arch":
        raise SystemExit("The Omarchy package is built on x86_64 Linux.")


def package_macos(binary, worker, work, output):
    stage = work / "dmg"
    app = stage / "Prudown.app"
    contents = app / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "Resources").mkdir()
    shutil.copy2(binary, contents / "MacOS/prudown")
    # PyInstaller signs its executables and libraries during collection.
    # Keep the mixed code and data tree together when sealing the app bundle.
    bundled_worker = contents / "Resources/mirage-worker"
    shutil.copytree(worker, bundled_worker, symlinks=True)
    icon(1024).save(contents / "Resources/Prudown.icns")
    (contents / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleName": "Prudown",
        "CFBundleDisplayName": "Prudown",
        "CFBundleIdentifier": APP_ID,
        "CFBundleExecutable": "prudown",
        "CFBundleIconFile": "Prudown.icns",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": VERSION,
        "CFBundleVersion": VERSION,
        "LSMinimumSystemVersion": "12.0",
        "LSUIElement": True,
    }))
    run("codesign", "--force", "--sign", "-", app)
    run("codesign", "--verify", "--deep", "--strict", app)
    test_worker(bundled_worker, work)
    (stage / "Applications").symlink_to("/Applications", target_is_directory=True)
    run("hdiutil", "create", "-ov", "-srcfolder", stage, "-volname", "Prudown", "-format", "UDZO",
        output / f"Prudown-{VERSION}-macos-{ARCH}.dmg")


def package_windows(binary, worker, work, output):
    payload = work / "windows"
    copy_app(binary, worker, payload)
    icon(256).save(payload / "Prudown.ico")
    compiler = os.environ.get("PRUDOWN_ISCC") or shutil.which("ISCC")
    if not compiler:
        compiler = Path(os.environ["ProgramFiles(x86)"]) / "Inno Setup 6/ISCC.exe"
    run(compiler, f"/DVersion={VERSION}", f"/DPayload={payload}", f"/DOutput={output}",
        ROOT / "packaging/Prudown.iss")


def publish(package, output):
    with tempfile.TemporaryDirectory(prefix=".prudown-package-", dir=output) as directory:
        staged = Path(directory) / package.name
        shutil.copyfile(package, staged)
        staged.chmod(0o644)
        staged.replace(output / package.name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--format", choices=("all", "deb", "arch"), default="all")
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    parser.add_argument("--binary", type=Path, help="Use a previously built native Prudown executable")
    parser.add_argument("--check-tag", action="store_true", help="Validate the release tag and exit")
    arguments = parser.parse_args()
    if arguments.check_tag:
        tag = os.environ.get("GITHUB_REF_NAME")
        if tag != f"v{VERSION}":
            parser.error(f"Release tag {tag!r} must match Cargo.toml version v{VERSION}.")
        return
    if SYSTEM not in {"Linux", "Darwin", "Windows"} or (arguments.format != "all" and SYSTEM != "Linux"):
        parser.error("Select a package format supported by this build host")
    env = os.environ.copy()
    if SYSTEM == "Darwin":
        env.setdefault("MACOSX_DEPLOYMENT_TARGET", "12.0")
    binary = arguments.binary
    if binary is None:
        run("cargo", "build", "--release", "--locked", env=env)
        binary = ROOT / "target/release" / ("prudown" + EXE)
    binary = binary.resolve(strict=True)
    output = arguments.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="prudown-package-") as directory:
        work = Path(directory)
        packages = work / "packages"
        packages.mkdir()
        worker = bundle_worker(work)
        if SYSTEM == "Windows":
            test_worker(worker, work)
        if SYSTEM == "Linux":
            package_linux(binary, worker, work, packages, arguments.format)
        elif SYSTEM == "Darwin":
            package_macos(binary, worker, work, packages)
        else:
            package_windows(binary, worker, work, packages)
        for package in packages.iterdir():
            publish(package, output)


if __name__ == "__main__":
    main()
