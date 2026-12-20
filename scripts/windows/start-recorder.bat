@echo off
setlocal
set "DIR=%~dp0"
set "EXE=%DIR%rsre-gui.exe"
if not exist "%EXE%" (
  echo rsre-gui.exe was not found next to this script.
  pause
  exit /b 1
)
start "" "%EXE%"
