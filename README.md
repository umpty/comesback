<img src=".github/logo.svg" width="72" height="72" alt="">

# comesback

Proves that a restic, BorgBackup, Kopia or tar backup can be restored, by restoring it and checking the result.

Not released yet.

## Install and update

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- comesback
```

Windows:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/umpty/install/main/install.ps1))) -Name comesback
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/comesback` and `brew upgrade`.

## Usage

```sh
comesback
```

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
