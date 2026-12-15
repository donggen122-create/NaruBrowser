# 나루 서버

동기화 저장소와 기기별 명령 전달을 제공하는 독립 Rust 실행 파일이다. 첫 버전은 HTTP/1.1 JSON API, 자체 계정과 기기 인증, 로컬 상태 저장을 제공한다. 명령의 payload와 result는 JSON으로 저장·전달한다. 기기 클라이언트가 작업의 권한, 실제 실행, 취소 및 결과를 처리한다.

## 실행

프로젝트 루트에서 `cargo run --manifest-path server/Cargo.toml`로 실행한다. Windows 개발 환경에서는 작업 경로를 다음과 같이 설정할 수 있다.

```powershell
Set-Location '<NaruBrowser-repo-root>'
$env:CARGO_HOME = Join-Path (Get-Location) '.tools/cargo'
$env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA 'NaruBrowser\Build\server-target'
$env:TEMP = Join-Path (Get-Location) '.tools/temp'
$env:TMP = $env:TEMP

function New-NaruSecret {
    $bytes = New-Object byte[] 32
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try { $rng.GetBytes($bytes) } finally { $rng.Dispose() }
    [Convert]::ToBase64String($bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_')
}

$env:NARU_SERVER_BOOTSTRAP_SECRET = New-NaruSecret
cargo run --manifest-path server/Cargo.toml
```

- 최초 시작에 Base64URL(패딩 없음)로 인코딩한 난수 32바이트를 `NARU_SERVER_BOOTSTRAP_SECRET`으로 제공한다. 서버에는 해시가 저장된다. 운영자는 추가 계정 등록에 사용할 원문을 비밀 저장소에 보관한다. 이후 실행에서 환경 변수를 생략해도 되며, 값을 제공하면 기존 저장소의 해시와 일치해야 한다.
- 기본 주소는 `127.0.0.1:48730`이다. `NARU_SERVER_BIND`로 IP와 포트를, `NARU_SERVER_DATA_DIR`로 데이터 폴더를 지정한다. Windows 기본 데이터 경로는 설치형과 같은 `%LOCALAPPDATA%\NaruBrowser\BetaServer\data`다. 새 기본 경로가 비어 있고 예전 작업 폴더의 `server/data`·`data` 또는 빌드 당시의 `server/data`에 기존 상태가 있으면 시작을 중지하고 해당 경로를 표시한다. 기존 데이터를 NTFS에 복사·검증한 뒤 `NARU_SERVER_DATA_DIR`로 지정한다. Unix의 기본 경로는 빌드 당시의 `server/data`다.
- 기본 Host 허용 값은 리스너의 IP와 포트 또는 `localhost`와 포트다. `NARU_SERVER_HOST`를 지정하면 해당 Host 값 하나만 허용한다.
- 원격 클라이언트는 TLS 종료 프록시를 통해 연결한다. 기본 loopback 리스너를 유지하고 프록시의 upstream `Host`를 서버 허용 값으로 설정한다. `Origin`, `Sec-Fetch-Site`, CORS 사전 요청 헤더는 전달하고 인증 헤더 및 요청 본문은 프록시 로그에 기록하지 않는다. 서버는 수신자 뷰어의 정확한 경로(아래 "수신자 웹 뷰어")를 제외한 브라우저 요청과 `OPTIONS`를 거부한다.
- loopback 외 IP에 직접 바인딩하려면 `NARU_SERVER_ALLOW_PLAINTEXT_REMOTE=1`과 `NARU_SERVER_HOST`를 함께 지정해야 한다. 이 경로의 HTTP는 평문이다.
- `cargo test --manifest-path server/Cargo.toml`은 실제 요청 라우팅과 상태 파일을 대상으로 충돌, 격리, lease, 폐기, 재시작, 쓰기 실패 및 손상 파일 보존을 시험한다. 시험 파일은 임시 디렉터리 아래 고유 폴더에 생성된다. `NARU_SERVER_TEST_ROOT`로 시험 루트를 지정할 수 있다. Windows에서는 NTFS 폴더를 사용한다. `cargo build --manifest-path server/Cargo.toml` 후 `node server/tests/http-smoke.cjs --run`은 연결 32개 포화와 강제 재시작을 포함한 HTTP 시험을 실행한다. `server/tests/windows-storage.ps1`은 폴더, 기존 파일, WAL·SHM의 실제 권한을 검사한다. 두 시험은 서버 빌드와 같은 `CARGO_TARGET_DIR`를 사용한다.

