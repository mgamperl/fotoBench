<#
.SYNOPSIS
    Startet fotoLib, fotoSync oder fotoViewer im Testmodus „wie beim ersten Start“.

.DESCRIPTION
    Im Testmodus (Schalter --fresh) nutzen die Programme ein eigenes, frisches
    Datenverzeichnis unter %LOCALAPPDATA%\fotoSync-test: Konfiguration, Library-Datenbank,
    Vorschauen, Modelle und Protokolle. Die echten Daten und Einstellungen bleiben unberührt.
    Im Testmodus laufen keine MCP-Server, fotoSync installiert keine Updates und verarbeitet
    SD-Karten nur, wenn das in seinen Einstellungen (Allgemein → Testmodus) erlaubt wird.

.PARAMETER Programm
    fotoLib (Standard), fotoSync oder fotoViewer.

.PARAMETER Zuruecksetzen
    Löscht den Testordner (nur %LOCALAPPDATA%\fotoSync-test). Vorher alle Programme im
    Testmodus beenden. Mit -Programm zusammen wird danach frisch gestartet.

.PARAMETER Verknuepfungen
    Legt im Startmenü den Ordner „fotoBench Testmodus“ mit Verknüpfungen an.

.PARAMETER Ordner
    Ordner mit den Programmen (Standard: Ordner dieses Skripts, sonst die Installation unter
    %LOCALAPPDATA%\Programs\fotoSync).

.EXAMPLE
    .\fotoBench-Testmodus.ps1 -Programm fotoSync
.EXAMPLE
    .\fotoBench-Testmodus.ps1 -Zuruecksetzen -Programm fotoLib
#>
param(
    [ValidateSet('fotoLib', 'fotoSync', 'fotoViewer', 'fujiSims')]
    [string]$Programm,
    [switch]$Zuruecksetzen,
    [switch]$Verknuepfungen,
    [string]$Ordner
)

$ErrorActionPreference = 'Stop'
$exes = @{ fotoLib = 'fotolib.exe'; fotoSync = 'fotosync.exe'; fotoViewer = 'fotoviewer.exe'; fujiSims = 'fujisims.exe' }

# Programmordner finden
if (-not $Ordner) {
    $Ordner = $PSScriptRoot
    if (-not (Test-Path (Join-Path $Ordner 'fotolib.exe'))) {
        $Ordner = Join-Path $env:LOCALAPPDATA 'Programs\fotoSync'
    }
}

$testRoot = Join-Path $env:LOCALAPPDATA 'fotoSync-test'

if ($Zuruecksetzen) {
    # Nur genau diesen Ordner anfassen
    if ((Split-Path $testRoot -Leaf) -ne 'fotoSync-test') { throw "Unerwarteter Testordner: $testRoot" }
    if (Test-Path $testRoot) {
        $fehler = @()
        Get-ChildItem -LiteralPath $testRoot -Force | ForEach-Object {
            try { Remove-Item -LiteralPath $_.FullName -Recurse -Force -Confirm:$false -ErrorAction Stop }
            catch { $fehler += $_.Exception.Message }
        }
        if ($fehler.Count -gt 0) {
            Write-Warning 'Nicht alles ließ sich löschen – läuft noch ein Programm im Testmodus (auch fotoSync im Infobereich)?'
            $fehler | Select-Object -First 5 | ForEach-Object { Write-Warning $_ }
        } else {
            Write-Host "Testordner geleert: $testRoot"
        }
    } else {
        Write-Host "Kein Testordner vorhanden ($testRoot)."
    }
}

if ($Verknuepfungen) {
    $menu = Join-Path ([Environment]::GetFolderPath('Programs')) 'fotoBench Testmodus'
    New-Item -ItemType Directory -Force -Path $menu | Out-Null
    $shell = New-Object -ComObject WScript.Shell
    foreach ($name in $exes.Keys) {
        $exe = Join-Path $Ordner $exes[$name]
        if (-not (Test-Path $exe)) { Write-Warning "$exe fehlt – Verknüpfung übersprungen"; continue }
        $lnk = $shell.CreateShortcut((Join-Path $menu "$name (Testmodus).lnk"))
        $lnk.TargetPath = $exe
        $lnk.Arguments = '--fresh'
        $lnk.WorkingDirectory = $Ordner
        $lnk.Description = "$name wie beim ersten Start, mit eigenen Testdaten"
        $lnk.Save()
    }
    $reset = $shell.CreateShortcut((Join-Path $menu 'Testordner zurücksetzen.lnk'))
    $reset.TargetPath = 'powershell.exe'
    $reset.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Zuruecksetzen"
    $reset.Description = 'Löscht die Testdaten (nur %LOCALAPPDATA%\fotoSync-test)'
    $reset.Save()
    Write-Host "Verknüpfungen angelegt: $menu"
}

if ($Programm -or (-not $Zuruecksetzen -and -not $Verknuepfungen)) {
    if (-not $Programm) { $Programm = 'fotoLib' }
    $exe = Join-Path $Ordner $exes[$Programm]
    if (-not (Test-Path $exe)) { throw "$exe nicht gefunden. Ordner mit -Ordner angeben." }
    Start-Process -FilePath $exe -ArgumentList '--fresh' -WorkingDirectory $Ordner
    Write-Host "$Programm im Testmodus gestartet (Daten: $testRoot)"
}
