<img src=".github/logo.svg" width="72" height="72" alt="">

# comesback

Proves that a restic backup can be restored, by restoring it and checking the result.

Not released yet.

## Install and update

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- comesback
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/comesback` and `brew upgrade`.

## Usage

```sh
comesback check restic /srv/backup
```

It takes the password from where restic does, restores a random sample of the newest snapshot into a private temporary directory, compares it with the live files, and removes it. The repository is only read.

`comesback check --help` describes every option.

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/architecture.md](docs/architecture.md).

## License

[MIT](LICENSE)
