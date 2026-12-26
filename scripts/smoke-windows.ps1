<#
.SYNOPSIS
  Uses DriveSalvage the way an employee does and fails if anything goes wrong.

.DESCRIPTION
  Clicks through the installer, starts the app from the Finish page, opens a disk image,
  scans it, recovers everything and compares every recovered file with its known SHA-256.
  Also checks that the image itself was not changed.

  Run it as administrator (the installer and the app both need it). It never touches a
  physical drive: it uses the image given with -Image, or a virtual disk it creates itself.

.PARAMETER Installer
  Path of DriveSalvage-Setup-<version>-x64.exe.

.PARAMETER Image
  A disk image with a fixtures-style <name>.manifest.json next to it. Without it, a virtual
  FAT32 disk is created, which also tests reading and imaging a drive directly.

.PARAMETER Uninstall
  Remove DriveSalvage afterwards and check that nothing is left. For build machines.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Installer,
    [string]$Image,
    [string]$WorkDir = (Join-Path ([IO.Path]::GetTempPath()) 'drivesalvage-smoke'),
    [string]$InstallDir = (Join-Path $env:ProgramFiles 'DriveSalvage'),
    [string[]]$InstallerArgs = @(),
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing
Add-Type -Namespace Smoke -Name Native -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr w, IntPtr l);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr w, string text);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
'@
$null = [Smoke.Native]::SetProcessDPIAware()
$UIA = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]

$Installer = (Resolve-Path $Installer).Path
if (Test-Path $WorkDir) { Remove-Item $WorkDir -Recurse -Force }
$null = New-Item -ItemType Directory $WorkDir
$dest = (New-Item -ItemType Directory (Join-Path $WorkDir 'recovered')).FullName
$script:shot = 0

function Step([string]$Text) { Write-Host "==> $Text" }

# Captures only the windows under test, never the rest of the screen.
function Save-Screenshot([string]$Name) {
    foreach ($w in @(Get-Windows 'DriveSalvage*')) {
        try {
            $r = $w.Current.BoundingRectangle
            if ($r.Width -lt 100 -or $r.Height -lt 100) { continue }
            $script:shot++
            $bmp = New-Object System.Drawing.Bitmap ([int]$r.Width), ([int]$r.Height)
            $g = [System.Drawing.Graphics]::FromImage($bmp)
            $dc = $g.GetHdc()
            $null = [Smoke.Native]::PrintWindow([IntPtr]$w.Current.NativeWindowHandle, $dc, 2)
            $g.ReleaseHdc($dc)
            $bmp.Save((Join-Path $WorkDir ('{0:d2}-{1}.png' -f $script:shot, $Name)))
            $g.Dispose(); $bmp.Dispose()
        } catch { Write-Verbose "no picture of a window for ${Name}: $_" }
    }
}

function Wait-Until([string]$What, [int]$Seconds, [scriptblock]$Test) {
    $end = (Get-Date).AddSeconds($Seconds)
    do {
        # Windows open and close while the tree is read, so a failed look just means "not yet".
        try { $r = & $Test } catch { $r = $null }
        if ($r) { return $r }
        Start-Sleep -Milliseconds 300
    } while ((Get-Date) -lt $end)
    Save-Screenshot 'timeout'
    throw "Timed out after $Seconds s waiting for: $What"
}

function Get-Windows([string]$ProcessName) {
    $ids = @(Get-Process $ProcessName -ErrorAction SilentlyContinue | ForEach-Object Id)
    $UIA::RootElement.FindAll($Scope::Children, [System.Windows.Automation.Condition]::TrueCondition) |
        Where-Object { $ids -contains $_.Current.ProcessId }
}

function Find-Control($Windows, [string]$Pattern, [string]$Type) {
    foreach ($w in @($Windows)) {
        foreach ($e in $w.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)) {
            $c = $e.Current
            if ($c.Name -match $Pattern -and $c.IsEnabled -and
                (-not $Type -or $c.ControlType.ProgrammaticName -eq "ControlType.$Type")) { return $e }
        }
    }
}

function Invoke-Control($Element) {
    $p = $null
    if ($Element.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$p)) { $p.Invoke() }
    elseif ($Element.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$p)) { $p.Toggle() }
    elseif ($Element.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$p)) { $p.Select() }
    elseif ($Element.Current.NativeWindowHandle) {
        # Classic Windows buttons (installer, file dialogs) offer no accessibility action;
        # BM_CLICK is what a click sends them.
        $null = [Smoke.Native]::PostMessage([IntPtr]$Element.Current.NativeWindowHandle, 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero)
    }
    else { throw "cannot click '$($Element.Current.Name)'" }
}

function Click([string]$Process, [string]$Pattern, [string]$Type = 'Button', [int]$Seconds = 30) {
    $e = Wait-Until "'$Pattern' in $Process" $Seconds { Find-Control (Get-Windows $Process) $Pattern $Type }
    Invoke-Control $e
    Start-Sleep -Milliseconds 400
}

