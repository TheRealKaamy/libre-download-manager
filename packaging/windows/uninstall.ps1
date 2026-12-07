# Remove rdm (installed by install.ps1). Your downloads, settings and download
# list (%LOCALAPPDATA%\rdm) stay.
$ErrorActionPreference = 'Continue'
$dst = Join-Path $env:LOCALAPPDATA 'Programs\rdm'
Get-Process rdm -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$dst\*" } |
    ForEach-Object { $_.CloseMainWindow() | Out-Null; Start-Sleep -Seconds 2; if (!$_.HasExited) { $_.Kill() } }
foreach ($d in 'Programs', 'Desktop', 'Startup') {
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path ([Environment]::GetFolderPath($d)) 'rdm.lnk')
}
# Only the files install.ps1 copied; then the folders if they are empty.
foreach ($f in 'rdm.exe', 'rdm-cli.exe', 'rdm-nmh.exe', 'README.txt', 'uninstall.ps1', 'Uninstall rdm.cmd') {
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $dst $f)
}
foreach ($b in 'chromium', 'firefox') {
    $e = Join-Path $dst "extension\$b"
    foreach ($f in 'manifest.json', 'background.js', 'icons\16.png', 'icons\32.png', 'icons\48.png', 'icons\128.png') {
        Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $e $f)
    }
    Remove-Item -ErrorAction SilentlyContinue (Join-Path $e 'icons')
    Remove-Item -ErrorAction SilentlyContinue $e
}
Remove-Item -ErrorAction SilentlyContinue (Join-Path $dst 'extension')
# Starting at sign-in (Options > Interface, or install.ps1 -Autostart).
Remove-ItemProperty -ErrorAction SilentlyContinue -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'rdm'
Remove-ItemProperty -ErrorAction SilentlyContinue -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run' -Name 'rdm'
# What Options > Browsers registered with each browser.
foreach ($k in 'Google\Chrome', 'Microsoft\Edge', 'BraveSoftware\Brave-Browser', 'Vivaldi', 'Chromium', 'Mozilla', 'LibreWolf') {
    Remove-Item -Force -ErrorAction SilentlyContinue "HKCU:\Software\$k\NativeMessagingHosts\rdm_bridge"
}
$lic = Join-Path $dst 'licenses'
Get-ChildItem $lic -File -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item -Force $_.FullName }
Remove-Item -ErrorAction SilentlyContinue $lic
Remove-Item -ErrorAction SilentlyContinue $dst
Write-Host "rdm is removed. Your settings and download list are still in $env:LOCALAPPDATA\rdm."
