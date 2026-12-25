# Contributing

This project follows the [umpty handbook](https://github.com/umpty/handbook). Read `process.md` there before the first change.

```sh
make check
```

runs the lint, tests and audit of CI. `make fmt` formats. A change is ready when `make check` passes.

## Requirements

- Rust through [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`
- make
- `make setup` installs the remaining tools, and downloads the backup programs that the tests restore with into `target/tools`
- docker for the tests that load database dumps. Without it they are skipped, except in CI on Linux

## Deviations

- There is no Windows build. The containment of hostile content rests on opening files relative to a directory, on process groups and on permissions of the owner, and all three work differently there.
