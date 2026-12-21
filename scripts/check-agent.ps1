<#
.SYNOPSIS
    Build the branch's viewer and run the agent tests in the offline plaza.
    -InstallRust installs rustup via WinGet on Windows if it is missing.
    -Screenshot keeps the PNG from the creator test at a new path.
#>
param(
    [switch]$InstallRust,
    [string]$Screenshot
)
. "$PSScriptRoot\common.ps1"

$repo = Split-Path -Parent $PSScriptRoot
$windowsHost = $env:OS -eq 'Windows_NT'
$python = if ($windowsHost) { 'python' } else { 'python3' }
$save = @()
if ($Screenshot) {
    $destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Screenshot)
    if ([IO.Path]::GetExtension($destination) -ne '.png' -or (Test-Path -LiteralPath $destination) -or
        -not (Test-Path -LiteralPath (Split-Path -Parent $destination) -PathType Container)) {
        throw 'Choose a new .png file in an existing directory.'
    }
    $save = @('--save-png', $destination)
}

Push-Location -LiteralPath $repo -ErrorAction Stop
$oldPath = $env:PATH
try {
    $test = Join-Path $PSScriptRoot 'test_aurora_cli.py'
    Invoke-Checked 'Controller tests' { & $python -X dev -W error $test -v }

    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
    $cargoBin = Join-Path $cargoHome 'bin'
    $env:PATH += [IO.Path]::PathSeparator + $cargoBin
    if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
        if (-not ($windowsHost -and $InstallRust)) {
            throw 'Install rustup or run with -InstallRust on Windows.'
        }
        Invoke-Checked 'Install rustup' { winget.exe install --id Rustlang.Rustup --exact --source winget }
    }
    Install-RustVersion $repo
    Invoke-Checked 'Pinned Rust toolchain' { rustc --version }
    $metadata = cargo metadata --format-version 1 --no-deps --locked
    if ($LASTEXITCODE -ne 0) { throw 'Cannot locate the Cargo build directory.' }
    $target = ($metadata | ConvertFrom-Json -ErrorAction Stop).target_directory
    $exe = if ($windowsHost) { 'aurora-viewer.exe' } else { 'aurora-viewer' }
    $viewer = Join-Path (Join-Path $target 'debug') $exe
    $slot = Enter-BuildSlot
    try {
        Invoke-Checked 'Viewer build' { cargo build --locked -p aurora-viewer }
        Invoke-Checked 'Native agent tests' {
            cargo test --locked -p aurora-viewer --bin aurora-viewer -- app::agent_cli:: imports::agent::
        }
    } finally {
        Exit-BuildSlot $slot
    }
    if (-not (Test-Path -LiteralPath $viewer -PathType Leaf)) { throw "Missing viewer $viewer" }
    $options = @('--viewer', $viewer, '--timeout', '240', '--width', '800', '--height', '600')
    Invoke-Checked 'Offline camera and PNG readback' { & $python $test --smoke @options }
    Invoke-Checked 'Offline creator deployment' { & $python $test --smoke-creator @options @save }
    Write-Host 'All offline agent checks passed.'
} catch {
    [Console]::Error.WriteLine("Agent checks stopped. " + $_.Exception.Message)
    exit 1
} finally {
    $env:PATH = $oldPath
    Pop-Location
}
