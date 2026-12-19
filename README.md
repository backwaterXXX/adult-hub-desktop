# Adult Hub Desktop

> A modern, privacy-focused desktop client for the Adult Hub ecosystem.

Adult Hub Desktop connects to an Adult Hub server you configure and brings catalog browsing, performer and studio details, Resolver channels, downloads, and video playback together in one Windows or Linux app.

The [Adult Hub ecosystem](https://github.com/backwaterXXX/adult-hub) also provides separate Android TV and mobile apps. The desktop, TV, and mobile clients can connect to the same Adult Hub server and Resolver, so your catalog and channel setup stay in the same ecosystem. Desktop has its own interface, built for a keyboard, mouse, or HTPC setup.

For a server on another network, use a secure HTTPS reverse proxy that you control. The app is a client and does not include or host the Adult Hub server, Resolver, or a reverse proxy.

## How It Works

1. Connect the app to your Adult Hub server with your account credentials.
2. Browse your libraries, search titles, and explore performers, studios, and channels.
3. Play a video in the built-in libmpv player or add it to the download queue.

The app is a client. You provide the Adult Hub server and, when needed, a separate Resolver service.

## Highlights & Features

### 🎬 Your Media Collection, Organized

- **Full library browsing**: Browse movies, categories, performers, and studios, with search and filters.
- **Random**: shuffle the catalog at random and narrow it with the same filters (genre, studio, performer, length, HD, unwatched, favorites).
- **Detailed profiles**: Explore performer and studio pages and related titles.
- **Watch progress and history**: Resume playback from server progress and keep a local playback history.
- **Download queue**: Queue downloads, pause or resume them, and review completed items.

### 📡 Resolver Channels

- Browse channel listings and play supported streams directly in the built-in player.
- Use the companion Resolver service for synchronized channel catalogs and streams.

### ⚡ Powerful Video Player

- **libmpv playback**: Hardware-accelerated playback with seeking, volume, and fullscreen controls.
- **Track selection**: Switch audio and subtitle tracks during playback.
- **Playback details**: View technical stream information in the player HUD.
- **Custom buffering**: Choose Fast Start, Standard, or Large Buffer profiles.

### 🎲 Smart Discovery

- Use **Surprise Me** or shuffle to find a title when you are not sure what to watch.
- Browse and filter the catalog by performers, studios, and categories.

### 🖥️ Built for Desktop and HTPC

- Available for Windows and Linux, with keyboard controls for common playback and navigation actions.
- Use `Ctrl+Shift+Q` as a quick panic exit; it hides app windows, silences audio, and closes the app.

### 🔒 Privacy by Design

- Connect only to the Adult Hub and Resolver addresses you configure; use HTTPS for remote servers.
- Credentials stay on your device and use the operating system's protected credential store when available.
- Export diagnostics only when requested; sensitive values are redacted.

### 🔄 Signed In-App Updates

- Check for new releases on GitHub and verify the update signature and package hash before installation.
- An update is announced, never forced: the app checks for a newer release (at start-up when
  automatic checks are on) and only downloads and installs it after you choose to.

### ⚠️ Before updating to 0.2.100 (or from anything older) — back up the profile

0.2.100 moves the local database to schema **v10**, which keys playback progress and watch history
by account instead of by device. The upgrade runs once, inside one SQLite transaction, and rewrites
both tables in place. **There is no automatic file copy of the database**, so make your own copy of
the profile before the first start of 0.2.100. The file is `store.db` in `%APPDATA%\AdultHubDesktop\`
on Windows and in `~/.local/share/adult-hub-desktop/` on Linux; copy the whole folder while the app
is closed.

The move is one-way in practice:

- rows written by an older build belong to the empty account scope, which no signed-in account reads,
  so after the upgrade they are kept but no longer shown as your history;
- going back to 0.2.99 after 0.2.100 has opened the database is **not** a supported downgrade. The
  older build writes progress with a key that no longer matches the v10 primary key (its insert
  fails with `ON CONFLICT clause does not match any PRIMARY KEY or UNIQUE constraint`), its plain
  writes land in the empty scope where nobody sees them, and deleting one film's progress it issues
  by film id removes the progress of **every** account. Its migrator only checks whether the stored
  schema version is below 1, so it opens a v10 file without a warning and the damage is silent.

Restoring the folder you copied is the only supported way back.

## Supported Platforms

- **Windows 10/11, 64-bit**: The app uses `adult-hub-desktop.exe` and `libmpv-2.dll` from the same folder. Video playback requires a graphics driver with the Vulkan Runtime.
- **Linux, 64-bit**: Install the Debian/Ubuntu `.deb` package or run the AppImage.

## Installation

Download the latest package from [GitHub Releases](https://github.com/backwaterXXX/adult-hub-desktop/releases/latest).

### Windows

Download both `adult-hub-desktop.exe` and `libmpv-2.dll` into one folder, then run the EXE.

### Linux

Use the `.deb` package on Debian or Ubuntu. For other distributions, download the AppImage and run:

```sh
chmod +x Adult_Hub_Desktop-x86_64.AppImage
./Adult_Hub_Desktop-x86_64.AppImage
```

## Quick Start

### 1. Connect to Adult Hub

Enter your Adult Hub server URL, then sign in with your username and password. Use HTTPS for servers reached over the internet. HTTP is intended for local network connections and requires in-app consent.

### 2. Browse the catalog

Use search and filters to find titles, performers, studios, or categories.

### 3. Configure Resolver if needed

The Resolver URL follows the Adult Hub server by default. If your Resolver is hosted separately, set its address in **Settings → Integrations & Resolver**.

## Upgrading from the Jellyfin-based desktop builds

Older desktop versions could keep a saved Jellyfin session and library item IDs locally. After upgrading, sign in again to your Adult Hub server. Local resume/history entries whose old Telegram hash no longer exists are matched by title when possible; entries that cannot be matched are hidden from the Home shelves instead of failing during playback.

## Debug Logging

Run the app with `--debug` to write detailed, redacted diagnostics to the
startup log:

- Windows: `%APPDATA%\AdultHubDesktop\startup.log`
- Linux: `~/.local/share/adult-hub-desktop/startup.log`

The log rotates at 512 KB. Account tokens, authorization headers, URLs,
titles, paths and identifiers are redacted before they reach the file.

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `F5` / `Ctrl+R` | Refresh the current screen (Home, Browse, Channels, video/performer/studio details) |
| `Ctrl+F` | Focus catalog search |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Zoom cards in Browse, Channels, performer and studio grids |
| `Ctrl+wheel` | Zoom cards in the same grids |
| `Ctrl+Shift+Q` | Panic exit |

## Security Notes

- Playback hands authentication headers to libmpv over IPC, never through process arguments.
- HLS **downloads** pass the header to `ffmpeg -headers`, so the token is visible in the process list of the same user (and root) while the download runs. This is the accepted F-01 trade-off recorded in the security audit; a loopback proxy would remove it if the threat model changes.

## Privacy and Account Data

The app connects to the Adult Hub and Resolver addresses you configure and checks GitHub Releases for updates. It does not bundle an Adult Hub or Resolver server. Credentials and account settings are stored locally; the app uses Windows Credential Manager or Linux Secret Service for protected storage when available.

Use **Settings → Privacy** for the panic exit and related privacy controls. Diagnostics are exported only when you request an export, and sensitive values are redacted.

## Frequently Asked Questions

<details>
<summary><strong>Why does Windows need two files?</strong></summary>
<br>
The executable loads the adjacent `libmpv-2.dll` for video playback. Keep both files in the same folder.
</details>

<details>
<summary><strong>Can I connect to a local Adult Hub server over HTTP?</strong></summary>
<br>
Yes. The app supports HTTP for local network addresses after you approve the in-app consent prompt. Use HTTPS for public or remote servers.
</details>

<details>
<summary><strong>Where are my credentials stored?</strong></summary>
<br>
Credentials are kept on the device. The app uses the platform's protected credential store when available; if secure storage is unavailable, saved credentials are not silently written in plaintext.
</details>

## Building from Source

The Cargo workspace and Rust toolchain configuration are under `desktop/`. A Docker-based development environment is available in `dev/`.

```sh
# Start an interactive development shell
./dev/run.sh

# Build the workspace
./dev/run.sh cargo build --manifest-path desktop/Cargo.toml

# Check formatting
./dev/run.sh cargo fmt --manifest-path desktop/Cargo.toml --all -- --check
```

Packaging scripts are available in `scripts/`:

```sh
./scripts/package-deb.sh
./scripts/package-appimage.sh
./scripts/package-windows.sh
```

### Workspace Crates

| Crate | Purpose |
|---|---|
| `adult-hub-app` | Desktop application, UI, and update flow |
| `adult-hub-client` | Adult Hub and Resolver API clients |
| `adult-hub-player` | libmpv playback integration |
| `adult-hub-storage` | Local database, settings, and account storage |

## License and Notices

Licensed under the [Apache License 2.0](LICENSE). Third-party licenses and notices are listed in [NOTICES.txt](NOTICES.txt).