## 인증과 요청 형식

각 계정 관리자 비밀과 각 기기 비밀은 클라이언트가 32바이트 난수로 생성한다. 초기 등록을 재시도할 수 있도록 생성한 비밀을 요청 전에 안전하게 저장한다. 다른 계정 또는 기기에 같은 비밀을 사용할 수 없다. 기기 Bearer 값은 `<device_id>.<device_secret>`이고 부트스트랩과 관리자 Bearer 값은 접두사 없는 각 비밀이다. 모든 비밀은 해시만 영속 저장하며 등록 응답에도 원문이 포함되지 않는다.

모든 보호된 요청에 `Authorization: Bearer <token>`을 보낸다. 본문이 있는 요청은 `Content-Type: application/json`을 보낸다. ID는 ASCII 영문, 숫자, 하이픈, 밑줄로 구성하며 최대 64자다. 오류 응답은 `{"error":"..." }` 형식이며 충돌과 커서 오류에 추가 필드가 들어갈 수 있다. 서비스 확인은 `GET /healthz`이며 응답의 `api_version`은 1이다.

아래의 상대 경로 기준은 `/v1/accounts/{account_id}`다. 계정 생성 경로만 절대 경로로 표기했다.

| 메서드 및 경로 | 자격 | 본문과 결과 |
| --- | --- | --- |
| `POST /v1/accounts` | 부트스트랩 | `{account_id, admin_secret}`. `201 {"id":...}`, 동일 요청 재시도는 `200`. |
| `GET /recovery-key` | 관리자 | 복구 키 상태 `{id, enabled, version}`. 기존 계정의 초기 상태는 `enabled: false, version: 0`. |
| `PUT /recovery-key` | 관리자 | `{expected_version, recovery_secret}`. `200`과 갱신된 복구 키 상태. |
| `POST /recover` | 현재 계정의 복구 키 | `{admin_secret}`. `200`과 사용 후 복구 키 상태. |
| `GET /devices` | 관리자 | `{devices:[{id,label,revoked}]}`. |
| `PUT /devices/{id}` | 관리자 | `{label, device_secret}`. `201 {"id":...}`, 동일 요청 재시도는 `200`. |
| `DELETE /devices/{id}` | 관리자 | `200 {id, revoked:true}`. 해당 토큰은 즉시 거부되고 미완료 명령은 취소된다. 폐기된 ID는 다시 등록할 수 없다. |
| `GET /objects/{id}` | 기기 | 최신 객체 또는 삭제 표식. 처음 보는 ID는 `404`. |
| `PUT /objects/{id}` | 기기 | `{expected_version, value}`. `200`과 새 객체. |
| `DELETE /objects/{id}` | 기기 | `{expected_version}`. `200`과 삭제 표식. |
| `GET /bookmark-copies`, `GET /bookmark-copies/after/{id}` | 기기 | 이름 있는 북마크·폴더 사본 목록 한 쪽. 아래 설명 참고. |
| `GET /tab-group-copies`, `GET /tab-group-copies/after/{id}` | 기기 | 저장한 탭 그룹 목록 한 쪽. 아래 설명 참고. |
| `GET /newtab-shortcuts`, `PUT /newtab-shortcuts`, `DELETE /newtab-shortcuts` | 기기 | 사용자가 명시적으로 전송한 새 탭 바로가기 사본 한 개. 아래 설명 참고. |
| `GET /memory-copies`, `GET /memory-copies/after/{id}` | 기기 | 보관된 메모리 사본과 삭제 표식 목록 한 쪽. |
| `GET /memory-copies/{id}`, `PUT /memory-copies/{id}`, `DELETE /memory-copies/{id}` | 기기 | 메모리 사본 하나를 조회, 저장, 삭제한다. |
| `GET /changes?after=0&limit=64` | 기기 | `{next_cursor,has_more,objects:[...]}`. `limit`은 1~128. |
| `PUT /commands/{id}` | 관리자 | `{target, payload}`. `201`과 명령. 같은 ID·대상·payload로 재시도하면 `200`과 기존 명령. |
| `POST /commands/claim` | 기기 | `{claim_id}`. `200`과 이 기기에 대기 중인 가장 오래된 명령, 없으면 `204`. |
| `GET /commands/{id}` | 관리자 또는 대상 기기 | `200`과 현재 상태. 다른 기기의 요청은 `404`. |
| `POST /commands/{id}/result` | 대상 기기 | `{claim_id, result}`. 유효한 lease에 한해 `200`. 같은 결과로 재시도 가능. |
| `POST /commands/{id}/cancel` | 관리자 | `200`과 취소 상태. 완료된 명령이면 `409`. |

