![Suonelo’s main window showing a download queue in the sage dark theme](docs/images/banner.png)

<p align="center"><img src="docs/images/logo.png" width="222" alt="Suonelo logo in its original sage and charcoal colors"></p>

<p align="center"><img src="docs/images/say-elo.png" width="680" alt="say elo to suenelo"></p>

Suonelo is a desktop app for browsing Qobuz and saving music to your computer. Search for an album, set a few releases aside for later, or queue a whole list of links at once. Connect your Qobuz account to get started. Full-track downloads require an eligible account.

[GitHub Releases](https://github.com/arceenic/suonelo/releases) · [Changelog](docs/CHANGELOG.md) · [Build from source](#build-from-source)

## What you can do

The screenshots use sample releases. Open any feature image for its SVG version.

### Download from Qobuz

Save tracks, albums, and playlists in the quality available to your account, including lossless FLAC. You can pause the queue and retry failed downloads.

<a href="docs/images/qobuz-downloads.svg"><img src="docs/images/qobuz-downloads.png" width="725" alt="The Downloads queue with release artwork, transfer progress, and FLAC quality"></a>

### Search the catalog in the app

Find releases, individual tracks, and artists without leaving Suonelo. Filter by genre and choose what to download or bookmark.

<a href="docs/images/catalog-search.svg"><img src="docs/images/catalog-search.png" width="830" alt="Qobuz search for Harbor with release artwork and search filters"></a>

### Queue a batch from a TXT file

Drop in a UTF-8 `.txt` file with one Qobuz link per line to queue the whole list at once.

<a href="docs/images/batch-import.svg"><img src="docs/images/batch-import.png" width="540" alt="The Add links dialog with a TXT file attached"></a>

### Bookmark a release for later

Save releases and tracks as you browse, then download them individually or all together when you’re ready.

<a href="docs/images/bookmarks.svg"><img src="docs/images/bookmarks.png" width="725" alt="Saved bookmarks with a selected release and controls for downloading the selection"></a>

### Save lyrics with your music

When LRCLIB has a match, embed the lyrics in the audio file or save them alongside the track as `.lrc` or plain text.

<a href="docs/images/lyrics.svg"><img src="docs/images/lyrics.png" width="536" alt="The Lyrics setting with options to embed lyrics or save them as an external file"></a>

## Light and dark mode

Pick a mode in **Settings → Appearance**, or let Suonelo follow your system setting.

![The same Suonelo catalog search shown side by side in light mode and dark mode](docs/images/light-and-dark.png)

## System requirements

These are practical starting points for running the app. RAM, free space, and download speeds are planning estimates.

| | Minimum | Recommended |
| --- | --- | --- |
| **Windows** | Windows 10 22H2 | Windows 11 |
| **macOS** | macOS 13 Ventura | A current macOS release |
| **Linux** | x86-64 Linux with a graphical session, glibc 2.34 or later, GTK 3, WebKitGTK 4.1, and D-Bus. Sign-in requires a Secret Service provider. | Ubuntu 22.04 LTS with GNOME Keyring |
| **CPU** | Windows and Linux x86-64. Mac Intel x64 or Apple silicon (ARM64). | Native build for your CPU |
| **System RAM** | 4 GB | 8 GB or more |
| **Free storage** | 1 GB | 10 GB or more for your music |
| **Download speed** | Around 5 Mbps | 25 Mbps or faster for hi-res batches |

On Linux, install the x86-64 `.deb` from GitHub Releases with `sudo apt install ./suonelo-1.0.15-linux-x64.deb`. The package declares the desktop runtime dependencies and recommends GNOME Keyring. Other Secret Service providers can work with an encrypted session and a persistent default collection. If access is interrupted, unlock or start the keyring and choose **Retry keyring access**.

Linux stores the profile in `$XDG_DATA_HOME/com.suonelo.desktop`, normally `~/.local/share/com.suonelo.desktop`. A persistent Secret Service collection holds the credentials for that profile. Launch with `--qa-profile=NAME` to use a separate profile and keyring item. Existing experimental Linux data beside a previously built executable stays in its original location. Package removal leaves the profile and keyring item available for reinstall.

## Build from source

Install Git, Node.js 20.9 or later (CI uses Node.js 24), and Rust 1.99.1 via `rustup`. Clone the repo and run the commands for your platform from its root. [Tauri setup guide](https://v2.tauri.app/start/prerequisites/)

```sh
git clone https://github.com/arceenic/suonelo.git
cd suonelo
```

### Windows x64

Install PowerShell 7 and Visual Studio Build Tools with **Desktop development with C++** and the Windows SDK. Then run this in PowerShell:

```powershell
rustup target add x86_64-pc-windows-msvc
pwsh -File scripts/build-win.ps1
```

The script writes the unpacked portable release (including `Licenses/`) to `release/suonelo-X.Y.Z-win-x64/` and places `suonelo-X.Y.Z-win-x64.zip` with its matching `suonelo-X.Y.Z-win-x64.txt` SHA-256 checksum in `release/packages/win/`. Pass `-Force` to replace an existing build for the same version.

### macOS

Install Xcode (or the Xcode Command Line Tools with `xcode-select --install`). Open a native Terminal session with Node and Rust built for your Mac’s CPU.

```sh
# Apple silicon
rustup target add aarch64-apple-darwin

# Intel
rustup target add x86_64-apple-darwin
```

Run only the target command for your Mac, then build and package the app:

```sh
bash scripts/build-mac.sh
```

`build-mac.sh` compiles with privacy path remapping enabled by default, builds adaptive Light/Dark/Tinted `Assets.car` icons when Xcode's `actool` is available, ad-hoc signs `suonelo.app`, stages `release/suonelo-X.Y.Z-macOS-arm64|x64/` (with `Licenses/`), and outputs the verified `.dmg` and matching `.txt` checksum in `release/packages/macOS/`. Pass `--cpu arm64` or `--cpu x64` to target a specific architecture, or `--force` to replace an existing build for the same version.

### Linux x86-64

On Ubuntu 22.04, install the native Tauri and packaging tools, then run the build script:

```sh
sudo apt install build-essential libwebkit2gtk-4.1-dev libxdo-dev \
  libayatana-appindicator3-dev libdbus-1-dev librsvg2-dev desktop-file-utils \
  libasound2-dev binutils patchelf file python3
bash scripts/build-linux.sh
```

Find the unpacked release (with `Licenses/`) in `release/suonelo-X.Y.Z-linux-x64/` and the packaged `.deb`, `.AppImage`, and `suonelo-X.Y.Z-linux-x64.txt` checksum in `release/packages/linux/`. Pass `--force` to replace an existing build for the same version.

## Backup the source

Run `python scripts/project/create-backup.py --scope <default|full|complete>` with Python 3.10 or later on Linux, macOS, or Windows. The script writes a UTC+4 archive (`suonelo-source-YYMMMDD-HHMMSS.zip`) and matching SHA-256 checksum (`suonelo-source-YYMMMDD-HHMMSS.txt`) under `.agent-backups/` and verifies integrity via isolated restoration. Use `--scope default` (default) to preserve Git and compilable source, `--scope full` to also include docs, scripts, `p.cmd`, `.tools`, and `.agents`, or `--scope complete` to capture the full workspace except `.agent-backups/` and `release/`.


## Disclaimer

Suonelo is an independent project. It has no affiliation with Qobuz and carries no endorsement or sponsorship from Qobuz. Use it only for content you’re authorized to download and follow Qobuz’s terms and applicable law. The software is provided as is. To the extent permitted by law, the repository owner and contributors disclaim warranties and liability for claims, damages, or losses arising from use of the software.
