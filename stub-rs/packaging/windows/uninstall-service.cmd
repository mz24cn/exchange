@echo off
rem ---------------------------------------------------------------------------
rem Launcher for uninstall-service.ps1.  ASCII only, same reason as
rem install-service.cmd (cmd.exe reads this file with the console OEM codepage).
rem It exists because handing a .ps1 to cmd.exe is not guaranteed to run
rem PowerShell at all - on many installs the default "Open" verb for .ps1 is
rem Notepad, so uninstall appears to do nothing.  https://x.ei.ac.cn/help/ops-en
rem
rem The config (and the link_secret inside it) is kept by default: that secret
rem is this node's identity on the center.  -Purge is the only thing that
rem deletes it.  Pass through whatever the .ps1 accepts.
rem ---------------------------------------------------------------------------
setlocal
set "PS1=%~dp0uninstall-service.ps1"
set "SELF=uninstall-service.cmd"

if not exist "%PS1%" (
    echo [err] uninstall-service.ps1 is not next to %SELF%.
    echo       Extract the whole zip and run this from inside that folder.
    exit /b 2
)

whoami /groups | "%SystemRoot%\System32\find.exe" "S-1-16-12288" >nul
if not errorlevel 1 goto :elevated
whoami /groups | "%SystemRoot%\System32\find.exe" "S-1-16-16384" >nul
if not errorlevel 1 goto :elevated

echo [err] Not elevated - removing the scheduled task needs administrator rights.
echo       Open an elevated console, cd to this folder, run %SELF% again.
exit /b 1

:elevated
powershell -NoProfile -ExecutionPolicy Bypass -File "%PS1%" %*
set "RC=%ERRORLEVEL%"
echo.
echo stubd uninstaller exit code = %RC%
exit /b %RC%