### 계정 관리자 복구

관리자는 새 복구 키를 Base64URL(패딩 없음)로 인코딩한 난수 32바이트로 생성하고, `GET /recovery-key`에서 읽은 버전을 `PUT`의 `expected_version`에 넣어 등록한다. 같은 활성 키와 같은 요청 버전으로 다시 보내면 이전 성공과 같은 상태가 반환된다. 그 외 이전 버전 요청은 `409`와 `current_version`을 반환한다.

계정 복구 시 계정 ID와 해당 계정의 복구 키를 사용한다. 복구 키를 Bearer에 넣고, 생성한 새 관리자 비밀을 `POST /recover`의 JSON 본문에 넣는다. 성공하면 관리자 비밀이 교체되고 복구 키가 소비되며 버전은 1 증가한다. 기존 기기 등록과 저장 데이터는 보존된다. 응답을 받지 못했다면 같은 복구 키와 같은 새 관리자 비밀로 요청을 재시도할 수 있다. 새 복구 키를 등록하면 이전 요청의 재시도도 종료된다. 서버에는 비밀의 해시만 저장된다.

### 북마크 사본 목록

기기가 객체 ID를 몰라도 서버에 올라간 북마크(`naru_bookmark_v1`)와 북마크 폴더(`naru_bookmark_folder_v1`) 사본을 찾을 수 있다. 기기 토큰만 허용하며(관리자는 `403`) 본문과 쿼리는 받지 않는다. 응답은 `{copies:[{id,version,kind,title}], next_after?}`다.

- `kind`는 `bookmark` 또는 `folder`, `title`은 최대 512자. 북마크 주소, 폴더 구조, 토큰은 포함하지 않는다. 값은 기존 `GET /objects/{id}`로만 읽는다.
- 객체 ID 오름차순 키셋 페이지이며 한 쪽은 최대 50개다. 첫 쪽은 `/bookmark-copies`, 다음 쪽은 `/bookmark-copies/after/{마지막 id}`다. `next_after`는 뒤에 사본이 하나 이상 더 있을 때만 있고 값은 이 쪽의 마지막 `id`다.
- 삭제 표식, 다른 종류의 객체, 알 수 없는 형식의 값은 제외한다.
- 사본 삭제는 기존 `DELETE /objects/{id}`를 그대로 쓴다. `expected_version`이 현재 버전과 다르면 `409 {current_version}`이고, 같으면 삭제 표식(버전 +1)이 된다. 기기의 로컬 북마크는 서버가 알지 못하므로 바뀌지 않는다.

### 저장한 탭 그룹 목록

