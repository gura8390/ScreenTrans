@echo off
setlocal
if defined SCREENTRANS_VCVARS (
  call "%SCREENTRANS_VCVARS%" >nul
)
if defined SCREENTRANS_SDK if exist "%SCREENTRANS_SDK%\um\x64\kernel32.lib" set "LIB=%SCREENTRANS_SDK%\um\x64;%SCREENTRANS_SDK%\ucrt\x64;%LIB%"
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
cd /d "%~dp0.."
cargo %*
