<img src="crates/explorer/assets/logo.png" alt="" width="96">

# Tunplorer

Ein schlanker Dateiexplorer für Windows, der Dateien auf allen internen NTFS-Laufwerken schon beim Tippen
findet. Geschrieben in Rust mit [GPUI](https://crates.io/crates/gpui-kit).

> **Früher Entwicklungsstand.** Die Oberfläche ist nur auf Deutsch verfügbar.

## Installieren

Das Setup für Windows 11 (64 Bit) liegt unter [Releases](https://github.com/Tunly/tunplorer/releases). Es ist noch
nicht signiert, deshalb meldet Windows „Der Computer wurde durch Windows geschützt“. Weiter geht es über „Weitere
Informationen“ und „Trotzdem ausführen“.

Entfernen lässt sich Tunplorer in den Windows-Einstellungen unter „Installierte Apps“. Die eigenen Einstellungen bleiben
in `%APPDATA%\Tunplorer` liegen.

## Funktionen

- **Suche:** Dateinamen auf allen internen Laufwerken, Inhalte von Textdateien im offenen Ordner, zuletzt
  geänderte Dateien
- **Navigation:** Laufwerke immer sichtbar, Tabs, zwei Bereiche nebeneinander, Favoriten
- **Dateien:** Kopieren, Verschieben, Papierkorb, Rückgängig, mehrere umbenennen, Windows-Kontextmenü
- **Ansicht:** Liste oder Kacheln mit Vorschaubildern (Größe mit Strg+Mausrad), Schnellvorschau, Ordnergrößen

### Filter im Suchfeld

| Filter | Findet |
|---|---|
| `ext:jpg;png` | Dateien mit diesen Endungen |
| `type:folder`, `type:file` | nur Ordner, nur Dateien |
| `size:>100mb`, `size:<10kb`, `size:1mb..5mb` | Dateien nach Größe, ohne Suchwort die größten zuerst |
| `date:today`, `yesterday`, `week`, `month`, `year` | zuletzt geändert: heute, gestern, in den letzten 7, 30 oder 365 Tagen |
| `date:2026`, `date:2026-12`, `date:24.12.2026` | in diesem Jahr, Monat oder an diesem Tag geändert |
| `date:>2026-12-01`, `date:2026-01..2026-03` | nach einem Tag oder in einem Zeitraum geändert |

Filter lassen sich mit Wörtern und miteinander verbinden: `rechnung ext:pdf date:2026`.

Nicht im Suchindex: USB- und Netzlaufwerke sowie Laufwerke ohne NTFS.

## Bauen und starten

Voraussetzungen: Windows, [rustup](https://rustup.rs) und die C++-Buildtools von Visual Studio. Die passende
Rust-Version lädt rustup selbst.

```powershell
cargo build --release
.\target\release\tunplorer.exe
```

### Setup bauen

Braucht zusätzlich [Inno Setup 6.7](https://jrsoftware.org/isinfo.php) und `cargo-about`:

```powershell
cargo install cargo-about --locked --features cli
.\installer\build.ps1
```

Das Setup liegt danach in `target\installer`. Es richtet auch den Suchdienst ein. `installer\test.ps1` installiert,
aktualisiert und entfernt es zur Probe.

## Suchdienst

Namenssuche, „Zuletzt geändert“ und Ordnergrößen brauchen einen Windows-Dienst. Alles andere geht auch ohne ihn.
Das Setup richtet ihn ein. Ohne Setup in einem Admin-Terminal:

```powershell
.\target\release\tunplorer-service.exe install
.\target\release\tunplorer-service.exe uninstall
```

- Der Dienst läuft als `LocalSystem` mit eingeschränkten Rechten, weil sich der NTFS-Index sonst nicht auf jedem
  Laufwerk lesen lässt. Tunplorer selbst braucht keine Adminrechte.
- Er beantwortet nur lesende Anfragen von lokal angemeldeten Nutzern und zeigt nur Treffer aus Ordnern, die der
  Nutzer auflisten darf.
- Ordnergrößen zählen auch gesperrte Unterordner mit, ohne deren Namen zu nennen.
- Der Index liegt im Arbeitsspeicher, gemessen rund 540 MB bei 9,3 Millionen Einträgen. Nach jedem Neustart wird
  er neu eingelesen.

## Entwicklung

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

| Ordner | Inhalt |
|---|---|
| `crates/explorer` | Oberfläche, Dateiaktionen, Inhaltssuche |
| `crates/index-service` | Dienst und Verbindung zu ihm |
| `crates/search-core` | Index und Namenssuche |
| `crates/search-cli` | Messwerkzeug für die Kommandozeile |

## Lizenz

Copyright (C) 2026 Karim Mahmoudi

Dieses Programm ist freie Software. Du darfst es unter den Bedingungen der GNU General Public License
weitergeben und verändern, wie von der Free Software Foundation veröffentlicht, entweder nach Version 3 der
Lizenz oder nach deiner Wahl jeder späteren Version. Es kommt **ohne jede Gewährleistung**. Der vollständige
Text steht in [LICENSE](LICENSE).

Die Symbole der Dateitypen stammen aus dem
[Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) und stehen unter der
[MIT-Lizenz](crates/explorer/assets/file-icons.LICENSE). Gezeigte Logos sind Marken ihrer Inhaber.
