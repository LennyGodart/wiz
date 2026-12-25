# Installiert, prüft, spielt noch einmal darüber und entfernt alles wieder. Braucht Adminrechte, läuft auf GitHub.
$ErrorActionPreference = 'Stop'
$msi = (Get-Item "$PSScriptRoot\..\target\installer\*.msi").FullName
$ziel = "$env:ProgramFiles\wiz"
$dateien = @(
    "$ziel\wizgui.exe", "$ziel\wiz.exe",
    "$([Environment]::GetFolderPath('CommonDesktopDirectory'))\wiz.lnk",
    "$([Environment]::GetFolderPath('CommonPrograms'))\wiz.lnk")
function Msi($art, $log, $mehr) {
    $p = Start-Process msiexec -ArgumentList (@($art, "`"$msi`"", '/qn', '/norestart', '/l*v', "$env:TEMP\$log.txt") + $mehr) -Wait -PassThru
    if ($p.ExitCode) { Get-Content "$env:TEMP\$log.txt" -Tail 60; throw "msiexec $art meldet $($p.ExitCode)" }
}
function Eintraege { @(Get-ItemProperty 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' | Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'wiz' }).Count }

foreach ($mal in 'neu', 'darueber') {
    Msi '/i' $mal
    foreach ($d in $dateien) { if (-not (Test-Path $d)) { throw "Fehlt nach der Installation ($mal): $d" } }
    if ((Eintraege) -ne 1) { throw "Einträge unter Apps: $(Eintraege) statt 1" }
}
$s = New-Object -ComObject WScript.Shell
foreach ($l in $dateien[2, 3]) {
    $z = $s.CreateShortcut($l).TargetPath
    if ($z -ne $dateien[0]) { throw "$l zeigt auf $z" }
}
& $dateien[1] "$env:ProgramFiles\wiz" -d 1 | Out-Host
if ($LASTEXITCODE) { throw 'wiz.exe läuft nicht' }
Msi '/x' 'weg'
foreach ($d in $dateien + $ziel) { if (Test-Path $d) { throw "Bleibt nach dem Entfernen liegen: $d" } }
if (Eintraege) { throw 'Eintrag unter Apps bleibt stehen' }

# Wer einen eigenen Ordner gewählt hat, behält ihn beim nächsten Update
$eigen = "$env:SystemDrive\wiz-eigener-ordner"
Msi '/i' 'eigen' "INSTALLFOLDER=$eigen"
Msi '/i' 'eigen-darueber'
if (-not (Test-Path "$eigen\wizgui.exe") -or (Test-Path $ziel)) { throw 'Das Update ist in einen anderen Ordner umgezogen' }
Msi '/x' 'eigen-weg'
if (Test-Path $eigen) { throw "Bleibt nach dem Entfernen liegen: $eigen" }
'Installieren, darüber installieren, eigener Ordner und entfernen: alles in Ordnung'
