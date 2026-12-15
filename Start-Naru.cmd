@echo off
rem Naru Browser (CEF). The 0.8 WebView2 build stays available through
rem Start-Naru-WebView2.cmd. On the first run the 0.8 profile is read once
rem (never changed) and its tabs, bookmarks, history and AI data are copied
rem into profile-cef. See docs\CEF_C3_MIGRATION.md.
setlocal DisableDelayedExpansion
set "NARU_HOME=%~dp0"
rem The source checkout launcher in src\bin\naru.rs uses the same bundle.
set "NARU_BUNDLE=%NARU_HOME%app\naru"
set "NARU_APP=%NARU_BUNDLE%\naru-cef.exe"
if not exist "%NARU_APP%" (
  echo Naru is not installed in app\naru. Build it with:
  echo   powershell -File cef-host\tools\build.ps1 -Release
  echo   powershell -File cef-host\bundle.ps1 -Profile release -Output "%NARU_HOME%app\naru"
  pause
  exit /b 1
)
"%NARU_HOME%scripts\DevelopmentProfile.cmd" profile-cef
