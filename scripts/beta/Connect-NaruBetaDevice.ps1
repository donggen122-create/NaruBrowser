#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('NewSecret', 'StartServer', 'CreateAccount', 'AddDevice')][string]$Action,
    [string]$Endpoint = 'http://127.0.0.1:48730',
    [string]$AccountId,
    [string]$DeviceId,
    [string]$Label,
    [string]$ServerPath = (Join-Path $PSScriptRoot 'server\naru-server.exe'),
    [string]$DataDirectory = (Join-Path $env:LOCALAPPDATA 'NaruBrowser\BetaServer\data')
)

$ErrorActionPreference = 'Stop'

function New-NaruSecret {
    $bytes = New-Object byte[] 32
    $random = [Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $random.GetBytes($bytes)
        return [Convert]::ToBase64String($bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_')
    } finally {
        [Array]::Clear($bytes, 0, $bytes.Length)
        $random.Dispose()
    }
}

function Read-NaruSecret([string]$Prompt) {
    $value = Read-Host -Prompt $Prompt -AsSecureString
    $pointer = [IntPtr]::Zero
    try {
        $pointer = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($value)
        $decoded = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($pointer)
        if ($decoded -cnotmatch '\A[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]\z') {
            throw '32바이트 난수로 만든 Base64URL 비밀을 입력하세요. 이 도구의 NewSecret으로 만들 수 있습니다.'
        }
        return $decoded
    } finally {
        if ($pointer -ne [IntPtr]::Zero) {
            [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($pointer)
        }
        $value.Dispose()
    }
}

function Assert-ClipboardThread {
    if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT -or
        [Threading.Thread]::CurrentThread.GetApartmentState() -ne [Threading.ApartmentState]::STA) {
        throw 'Windows PowerShell을 열어 실행하세요. PowerShell 7을 사용하는 경우 Windows에서 pwsh -STA로 시작하세요.'
    }
    try { Add-Type -AssemblyName System.Windows.Forms } catch {
        throw 'Windows 클립보드를 준비하지 못했습니다. Windows PowerShell에서 다시 실행하세요.'
    }
}

function Send-ToClipboard([string]$Description) {
    # The value lives in the enclosing session and is passed only to the .NET clipboard API.
    while ($true) {
        $choice = Read-Host "$Description 복사하려면 '복사', 그만두려면 '끝'을 입력하세요"
        if ($choice -ceq '끝') { return }
        if ($choice -cne '복사') { continue }
        try {
            [System.Windows.Forms.Clipboard]::SetText($clipboardValue)
        } catch {
            Write-Host '클립보드가 사용 중입니다. 잠시 뒤 다시 복사하세요.'
            continue
        }
        try {
            [void](Read-Host '지정한 입력란에 붙여넣은 뒤 여기로 돌아와 Enter를 누르면 클립보드를 지웁니다')
        } finally {
            try {
                if ([System.Windows.Forms.Clipboard]::GetText() -ceq $clipboardValue) {
                    [System.Windows.Forms.Clipboard]::Clear()
                }
            } catch {
                Write-Host '클립보드를 지우지 못했습니다. 다른 값을 복사해 클립보드의 내용을 바꾸세요.'
            }
        }
        return
    }
}

function Get-NaruEndpoint([string]$Address) {
    $uri = $null
    if ($Address -notmatch '\Ahttps?://[^/\s\\@?#\p{Cc}]+/?\z' -or
        ![Uri]::TryCreate($Address, [UriKind]::Absolute, [ref]$uri) -or
        $uri.AbsolutePath -ne '/') {
        throw '경로가 없는 HTTPS 서버 주소 또는 로컬 HTTP 서버 주소를 입력하세요.'
    }
    if ($uri.Scheme -eq 'http') {
        if ($uri.DnsSafeHost -eq 'localhost') {
            # Keep a plaintext localhost request on loopback even with an overridden resolver.
            $builder = [UriBuilder]::new($uri)
            $builder.Host = '127.0.0.1'
            return $builder.Uri
        }
        $ipAddress = $null
        if (![Net.IPAddress]::TryParse($uri.DnsSafeHost, [ref]$ipAddress) -or
            ![Net.IPAddress]::IsLoopback($ipAddress)) {
            throw 'HTTP는 이 기기의 루프백 서버에서만 사용할 수 있습니다. 다른 기기에서는 HTTPS 주소를 입력하세요.'
        }
    }
    return $uri
}

function Start-NaruBetaServer {
    if (!(Test-Path -LiteralPath $ServerPath -PathType Leaf)) {
        throw '나루 서버 실행 파일을 찾지 못했습니다. 키트의 server 폴더를 확인하거나 -ServerPath에 경로를 지정하세요.'
    }
    $file = Get-Item -LiteralPath $ServerPath
    if ($file.Name -ne 'naru-server.exe') { throw 'naru-server.exe의 경로를 지정하세요.' }
    $dataPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($DataDirectory)
    $info = [Diagnostics.ProcessStartInfo]::new($file.FullName)
    $info.WorkingDirectory = $file.DirectoryName
    $info.UseShellExecute = $false
    $info.EnvironmentVariables['NARU_SERVER_DATA_DIR'] = $dataPath
    $info.EnvironmentVariables['NARU_SERVER_BIND'] = '127.0.0.1:48730'
    $info.EnvironmentVariables.Remove('NARU_SERVER_HOST')
    $info.EnvironmentVariables.Remove('NARU_SERVER_ALLOW_PLAINTEXT_REMOTE')
    $info.EnvironmentVariables.Remove('NARU_SERVER_BOOTSTRAP_SECRET')
    try {
        $hasDatabase = Test-Path -LiteralPath (Join-Path $dataPath 'store.sqlite3') -PathType Leaf
        $hasSnapshot = Test-Path -LiteralPath (Join-Path $dataPath 'state.json') -PathType Leaf
        if (!$hasDatabase -and !$hasSnapshot) {
            $info.EnvironmentVariables['NARU_SERVER_BOOTSTRAP_SECRET'] = Read-NaruSecret '서버의 첫 부트스트랩 비밀'
        }
        $server = [Diagnostics.Process]::Start($info)
    } finally {
        $info.EnvironmentVariables.Remove('NARU_SERVER_BOOTSTRAP_SECRET')
    }
    try {
        $server.WaitForExit()
        if ($server.ExitCode -ne 0) { throw "나루 서버가 종료되었습니다. 종료 코드 $($server.ExitCode)" }
    } finally {
        $server.Dispose()
    }
}

function Invoke-NaruRegistration([Net.Http.HttpMethod]$Method, [string]$Path, [string]$ExpectedId, [string]$Step) {
    # Send only to the validated origin. Credentials and JSON stay in the enclosing session.
    $target = [Uri]::new($origin, $Path)
    while ($true) {
        $request = [Net.Http.HttpRequestMessage]::new($Method, $target)
        $response = $null
        try {
            $request.Headers.Authorization = [Net.Http.Headers.AuthenticationHeaderValue]::new('Bearer', $credential)
            $request.Content = [Net.Http.StringContent]::new($jsonBody, [Text.Encoding]::UTF8, 'application/json')
            try {
                $response = $client.SendAsync($request).GetAwaiter().GetResult()
            } catch {
                Write-Host "$Step 요청의 응답을 받지 못했습니다. 서버에는 요청이 적용되었을 수 있습니다."
                if ((Read-Host "같은 정보로 다시 요청하려면 '재시도'를 입력하세요") -ceq '재시도') { continue }
                throw "$Step 요청의 결과를 확인하지 못했습니다."
            }
            $status = [int]$response.StatusCode
            if ($status -notin 200, 201) {
                $explanation = switch ($status) {
                    { $_ -in 401, 403 } { '서버 주소와 비밀을 확인하세요.' }
                    409 { '같은 ID의 등록 정보가 다릅니다. 계정 비밀을 확인하거나 새 기기 ID를 사용하세요.' }
                    default { '서버 상태와 등록 정보를 확인하세요.' }
                }
                throw "$Step 요청을 처리하지 못했습니다. HTTP $status. $explanation"
            }
            $result = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
            $expected = '\A\s*\{\s*"id"\s*:\s*"' + [Regex]::Escape($ExpectedId) + '"\s*\}\s*\z'
            if ($result -cnotmatch $expected) { throw "$Step 요청의 응답에서 등록된 ID를 확인하지 못했습니다." }
            return
        } finally {
            if ($null -ne $response) { $response.Dispose() }
            $request.Dispose()
        }
    }
}

if ($Action -eq 'NewSecret') {
    Assert-ClipboardThread
    $clipboardValue = New-NaruSecret
    try { Send-ToClipboard '새 비밀을 안전한 비밀 저장소에' } finally { $clipboardValue = $null }
    return
}
if ($Action -eq 'StartServer') {
    Start-NaruBetaServer
    return
}

$origin = Get-NaruEndpoint $Endpoint
foreach ($id in $AccountId, $DeviceId) {
    if ($id -cnotmatch '\A[A-Za-z0-9_-]{1,64}\z') {
        throw '계정 ID와 기기 ID는 영문, 숫자, 밑줄, 붙임표를 사용해 1~64자로 입력하세요.'
    }
}
if (!$Label) { $Label = $DeviceId }
if ([string]::IsNullOrWhiteSpace($Label) -or [Text.Encoding]::UTF8.GetByteCount($Label) -gt 80 -or
    $Label -match '\p{Cc}') {
    throw '기기 이름은 제어 문자 없이 UTF-8 80바이트 이내로 입력하세요.'
}
Assert-ClipboardThread
$kind = if ($Action -eq 'CreateAccount') { '계정과 첫 기기' } else { '새 기기' }
Write-Host "$($origin.GetLeftPart([UriPartial]::Authority)) 서버에 $kind 등록을 요청합니다. 계정 ID $AccountId, 기기 ID $DeviceId"
if ((Read-Host "이 서버에 요청하려면 '등록'을 입력하세요") -cne '등록') { return }

Add-Type -AssemblyName System.Net.Http
$handler = [Net.Http.HttpClientHandler]::new()
$handler.AllowAutoRedirect = $false
$handler.UseProxy = $false
$handler.UseCookies = $false
$client = [Net.Http.HttpClient]::new($handler)
$client.Timeout = [TimeSpan]::FromSeconds(10)
$client.MaxResponseContentBufferSize = 65536
try {
    if ($Action -eq 'CreateAccount') {
        $credential = Read-NaruSecret '부트스트랩 비밀'
        $adminSecret = Read-NaruSecret '새로 만들 계정의 관리자 비밀'
        $jsonBody = '{"account_id":"' + $AccountId + '","admin_secret":"' + $adminSecret + '"}'
        Invoke-NaruRegistration ([Net.Http.HttpMethod]::Post) '/v1/accounts' $AccountId '계정 등록'
        Write-Host '계정 등록을 확인했습니다.'
    } else {
        $adminSecret = Read-NaruSecret '기존 계정의 관리자 비밀'
    }

    $credential = $adminSecret
    $adminSecret = $null
    $deviceSecret = New-NaruSecret
    # The label was checked for control characters. Only two JSON escapes remain.
    $escapedLabel = $Label.Replace('\', '\\').Replace('"', '\"')
    $jsonBody = '{"label":"' + $escapedLabel + '","device_secret":"' + $deviceSecret + '"}'
    Invoke-NaruRegistration ([Net.Http.HttpMethod]::Put) "/v1/accounts/$AccountId/devices/$DeviceId" $DeviceId '기기 등록'
    $credential = $null
    $jsonBody = $null

    Write-Host '기기를 등록했습니다. 나루의 기기 토큰 입력란에 붙여넣을 수 있습니다.'
    $clipboardValue = $DeviceId + '.' + $deviceSecret
    Send-ToClipboard '이 기기의 토큰을'
} finally {
    $credential = $null
    $adminSecret = $null
    $deviceSecret = $null
    $jsonBody = $null
    $clipboardValue = $null
    $client.Dispose()
}
