# Install rdm for this user (no admin rights needed).
# Copies rdm into %LOCALAPPDATA%\Programs\rdm and adds a Start menu shortcut.
param([switch]$Desktop, [switch]$Autostart)
$ErrorActionPreference = 'Stop'
$src = $PSScriptRoot
$dst = Join-Path $env:LOCALAPPDATA 'Programs\rdm'
New-Item -ItemType Directory -Force -Path $dst | Out-Null

# Stop a running rdm first, or its files can't be replaced.
Get-Process rdm -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$dst\*" } |
    ForEach-Object { $_.CloseMainWindow() | Out-Null; Start-Sleep -Seconds 2; if (!$_.HasExited) { $_.Kill() } }

foreach ($f in 'rdm.exe', 'rdm-cli.exe', 'rdm-nmh.exe', 'README.txt', 'uninstall.ps1', 'Uninstall rdm.cmd') {
    Copy-Item -Force (Join-Path $src $f) $dst
}
# The browser add-on (Options > Browsers in rdm sets it up).
$ext = Join-Path $dst 'extension'
New-Item -ItemType Directory -Force -Path $ext | Out-Null
Copy-Item -Recurse -Force (Join-Path $src 'extension\*') $ext
New-Item -ItemType Directory -Force -Path (Join-Path $dst 'licenses') | Out-Null
Copy-Item -Force (Join-Path $src 'licenses\*') (Join-Path $dst 'licenses')

$shell = New-Object -ComObject WScript.Shell
function Add-Shortcut($path, $arguments) {
    $s = $shell.CreateShortcut($path)
    $s.TargetPath = Join-Path $dst 'rdm.exe'
    $s.Arguments = $arguments
    $s.WorkingDirectory = $dst
    $s.Description = 'rdm download manager'
    $s.Save()
}
$programs = [Environment]::GetFolderPath('Programs')
Add-Shortcut (Join-Path $programs 'rdm.lnk') ''
if ($Desktop) { Add-Shortcut (Join-Path ([Environment]::GetFolderPath('Desktop')) 'rdm.lnk') '' }
# Starting at sign-in uses the same per-user Run entry as Options > Interface >
# "Start rdm when I sign in" (one entry, never two). Older versions used a
# Startup-folder shortcut: it is replaced.
Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path ([Environment]::GetFolderPath('Startup')) 'rdm.lnk')
if ($Autostart) {
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    New-ItemProperty -Force -Path $run -Name 'rdm' -PropertyType String -Value ('"' + (Join-Path $dst 'rdm.exe') + '" --minimized') | Out-Null
}

Write-Host "rdm is installed in $dst. Find it in the Start menu."
