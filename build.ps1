# Rust Agent Loop build and test entrypoint; compile only when explicitly requested.
#   .\build.ps1 test     cargo test --locked
#   .\build.ps1 run      cargo run --locked --bin agent-loop-demo
#   .\build.ps1 check    cargo fmt check + clippy
#   .\build.ps1 clean    cargo clean
param([string]$Task = "test")
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Definition
Set-Location (Join-Path $root "rust/agent-loop")
switch ($Task) {
    "test"  { cargo test --locked }
    "run"   { cargo run --locked --bin agent-loop-demo }
    "check" { cargo fmt --all -- --check; cargo clippy --locked --all-targets -- -D warnings }
    "clean" { cargo clean }
    default { Write-Error "usage: .\build.ps1 [test|run|check|clean]" }
}
