$ErrorActionPreference = "Stop"

$InstallDir = Join-Path $env:LOCALAPPDATA "Lumen"
$BinSource = "c:\Lumen\target\release"
$ShaderSource = "c:\Lumen\shaders"
$StartMenuShortcut = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\Lumen.lnk"
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumen"

Write-Host "Installing Lumen to $InstallDir..."
Get-Process -Name lumen-ui, lumen-renderer -ErrorAction SilentlyContinue | Stop-Process -Force

New-Item -ItemType Directory -Force $InstallDir | Out-Null
New-Item -ItemType Directory -Force (Join-Path $InstallDir "shaders") | Out-Null

Copy-Item (Join-Path $BinSource "lumen-ui.exe") $InstallDir -Force
Copy-Item (Join-Path $BinSource "lumen-renderer.exe") $InstallDir -Force
Copy-Item (Join-Path $ShaderSource "*.hlsl") (Join-Path $InstallDir "shaders") -Force
Copy-Item "c:\Lumen\installer\uninstall.ps1" $InstallDir -Force

# Create Start Menu Shortcut
$wsh = New-Object -ComObject WScript.Shell
$sc = $wsh.CreateShortcut($StartMenuShortcut)
$sc.TargetPath = Join-Path $InstallDir "lumen-ui.exe"
$sc.WorkingDirectory = $InstallDir
$sc.Description = "Lumen Live Wallpaper Manager"
$sc.Save()

# Register in Windows Installed Apps (per-user, no admin required)
New-Item -Path $UninstallKey -Force | Out-Null
Set-ItemProperty -Path $UninstallKey -Name "DisplayName" -Value "Lumen Live Wallpaper"
Set-ItemProperty -Path $UninstallKey -Name "DisplayVersion" -Value "0.1.0"
Set-ItemProperty -Path $UninstallKey -Name "Publisher" -Value "Lumen"
Set-ItemProperty -Path $UninstallKey -Name "InstallLocation" -Value $InstallDir
Set-ItemProperty -Path $UninstallKey -Name "DisplayIcon" -Value (Join-Path $InstallDir "lumen-ui.exe")
Set-ItemProperty -Path $UninstallKey -Name "UninstallString" -Value "powershell.exe -ExecutionPolicy Bypass -File `"$(Join-Path $InstallDir 'uninstall.ps1')`""
Set-ItemProperty -Path $UninstallKey -Name "NoModify" -Value 1 -Type DWord
Set-ItemProperty -Path $UninstallKey -Name "NoRepair" -Value 1 -Type DWord

Write-Host "Lumen installed successfully!"
Write-Host "Launch from Start Menu -> Lumen, or run: $(Join-Path $InstallDir 'lumen-ui.exe')"
