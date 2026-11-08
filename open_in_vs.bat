@echo off
echo Opening ScrcpyBar in Visual Studio...
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
set "DEVENV="
if exist "%VSWHERE%" (
  for /f "usebackq delims=" %%I in (`"%VSWHERE%" -latest -requires Microsoft.Component.MSBuild -find "Common7\IDE\devenv.exe"`) do set "DEVENV=%%I"
)
if not defined DEVENV set "DEVENV=C:\Program Files\Microsoft Visual Studio\2022\Community\Common7\IDE\devenv.exe"
if not exist "%DEVENV%" (
  echo [!] devenv.exe not found. Install Visual Studio 2022 or open ScrcpyBar.sln manually.
  pause
  exit /b 1
)
start "" "%DEVENV%" "%~dp0ScrcpyBar.sln"
