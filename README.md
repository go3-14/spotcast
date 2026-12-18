# Spotcast

Spotcast is a fast, private launcher that finds files by name or by what is inside them, and finds photos by description.

> **Status:** early development. Nothing is usable yet. Progress is tracked in the [milestones](https://github.com/go3-14/spotcast/milestones).

## Planned features

- Search by file name.
- Search inside documents and code.
- Find photos by description, for example "blue t-shirt near slide".
- Search by meaning, not only by exact words.
- Find text inside images (opt-in).
- Launch apps.

Everything runs on your own computer. Files are never modified.

## Platforms

- Linux first.
- Windows second.

## Build from source

```sh
git clone https://github.com/go3-14/spotcast.git
cd spotcast
mise install        # or install Rust with rustup, which reads rust-toolchain.toml
cargo build --workspace
cargo test --workspace
```

## Design

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- [docs/DECISIONS.md](docs/DECISIONS.md)

## Licence

MIT. See [LICENSE](LICENSE).