기기가 전송 ID를 잊었을 때 같은 계정에 올라온 저장 탭 그룹(`naru-tabgroup-` 객체, `naru_saved_tab_group_v1`)을 찾을 수 있다. 기기 토큰만 허용하며(관리자는 `403`) 본문과 쿼리는 받지 않는다. 응답은 `{copies:[{id,title,color,tab_count,version}], next_after?}`다.

- `id`는 객체 ID에서 `naru-tabgroup-`를 뺀 전송 ID(영문 소문자·숫자·붙임표 3~40자), `title`은 그룹 이름(최대 80자), `color`는 그룹 색, `tab_count`는 탭 수(1~100)다. 웹 주소, 그룹 제목, 토큰은 포함하지 않는다. 내용은 기존 `GET /objects/naru-tabgroup-{id}`로만 읽는다.
- 전송 ID 오름차순 키셋 페이지이며 한 쪽은 최대 50개다. 첫 쪽은 `/tab-group-copies`, 다음 쪽은 `/tab-group-copies/after/{마지막 id}`다. `next_after`는 뒤에 목록에 오를 그룹이 하나 이상 더 있을 때만 있다.
- 이 계정의 삭제 표식, 다른 종류의 객체, 형식·크기·주소가 올바르지 않은 그룹은 제외한다. 이 경로가 없는 이전 서버는 `404`이며, 그 경우에도 전송 ID를 직접 입력하는 방식은 그대로 쓸 수 있다.

### 새 탭 바로가기 사본

같은 계정에 등록된 활성 기기만 `/newtab-shortcuts`에서 사본을 읽고, 올리고, 삭제할 수 있다. 응답은 `{id, version, deleted, value}`이며 ID는 `naru-newtab-shortcuts-v1`이다. 최초 조회는 `version: 0, deleted: false, value: null`을 반환한다.

- `PUT` 본문은 `{expected_version, value: {kind: "naru_newtab_shortcuts_v1", links: [{title, url}]}}`이다. 바로가기 1~12개를 요청 순서대로 저장한다. 앞뒤 공백이 없는 제목은 UTF-16 코드 단위로 1~80자다. 주소는 원문과 정규화된 주소 모두 UTF-16 코드 단위로 최대 2048자다. 사용자 이름이나 비밀번호가 없는 서로 다른 HTTP 또는 HTTPS 주소를 받는다.
- `DELETE` 본문은 `{expected_version}`이며 버전은 양수여야 한다. 현재 버전과 같으면 새 버전의 삭제 표식(`deleted: true, value: null`)을 반환한다. 삭제 표식에서 그 버전으로 다시 삭제하면 같은 표식을 반환한다. 그 버전으로 `PUT`하면 사본을 다시 만들 수 있다.
- 현재 버전과 다른 `expected_version`으로 쓰면 `409`와 `current_version`이 반환된다. 사본은 전용 경로에서만 조회할 수 있다.

### 메모리 사본

같은 계정에 등록된 활성 기기만 조회하고 변경할 수 있다. ID는 `m_` 뒤에 소문자 16진수 32자리로 구성된다. 개별 응답은 `{id,version,deleted,text}`다. 처음 조회하는 ID의 상태는 `version: 0, deleted: false, text: null`이다.

- 목록 응답은 `{items,next_after}`다. ID 오름차순으로 최대 50개씩 반환하며 삭제 표식도 포함한다. 다음 쪽이 있으면 `next_after`의 ID를 `/memory-copies/after/{id}`에 넣는다. 마지막 쪽의 `next_after`는 `null`이다.
- `PUT` 본문은 `{expected_version,text}`다. 앞뒤 공백을 제거하고, 비어 있거나 유니코드 문자 500자를 넘기는 텍스트를 거부한다. 제어 문자는 줄바꿈과 탭만 허용한다. 저장하면 버전이 1 증가하며, 삭제 표식의 버전을 사용하면 같은 ID를 복구할 수 있다.
- `DELETE` 본문은 `{expected_version}`이며 양수 버전만 받는다. 현재 사본의 버전이 일치하면 버전을 1 올리고 `deleted: true, text: null`을 반환한다. 현재 삭제 표식의 버전으로 다시 요청하면 같은 삭제 표식을 반환한다.
- 다른 버전으로 변경하면 `409`와 `current_version`을 반환한다. 계정별로 삭제 표식까지 합쳐 ID를 2,048개까지 유지하며 새 ID가 한도를 넘으면 `507 memory_copy_capacity`를 반환한다. 메모리 사본은 이 전용 경로에서 조회하며 상태 파일에는 평문으로 저장된다.

