<#
.SYNOPSIS
  Baut die Windows-Pakete von fotoSync: Update-Paket (.tar.gz) und Installer (Inno Setup).

.DESCRIPTION
  1. cargo build --release --workspace (außer mit -SkipBuild)
  2. Programmdateien nach dist\stage-windows-x64 kopieren
  3. dist\fotoSync-<Version>-windows-x64.tar.gz   – Paket für den eingebauten Updater
  4. dist\fotoSync-<Version>-windows-x64-setup.exe – Installer (Inno Setup 6, ISCC.exe)
  5. dist\SHA256SUMS.txt                           – Prüfsummen (im Release-Workflow für alle Plattformen neu erzeugt)

  Die Namen müssen zu fotocore::update (package_name, installer_name, SUMS_NAME) passen.
  Für Updates aus GitHub muss beim Bauen FOTOSYNC_UPDATE_REPO=besitzer/name gesetzt sein
  (macht der Workflow); lokale Builds suchen sonst nicht nach Updates.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File packaging\windows\build.ps1
#>
param(
    [switch]$SkipBuild,
    [string]$OutDir = "",
    [string]$Iscc = ""
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $OutDir) { $OutDir = Join-Path $root 'dist' }
$platform = 'windows-x64'
$release = Join-Path $root 'target\release'

# Version aus Cargo.toml (Workspace)
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw 'Version in Cargo.toml nicht gefunden' }
Write-Host "fotoSync $version für $platform"

$exes = @('fotosync.exe', 'fotolib.exe', 'fotoviewer.exe', 'fujisims.exe')

if (-not $SkipBuild) {
    # Laufende Programme sperren ihre EXE in target\release: umbenennen statt Build-Abbruch
    foreach ($e in $exes) {
        $p = Join-Path $release $e
        if (Test-Path $p) {
            try { $f = [IO.File]::Open($p, 'Open', 'ReadWrite', 'None'); $f.Close() }
            catch {
                $new = $p -replace '\.exe$', (".running{0}.exe" -f (Get-Date -Format 'HHmmss'))
                Write-Host "  $e ist gesperrt – umbenannt in $(Split-Path $new -Leaf)"
                Rename-Item $p $new
            }
        }
    }
    Push-Location $root
    try {
        cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) { throw "cargo build fehlgeschlagen ($LASTEXITCODE)" }
    } finally { Pop-Location }
}

# Programmordner zusammenstellen
$stage = Join-Path $OutDir "stage-$platform"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force $stage | Out-Null
foreach ($e in $exes) {
    $p = Join-Path $release $e
    if (-not (Test-Path $p)) { throw "$p fehlt" }
    Copy-Item $p $stage
}
# Laufzeitbibliotheken neben den EXEs (z. B. DirectML.dll für die Gesichtserkennung)
Get-ChildItem $release -Filter *.dll -File | ForEach-Object { Copy-Item $_.FullName $stage }

# Update-Paket: Dateien ohne Oberordner (fotocore::update::apply tauscht sie einzeln aus).
# Ausdrücklich Windows' bsdtar nehmen – GNU tar aus Git hält „D:“ für einen Rechnernamen.
$tarExe = Join-Path $env:SystemRoot 'System32\tar.exe'
$pkg = Join-Path $OutDir "fotoSync-$version-$platform.tar.gz"
if (Test-Path $pkg) { Remove-Item $pkg -Force }
$names = Get-ChildItem $stage | ForEach-Object { $_.Name }
& $tarExe -czf $pkg -C $stage @names
if ($LASTEXITCODE -ne 0) { throw "tar fehlgeschlagen ($LASTEXITCODE)" }

# Installer
if (-not $Iscc) {
    $cands = @(
        (Get-Command ISCC.exe -ErrorAction SilentlyContinue | ForEach-Object Source),
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe')
    ) | Where-Object { $_ -and (Test-Path $_) }
    $Iscc = $cands | Select-Object -First 1
}
if (-not $Iscc) { throw 'Inno Setup 6 (ISCC.exe) nicht gefunden – z. B. winget install JRSoftware.InnoSetup' }
$isccArgs = @("/DAppVersion=$version", "/DSourceDir=$stage", "/DOutputDir=$OutDir", '/Q')
# Programmsymbol von fotoSync (erzeugt build.rs) auch für den Installer
$ico = Get-ChildItem (Join-Path $release 'build') -Recurse -Filter fotosync.ico -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if ($ico) { $isccArgs += "/DSetupIcon=$($ico.FullName)" }
& $Iscc @isccArgs (Join-Path $PSScriptRoot 'fotoSync.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC fehlgeschlagen ($LASTEXITCODE)" }
$setup = Join-Path $OutDir "fotoSync-$version-$platform-setup.exe"
if (-not (Test-Path $setup)) { throw "$setup fehlt" }

# Prüfsummen (Format von sha256sum: „<hex>  <name>“)
$lines = Get-ChildItem $OutDir -File -Filter "fotoSync-$version-*" | Sort-Object Name | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
}
[IO.File]::WriteAllText((Join-Path $OutDir 'SHA256SUMS.txt'), (($lines -join "`n") + "`n"))

Write-Host ''
Write-Host 'Fertig:'
Get-ChildItem $OutDir -File | ForEach-Object { Write-Host ('  {0,-48} {1,8:N1} MB' -f $_.Name, ($_.Length / 1MB)) }
