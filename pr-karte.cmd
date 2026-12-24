@echo off
rem Startet die PR-Karte in einem minimierten Fenster; Fenster schliessen beendet sie.
python -c "import sys; sys.exit(sys.version_info < (3, 12))"
if errorlevel 1 (
  echo PR-Karte braucht Python 3.12 oder neuer / needs Python 3.12 or newer: https://www.python.org/downloads/
  pause
  exit /b 1
)
start "PR-Karte" /min python "%~dp0pr-karte.py"