## 대화 공유 스냅샷

소유자가 나루 대화의 제목과 명시적으로 넘긴 평문 user/assistant 메시지를 읽기 전용 스냅샷으로 공유하고 이후 폐기한다. 첨부, 도구 기록, system 메시지, HTML 형식은 받지 않으며(알 수 없는 필드와 다른 `role`은 `400`) 본문은 항상 JSON 문자열로만 반환한다. 받는 사람은 나루 계정 없이 읽기 전용 웹 뷰어(`GET /share`)로 연다. 자동 게시는 없다.

| 메서드 및 경로 | 자격 | 본문과 결과 |
| --- | --- | --- |
| `POST /shares` | 관리자 또는 기기 | `{share_secret, id, ttl_seconds, title, messages:[{role:"user"\|"assistant", text}]}`. `201`과 메타데이터, 동일 요청 재시도는 `200`과 기존 메타데이터. |
| `GET /shares` | 관리자 또는 기기 | `{shares:[메타데이터]}`. 관리자는 계정 전체, 기기는 자신이 만든 것만. |
| `DELETE /shares/{id}` | 관리자 또는 소유 기기 | `200`과 메타데이터(`status:"revoked"`). 이미 폐기됐으면 변경 없이 `200`. 다른 기기 소유나 없는 ID는 `404`. |
| `GET /v1/public/shares/{account}/{id}/{generation}` | 링크 비밀 | `Authorization: Bearer <share_secret>`. `200 {id,generation,title,created_at,expires_at,messages}`. generation은 필수이며 없는 형식은 `404`다. 계정 Bearer 인증을 거치지 않는 유일한 API 경로다. |

- `share_secret`은 신뢰하는 클라이언트가 만든 난수 32바이트의 소문자 hex 64자다. 서버는 도메인 분리 SHA-256 해시만 저장하고 상수 시간으로 비교하며 원문은 응답·로그·상태 파일에 남지 않는다. 뷰어는 비밀을 URL fragment에 두고, 사용자가 링크를 명시적으로 열 때만 `Authorization`으로 보낸다.
- 공유 링크 형식은 `https://<공개 호스트>/share#<account>/<id>/<generation>/<64자 hex 읽기 비밀>`이다. `generation`은 `POST /shares` 응답의 값이고 fragment는 서버로 전송되지 않는다.
- `generation`은 새 공유마다 계정 단위로 엄격히 증가하며 상태 파일에 저장된다(이전 파일은 serde 기본값 0에서 시작하고 저장된 기록의 최댓값보다 낮아지지 않는다). 기록이 보관 기간 후 제거되어 같은 ID와 비밀로 다시 만들어도 새 generation을 받으므로 지연된 클라이언트가 옛 링크를 재생해도 `404`다. 보관 중인 기록에 대한 동일 재시도는 기존 generation을 유지한다.
- 메타데이터는 `{id,generation,title,owner_device,message_count,created_at,expires_at,status,revoked_at?}`이며 `status`는 `active|expired|revoked`다. 비밀과 메시지는 포함하지 않는다.
- 한도: `ttl_seconds` 60~2,592,000(30일), 제목 120바이트(공백 전용·제어 문자 불가), 메시지 1~100개, 메시지당 8 KiB, 합계 32 KiB(`\n`, `\r`, `\t` 외 제어 문자 불가, 초과는 `413 share_too_large`). 계정당 활성 공유 32개(`507 share_capacity`), 기록 256개.
- 만료는 `created_at + ttl_seconds` 시각 정각부터이며 그 초에 이미 거부한다. 폐기·만료된 공유는 활성 한도에서 빠지고, 다음 생성 때 메시지 원문이 비워지며 7일이 지나면 기록이 제거된다. 기록 제거 전의 동일 재시도만 멱등이고, 폐기되거나 만료된 링크는 되살아나지 않는다.
- 같은 ID라도 소유자, 비밀, 제목·메시지·TTL 중 하나가 다르면 `409 share_exists`다. 기기를 폐기해도 그 기기의 공유는 남으므로 관리자가 직접 폐기한다.
- 읽기에서 형식 오류, 계정 없음, ID 없음, 틀린 토큰, 만료, 폐기는 모두 동일한 `404 not_found`다. 기존 상태 파일은 `shares`가 없어도 그대로 읽히고, 공유가 없으면 저장 형식도 바뀌지 않는다.

