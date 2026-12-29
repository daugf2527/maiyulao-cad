@echo off
rem Maiyulao CAD (maiyulao-cad) - double-click web viewer launcher for Windows.
rem
rem   * Double-click this file to open the embedded web viewer in your browser.
rem   * Drag a .dwg / .dxf file onto this file to open that drawing directly.
rem
rem The viewer runs in this console window: close the window (or press Ctrl+C)
rem to stop it. Nothing keeps running in the background after the window closes.
setlocal
title Maiyulao CAD Web Viewer
set "MAIYULAO_EXE=%~dp0maiyulao-cad.exe"
if not exist "%MAIYULAO_EXE%" (
  echo maiyulao-cad.exe was not found next to this launcher:
  echo   "%MAIYULAO_EXE%"
  echo Keep this file in the same folder as maiyulao-cad.exe.
  pause
  exit /b 1
)
if "%~1"=="" (
  "%MAIYULAO_EXE%" web --open
) else (
  "%MAIYULAO_EXE%" web --open "%~1"
)
set "MAIYULAO_RC=%ERRORLEVEL%"
if not "%MAIYULAO_RC%"=="0" (
  echo.
  echo maiyulao-cad web exited with code %MAIYULAO_RC%.
  pause
)
endlocal & exit /b %MAIYULAO_RC%
