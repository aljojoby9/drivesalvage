<#
.SYNOPSIS
  Lets an installed app update itself from a test server on this computer. No admin needed.

.DESCRIPTION
  Builds the app with a local update address, installs it as a per-user product with its own
  identity, and clicks "Check for updates". First the server offers a file that does not match
  its published fingerprint, which must be refused; then a proper version 9.9.9, which must
  wait for a second window and, without one, install and start. Finally everything is removed.

  The test build goes to its own folder, so it can never end up in a release. Needs Python
  and Inno Setup 6.
#>
[CmdletBinding()]
param([int]$Port = 8765)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing
Add-Type -Namespace Rehearsal -Name Native -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
'@
$null = [Rehearsal.Native]::SetProcessDPIAware()
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $Root
$out = Join-Path $Root 'target\rehearsal-update'
$app = Join-Path $out 'app'
$exe = Join-Path $app 'DriveSalvage.exe'
$shots = Join-Path $out 'work'
$site = Join-Path $out 'site'
$files = Join-Path $site 'releases\download\v9.9.9'
$latest = Join-Path $site 'releases\latest\download'
$installer = 'DriveSalvage-Setup-9.9.9-x64.exe'
$uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{0D5A17E5-3C52-4B0E-9F0B-7E57A9900001}_is1'

$iscc = @(
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'ISCC.exe not found. Install Inno Setup 6 (winget install JRSoftware.InnoSetup).' }

function Step([string]$Text) { Write-Host "==> $Text" }

function Get-App { Get-Process DriveSalvage -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe } }

function Find-Control([string]$Pattern) {
    $any = [System.Windows.Automation.Condition]::TrueCondition
    $ids = @(Get-App | ForEach-Object Id)
    foreach ($w in [System.Windows.Automation.AutomationElement]::RootElement.FindAll('Children', $any)) {
        if ($ids -notcontains $w.Current.ProcessId) { continue }
        foreach ($e in $w.FindAll('Descendants', $any)) {
            # The window's own Close button has the same name as the one in a dialog.
            if ($e.Current.AutomationId -eq 'Close') { continue }
            if ($e.Current.Name -match $Pattern -and $e.Current.IsEnabled) { return $e }
        }
    }
}

function Wait-Until([string]$What, [int]$Seconds, [scriptblock]$Test) {
    $end = (Get-Date).AddSeconds($Seconds)
    do {
        # Windows open and close while they are read, so a failed look means "not yet".
        try { $r = & $Test } catch { $r = $null }
        if ($r) { return $r }
        Start-Sleep -Milliseconds 200
    } while ((Get-Date) -lt $end)
    Save-Screenshot 'timeout'
    throw "Timed out after $Seconds s waiting for: $What"
}

function Click([string]$Pattern) {
    $e = Wait-Until "'$Pattern'" 30 { Find-Control $Pattern }
    $e.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    Start-Sleep -Milliseconds 300
}

