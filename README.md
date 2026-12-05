# ShiftVault Connector

Remote, read-only viewing of the printers a user has set up in ShiftVault Desktop: progress, time left, temperatures and camera pictures, from anywhere, behind a username and password the user chooses.

```
printers (LAN) -> ShiftVault Connector (Raspberry Pi 3/4/5, Unraid Docker, or a PC) -> Cloudflare Tunnel -> https://printers.<your domain>
```

| Folder | What it is |
|---|---|
| `printer-core/` | Read-only printer protocols (Bambu, Snapmaker U1, Anycubic, FlashForge) and the pairing crypto. **Shared with ShiftVault Desktop** (path dependency), so a fix is made once. |
| `connector/` | The server: login, dashboard page, polling, LAN-only pairing/sync. `examples/e2e.rs` is an end-to-end API check. |
| `deploy/` | `install-pi.sh` and the systemd unit for Raspberry Pi OS Lite (64-bit). |
| `docs/` | **`PI-SETUP-GUIDE.md`** (end users, start to finish) and **`UNRAID-SETUP.md`** (owner). |
| `Dockerfile` | Builds the Unraid image (also produces the Pi binary with buildx). |
| `.github/workflows/release.yml` | Builds arm64, x86_64 and Windows binaries on a tag. Untested. |
| `dist/shiftvault-connector-source.tar.gz` | Source bundle for the Unraid `docker build`. Re-create it after any change (see below). |
| `printers.rs.desktop-backup` | The desktop app's printers.rs from before the shared-crate refactor. Safe to delete once the desktop GUI is verified. |

## How it works

- Setup, pairing and sync are only accepted from the home LAN (requests that carry Cloudflare/proxy headers are refused). The dashboard itself is reachable through the tunnel after login.
- Pairing: dashboard "Pair with desktop" shows a one-time code; ShiftVault Desktop (Printers > My printers > Remote viewing) encrypts the printer list with it (AES-256-GCM) and sends it over the LAN. A sync token is then kept in Windows Credential Manager so later changes sync automatically.
- Cameras are stills every 5 seconds, fetched only while someone has the dashboard open.
- Env: `SV_DATA_DIR` (default `./data`), `SV_PORT` (default 8787). `shiftvault-connector reset-login` clears the dashboard login.

## Develop

```powershell
cargo test -p printer-core
cargo build -p shiftvault-connector
$env:SV_DATA_DIR="$PWD\data"; cargo run -p shiftvault-connector      # http://localhost:8787
cargo run -p shiftvault-connector --example e2e -- http://127.0.0.1:8787   # needs a fresh data dir
```

Rebuild the Unraid bundle:

```powershell
tar -czf dist/shiftvault-connector-source.tar.gz --exclude=./target --exclude=./dist --exclude=./printers.rs.desktop-backup .
```

## Status

Verified: shared-crate tests, API end-to-end test, dashboard sign-in. Not yet verified: Docker/arm64 builds, Pi installer, Cloudflare tunnel, real printers through the connector. Roadmap items (live video, control, Windows service) are in the desktop app's `ROADMAP.md`, Stage 7c.
