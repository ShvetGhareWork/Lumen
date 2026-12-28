$ErrorActionPreference = "SilentlyContinue"

$InstallDir = Join-Path $env:LOCALAPPDATA "Lumen"
$StartMenuShortcut = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\Lumen.lnk"
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumen"
$RunKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"

Get-Process -Name lumen-ui, lumen-renderer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400

Remove-ItemProperty -Path $RunKey -Name "Lumen" -ErrorAction SilentlyContinue
Remove-Item $StartMenuShortcut -Force -ErrorAction SilentlyContinue
Remove-Item $UninstallKey -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item $InstallDir -Recurse -Force -ErrorAction SilentlyContinue

Write-Host "Lumen uninstalled cleanly."