# Types a path into the Windows file or folder dialog the app opened, and accepts it.
function Complete-FileDialog([string]$Title, [string]$Path) {
    # Fixed control numbers of the common dialog, the same in every display language:
    # 1148 is the file name box, 1152 the folder box and 1 the accept button.
    $parts = Wait-Until "the '$Title' dialog" 30 {
        $dialog = Get-Windows 'DriveSalvage' | Where-Object { $_.Current.Name -eq $Title }
        if ($dialog) {
            $all = @($dialog.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition))
            $edit = $all | Where-Object { $_.Current.ClassName -eq 'Edit' -and $_.Current.AutomationId -in '1148', '1152' } | Select-Object -First 1
            $accept = $all | Where-Object { $_.Current.ClassName -eq 'Button' -and $_.Current.AutomationId -eq '1' } | Select-Object -First 1
            if ($edit -and $accept) { @{ Edit = $edit; Accept = $accept } }
        }
    }
    $WM_SETTEXT = 0x000C
    $null = [Smoke.Native]::SendMessage([IntPtr]$parts.Edit.Current.NativeWindowHandle, $WM_SETTEXT, [IntPtr]::Zero, $Path)
    Start-Sleep -Milliseconds 400
    Invoke-Control $parts.Accept
    Start-Sleep -Milliseconds 400
}

