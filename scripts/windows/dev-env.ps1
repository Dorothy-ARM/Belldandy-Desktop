[CmdletBinding(PositionalBinding = $false)]
param(
    [string]$W64DevkitBin = $(if ($env:BELLDANDY_W64DEVKIT_BIN) { $env:BELLDANDY_W64DEVKIT_BIN } else { 'E:\Android\w64devkit\bin' }),
    [string]$CargoBin = $(if ($env:BELLDANDY_CARGO_BIN) { $env:BELLDANDY_CARGO_BIN } else { 'E:\Android\rust-home\.cargo\bin' }),
    [string]$NodeBin = $(if ($env:BELLDANDY_NODE_BIN) { $env:BELLDANDY_NODE_BIN } else { 'E:\Android\node' }),
    [switch]$PrintOnly,
    [Parameter(Position = 0, ValueFromRemainingArguments = $true)]
    [string[]]$Command
)

$ErrorActionPreference = 'Stop'

$prepend = @()
foreach ($dir in @($W64DevkitBin, $CargoBin, $NodeBin)) {
    if ($dir -and (Test-Path $dir)) {
        $prepend += $dir
    }
}

$existing = ($env:PATH -split ';') | Where-Object { $_ -and ($prepend -notcontains $_) }
$env:PATH = (($prepend + $existing) -join ';')

$env:CC = 'gcc'
$env:CXX = 'g++'
$env:AR = 'ar'
$env:RC = 'windres'
$env:CMAKE_GENERATOR = 'Unix Makefiles'
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = 'gcc'
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_AR = 'ar'
if (-not $env:HTTP_PROXY) { $env:HTTP_PROXY = 'http://127.0.0.1:7897' }
if (-not $env:HTTPS_PROXY) { $env:HTTPS_PROXY = 'http://127.0.0.1:7897' }

if ($Command -and $Command.Count -gt 0 -and $Command[0] -eq 'cargo' -and (& gcc '-print-file-name=libgcc_eh.a') -eq 'libgcc_eh.a') {
    $sysroot = & rustc --print sysroot
    $unwinder = Join-Path $sysroot 'lib\rustlib\x86_64-pc-windows-gnu\lib\self-contained\libgcc_eh.a'
    if (Test-Path -LiteralPath $unwinder) {
        $lib = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\src-tauri\target\gnu-lib'))
        [void][IO.Directory]::CreateDirectory($lib)
        Copy-Item -LiteralPath $unwinder -Destination $lib -Force
        $extra = "-Lnative=$lib"
        if ($env:CARGO_ENCODED_RUSTFLAGS) {
            $env:CARGO_ENCODED_RUSTFLAGS += [char]31 + $extra
        } elseif ($env:RUSTFLAGS -notlike "*$extra*") {
            $env:RUSTFLAGS = "$env:RUSTFLAGS $extra".Trim()
        }
    }
}

if ($PrintOnly -or -not $Command -or $Command.Count -eq 0) {
    exit 0
}

$exe = $Command[0]
$argsList = @()
if ($Command.Count -gt 1) {
    $argsList = $Command[1..($Command.Count - 1)]
}

& $exe @argsList
exit $LASTEXITCODE
