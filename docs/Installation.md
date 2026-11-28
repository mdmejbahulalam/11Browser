# Installation

## From a release zip (Windows)
1. Download `11browser-<version>-windows-x64.zip` and `SHA256SUMS` from the release page.
2. Check the hash: `(Get-FileHash .\11browser-*.zip -Algorithm SHA256).Hash` must equal the line in `SHA256SUMS`.
3. Unzip anywhere and run `.\11browser.exe fetch https://example.com --dump text`. Keep any DLLs beside the executable.

With Scoop, use `scripts/11browser.scoop.json` as the manifest (fill in the release URL and hash).

## Docker
`docker build -t 11browser .` builds a distroless, non-root image whose default command is `serve --host 0.0.0.0 --port 9222`. A non-loopback bind requires `CDP_TOKEN`. Publish the port on loopback only: `-p 127.0.0.1:9222:9222 -e CDP_TOKEN=...`.

## From source (Windows)
```powershell
. .\scripts\dev-env.ps1        # loads the MSVC environment
cargo build -p eleven-cli --release
```
Variants: default (render on), `--features stealth`, `--no-default-features` (no renderer, no screenshots or PDF).
Release-size build: `cargo build --profile release-dist -p eleven-cli` or `scripts\package-windows.ps1`.
