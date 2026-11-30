@echo off
setlocal
pushd "%~dp0" || exit /b 1

where.exe node.exe >nul 2>&1
if errorlevel 1 (
    echo [ERROR] node.exe is required on PATH. See README.md.
    set "bump_exit=1"
    if "%~1"=="" pause
    popd
    exit /b %bump_exit%
)

if "%~1"=="" (
    call node.exe scripts\bump-version.cjs --interactive
    set "bump_exit=%ERRORLEVEL%"
    popd
    pause
    exit /b %bump_exit%
)

call node.exe scripts\bump-version.cjs %*
set "bump_exit=%ERRORLEVEL%"
popd
exit /b %bump_exit%
