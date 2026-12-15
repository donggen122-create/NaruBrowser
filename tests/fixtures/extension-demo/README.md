# Naru Extension Demo

자체 제작한 Manifest V3 시험용 확장이다. 이 폴더의 `manifest.json`을 수정하거나 원본 파일을 복사하지 않고 압축 해제 확장으로 설치한다. 설치 전 `storage` 권한과 localhost/127.0.0.1 접근 범위를 UI에서 검토한다.

1. 나루 확장 관리에서 이 폴더를 검사한 다음 설치한다.
2. `http://localhost:<port>/` 또는 `http://127.0.0.1:<port>/` 시험 페이지를 새로 열면 연녹색 배경과 오른쪽 아래 버전 표식이 나타난다. 표식의 `data-storage-ready`는 백그라운드 `chrome.storage.local` 응답을 나타낸다.
3. 관리 UI의 명시적 팝업 열기로 버전과 백그라운드 저장소 상태를 확인한다. `popup.html`의 `#storage[data-ready="true"]`가 성공 표식이다.
4. 비활성화 후 새로 로드한 localhost 페이지에는 표식이 없어야 한다. 다시 활성화하거나 제거하는 동작도 시험한다. 이미 삽입된 DOM은 비활성화만으로 되돌아가지 않으므로 페이지를 새로 로드한다.

확장에는 나루의 IPC가 제공되지 않는다. WebView2는 원본 폴더를 참조하며, 설치 뒤 파일을 바꾸면 확장이 제거될 수 있다. Chrome Web Store 설치나 모든 Chrome 확장 API 지원을 시험하는 fixture는 아니다.
