<#
.SYNOPSIS
  Runs smoke-windows.ps1 without administrator rights, on a throwaway copy of the installer.

.DESCRIPTION
  Builds the installer from the release executables as a per-user product with its own
  identity, so an installed DriveSalvage is left alone, then installs it, recovers files
  from a disk image with it, and removes it. Without administrator rights the app cannot
  read drives, so only the disk-image path is covered.

  Needs `cargo build --release -p salvage-gui -p salvage-cli`, Inno Setup 6 and fixtures\out.
#>
[CmdletBinding()]
param([string]$Image = 'fixtures\out\fat32_mbr.img')

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $Root
$out = Join-Path $Root 'target\rehearsal'
$app = Join-Path $out 'app'

$iscc = @(
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'ISCC.exe not found. Install Inno Setup 6 (winget install JRSoftware.InnoSetup).' }
$version = (Select-String Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
& $iscc /Q /DRehearsal "/DAppVersion=$version" "/DOutputDir=$out" packaging\windows\DriveSalvage.iss
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

# The app's manifest asks for administrator rights; this starts it with the ones we have.
$env:__COMPAT_LAYER = 'RunAsInvoker'
try {
    & (Join-Path $PSScriptRoot 'smoke-windows.ps1') -Installer (Join-Path $out "DriveSalvage-Setup-$version-x64.exe") `
        -Image $Image -WorkDir (Join-Path $out 'work') -InstallDir $app -InstallerArgs "/DIR=`"$app`"" -Uninstall
} finally {
    Remove-Item Env:__COMPAT_LAYER
}
