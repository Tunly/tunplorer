# Builds target\installer\Tunplorer-Setup-<version>.exe.
# Needs Inno Setup 6.7 and cargo-about (cargo install cargo-about --locked --features cli).
param([string]$Iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe")
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

function Assert-Success([string]$what) { if ($LASTEXITCODE -ne 0) { throw "$what failed" } }

cargo build --release --locked -p explorer -p index-service
Assert-Success 'cargo build'
foreach ($name in 'tunplorer', 'tunplorer-service') {
    $bytes = [IO.File]::ReadAllBytes("$PWD\target\release\$name.exe")
    if ([Text.Encoding]::ASCII.GetString($bytes) -match 'VCRUNTIME\d+(_\d)?\.dll') { throw "$name.exe needs $($Matches[0])" }
}

$out = "$PWD\target\installer"
# Setups of other versions must not end up in a release.
if (Test-Path $out) { Remove-Item $out -Recurse }
New-Item -ItemType Directory $out | Out-Null
cargo about generate --workspace --locked --fail installer/licenses.hbs -o "$out\crates.txt"
Assert-Success 'cargo about'
$packages = (cargo metadata --format-version 1 --locked | ConvertFrom-Json).packages
$icons = Split-Path ($packages | Where-Object name -eq 'gpui-kit-assets').manifest_path
$line = '=' * 80
$read = { param($path) [IO.File]::ReadAllText($path) }
$text = @(
    'Tunplorer contains the work of others. Their licenses:', ''
    $line, 'File type icons: Material Icon Theme, https://github.com/material-extensions/vscode-material-icon-theme', ''
    (& $read "$PWD\crates\explorer\assets\file-icons.LICENSE")
    $line, 'Other icons: Lucide, https://lucide.dev', ''
    (& $read "$icons\LICENSE-LUCIDE")
    (& $read "$out\crates.txt")
) -join "`n"
[IO.File]::WriteAllText("$out\THIRD-PARTY.txt", $text)
Remove-Item "$out\crates.txt"

& $Iscc /Qp installer\tunplorer.iss
Assert-Success 'Inno Setup'
Get-ChildItem "$out\*.exe" | ForEach-Object { "$($_.Name)  $([math]::Round($_.Length / 1MB, 1)) MB  $((Get-FileHash $_).Hash)" }
