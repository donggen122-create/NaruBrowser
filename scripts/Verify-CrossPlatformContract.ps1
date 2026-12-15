[CmdletBinding()]
param(
    [switch]$SkipCargo
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {

    $required = @(
        'src/platform/mod.rs',
        'src/platform/windows.rs',
        'src/platform/linux.rs',
        'src/platform/macos.rs',
        '.github/workflows/cross-platform-ci.yml'
    )
    foreach ($rel in $required) {
        if (!(Test-Path $rel)) {
            throw "Missing cross-platform deliverable: $rel"
        }
    }

    $platformSources = Get-ChildItem -Path 'src/platform' -Filter '*.rs' -File
    foreach ($file in $platformSources) {
        $text = Get-Content -Raw -Encoding UTF8 $file.FullName
        if ($text -match '\bsandbox_init_with_parameters\s*\(') {
            throw "Prohibited deprecated macOS sandbox_init_with_parameters call in $($file.Name)"
        }
        if ($text -match '\bRENAME_EXCHANGE\b') {
            throw "Prohibited RENAME_EXCHANGE usage in $($file.Name)"
        }
        if ($text -match '\bO_SYMLINK\b') {
            throw "Prohibited O_SYMLINK flag in $($file.Name)"
        }
    }

    if (-not $SkipCargo) {
        $env:CARGO_HOME = "$repoRoot\.tools\cargo"
        $env:CEF_PATH = "$repoRoot\.tools\cef"
        $env:CMAKE = "$repoRoot\.tools\cmake-4.5.1-windows-x86_64\bin\cmake.exe"
        $env:PATH = "$repoRoot\.tools\ninja;$env:CEF_PATH;$env:USERPROFILE\.cargo\bin;$env:PATH"
        if (-not $env:CARGO_TARGET_DIR) {
            $env:CARGO_TARGET_DIR = 'C:\ProgramData\NaruBuild-c74faa0572ec\a05d47cc8fd1'
        }
        if (-not $env:CARGO_BUILD_BUILD_DIR) {
            $env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
        }

        cargo clippy --offline --locked --lib -- -D warnings; if ($LASTEXITCODE -ne 0) { throw 'root lib clippy failed' }
        cargo clippy --offline --locked --bin naru-cli -- -D warnings; if ($LASTEXITCODE -ne 0) { throw 'naru-cli clippy failed' }
        cargo clippy --manifest-path cef-host/Cargo.toml --offline --locked --lib -- -D warnings; if ($LASTEXITCODE -ne 0) { throw 'cef-host clippy failed' }
        cargo clippy --manifest-path server/Cargo.toml --offline --locked -- -D warnings; if ($LASTEXITCODE -ne 0) { throw 'server clippy failed' }
        $platOut = cargo test --offline --locked --lib platform:: -- --test-threads=4 | Out-String
        Write-Host $platOut
        if ($LASTEXITCODE -ne 0 -or $platOut -match '0 passed;') { throw 'platform tests failed or matched 0 tests' }
        Write-Output 'CROSS_PLATFORM_CONTRACT=FULL_PASS'
    } else {
        Write-Output 'CROSS_PLATFORM_CONTRACT=STATIC_ONLY_PASS'
    }
} finally {
    Pop-Location
}
