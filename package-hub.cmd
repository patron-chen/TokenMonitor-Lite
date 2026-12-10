@echo off
setlocal DisableDelayedExpansion
set "hub_package_exit=1"
pushd "%~dp0" || goto :finish

set "hub_archive=release\token-monitor-lite-hub.tar.gz"
set "hub_temp=%hub_archive%.%RANDOM%-%RANDOM%.tmp"

where.exe git.exe >nul 2>&1
if errorlevel 1 (
    echo [ERROR] git.exe is required on PATH. See server\README.md.
    goto :failed
)

if not exist "release\." (
    mkdir "release"
    if errorlevel 1 goto :failed
)

echo Packaging Lite Hub source from HEAD...
rem Publish the archive only after Git finishes writing it.
git.exe archive --format=tar.gz --output="%hub_temp%" HEAD LICENSE server
if errorlevel 1 goto :failed

move /y "%hub_temp%" "%hub_archive%" >nul
if errorlevel 1 goto :failed

echo [OK] Hub source archive saved to "%CD%\%hub_archive%".
set "hub_package_exit=0"
goto :done

:failed
if exist "%hub_temp%" del "%hub_temp%"
echo [ERROR] Packaging failed. See the output above.

:done
popd

:finish
pause
exit /b %hub_package_exit%