### 수신자 웹 뷰어

- `GET /share`(HTML), `/share/reader.css`, `/share/reader.js`는 고정 정적 파일이며 외부 자원, 인라인 스크립트·스타일, 편집 요소가 없다. 뷰어는 fragment를 파싱해 `fetch`(`credentials: "omit"`, `redirect: "error"`, `referrerPolicy: "no-referrer"`, `cache: "no-store"`, same-origin)로 위 공개 읽기만 호출한다. 제목과 user/assistant 평문만 `textContent`로 표시하고 토큰 출력, 클립보드, `localStorage`는 쓰지 않는다. 만료·폐기·형식 오류는 한국어 안내를 표시한다. 서버는 fragment를 받지 않으므로 저장·기록할 수 없다.
- 모든 응답은 `Cache-Control: private, no-store`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `X-Robots-Tag: noindex, nofollow`를 보낸다. HTML에는 `default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'` 등의 CSP와 `X-Frame-Options: DENY`를 추가한다.
- 브라우저 접근은 두 가지로 한정한다. (1) 위 세 정적 경로의 `GET`은 일반 탐색과 하위 자원 로드(`Sec-Fetch-Site` 값 무관). (2) 공개 읽기 경로의 `GET`은 `Sec-Fetch-Site: same-origin`(`Sec-Fetch-Dest`는 없거나 `empty`)일 때만. 두 경우 모두 `Origin`, `OPTIONS`, CORS 사전 요청 헤더는 `403`이며 CORS 허용 헤더는 없다. 관리·동기화 등 다른 모든 경로는 기존의 브라우저 요청(`Origin`, `Sec-Fetch-Site`) 일괄 거부를 유지한다.
- Host 검증은 그대로다. 로컬 확인은 `http://localhost:<포트>/share#...`이고, 원격은 TLS 종료 프록시가 upstream `Host`를 `NARU_SERVER_HOST` 또는 리스너 값으로 바꿔 전달한다. 프록시는 `Sec-Fetch-*` 헤더를 지우지 말고 fragment 없는 요청 경로만 기록한다.
- 시험: `cargo test --manifest-path server/Cargo.toml share_tests::` 또는 개별로 `replayed_link_stays_dead`, `browser_read_is_limited`, `reader_replies_are_private`.

## 동기화

객체는 `{id, version, cursor, deleted, value}` 형식이다. 새 ID의 기대 버전은 0이고, 현재와 다른 버전으로 쓰면 `409`와 `current_version`을 반환한다. 삭제는 버전과 커서를 올리고 `value`를 생략한다. JSON `null`은 저장할 수 있는 일반 값이다. 삭제 표식의 현재 버전을 명시하면 동일 ID를 의도적으로 복구할 수 있다.

