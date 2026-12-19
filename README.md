<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/soundtime-signature-white.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/soundtime-signature.png">
    <img src="docs/assets/soundtime-signature.png" width="320" alt="SoundTime">
  </picture>
</h1>

<p align="center"><strong>Self-hosted music streaming with peer-to-peer sharing</strong></p>

<p align="center">
  <a href="https://github.com/CICCADA-CORP/SoundTime/actions/workflows/ci.yml?query=branch%3Amain"><img src="https://github.com/CICCADA-CORP/SoundTime/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status on main"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg" alt="License: AGPL-3.0-or-later"></a>
  <a href="backend/crates/soundtime-server/Cargo.toml"><img src="https://img.shields.io/badge/version-0.1.0-green.svg" alt="Package version: 0.1.0"></a>
  <a href=".github/workflows/ci.yml"><img src="https://img.shields.io/badge/Rust-1.97.0-orange.svg" alt="Rust 1.97.0 in CI"></a>
  <a href=".github/workflows/ci.yml"><img src="https://img.shields.io/badge/Node.js-24-339933.svg" alt="Node.js 24 in CI"></a>
</p>

<p align="center">
  <a href="https://discord.gg/UVCZCNcJvM"><img src="https://img.shields.io/badge/Discord-Join%20the%20community-5865F2?style=for-the-badge&amp;logo=discord&amp;logoColor=white" alt="Join the SoundTime Discord"></a>
</p>

SoundTime is a self-hosted music server for your own audio collection. Browse by artist or album, build a queue, and listen from a desktop or mobile browser. You decide who can access the web catalog and whether your server shares music with other SoundTime instances.

