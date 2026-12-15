# Prudown

Prudown is a native desktop app that renames new files with generic or scrambled names in Downloads and any other folders you choose. The interface uses Rune. Cactus Mirage reads images and the first page of PDFs on your device. Prudown uses detected text, objects, or the scene to make a short filename.

## Install

The installers include Python, the Cactus engine, and the Mirage model. File naming works offline from the first run.

| Platform | Installer |
| --- | --- |
| Omarchy or Arch Linux x86-64 | Install `prudown-…-x86_64.pkg.tar.zst` with `sudo pacman -U ./prudown-…-x86_64.pkg.tar.zst`. |
| Debian or Ubuntu | Install the `.deb` for your architecture with `sudo apt install ./prudown_….deb`. |
| Windows x64 | Run `Prudown-…-windows-x64.exe`. This installs Prudown for the current user. |
| macOS (Apple Silicon) | Open the `.dmg` and drag Prudown to Applications. |

On Omarchy, Prudown appears in the bar’s tray drawer. You can pin it from the tray’s management popup. Left-click to reopen Prudown or right-click for its menu. Selecting Prudown in the app launcher also reopens a running instance.

### Build installers

Pushing a tag that matches `v*` starts the [installer workflow](.github/workflows/installers.yml). The tag must match the version in `Cargo.toml`, such as `v0.2.0` for version `0.2.0`. After every platform build succeeds, the workflow publishes the installers together on the GitHub Release for that tag. New releases get generated release notes. Manual runs upload the installers as workflow artifacts for testing. Windows installers are unsigned and macOS builds are ad-hoc signed without notarization.

To build on a native host, install the source-build tools below and use Python 3.11 or later:

```sh
python -m pip install -r packaging/requirements.txt
python packaging/build.py
```

Artifacts are written to `dist/`. On Linux, the builder uses `ar` and `readelf` from binutils, plus `bsdtar` and `zstd` for the Arch package. Use `--format deb` or `--format arch` to produce one package. The Debian package requires at least the glibc version used by the built application and runtime. The workflow uses Ubuntu 22.04 to target older Linux installations. Windows requires Inno Setup 6. Set `PRUDOWN_ISCC` to the compiler's full path if it uses a custom install location. macOS uses Xcode Command Line Tools and `hdiutil`.

## Run from source

Install Rust 1.97 or later, plus Python 3.10 or later with pip. Use a Python build for your machine's architecture. On Windows, use the Rust MSVC toolchain and Visual Studio C++ Build Tools. On Linux, the native folder picker requires an XDG desktop portal with a FileChooser backend.

In the repository root on Linux or macOS:

```sh
python3 -m venv .venv
.venv/bin/python -m pip install -r requirements.txt
cargo run --locked
```

On Windows PowerShell:

```powershell
py -3 -m venv .venv
.venv\Scripts\python.exe -m pip install -r requirements.txt
cargo run --locked
```

An existing virtual environment can be used by setting `PRUDOWN_PYTHON` to its Python executable. For a release build, run `cargo build --release --locked` on your target OS. The binary is in `target/release`. For launches outside the repository, place the Python environment alongside the executable or set `PRUDOWN_PYTHON` before launching.

## Use

1. On first run, choose the folders to watch and whether to **Launch at login** and **Start watching now**.
2. Use **Activity** to pause or resume watching, see recent renames, or select **Undo** to restore a file's original name. Use **Settings** to change watched folders or launch at login.
3. Drop or download a supported file directly into a watched folder. With a source build, the first eligible file can take longer while Cactus downloads and caches the Mirage model and runtime.

Prudown supports JPEG, PNG, WebP, GIF, BMP, TIFF, and PDF. It checks files directly inside watched folders and waits for their size and modification time to settle. Existing files, subfolders, hidden files, symlinks, and unsupported formats are skipped. Descriptive filenames are preserved. Eligible names include recognizable placeholders (such as `Untitled (1)` or `image(1)`), numeric names, camera and screenshot numbers, hashes, UUIDs, long mixed letter-and-number identifiers, and keyboard mashes of at least eight characters confined to a group of four consecutive keys on one keyboard row, with a repeated three-character sequence (such as `asdafasdafa`). The filename filter is conservative and may leave unfamiliar scrambled names unchanged. The original extension stays intact. If a name is taken, Prudown adds a numeric suffix.

## Tray and launch at login

Closing the window keeps Prudown running in the system tray or macOS menu bar. The icon's menu can open the window, open Settings, pause or resume watching, or quit the app. On Linux desktops without a StatusNotifier tray host, Prudown opens a regular window and exits when you close it.

**Launch at login** is off by default. When enabled, Prudown starts in the background after you sign in. It still respects whether watching was paused. If you move the executable, toggle launch at login off and back on from the new location.

## Updates

Prudown checks GitHub on startup after setup and once a day while it runs, including in the tray. In **Settings → Updates**, you can turn off background checks or select **Check now**. When a newer stable release is available, select **Download update**. Prudown verifies the installer's SHA-256 checksum before offering to open it.

- **Windows**. Select **Run installer** to start setup and close Prudown.
- **macOS**. Select **Open disk image**, quit Prudown, then replace it in Applications.
- **Linux**. Select **Open download folder**. Quit Prudown and install the package with your package manager. From that folder, use `sudo pacman -U ./prudown-update.pkg.tar.zst` on Arch or `sudo apt install ./prudown-update.deb` on Debian or Ubuntu.

When there is no verified installer for the current installation, Settings links to the GitHub release.

Run `cargo test --locked` for the watcher, startup registration, wizard, and updater tests.