커서는 계정 안에서 증가한다. 변경 조회는 `after` 이후에 바뀐 ID별 최신 상태를 커서 순으로 반환한다. 한 객체의 여러 변경이 한 번에 조회되면 최신 상태 하나가 전달된다. 클라이언트는 로컬에 페이지를 적용한 뒤 `next_cursor`를 저장하고 `has_more`가 참이면 같은 규칙으로 계속 조회한다. 전체 동기화는 `after=0`부터 진행한다.

## 명령 lease

명령은 `queued`, `claimed`, `completed`, `cancelled`, `expired` 상태를 가진다. claim 요청마다 새 ID를 생성하고, 통신 실패 시 같은 ID로 재요청한다. 서버가 이미 그 ID에 배정했다면 동일 명령의 현재 상태를 반환한다. `lease`에는 `claim_id`와 Unix 초 기준 `expires_at`이 들어간다. 유효 기간은 120초다.

만료 명령의 lease는 다시 배정하지 않는다. 기기 클라이언트는 명령 ID로 실행 이력을 기록하고 응답 재수신 시 이를 확인해야 한다. 취소와 기기 폐기는 서버가 이후 결과를 수락하지 않도록 한다. 이미 기기에서 시작한 작업의 실제 중단은 기기 클라이언트가 처리한다. 종료되거나 만료된 기록은 7일이 지난 뒤 계정의 다음 성공적인 enqueue에서 제거된다. 멱등키의 보관 범위도 동일하다.

## 저장과 한도

서버는 디렉터리별로 `state.lock`을 잡고 `store.sqlite3`를 SQLite WAL 모드로 연다. Windows에서는 운영체제의 `winsqlite3`, Unix에서는 시스템의 `libsqlite3`를 사용한다. 쓰기 요청의 인증·버전 검사·명령 배정은 순서대로 처리한다. 변경된 레코드와 카운터를 한 트랜잭션으로 동기화한 뒤 새 상태를 공개한다. GET은 요청 시점에 공개된 상태를 참조한다. 32개 활성 연결이 모두 사용 중이면 추가 연결에 `503 server_overloaded`와 `Retry-After: 1`을 전송한다.

기존 `state.json`은 처음 열 때 스키마·용량·계정별 불변조건을 검증한다. 임시 데이터베이스를 커밋하고 닫은 뒤 최종 이름으로 옮긴다. 기존 JSON 원본은 보존한다. 완성된 데이터베이스가 있으면 이후 재시작에는 그 데이터베이스를 사용한다. 손상된 데이터베이스, 데이터베이스가 사라진 이전 완료 디렉터리, 단독으로 남은 구형 `state.pending`은 운영자가 복구할 수 있도록 시작을 거부한다. 공유 본문, 명령 payload·result는 평문이며 예전 JSON 원본에는 이전 당시의 내용이 남는다.

Windows에서는 전용 데이터 디렉터리와 저장 파일을 현재 사용자와 SYSTEM만 접근할 수 있도록 설정한다. SQLite가 만드는 WAL·SHM은 전용 폴더 권한을 상속한다. 서버는 영구 ACL이 없는 볼륨, 경로의 재분석 지점, 하드링크된 상태 파일 및 신뢰할 수 없는 소유자를 거부한다. 백업은 서버를 종료한 뒤 데이터 디렉터리 전체를 복사한다. 강제 종료한 경우 마지막 커밋이 WAL에 남을 수 있으므로 데이터베이스와 WAL을 함께 보존한다.

요청 본문은 최대 64 KiB, 각 JSON 값은 직렬화 기준 48 KiB와 제한된 중첩 깊이를 허용한다. 변경 목록은 객체 합계 약 256 KiB로 제한한다. 논리적 상태의 JSON 환산 최대 크기는 16 MiB이며, 계정 16개, 계정당 기기 64대·객체 2,048개·명령 기록 512개, 기기당 활성 명령 64개로 제한한다. 폐기된 기기와 삭제 표식도 저장 한도에 포함된다. 용량을 초과한 변경은 `507`이고 기존 상태를 보존한다.
