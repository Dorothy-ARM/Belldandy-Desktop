[CmdletBinding()]
param(
    [switch]$SkipFrontend
)

$ErrorActionPreference = 'Stop'
$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$devEnv = Join-Path $PSScriptRoot 'dev-env.ps1'

Push-Location $repoRoot
try {
    if (-not $SkipFrontend) {
        & powershell -ExecutionPolicy Bypass -File $devEnv npx --yes pnpm@11.5.0 build
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }

    & powershell -ExecutionPolicy Bypass -File $devEnv cargo build --manifest-path src-tauri/Cargo.toml --release --features tauri/custom-protocol
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $exe = Join-Path $repoRoot 'src-tauri\target\release\Belldandy.exe'
    if (-not (Test-Path -LiteralPath $exe)) {
        throw "Release binary not found at $exe"
    }

    $distIndex = Join-Path $repoRoot 'dist\index.html'
    if (-not (Test-Path -LiteralPath $distIndex)) {
        throw "Frontend dist bundle not found at $distIndex"
    }

    Write-Host "Built Belldandy release binary (custom-protocol): $exe"
} finally {
    Pop-Location
}
