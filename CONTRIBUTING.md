# Contributing

Thanks for helping. Small, focused pull requests are easiest to review.

## Before you start

- Open an issue first for anything bigger than a bug fix, so we can agree on the approach.
- One change per pull request. Link the issue with `Closes #N`.

## Development

You need a Debian or Ubuntu machine with the packages listed in `install.sh`.

```sh
cargo build --release     # the web UI in web/ is embedded in the binary
cargo test --release
```

Run it locally against a test data folder:

```sh
BT_DATA=./data BT_RUN=./run BT_BIND=127.0.0.1:3270 ./target/release/browser-t serve
```

## Style

- Rust: `cargo fmt` and no new warnings.
- Web: plain HTML, CSS and JavaScript, no build step and no frameworks.
- Keep user-facing text short and plain.

## Pull requests

- Describe what changed and how you tested it.
- Update `CHANGELOG.md` under **Unreleased**.