[Install from your terminal](#guided-installation) · [Manual installation](#manual-installation) · [Library and playback](#library-and-playback) · [Operating an instance](#operating-an-instance) · [Development](#development) · [API reference](docs/api-reference.md) · [Community](#community) · [Disclaimer](#disclaimer)

## Quick start

### Guided installation

**Copy the block for your terminal and press Enter.** It downloads SoundTime CLI 2.0.2, verifies the archive and starts the installer. You can run it on the host itself or on the computer you use to manage a remote server or NAS.

**macOS or Linux**

```sh
sh -c 'start=$(curl -fsSL https://raw.githubusercontent.com/CICCADA-CORP/SoundTime/installer-v2.0.2/installer/bootstrap.sh) && exec sh -c "$start"'
```

**Windows PowerShell**

```powershell
$start = Join-Path $env:TEMP ("SoundTime-" + [guid]::NewGuid() + ".cmd")
try {
    Invoke-WebRequest -UseBasicParsing -ErrorAction Stop -Uri 'https://raw.githubusercontent.com/CICCADA-CORP/SoundTime/installer-v2.0.2/installer/bootstrap.cmd' -OutFile $start
    & $start
} finally {
    Remove-Item -LiteralPath $start -ErrorAction SilentlyContinue
}
```

**Windows Command Prompt (cmd)**

```bat
powershell.exe -NoProfile -Command "$f=Join-Path $env:TEMP ('SoundTime-'+[guid]::NewGuid()+'.cmd'); try { Invoke-WebRequest -UseBasicParsing -ErrorAction Stop 'https://raw.githubusercontent.com/CICCADA-CORP/SoundTime/installer-v2.0.2/installer/bootstrap.cmd' -OutFile $f; & $f; exit $LASTEXITCODE } finally { Remove-Item -LiteralPath $f -ErrorAction SilentlyContinue }"
```

Choose **This computer** to detect your operating system, or **Another machine** to install over SSH. For SSH, enter the host, account and port. The CLI detects the remote system and architecture, shows where your music will live, and checks Docker, the installation folder and the ports before you confirm. For a NAS managed through Synology Container Manager or QNAP Container Station, choose the project export under **Another machine**.

SoundTime needs Docker with Linux containers on the host that will run your library. You can choose local or S3-compatible audio storage and create your first administrator account in the terminal. The installer runs in English. Use `--help` to see its commands. [Installation guide](docs/install.md)

On a root installation, port 80 is used when available and the URL needs no port suffix; to choose another port, use `PORT=xxxx ./install.sh` or `./soundtime install --port xxxx`. The public address is detected automatically. To publish the instance in the directory, open **Admin → Settings → Public Directory** and use `https://list.soundtime.app` as the directory URL.

To keep a copy of the CLI, download and extract the complete archive. [Download ZIP](https://github.com/CICCADA-CORP/SoundTime/releases/download/installer-v2.0.2/SoundTime-CLI.zip) · [SHA-256 checksum](https://github.com/CICCADA-CORP/SoundTime/releases/download/installer-v2.0.2/SoundTime-CLI.zip.sha256)

### Manual installation

You can install SoundTime directly from the repository with Git and Docker Compose. Use Docker Desktop with Linux containers on Windows or macOS, or Docker Engine with Compose on Linux. Run these steps on the machine that will host SoundTime. Compose pulls the published AMD64 or ARM64 images. [Development setup for building from source](#development)

#### 1. Configure a new instance

```sh
git clone https://github.com/CICCADA-CORP/SoundTime.git
cd SoundTime
```

On **macOS or Linux**, create the configuration file and use OpenSSL to generate two different secrets. Keep the two values private.

```sh
(umask 077 && cp .env.example .env)
openssl rand -hex 32
openssl rand -hex 32
```

On **Windows**, open PowerShell in the repository directory. These commands create the configuration file and print two independently generated secrets.

```powershell
Copy-Item .env.example .env
$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
1..2 | ForEach-Object {
    $bytes = New-Object byte[] 32
    $rng.GetBytes($bytes)
    [BitConverter]::ToString($bytes).Replace('-', '')
}
$rng.Dispose()
```

Open `.env` in a text editor and save these settings.

| Setting | What to enter |
| --- | --- |
| `POSTGRES_PASSWORD` | The first generated value. Compose uses it for PostgreSQL and the backend connection. |
| `JWT_SECRET` | The second generated value. Keep it across upgrades so existing sessions remain valid. |
| `P2P_ENABLED` | Set to `false` for a standalone server, or `true` to enable peer networking. |

To keep first-time administrator setup private, use Docker Compose 2.24.4 or newer and save the following as `docker-compose.override.yml` beside `docker-compose.yml`. This exposes the web entrance only on the host itself.

```yaml
services:
  backend:
    ports: !reset []
  frontend:
    ports: !reset []
  nginx:
    ports: !override
      - "127.0.0.1:8880:80"
```

#### 2. Start the services

```sh
docker compose config --quiet
docker compose pull
docker compose up -d
docker compose ps
```

Open `http://localhost:8880/setup` and create the first administrator account. On a remote host, run `ssh -N -L 18880:127.0.0.1:8880 user@host` from your own computer and open `http://localhost:18880/setup`. Choose **Private Instance** to require sign-in. For a standalone server, also turn off **P2P Network (iroh)** in setup. To share the installation, configure HTTPS, firewall rules and the intended listening address after setup. [Deployment and peer networking](docs/deployment.md)

#### 3. Play your first track

Sign in, open **Upload**, and add an audio file. Open **Tracks** and press **Play**. SoundTime reads artist, album and cover tags during import. A track without an album stays in **Tracks** and on its artist’s page. An explicitly named album appears in **Albums**, even when you own only one of its tracks. Tracks with no artist credit remain playable and searchable by title. The artist directory lists credited artists.

## Library and playback

![SoundTime playing Last Light from the demo library, with cover art on the left and the next three tracks queued on the right](docs/assets/soundtime-player.webp)

- **Import a collection.** Upload MP3, FLAC, Ogg, WAV, AAC, Opus, M4A or AIFF files. SoundTime converts AIFF uploads to FLAC. On Linux, you can also mount an existing SMB or NFS library read-only and import its files from the administration panel. [Network library setup](docs/deployment.md#read-only-smb-and-nfs-music-libraries)
- **Choose what plays next.** Search for a track, album or artist, build a playlist, or start a radio station from a track, artist or genre. The player keeps the queue available as you browse and supports seeking, shuffle, repeat and lock-screen controls on compatible browsers.
- **Listen to radio and podcasts.** Open **Radio & podcasts** below **Radio** for live stations and Apple’s podcast charts. Search stations by name or genre, or search for a show or creator in a selected country. Episodes stream from the publisher and support pause and seeking. These directories are enabled by default, with individual preferences and an instance-wide switch. [Radio Browser](https://www.radio-browser.info/) · [Apple Podcasts](https://podcasts.apple.com/)
- **Keep a personal collection.** Save favorites, revisit listening history and make playlists public or private. Explore brings together recent releases, trending tracks and genres from the catalog.
- **Fill in missing metadata.** Administrators can look up a track on MusicBrainz or run a batch for tracks missing a recording ID. SoundTime checks embedded recording IDs and ISRCs, then compares titles, artists, releases, versions and durations. Ambiguous matches can be reviewed and confirmed individually.

## Operating an instance

Nginx serves the web interface and the API on the same origin. The default web port is **8880** and can be changed with `NGINX_PORT`. The stock Compose file also publishes the frontend on TCP 3000, the backend on TCP 8080 and the peer transport on UDP 11204 by default. For an internet-facing installation, configure HTTPS and restrict host ports to the services you intend to expose. [Deployment guide](docs/deployment.md)

| Data to keep | Default location |
| --- | --- |
| Accounts, catalog, playlists and instance settings | PostgreSQL 16 with pgvector, in the `postgres_data` volume |
| Uploaded audio and artwork | The `music_data` volume, or your configured S3-compatible bucket |
| Peer identity and blob store | The `p2p_data` volume |
| Database credentials and token-signing secret | The install directory’s `.env` file |

Before an upgrade, back up the database, media, configuration and any peer store. If the instance has an iroh-blobs 0.96 store, follow the index migration procedure before starting a newer backend. The backend applies database migrations at startup. [Backups](docs/deployment.md#backups) · [P2P upgrade and rollback](docs/p2p-networking.md#upgrading-the-p2p-store)

From the install directory, update the checkout and restart with the published images.

```sh
git pull --ff-only
docker compose pull
docker compose up -d
```

To check a running instance, request `/healthz` through Nginx. If it fails, inspect startup and database connection messages with `docker compose logs --tail=100 backend`. [Local health endpoint](http://localhost:8880/healthz)

### Connecting peers

Web access and federation have separate controls. With P2P enabled, SoundTime instances can exchange catalog information and transfer audio over encrypted iroh connections. An administrator can add a known peer by its node ID. Operators can also configure a shared rendezvous for discovery. Keep the peer identity volume across restarts so other operators can continue to reach the same node. The opt-in streaming mode lets a small instance follow catalogues and play remote tracks with a zero-byte audio cache. [Peer networking guide](docs/p2p-networking.md#verified-range-streaming-pilot)

## Development

The browser client uses Svelte 5, SvelteKit and shadcn-svelte. The Rust backend uses Axum for HTTP, SeaORM for PostgreSQL, Lofty for audio tags and Symphonia for waveform analysis. Redis tracks trending plays in the Compose deployment. [Architecture](docs/ARCHITECTURE.md)

CI uses **Rust 1.97** and **Node.js 24**. For local development, start PostgreSQL 16 with pgvector and set `DATABASE_URL` and `JWT_SECRET` in the repository’s `.env`. If PostgreSQL runs in Compose, enable its loopback port mapping and use the same database password in `DATABASE_URL`. Run the following commands from the repository root in separate terminals. [Development setup](docs/development.md#quick-setup)

```sh
cd backend
cargo run --locked -p soundtime-server
```

```sh
cd frontend
npm ci
npm run dev
```

The development client proxies `/api` to the backend on port 8080. [Open the development client](http://localhost:5173)

| Check | Run from | Command |
| --- | --- | --- |
| Rust workspace tests | `backend/` | `cargo test --locked --workspace --all-features` |
| Svelte and TypeScript checks | `frontend/` | `npm run check` |
| Frontend unit tests | `frontend/` | `npm test` |
| Private-instance playback through Nginx | Repository root, after `npm ci` in `frontend/` | `./scripts/test-private-listening.sh` |

The playback test starts a disposable Compose project and exercises the browser in headless mode. CI also runs the PostgreSQL integration tests against a dedicated test database. [CI workflow](.github/workflows/ci.yml)

## Project resources

| I want to… | Where to go |
| --- | --- |
| Configure storage, a domain or TLS | [Self-hosting guide](docs/SELF_HOSTING.md) · [Deployment reference](docs/deployment.md) |
| Build an integration or an extension | [HTTP API](docs/api-reference.md) · [Plugin development](docs/plugin-development.md) · [Themes](docs/themes.md) |
| Follow changes or contribute a patch | [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) |
| Ask a question or report a bug | [GitHub Discussions](https://github.com/CICCADA-CORP/SoundTime/discussions) · [Discord](https://discord.gg/UVCZCNcJvM) · [Issue tracker](https://github.com/CICCADA-CORP/SoundTime/issues) |
| Report a security vulnerability privately | [Security policy](SECURITY.md) |

## Community

- Chat with other listeners, instance operators and contributors on [Discord](https://discord.gg/UVCZCNcJvM).
- Ask a setup question or share an idea in [GitHub Discussions](https://github.com/CICCADA-CORP/SoundTime/discussions).
- Track ongoing work in [GitHub Issues](https://github.com/CICCADA-CORP/SoundTime/issues), [report a bug](https://github.com/CICCADA-CORP/SoundTime/issues/new?template=bug_report.md) or [request a feature](https://github.com/CICCADA-CORP/SoundTime/issues/new?template=feature_request.md).

## License

SoundTime is maintained by CICCADA and distributed under the GNU Affero General Public License, version 3 or later (`AGPL-3.0-or-later`). [License text](LICENSE)

Each operator is responsible for the media they host and share. Use recordings you have permission to distribute when sharing with peers. Rights holders can contact the operator of the instance serving the recording.
---

<a name="disclaimer"></a>

## ⚠️ Disclaimer

SoundTime is a **self-hosted music streaming tool** designed for managing and streaming your **own personal music library**. The peer-to-peer features are intended for sharing legally owned or royalty-free content between instances you operate or trust.

**The developers of SoundTime do not endorse, encourage, or condone the use of this software for sharing, distributing, or hosting copyrighted material without proper authorization from the rights holders.**

Each SoundTime instance is independently operated. The responsibility for the content hosted, shared, or made available through a given node lies **entirely with the operator of that node** — not with the authors, contributors, or maintainers of the SoundTime software.

By using SoundTime, you acknowledge that:
- You are solely responsible for ensuring that all content on your instance complies with applicable copyright laws and regulations in your jurisdiction.
- The SoundTime project and its contributors bear **no liability** for any unlawful use of the software.
- P2P connections are made at the discretion of instance operators. Connecting to another node does not imply endorsement of its content.

If you are a rights holder and believe your content is being shared through a SoundTime instance, please contact the **operator of that specific instance** directly.

---

<p align="center">
  Made with ❤️ by <a href="https://github.com/CICCADA-CORP">CICCADA</a>
</p>