function Read-Window($Process) {
    $w = [System.Windows.Automation.AutomationElement]::FromHandle($Process.MainWindowHandle)
    ($w.FindAll('Descendants', [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { $_.Current.Name }) -join ' '
}

# Captures only the app's own window.
function Save-Screenshot([string]$Name) {
    $p = Get-App | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
    if (-not $p) { return }
    $r = [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle).Current.BoundingRectangle
    $bmp = New-Object System.Drawing.Bitmap ([int]$r.Width), ([int]$r.Height)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $dc = $g.GetHdc()
    $null = [Rehearsal.Native]::PrintWindow($p.MainWindowHandle, $dc, 2)
    $g.ReleaseHdc($dc)
    $bmp.Save((Join-Path $shots "$Name.png"))
    $g.Dispose(); $bmp.Dispose()
}

if (Test-Path $shots) { Remove-Item $shots -Recurse -Force }
$null = New-Item -ItemType Directory -Force $shots, $files, $latest
$version = (Select-String Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value

Step 'Building the app with a local update address'
$target = Join-Path $out 'target'
$env:DRIVESALVAGE_UPDATE_SOURCE = "http://127.0.0.1:$Port"
try { cargo build --release --target-dir $target -p salvage-gui -p salvage-cli }
finally { Remove-Item Env:DRIVESALVAGE_UPDATE_SOURCE }
if ($LASTEXITCODE -ne 0) { throw "cargo failed with exit code $LASTEXITCODE" }
foreach ($build in @($version, $out), @('9.9.9', $files)) {
    & $iscc /Q /DRehearsal "/DBinDir=$target\release" "/DAppVersion=$($build[0])" "/DOutputDir=$($build[1])" packaging\windows\DriveSalvage.iss
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
}

$server = $null
# The app's manifest asks for administrator rights; this starts it with the ones we have.
$env:__COMPAT_LAYER = 'RunAsInvoker'
try {
    $server = Start-Process python -ArgumentList '-m', 'http.server', $Port, '--bind', '127.0.0.1', '--directory', "`"$site`"" -WindowStyle Hidden -PassThru
    Step "Installing version $version"
    Start-Process (Join-Path $out "DriveSalvage-Setup-$version-x64.exe") '/VERYSILENT', "/DIR=`"$app`"" -Wait
    Start-Process $exe
    $old = (Wait-Until 'the app' 30 { Get-App }).Id

    Step 'Offering a file with the wrong fingerprint'
    Set-Content (Join-Path $latest 'SHA256SUMS.txt') "$('0' * 64)  $installer" -Encoding ascii
    Click '^Check for updates$'
    $null = Wait-Until 'the offer' 30 { Find-Control '^Version 9\.9\.9 is available$' }
    Save-Screenshot '01-available'
    Click '^Update and restart$'
    $null = Wait-Until 'the refusal' 60 { Find-Control 'not the one that was published' }
    Save-Screenshot '02-refused'
    if (Test-Path "$app\update\$installer") { throw 'the wrong file was kept' }
    Click '^Close$'

    Step 'Updating while a second window is open'
    $hash = (Get-FileHash (Join-Path $files $installer)).Hash.ToLowerInvariant()
    Set-Content (Join-Path $latest 'SHA256SUMS.txt') "$hash  $installer" -Encoding ascii
    Click '^Check for updates$'
    $null = Wait-Until 'the offer' 30 { Find-Control '^Update and restart$' }
    Start-Process $exe
    $second = (Wait-Until 'the second window' 30 { Get-App | Where-Object { $_.Id -ne $old -and $_.MainWindowHandle -ne 0 } }).Id
    Click '^Update and restart$'
    $setup = [IO.Path]::GetFileNameWithoutExtension($installer) + '*'
    $box = Wait-Until 'the installer to give up' 60 { Get-Process $setup -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 -and (Read-Window $_) -match 'still open in another window' } }
    if (-not (Get-Process -Id $second -ErrorAction SilentlyContinue)) { throw 'the second window was closed' }
    $now = (Get-ItemProperty $uninstallKey).DisplayVersion
    if ($now -ne $version) { throw "version $now was installed over a running copy" }
    Get-Process $setup -ErrorAction SilentlyContinue | Stop-Process -Force
    $old = $second

    Step 'Updating to version 9.9.9'
    Click '^Check for updates$'
    Click '^Update and restart$'
    $null = Wait-Until 'the new version' 90 { Get-App | Where-Object { $_.Id -ne $old -and $_.MainWindowHandle -ne 0 } }
    if (Get-Process -Id $old -ErrorAction SilentlyContinue) { throw 'the old version is still running' }
    $now = (Get-ItemProperty $uninstallKey).DisplayVersion
    if ($now -ne '9.9.9') { throw "version $now is installed" }
    $null = Wait-Until 'the button of the new version' 30 { Find-Control '^Check for updates$' }
    Save-Screenshot '03-restarted'

    Step 'Offering nothing newer'
    Set-Content (Join-Path $latest 'SHA256SUMS.txt') "$hash  DriveSalvage-Setup-$version-x64.exe" -Encoding ascii
    Click '^Check for updates$'
    $null = Wait-Until 'the answer' 30 { Find-Control '^You have the newest version$' }
    Save-Screenshot '04-newest'
    Click '^Close$'

    Step 'Looking without a connection'
    Stop-Process -Id $server.Id; $server = $null
    Click '^Check for updates$'
    $null = Wait-Until 'the message' 60 { Find-Control 'could not be reached' }
    Save-Screenshot '05-offline'
} finally {
    Remove-Item Env:__COMPAT_LAYER
    if ($server) { Stop-Process -Id $server.Id }
    Get-App | Stop-Process -Force
    if (Test-Path "$app\unins000.exe") { Start-Process "$app\unins000.exe" '/VERYSILENT' -Wait }
}
if (Test-Path "$app\update") { throw 'the uninstaller left the update folder behind' }
Write-Host "PASSED. Screenshots: $shots"
