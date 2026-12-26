@echo off
cd /d "%~dp0"
cargo --version >nul 2>&1
if errorlevel 1 (
  echo PR-Karte needs Rust / braucht Rust: https://rustup.rs
  pause
  exit /b 1
)
cargo build --release --locked
if errorlevel 1 (
  pause
  exit /b 1
)
start "PR-Karte" /min cmd /c "cargo run --release --locked --quiet -- --dir . %* || pause"
