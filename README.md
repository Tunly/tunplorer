<img src="crates/explorer/assets/logo.png" alt="" width="96">

# Tunplorer

A lean file explorer for Windows that finds files on all internal NTFS drives as you type. Written in Rust with
[GPUI](https://crates.io/crates/gpui-kit).

![Tunplorer showing a folder of pictures as tiles](docs/screenshot.png)

> **Early stage.** The interface is in German on a German Windows and in English on every other.

## Install

The setup for Windows 11 (64-bit) is under [Releases](https://github.com/Tunly/tunplorer/releases). It is not signed
yet, so Windows shows "Windows protected your PC". Choose "More info" and then "Run anyway" to continue.

To remove Tunplorer, use "Installed apps" in the Windows settings. Your own settings stay in `%APPDATA%\Tunplorer`.

## Features

- **Search:** file names on all internal drives, contents of text files in the open folder, recently changed files
- **Navigation:** drives always in view, tabs, two panes side by side, favorites
- **Files:** copy, move, recycle bin, undo, rename many at once, the Windows context menu
- **View:** list or tiles with thumbnails (Ctrl + mouse wheel changes the size), quick preview, folder sizes
- **Disk usage:** a map of the open folder shows what takes the most room on the drive, beside it the largest files (Ctrl+Shift+M)

![Map of a drive: large areas for videos, a virtual disk and games, beside it the largest files](docs/disk-usage.png)

### Search filters

| Filter | Finds |
|---|---|
| `ext:jpg;png` | files with these extensions |
| `type:folder`, `type:file` | only folders, only files |
| `size:>100mb`, `size:<10kb`, `size:1mb..5mb` | files by size, the largest first if there is no search word |
| `date:today`, `yesterday`, `week`, `month`, `year` | changed today, yesterday, or within the last 7, 30 or 365 days |
| `date:2026`, `date:2026-12`, `date:2026-12-24` | changed in this year, in this month or on this day |
| `date:>2026-12-01`, `date:2026-01..2026-03` | changed after a day or within a period |

Filters can be combined with words and with each other: `invoice ext:pdf date:2026`.

The search index does not cover USB drives, network drives and drives without NTFS.

## Build and run

You need Windows, [rustup](https://rustup.rs) and the C++ build tools of Visual Studio. rustup downloads the right
version of Rust by itself.

```powershell
cargo build --release
.\target\release\tunplorer.exe
```

### Build the setup

This also needs [Inno Setup 6.7](https://jrsoftware.org/isinfo.php) and `cargo-about`:

```powershell
cargo install cargo-about --locked --features cli
.\installer\build.ps1
```

The setup is then in `target\installer`. It also installs the search service. `installer\test.ps1` installs, updates and
removes it as a test.

## Search service

Searching for names, recently changed files, folder sizes and the disk usage map need a Windows service. Everything else works without it.
The setup installs it. Without the setup, use an administrator terminal:

```powershell
.\target\release\tunplorer-service.exe install
.\target\release\tunplorer-service.exe uninstall
```

- The service runs as `LocalSystem` with restricted rights, because the NTFS index cannot be read on every drive
  otherwise. Tunplorer itself does not need administrator rights.
- It only answers read requests from users logged on locally, and only shows hits from folders that the user may list.
- Folder sizes and the map include subfolders the user may not open, without revealing their names.
- The index is kept in memory, about 540 MB for 9.3 million entries when measured. It is read again after every restart.

## Development

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

| Folder | Contents |
|---|---|
| `crates/explorer` | interface, file actions, search within files |
| `crates/index-service` | service and the connection to it |
| `crates/search-core` | index and search for names |
| `crates/search-cli` | command line tool for measurements |

## License

Copyright (C) 2026 Karim Mahmoudi

This program is free software: you can redistribute it and/or modify it under the terms of the GNU General Public
License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later
version. It comes **without any warranty**. See [LICENSE](LICENSE) for the full text.

The file type icons are from the
[Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) and are under the
[MIT license](crates/explorer/assets/file-icons.LICENSE). Logos shown are trademarks of their owners.