function Invoke-Diskpart([string[]]$Commands) {
    $file = Join-Path $WorkDir 'diskpart.txt'
    Set-Content $file $Commands -Encoding ascii
    $out = diskpart /s $file
    if ($LASTEXITCODE -ne 0) { throw "diskpart failed:`n$($out -join "`n")" }
}

function Copy-WithoutFooter([string]$Vhd, [string]$Target) {
    # A fixed-size VHD is the raw disk followed by a 512-byte footer.
    Copy-Item $Vhd $Target
    $f = [IO.File]::Open($Target, 'Open', 'ReadWrite')
    try { $f.SetLength($f.Length - 512) } finally { $f.Dispose() }
}

function New-TestDisk {
    Step 'Creating a virtual FAT32 disk with known files, one of them deleted'
    $script:vhd = Join-Path $WorkDir 'test.vhd'
    $letter = [char[]]'RSTUVWXYZ' | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
    Invoke-Diskpart "create vdisk file=`"$vhd`" maximum=96 type=fixed", "select vdisk file=`"$vhd`"",
        'attach vdisk', 'create partition primary', 'format fs=fat32 quick label=SMOKE', "assign letter=$letter"
    $expected = @()
    try {
        $rng = New-Object Random 20
        $null = New-Item -ItemType Directory "${letter}:\Holiday photos\2026"
        $files = [ordered]@{ 'notes.txt' = 1200; 'Holiday photos\beach.bin' = 700000; 'Holiday photos\2026\a long file name.bin' = 3000000; 'deleted report.bin' = 250000 }
        foreach ($name in $files.Keys) {
            $bytes = New-Object byte[] $files[$name]
            $rng.NextBytes($bytes)
            [IO.File]::WriteAllBytes("${letter}:\$name", $bytes)
            $expected += (Get-FileHash "${letter}:\$name").Hash
        }
        Write-VolumeCache $letter
        Remove-Item "${letter}:\deleted report.bin"
        Write-VolumeCache $letter
    } finally {
        Invoke-Diskpart "select vdisk file=`"$vhd`"", 'detach vdisk'
    }
    $img = Join-Path $WorkDir 'test.img'
    Copy-WithoutFooter $vhd $img
    return @{ Image = $img; Expected = $expected }
}

function Assert-Recovered([string]$Folder, [string[]]$Expected) {
    $got = @{}
    Get-ChildItem $Folder -Recurse -File | ForEach-Object { $got[(Get-FileHash $_.FullName).Hash] = $true }
    $missing = @($Expected | Where-Object { -not $got.ContainsKey($_.ToUpperInvariant()) })
    if ($missing.Count) { throw "$($missing.Count) of $($Expected.Count) files did not come back byte for byte in $Folder" }
    Write-Host "    all $($Expected.Count) expected files came back byte for byte"
}

# --- test data -----------------------------------------------------------------
$vhd = $null
if ($Image) {
    $Image = (Resolve-Path $Image).Path
    $manifest = Get-Content ([IO.Path]::ChangeExtension($Image, '.manifest.json')) -Raw -Encoding utf8 | ConvertFrom-Json
    $expected = @($manifest.files | Where-Object { $_.expect -eq 'exact' } | ForEach-Object sha256)
    if (-not $expected.Count) { throw "no expected files in the manifest of $Image" }
} else {
    $disk = New-TestDisk
    $Image = $disk.Image; $expected = $disk.Expected
}
$imageHash = (Get-FileHash $Image).Hash

# --- installer -----------------------------------------------------------------
if (Get-Process DriveSalvage -ErrorAction SilentlyContinue) { throw 'Close DriveSalvage first.' }
Step "Installing $(Split-Path $Installer -Leaf) through its wizard"
$startArgs = @{ FilePath = $Installer }
if ($InstallerArgs.Count) { $startArgs.ArgumentList = $InstallerArgs }
Start-Process @startArgs
$setup = [IO.Path]::GetFileNameWithoutExtension($Installer)
# Inno Setup shows its pages from a second process named after the installer, with a .tmp suffix.
$wizard = "$setup*"
Click $wizard '^I &?accept the agreement' ''
$end = (Get-Date).AddMinutes(3)
while (-not (Find-Control (Get-Windows $wizard) '^&?Finish$' '')) {
    if ((Get-Date) -gt $end) { Save-Screenshot 'installer-stuck'; throw 'The installer did not reach its Finish page.' }
    $next = Find-Control (Get-Windows $wizard) '^&?(Next|Install)( >)?$' ''
    if ($next) { try { Invoke-Control $next } catch { Write-Verbose "page changed: $_" } }
    Start-Sleep -Milliseconds 700
}
Save-Screenshot 'finish-page'
Click $wizard '^&?Finish$' ''

# --- app -----------------------------------------------------------------------
Step 'Waiting for the app the Finish page launches'
$null = Wait-Until 'the DriveSalvage window' 60 { Find-Control (Get-Windows 'DriveSalvage') '^Open a disk image' 'Button' }
$app = Get-Process DriveSalvage
$exe = Join-Path $InstallDir 'DriveSalvage.exe'
if ($app.Path -ne $exe) { throw "the wrong copy is running: $($app.Path)" }
$null = Wait-Until 'the drive list' 60 { -not (Find-Control (Get-Windows 'DriveSalvage') '^Looking for drives' 'Text') }
Save-Screenshot 'app-started'
if (-not (Test-Path (Join-Path $InstallDir 'THIRD-PARTY-NOTICES.txt'))) { throw 'the licence notices were not installed' }
Click DriveSalvage '^About$'
$null = Wait-Until 'the licences button' 30 { Find-Control (Get-Windows 'DriveSalvage') '^Open-source licences$' 'Button' }
Save-Screenshot 'about'
Click DriveSalvage '^About$'

Step 'Opening the image, deep scanning and recovering everything'
Click DriveSalvage '^Open a disk image'
Complete-FileDialog 'Open a disk image' $Image
Click DriveSalvage '^Deep scan$' 'CheckBox' 60
Click DriveSalvage '^Start scan$'
Click DriveSalvage '^Choose files to recover$' 'Button' 180
Click DriveSalvage '^Select all$'
Save-Screenshot 'files-selected'
Click DriveSalvage '^Recover selected files$'
Click DriveSalvage '^Choose folder'
Complete-FileDialog 'Choose where to save the recovered files' $dest
Click DriveSalvage '^Recover [\d,.]+ files$'
$null = Wait-Until 'the recovery result' 180 { Find-Control (Get-Windows 'DriveSalvage') '^(All files recovered|Recovery finished)' 'Text' }
Save-Screenshot 'recovered'
Assert-Recovered $dest $expected
if ((Get-FileHash $Image).Hash -ne $imageHash) { throw 'THE SOURCE IMAGE WAS CHANGED' }
Write-Host '    the source image is unchanged'

$app.CloseMainWindow() | Out-Null
if (-not $app.WaitForExit(15000)) { throw 'the app did not close' }

# --- reading a drive directly -----------------------------------------------------
if ($vhd) {
    $cli = Join-Path $InstallDir 'drivesalvage-cli.exe'
    Step 'Reading, recovering from and imaging the virtual disk as a physical drive'
    # Read-only, so that Windows cannot change it either and the copies must match exactly.
    Invoke-Diskpart "select vdisk file=`"$vhd`"", 'attach vdisk readonly'
    try {
        $number = [string](Get-DiskImage $vhd | Get-Disk).Number
        & $cli list
        $rawDest = (New-Item -ItemType Directory (Join-Path $WorkDir 'recovered-from-drive')).FullName
        & $cli recover $number $rawDest --all --deleted
        # 2 means "recovered, but look at some files": Windows erases part of a deleted file's
        # location on FAT32, so DriveSalvage cannot vouch for that one by itself.
        if ($LASTEXITCODE -notin 0, 2) { throw "recover exited with $LASTEXITCODE" }
        Assert-Recovered $rawDest $expected
        $copy = Join-Path $WorkDir 'copy.img'
        & $cli image $number $copy
        if ($LASTEXITCODE -ne 0) { throw "image exited with $LASTEXITCODE" }
        if ((Get-FileHash $copy).Hash -ne $imageHash) { throw 'the safety copy differs from the drive' }
        Write-Host '    the safety copy is identical to the drive'
    } finally {
        Invoke-Diskpart "select vdisk file=`"$vhd`"", 'detach vdisk'
    }
}

if ($Uninstall) {
    Step 'Uninstalling'
    Start-Process (Join-Path $InstallDir 'unins000.exe') '/VERYSILENT' -Wait
    $null = Wait-Until 'the program folder to disappear' 30 { -not (Test-Path $InstallDir) }
}
Write-Host "PASSED. Screenshots and recovered files: $WorkDir"
