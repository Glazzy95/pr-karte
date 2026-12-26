@echo off
rem Version 3.0.0. Baut die PR-Karte bei Bedarf und startet sie in einem minimierten Fenster; Fenster schliessen beendet sie.
cd /d "%~dp0"
cargo --version >nul 2>&1
if errorlevel 1 (
  echo PR-Karte braucht Rust / needs Rust: https://rustup.rs
  pause
  exit /b 1
)
cargo build --release --locked
if errorlevel 1 (
  pause
  exit /b 1
)
rem Bei einem Laufzeitfehler bleibt das Fenster offen, damit die Meldung lesbar ist
start "PR-Karte" /min cmd /c "cargo run --release --locked --quiet -- --ordner "%~dp0." %* || pause"
