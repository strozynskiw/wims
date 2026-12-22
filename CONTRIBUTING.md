# Contributing to Wims

Wims helps people find and remove large files. Changes should keep navigation responsive while the disk is busy and make the scope of every file operation clear.

## Build and run

Install stable [Rust](https://rustup.rs/) with Cargo, rustfmt and Clippy. Use a disposable folder with sample files when testing moves or Trash.

```sh
git clone https://github.com/strozynskiw/wims.git
cd wims
cargo run --release --locked -- .
```

## Run the checks

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
```

CI runs these checks on macOS, Linux and Windows. Three additional tests need local storage fixtures.

- Set `WIMS_BENCH_DIR` to a large existing folder for the filter benchmark. It measures input handling separately from background matching.
- Set `WIMS_SECOND_VOLUME` to a writable folder on a different volume from the system temporary directory for the two transfer tests. The move test uses a temporary recovery directory in place of system Trash.

With both variables set, run `cargo test --release --locked -- --include-ignored --nocapture`.

## Where to start

| Code | Responsibility |
| --- | --- |
| [app](src/app.rs) | Keyboard commands, navigation, cached views and job results |
| [scanner](src/scanner.rs) | Recursive sizes, hard links, ranking and duplicates |
| [operations](src/operations.rs) | Trash, file changes and verified transfers |
| [storage](src/storage.rs) | Filesystem identity and allocation on each platform |
| [ui](src/ui/mod.rs) | Terminal layout, prompts and feedback |
| [tests](src/tests.rs) | Navigation, rendering and filesystem regression tests |

## Issues and pull requests

For a bug report, include your OS, terminal, steps to reproduce, expected result and what happened. Use sample filenames and remove private paths from screenshots.

Keep a pull request focused on one change. Include a regression test for behavior changes and a terminal screenshot for visible changes. Mention which platforms you tested and any checks you could not run.
