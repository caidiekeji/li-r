@echo off
setlocal
set "DIR=%~dp0"
set "EXE=%DIR%rsre.exe"
if not exist "%EXE%" (
  echo rsre.exe was not found next to this script.
  pause
  exit /b 1
)
set "SECONDS="
set /p "SECONDS=Recording seconds [10]: "
if "%SECONDS%"=="" set "SECONDS=10"
set "FPS="
set /p "FPS=Recording FPS [20]: "
if "%FPS%"=="" set "FPS=20"
set "OUT=%DIR%rsre-recording.mp4"
echo.
echo Recording the primary display for %SECONDS% seconds at %FPS% fps...
echo Output: "%OUT%"
echo Press Ctrl+C to stop early.
echo.
"%EXE%" record --source primary --fps %FPS% --duration %SECONDS% --output "%OUT%"
if errorlevel 1 (
  echo.
  echo Recording failed. Run "%EXE% capabilities" for build details.
  pause
  exit /b 1
)
echo.
echo Done: "%OUT%"
pause
