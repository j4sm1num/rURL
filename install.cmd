@echo off
rem SPDX-License-Identifier: GPL-3.0-only
rem Copyright (C) 2026 The rURL authors
rem rURL installer for Windows: runs install.ps1 with PowerShell 7 if present,
rem otherwise with Windows PowerShell 5.1. The execution-policy bypass applies
rem only to this one process. All arguments are passed through, e.g.:
rem   install.cmd -Prefix C:\Tools\rurl -Yes
rem   install.cmd -Uninstall
setlocal
where pwsh >nul 2>nul
if %ERRORLEVEL%==0 (
    pwsh -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
) else (
    powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
)
exit /b %ERRORLEVEL%
