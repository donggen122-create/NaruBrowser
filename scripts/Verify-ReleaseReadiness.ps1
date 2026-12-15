[CmdletBinding()]
param(
    [switch]$SkipCargo,
    [switch]$IncludeFullLib
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    $lockedFiles = @(
        'Cargo.toml',
        'Cargo.lock',
        'cef-host/Cargo.toml',
        'cef-host/Cargo.lock',
        'cef-host/extension/manifest.json',
        'server/Cargo.toml',
        'server/Cargo.lock'
    )
    Write-Host '>>> Checking 7 locked files remain unmodified'
    & git diff --exit-code -- $lockedFiles
    if ($LASTEXITCODE -ne 0) {
        throw "Locked manifest/lockfile modified!"
    }

    Write-Host '>>> Running extension TypeScript & DTO contract gate'
    & node scripts/Verify-ExtensionTypes.cjs
    if ($LASTEXITCODE -ne 0) {
        throw "Verify-ExtensionTypes.cjs failed ($LASTEXITCODE)"
    }

    Write-Host '>>> Running Node UI & static hygiene test suite'
    & node --test tests/cef-shell/*.test.cjs
    if ($LASTEXITCODE -ne 0) {
        throw "Node tests failed ($LASTEXITCODE)"
    }

    Write-Host '>>> Running E2E script syntax check'
    & node --check tests/cef-v160-e2e-live.cjs
    if ($LASTEXITCODE -ne 0) {
        throw "E2E syntax check failed ($LASTEXITCODE)"
    }
    if (Test-Path 'tests/cef-ab-e2e-live.cjs') {
        & node --check tests/cef-ab-e2e-live.cjs
        if ($LASTEXITCODE -ne 0) {
            throw "AB E2E syntax check failed ($LASTEXITCODE)"
        }
    }

    Write-Host '>>> Running cross-platform contract gate (SkipCargo)'
    & powershell -NoProfile -ExecutionPolicy Bypass -File scripts/Verify-CrossPlatformContract.ps1 -SkipCargo
    if ($LASTEXITCODE -ne 0) {
        throw "Verify-CrossPlatformContract.ps1 failed ($LASTEXITCODE)"
    }

    if (-not $SkipCargo) {
        if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $repoRoot '.tools\cargo' }
        if (-not $env:CEF_PATH) { $env:CEF_PATH = Join-Path $repoRoot '.tools\cef' }
        if (-not $env:CMAKE) { $env:CMAKE = Join-Path $repoRoot '.tools\cmake-4.5.1-windows-x86_64\bin\cmake.exe' }
        if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = 'C:\ProgramData\NaruBuild-c74faa0572ec\a05d47cc8fd1' }
        if (-not $env:CARGO_BUILD_BUILD_DIR) { $env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR }

        $cargoGates = @(
            @('clippy', '--offline', '--locked', '--lib', '--', '-D', 'warnings'),
            @('clippy', '--offline', '--locked', '--bin', 'naru-cli', '--', '-D', 'warnings'),
            @('clippy', '--manifest-path', 'cef-host/Cargo.toml', '--offline', '--locked', '--lib', '--', '-D', 'warnings'),
            @('clippy', '--manifest-path', 'server/Cargo.toml', '--offline', '--locked', '--', '-D', 'warnings'),
            @('test', '--offline', '--locked', '--lib', 'research_compare::'),
            @('test', '--offline', '--locked', '--lib', 'local_openai::'),
            @('test', '--offline', '--locked', '--lib', 'shell_core::vault', '--', '--test-threads=1'),
            @('test', '--offline', '--locked', '--bin', 'naru-cli', '--', '--test-threads=1'),
            @('test', '--manifest-path', 'cef-host/Cargo.toml', '--offline', '--locked', '--lib'),
            @('test', '--manifest-path', 'server/Cargo.toml', '--offline', '--locked')
        )
        if ($IncludeFullLib) {
            $cargoGates += ,@('test', '--offline', '--locked', '--lib', '--', '--skip', 'official_subscription_smoke', '--test-threads=1')
        }

        foreach ($gate in $cargoGates) {
            Write-Host ">>> cargo $($gate -join ' ')"
            & cargo @gate
            if ($LASTEXITCODE -ne 0) {
                throw "Cargo gate failed ($LASTEXITCODE): cargo $($gate -join ' ')"
            }
        }
    }

    Write-Host 'RELEASE_READINESS_PASS'
} finally {
    Pop-Location
}
