# BridgeDesktop — build headless estático Windows (zero DLLs)
# O /MT linka o CRT estaticamente → sem vcruntime140.dll no .exe final.
#
# Uso: powershell -File build.ps1
#       powershell -File build.ps1 --release --gui

param(
    [switch]$release,
    [switch]$gui
)

$env:CFLAGS  = "/MT"
$env:CXXFLAGS = "/MT"

$flags = if ($release) { "--release" } else { "" }
$features = if ($gui) { "" } else { "--no-default-features" }

Write-Host "Building BridgeDesktop..." -ForegroundColor Cyan
cargo build $flags $features $args

if ($LASTEXITCODE -eq 0) {
    $bin = if ($release) { "target\release\bridgedesktop.exe" } else { "target\debug\bridgedesktop.exe" }
    Write-Host "`nBuild OK: $bin" -ForegroundColor Green

    # Verifica se ficou estático (sem vcruntime)
    $deps = dumpbin /dependents $bin 2>$null | Select-String "vcruntime|msvcp"
    if ($deps) {
        Write-Host "AVISO: DLLs de runtime detectadas:" -ForegroundColor Yellow
        $deps
    } else {
        Write-Host "Estatico confirmado — zero DLLs de runtime." -ForegroundColor Green
    }
}
