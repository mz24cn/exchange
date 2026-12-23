@echo off
rem ---------------------------------------------------------------------------
rem Launcher for install-service.ps1.  ASCII ONLY on purpose: cmd.exe reads a
rem .cmd with the console OEM codepage, so any non-ASCII byte in this file
rem turns into '?' no matter which ANSI codepage the machine uses.  Everything
rem the user must read in Chinese is printed by install-service.ps1 (UTF-8 with
rem BOM), never from here.  https://x.ei.ac.cn/help/ops-en
rem
rem Why this file exists (user report, 0.1.7): at a cmd.exe prompt, typing
rem     .\install-service.ps1 -SetupKey sk-xxxx ...
rem does NOT have to run PowerShell at all.  The default "Open" verb for .ps1
rem on a lot of Windows installs is Notepad (it is what double-clicking a .ps1
rem in Explorer does), so cmd hands the script to an editor: zero output, no
rem error, nothing written, and the node never shows up on the center.  That is
rem indistinguishable from "the installer silently succeeded".
rem
rem Calling powershell.exe with -File bypasses the .ps1 association entirely.
rem ---------------------------------------------------------------------------
setlocal
set "PS1=%~dp0install-service.ps1"
set "SELF=install-service.cmd"

if not exist "%PS1%" (
    echo [err] install-service.ps1 is not next to %SELF%.
    echo       Extract the whole zip and run this from inside that folder.
    exit /b 2
)

rem Registering a boot-time scheduled task that runs as another user needs
rem elevation.  The High / System mandatory-label SIDs are locale independent,
rem so this check works on any localized Windows (whoami prints localized
rem headers, never the SID text, so grep the SID).
whoami /groups | "%SystemRoot%\System32\find.exe" "S-1-16-12288" >nul
if not errorlevel 1 goto :elevated
whoami /groups | "%SystemRoot%\System32\find.exe" "S-1-16-16384" >nul
if not errorlevel 1 goto :elevated

echo [err] Not elevated - this installer registers a scheduled task, which needs
echo       administrator rights.  Nothing was written, registered or started.
echo       Open an elevated console: right-click Start, pick "Terminal - Admin"
echo       or "Command Prompt - Administrator", cd to this folder, run %SELF%
echo       again.
exit /b 1

:elevated
powershell -NoProfile -ExecutionPolicy Bypass -File "%PS1%" %*
set "RC=%ERRORLEVEL%"
echo.
echo stubd installer exit code = %RC%   (0 = installed, 1 = identity not complete, 2 = bad argument)
exit /b %RC%
