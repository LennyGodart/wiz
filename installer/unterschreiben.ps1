# Unterschreibt den Installer eines Release-Entwurfs und gibt das Release frei.
#   ./installer/unterschreiben.ps1 0.2.5
# Braucht gh (angemeldet) und den privaten Schlüssel, den
# `cargo run --example signieren -- neu` einmal angelegt hat. Erst mit der
# Unterschrift bietet wiz die Version als Update an.
param([Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
$repo = 'LennyGodart/wiz'
$tag = "v$Version"
$msi = "wiz-$Version.msi"
$dir = Join-Path ([IO.Path]::GetTempPath()) "wiz-unterschrift-$Version"
Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $dir | Out-Null

$info = gh release view $tag -R $repo --json isDraft,assets | ConvertFrom-Json
if (-not $info.isDraft) { throw "$tag ist schon veröffentlicht" }
$asset = $info.assets | Where-Object name -eq $msi
if (-not $asset) { throw "$msi fehlt im Entwurf" }
"Installer im Entwurf: $msi, $($asset.size) Byte, hochgeladen $($asset.updatedAt)"

gh release download $tag -R $repo -p $msi -D $dir
if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo run --release --quiet --example signieren -- "$dir\$msi" $Version
if ($LASTEXITCODE) { exit $LASTEXITCODE }
gh release upload $tag "$dir\$msi.sig" -R $repo --clobber
if ($LASTEXITCODE) { exit $LASTEXITCODE }
gh release edit $tag -R $repo --draft=false --latest
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Remove-Item $dir -Recurse -Force
"$tag ist unterschrieben und veröffentlicht"
