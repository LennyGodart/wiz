# Baut target\installer\wiz-<Version>.msi aus den fertigen Programmen.
# Braucht WiX 4:  dotnet tool install --global wix --version 4.0.6
#                 wix extension add -g WixToolset.UI.wixext/4.0.6 WixToolset.Util.wixext/4.0.6
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$msi = "target\installer\wiz-$version.msi"
wix build installer\wiz.wxs -arch x64 -culture de-DE -d "Version=$version" -ext WixToolset.UI.wixext -ext WixToolset.Util.wixext -pdbtype none -out $msi
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Get-Item $msi | Select-Object FullName, Length
