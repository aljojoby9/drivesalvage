<#
.SYNOPSIS
  Builds the DriveSalvage Windows installer (dist\DriveSalvage-Setup-<version>-x64.exe).

.DESCRIPTION
  1. cargo build --release for the GUI and CLI
  2. optional Authenticode signing (only if WINDOWS_CERT_PFX_BASE64 and WINDOWS_CERT_PASSWORD are set)
  3. Inno Setup compile (ISCC), then signs the installer when signing is enabled

.PARAMETER Version
  Installer version, e.g. 1.2.3. Defaults to the workspace version in Cargo.toml.
#>
[CmdletBinding()]
param(
    [string]$Version
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Root = Resolve-Path (Join-Path $PSScriptRoot '..')
Set-Location $Root

function Invoke-Checked {
    param([string]$Exe, [string[]]$Arguments)
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Exe failed with exit code $LASTEXITCODE" }
}

$line = Select-String -Path 'Cargo.toml' -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
if (-not $line) { throw 'Could not read the version from Cargo.toml.' }
$cargoVersion = $line.Matches[0].Groups[1].Value
if (-not $Version) { $Version = $cargoVersion }
$Version = $Version -replace '^v', ''
# The app shows the Cargo version, so a mismatched tag would ship a mislabelled build.
if ($Version -ne $cargoVersion) { throw "Version $Version does not match Cargo.toml ($cargoVersion); bump Cargo.toml first." }
if ($env:DRIVESALVAGE_UPDATE_SOURCE) { throw 'DRIVESALVAGE_UPDATE_SOURCE is for rehearse-update.ps1 only; unset it.' }
Write-Host "Building DriveSalvage $Version"

Invoke-Checked cargo @('build', '--release', '-p', 'salvage-gui', '-p', 'salvage-cli')

$bin = Join-Path $Root 'target\release'
$exes = @((Join-Path $bin 'DriveSalvage.exe'), (Join-Path $bin 'drivesalvage-cli.exe'))
foreach ($e in $exes) { if (-not (Test-Path $e)) { throw "Missing build output: $e" } }

# --- signing -----------------------------------------------------------------
$signing = [bool]($env:WINDOWS_CERT_PFX_BASE64 -and $env:WINDOWS_CERT_PASSWORD)
$pfxPath = $null
$timestampUrl = if ($env:WINDOWS_TIMESTAMP_URL) { $env:WINDOWS_TIMESTAMP_URL } else { 'http://timestamp.digicert.com' }

function Find-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $found = Get-ChildItem -Path $kits -Filter signtool.exe -Recurse -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $found) { throw 'signtool.exe not found (install the Windows SDK).' }
    return $found.FullName
}

if ($signing) {
    $signtool = Find-SignTool
    $pfxPath = Join-Path ([IO.Path]::GetTempPath()) ("drivesalvage-" + [guid]::NewGuid().ToString('N') + '.pfx')
    [IO.File]::WriteAllBytes($pfxPath, [Convert]::FromBase64String($env:WINDOWS_CERT_PFX_BASE64))
    $signArgs = @('sign', '/fd', 'SHA256', '/tr', $timestampUrl, '/td', 'SHA256', '/f', $pfxPath, '/p', $env:WINDOWS_CERT_PASSWORD)
    Write-Host 'Signing executables'
    foreach ($e in $exes) { Invoke-Checked $signtool ($signArgs + $e) }
} else {
    Write-Warning 'WINDOWS_CERT_PFX_BASE64 / WINDOWS_CERT_PASSWORD not set: building UNSIGNED. Windows SmartScreen will warn users ("More info" -> "Run anyway").'
}

# --- installer -----------------------------------------------------------------
function Find-Iscc {
    $cmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
    )
    $hit = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $hit) { throw 'ISCC.exe not found. Install Inno Setup 6 (winget install JRSoftware.InnoSetup).' }
    return $hit
}

$iscc = Find-Iscc
$issArgs = @("/DAppVersion=$Version")
$issArgs += (Join-Path $Root 'packaging\windows\DriveSalvage.iss')

$installer = Join-Path $Root "dist\DriveSalvage-Setup-$Version-x64.exe"
try {
    Invoke-Checked $iscc $issArgs
    if (-not (Test-Path $installer)) { throw "Installer not produced: $installer" }
    if ($signing) {
        Write-Host 'Signing installer'
        Invoke-Checked $signtool ($signArgs + $installer)
    }
} finally {
    if ($pfxPath -and (Test-Path $pfxPath)) { Remove-Item $pfxPath -Force }
}
$size = [math]::Round((Get-Item $installer).Length / 1MB, 1)
Write-Host "Installer: $installer ($size MB)"
