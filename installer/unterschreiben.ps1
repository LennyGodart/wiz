# Unterschreibt den Installer eines Release-Entwurfs und gibt das Release frei.
#   ./installer/unterschreiben.ps1 0.2.5
# Braucht gh (angemeldet) und den privaten Schlüssel, den
# `cargo run --example signieren -- neu` einmal angelegt hat. Erst mit der
# Unterschrift bietet wiz die Version als Update an. Unterschrieben wird nur, was GitHub
# selbst aus genau dem Stand gebaut hat, auf dem der Tag hier auf dem PC steht.
param([Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
$repo = 'LennyGodart/wiz'
$tag = "v$Version"
$msi = "wiz-$Version.msi"
$dir = Join-Path ([IO.Path]::GetTempPath()) "wiz-unterschrift-$Version"
Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $dir | Out-Null

$commit = git rev-parse --verify --quiet "$tag^{commit}"
if (-not $commit) { throw "Den Tag $tag gibt es hier nicht" }
$run = gh run list -R $repo --workflow build.yml --branch $tag --limit 1 --json databaseId,headSha,conclusion | ConvertFrom-Json
if ($run.headSha -ne $commit) { throw "GitHub hat $tag aus einem anderen Stand gebaut: $($run.headSha) statt $commit" }
if ($run.conclusion -ne 'success') { throw "Der Bau von $tag auf GitHub ist nicht fertig oder gescheitert" }

$info = gh api "repos/$repo/releases" | ConvertFrom-Json | Where-Object tag_name -eq $tag
if (-not $info) { throw "Zu $tag gibt es keinen Entwurf" }
if (-not $info.draft) { throw "$tag ist schon veröffentlicht" }
$asset = $info.assets | Where-Object name -eq $msi
if (-not $asset) { throw "$msi fehlt im Entwurf" }
if ($asset.uploader.login -ne 'github-actions[bot]') { throw "$msi hat nicht GitHub gebaut, sondern $($asset.uploader.login) hochgeladen" }
"Installer im Entwurf: $msi, $($asset.size) Byte, hochgeladen $($asset.updated_at), gebaut aus $($commit.Substring(0, 7))"

# Aus dem Bau selbst, nicht aus dem Entwurf: Dort könnte jemand mit dem GitHub-Konto die Datei ausgetauscht haben
gh run download $run.databaseId -R $repo -n wiz-windows-x86_64 -D $dir
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$sum = 'sha256:' + (Get-FileHash "$dir\$msi" -Algorithm SHA256).Hash.ToLower()
if ($sum -ne $asset.digest) { throw "Im Entwurf liegt ein anderer Installer als der, den GitHub gebaut hat: $($asset.digest) statt $sum" }
cargo run --release --quiet --example signieren -- "$dir\$msi" $Version
if ($LASTEXITCODE) { exit $LASTEXITCODE }
gh release upload $tag "$dir\$msi.sig" -R $repo --clobber
if ($LASTEXITCODE) { exit $LASTEXITCODE }
gh release edit $tag -R $repo --draft=false --latest
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Remove-Item $dir -Recurse -Force
"$tag ist unterschrieben und veröffentlicht"
