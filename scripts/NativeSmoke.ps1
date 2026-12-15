[CmdletBinding()]
param(
    [string]$AppPath = '',
    [ValidateRange(5000,120000)][int]$TimeoutMs = 30000
)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
if (-not $AppPath) { $AppPath = Join-Path $project 'target/debug/naru-browser.exe' }
$node = Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $node) { throw 'Node.js 22 이상이 필요합니다. 자동 설치하지 않습니다.' }
if (-not (Test-Path -LiteralPath $AppPath -PathType Leaf)) { throw "디버그 실행 파일이 없습니다: $AppPath. 먼저 디버그 빌드를 완료하세요." }
Write-Host '디버그 앱을 새 QA 프로필로 실행하고 loopback HTTP/CDP로 실제 UI를 검사합니다. 기존 프로필은 사용하지 않습니다.'
& $node.Source (Join-Path $project 'tests/native-smoke.cjs') --app ([IO.Path]::GetFullPath($AppPath)) --timeout-ms $TimeoutMs
if ($LASTEXITCODE -ne 0) { throw "Native smoke 실패 (exit $LASTEXITCODE). artifacts/native-smoke-*/report.json을 확인하세요." }
