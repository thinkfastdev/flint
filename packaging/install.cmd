@echo off
setlocal
echo Installing FLINT...
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" -AutoStart %*
if %ERRORLEVEL% NEQ 0 (
    echo.
    echo Installation failed.
    pause
    exit /b %ERRORLEVEL%
)
echo.
echo Done! Press Alt+Space anytime after launching FLINT from the Start Menu.
pause
