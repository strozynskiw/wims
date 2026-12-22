# Wims

[![CI](https://github.com/strozynskiw/wims/actions/workflows/test.yml/badge.svg)](https://github.com/strozynskiw/wims/actions/workflows/test.yml)
[![Latest release](https://img.shields.io/github/v/release/strozynskiw/wims)](https://github.com/strozynskiw/wims/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-398466)](LICENSE)

Wims is a keyboard-driven terminal file manager for cleaning up disk space. It ranks files and folders together by **space occupied on disk**, keeps the scan in memory as you explore, and estimates what you could free before you move anything to Trash.

![Wims showing recordings, archives and folders ranked by disk use, with a sparse 4 GiB disk image occupying zero bytes](docs/screenshots/files.png)

In this sample folder, the 4 GiB disk image occupies **0 B**. The screen recordings take up **200 MiB**. Wims puts the recordings first.

## Install

Download the archive for your computer and extract it. **No Rust installation is needed.**

| System | Download |
| --- | --- |
| macOS | [Apple silicon and Intel](https://github.com/strozynskiw/wims/releases/latest/download/wims-macos-universal.tar.gz) |
| Linux | [x64](https://github.com/strozynskiw/wims/releases/latest/download/wims-linux-x64.tar.gz) or [ARM64](https://github.com/strozynskiw/wims/releases/latest/download/wims-linux-arm64.tar.gz) |
| Windows | [x64](https://github.com/strozynskiw/wims/releases/latest/download/wims-windows-x64.zip) or [ARM64](https://github.com/strozynskiw/wims/releases/latest/download/wims-windows-arm64.zip) |

**macOS and Linux** — Open a terminal in the extracted folder and run `./wims ~/Downloads`. To install for your user account, run these commands there.

```sh
mkdir -p "$HOME/.local/bin"
install -m 755 wims "$HOME/.local/bin/wims"
export PATH="$HOME/.local/bin:$PATH"
wims --version
```

If needed, add the `export` line to `~/.zshrc` or `~/.bashrc` so new terminals also find Wims.

**Windows** — Choose **Extract All**, open PowerShell in the folder containing `wims.exe`, and run `.\wims.exe "$HOME\Downloads"`. To use `wims` from any folder, add the folder containing `wims.exe` to your user `Path`.

The [release page](https://github.com/strozynskiw/wims/releases/latest) includes SHA-256 checksums. The Mac build is ad hoc signed and has no Apple notarization. The Windows builds have no publisher signature. Your operating system may ask you to confirm the download.

### Build from source

With a recent stable [Rust toolchain](https://rustup.rs/), you can also install from GitHub.

```sh
cargo install --git https://github.com/strozynskiw/wims.git --locked
```

Run `wims` in the current directory or pass a folder to scan.

```sh
wims ~/Downloads
```

From a local checkout, use `cargo run --release --locked -- .` to try it without installing. Press **?** for help and **q** to quit.

## Find what takes up space

| Key | View | What you can do |
| --- | --- | --- |
| **1** | Files | Compare files and recursive folder totals. Press **Enter** to open a folder and **Backspace** to return. |
| **2** | Tree | Expand a branch with **Enter**, or press **→** to open it in Files. |
| **3** | Top Files | Find the 200 largest files under the current folder. Press **Enter** to reveal one in Files. |
| **4** | Duplicates | Check for identical content on demand. Press **K** to choose which copy to keep. |

![Expanded folder tree showing the space used by interviews, rough cuts and photo exports](docs/screenshots/tree.png)

The scan runs in the background. You can browse while it works. Opening a measured subfolder reuses the scan, and returning to a recent folder restores your position and filter. Press **r** to pick up external changes. The cache lasts for the current session.

**Size** is the logical file length. **On disk** estimates the space allocated by the filesystem. Press **s** to cycle through disk use, logical size, name and date. **S** returns to the largest item on disk.

An ellipsis means Wims is still measuring. **≥** marks a partial total, and a dash means a measurement is unavailable. Press **!** to see skipped paths.

## Review a cleanup

1. Press **Space** to mark files or folders, or **Shift+↑** and **Shift+↓** to extend a selection. Files, Tree and Top Files share marks until you open a different folder.
2. Press **d** or **Delete** to review the paths and estimated savings. Review includes marks hidden by a filter or collapsed branch. A folder includes all its contents.
3. Press **y** to move the selection to system Trash. **Enter**, **Esc** and **n** cancel the prompt and keep your marks.

![Wims asking for confirmation before moving three marked items to Trash, with 232 MiB in estimated savings](docs/screenshots/review.png)

**Wims never empties Trash.** Space may stay occupied until you empty it yourself. Wims counts hard-linked data once and only when all links are selected. Filesystem snapshots, clones and incomplete scans can affect actual savings.

After a move to Trash, Wims updates the affected rows and totals from the existing scan. You can keep working without reopening branches or waiting for the drive to be scanned again.

## More shortcuts

| Keys | Action |
| --- | --- |
| ↑ ↓ or `k` `j` | Move the cursor |
| `g` `G` or Page Up / Down | Jump to the ends or move a page |
| `[` `]` or `L` | Go back, go forward or enter a path |
| `/` or `.` | Filter names or toggle hidden files |
| `i` | Inspect an item |
| `e` or `c` | Expand or collapse all folders in Tree |
| `y` `x` `p` | Copy, cut and paste |
| `n` or `R` | Create a folder or rename an item |
| Esc | Cancel work or clear a selection, filter or clipboard |

## File safety

Wims refuses to overwrite existing destinations. Trash operations require confirmation and stop if system Trash is unavailable. A failed or cancelled batch can leave some items already in Trash. Wims reports how many completed.

Cross-volume moves require an additional confirmation. Wims verifies the copied contents before sending the source to Trash. Copies preserve regular file contents and permissions. Extended attributes, ACLs and hard-link relationships are not preserved. See [file operations and disk measurements](docs/file-safety.md) for details.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) to build Wims, run the tests or report a bug. For security concerns, see [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
