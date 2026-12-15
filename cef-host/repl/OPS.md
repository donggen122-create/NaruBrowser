# REPL 호스트 작업 목록

2026-11-13. [docs/CEF_R3_REPL.md](../../docs/CEF_R3_REPL.md)(계약)의 R3a 범위에서 **호스트(Rust)가 구현할 것**을 적는다. 기준은 [docs/ASIDE_AGENT_RUNTIME.md](../../docs/ASIDE_AGENT_RUNTIME.md) 3장(명세)과 [docs/CEF_R3_SPIKE.md](../../docs/CEF_R3_SPIKE.md)(측정문서)다. 이 폴더의 파일:

| 파일 | 어디에 넣나 | 내용 |
| --- | --- | --- |
| `prelude.js` | 숨은 REPL 문맥(세션마다 하나) | 모델이 쓰는 전역(`page`·`tabs`·locator·`snapshot`…), 출력 규칙, 타이머 추적, 전역 가리기. 호스트 작업을 부르는 쪽 |
| `page-helper.js` | 탭의 각 프레임의 격리 세계 | 스냅숏, ref 등록부, 선택자 해석, 클릭 가능 검사, DOM 쪽 동작. 호스트가 불러 주는 쪽 |
| `ops.json` | (호스트가 읽거나 옮겨 적는다) | 작업 이름·권한 분류, 보조 스크립트 함수 이름·분류. 이 문서의 표와 같다. 시험이 두 JS 파일과 대조한다 |

두 JS 파일은 ASCII·LF이고 외부 의존이 없다. 값으로 `"installed"`(처음) 또는 `"present"`(이미 있음)를 돌려주는 식 하나다.

## 1. 보안 경계

머리말은 모델 코드와 같은 문맥이라 모델이 고칠 수 있다. **머리말이 보낸 것은 모델이 보낸 것으로 본다.** 그래서:

- 권한 판정은 작업마다 호스트가 한다(3장의 분류). 머리말의 검사·문구는 편의일 뿐이다.
- `t`(탭)는 세션 탭 표에 있는 `targetId`만 받는다. 없으면 `Tab <targetId> is not tracked in this session.`
- `helper` 작업은 `ops.json`의 `helper`에 있는 함수 이름만 받고 분류도 그 표로 정한다. `helperHostOnly`의 이름(`evaluate`·`evaluateAll`·`elementFor`)은 `helper` 작업으로 받지 않는다.
- 페이지에서 임의 코드를 돌리는 길은 `page.evaluate` 하나다(`modify`). `locator.evaluate`·`evaluateAll`도 이 작업으로 온다.
- 실행 중이 아닐 때 온 요청은 거절한다(머리말도 스스로 거절한다).
- 인수는 모양을 검사한다(문자열 길이, 숫자 범위, `seq` 길이 등). 좌표·주소·함수 소스는 모델이 정한 값이다.

## 2. 통로

### 2.1 준비(숨은 문맥의 문서 `OnLoadEnd` 뒤 한 번, 문맥이 다시 만들어질 때마다)

```
Runtime.enable
Runtime.addBinding {name: "__naru"}
Runtime.evaluate {expression: <prelude.js 전문>, replMode: true, returnByValue: true}   → "installed"
```

`prelude.js` 끝에 `//# sourceURL=naru-prelude.js`가 이미 있다(더 붙이지 않는다). 모델 코드에는 `\n//# sourceURL=repl.js`를 붙인다. 머리말은 스택에서 `repl.js:`가 든 줄만 남긴다.

### 2.2 요청·응답·알림

| 방향 | 형식 |
| --- | --- |
| 머리말 → 호스트 | `Runtime.bindingCalled {name: "__naru", payload}`. `payload` = `{"i": <번호>, "op": "<작업>", "a": {…}}`. `i`는 문맥 안에서 1부터 늘어난다. **`i`가 0이면 답을 기다리지 않는 알림**(`out`, `tab.activate`) |
| 호스트 → 머리말(응답) | `Runtime.evaluate {expression: "globalThis.__naruReply(" + <JSON 문자열을 JS 문자열 리터럴로> + ")"}`. JSON은 `{"i":7,"ok":true,"v":<값>}` 또는 `{"i":7,"ok":false,"e":{"name":"…","message":"…"}}`. 값이 없으면 `v`를 뺀다 |
| 호스트 → 머리말(사건) | `globalThis.__naruEvent(<JSON 문자열>)`(5장) |

- 응답에 `"p": <ms>`를 실을 수 있다: 그 작업이 **사용자 승인을 기다린 시간**. 머리말은 자기 시계(3초·5초·30초 대기)에서 그만큼을 뺀다. R4에서 `ask`를 일시중지로 처리할 때 쓴다(지금은 없어도 된다).
- 모르는 `i`의 응답은 머리말이 버린다(끝난 실행의 늦은 응답).
- `e.name`으로 머리말이 구분하는 것: `PermissionDeniedError`(권한 거절: 대체 동작을 하지 않고 그대로 던진다), `TimeoutError`, `TabClosedError`(탭이 닫힘: 대기를 그만둔다), `AbortError`(실행이 끝남), `RefStaleError`(보조 스크립트가 낸다). 그 밖은 `Error`.
- `helper`의 답은 보조 스크립트가 준 JSON 문자열을 **풀지 않고 그대로 끼워** 보낸다: `'{"i":' + i + ',"ok":true,"v":' + helperJson + '}'`. 보조 스크립트의 실패(`{"ok":false,"e":…}`)도 `v` 안에 든 채로 간다(머리말이 푼다). 호스트 쪽 실패(권한, 탭 없음, 주입 실패)만 바깥 `ok:false`로 보낸다.

### 2.3 한 번의 실행

```
(1) globalThis.__naruBeginRun(<JSON 문자열>)          → JSON 문자열 {run, page, tabs}
(2) Runtime.evaluate {expression: 코드 + "\n//# sourceURL=repl.js", replMode: true, awaitPromise: true, returnByValue: false}
      도는 동안: bindingCalled ↔ __naruReply, 필요하면 __naruEvent
(3) 오류면: globalThis.__naruFormatError(<던져진 값>)   → 결과 글 맨 앞에 둘 문자열
(4) globalThis.__naruEndRun(<JSON 문자열>)            → JSON 문자열 {run, page, url, timers, pending}
```

| 함수 | 넣는 것 | 하는 일 | 돌려주는 것 |
| --- | --- | --- | --- |
| `__naruBeginRun` | `{run, code, tabs: [탭…], active: targetId\|null, events: [사건…]}`. 탭 = `{targetId, url, title, ownership, source, viewport: {width, height}}` | `tabs`를 표에 맞춘다(같은 `targetId`의 `Page` 객체는 그대로 쓴다). 직전 `page`가 표에 있으면 유지, 없으면 `active`, 그것도 없으면 마지막 탭, 탭이 없으면 `null`. `events`를 순서대로 처리한다(유휴 중에 쌓인 줄·팝업·대화상자). `code`에 `tree.slice(`·`tree.substring(`·`tree.split(`가 보이면 경고 줄을 낸다 | `page` = 이번 실행의 현재 탭. 호스트의 활성 탭과 다르면 호스트가 맞춘다 |
| `__naruEndRun` | `{reason: "done"\|"error"\|"timeout"}` | 남은 타이머·`requestAnimationFrame`·`requestIdleCallback`을 지운다, 걸려 있는 작업을 `AbortError`로 거절한다, 밀린 출력을 `out`으로 내보낸다(이 호출의 응답보다 먼저 도착한다), 이후의 요청·출력을 막는다 | `url` = 끝났을 때 `page`의 주소(`details.currentUrl`), `timers`·`pending` = 지운 수 |
| `__naruFormatError` | 던져진 값. 객체면 `Runtime.callFunctionOn {objectId: exception.objectId, functionDeclaration: "function(){return globalThis.__naruFormatError(this)}", returnByValue: true}`, 문자열 등은 `globalThis.__naruFormatError(<JSON 값>)` | `Error: <이름>: <메시지>` + `repl.js:` 줄의 스택 + `Caused by: <이름>: <메시지>`(5단계까지). 메시지가 `Identifier '…' has already been declared`인 `SyntaxError`면 끝에 `[hint] This REPL keeps one persistent top-level scope. Use a fresh variable name across calls.` | 문자열 |

- 120초 초과: `Runtime.terminateExecution` → (2)의 응답을 2초까지 기다림 → 오든 안 오든 (4)를 `reason: "timeout"`으로 부른다. 결과 글 끝에 `[timed out while running: <코드 앞 120자>...]`는 호스트가 붙인다.
- `SyntaxError: Illegal return statement`면 `await (async () => {\n코드\n})()`로 (2)만 다시 한다((1)·(4)는 한 번씩).
- `Runtime.executionContextsCleared`가 오면 2.1부터 다시 하고, 다음 `events` 맨 앞에 `{type: "line", text: "[system] The REPL context was restarted; variables from earlier calls are gone."}`를 넣는다.
- (1)과 (4) 사이가 아닐 때는 요청을 받지 않는다. 팝업 유예(실행 끝 뒤 2초)는 호스트 시계로 잰다.

### 2.4 출력

`out` 알림의 `parts`는 문자열 배열이고 **조각 하나가 `console.log` 한 번**이다(인수는 머리말이 공백으로 이어 놓았다). 호스트는 조각을 `\n`으로 이어 글 블록을 만들고, `display`의 이미지가 사이에 오면 블록을 나눈다. 32,768바이트 한도와 `... [REPL output truncated for context. Save to a file if you need the full output.]`, 이미지 4장·4 MiB와 `[N older or oversized image(s) omitted from model context.]`는 호스트가 맡는다. 머리말은 출력을 모았다가 (가) 다음 작업 요청 직전 (나) 마이크로태스크 (다) 65,536자 넘을 때 (라) `__naruEndRun`에서 보낸다.

## 3. 작업 표

분류: `none`(판정 없음) · `read` · `modify` · `network` · `file`. 판정 주소는 **그 순간 그 탭의 현재 주소**다. 거절이면 `e.name = "PermissionDeniedError"`와 R2 판정기의 문구. 한 실행 안에서 같은 (탭, 분류, 출처)의 판정 결과는 다시 써도 된다(스냅숏 한 번이 프레임마다 `helper`를 부르고, 클릭 한 번이 `actionable` 여러 번과 `input.mouse`를 부른다).

| 작업 | 인수 `a` | 결과 `v` | 분류 | 구현 제안(CDP)과 실패 |
| --- | --- | --- | --- | --- |
| `out` (알림) | `{parts: string[]}` | — | none | 2.4 |
| `tab.activate` (알림) | `{t: targetId\|null}` | — | none | 모델이 `page`에 대입했거나 머리말이 `page`를 바꿨다. 세션의 `active_tab`을 맞춘다(`null`이면 그대로 둔다) |
| `display` | `{data: <base64>, format: "png"\|"jpeg"\|"gif"\|"webp"}` | `{path, format}` | none | 형식을 다시 확인(바이트의 머리로 정한다. `format`은 믿지 않는다), 세션 `tmp/repl-display-<id>.<확장자>`에 저장(가로·세로 2000이나 4,718,592바이트를 넘는 이미지는 먼저 숨은 문맥의 캔버스로 줄여 JPEG로 저장한다: docs/CEF_R5_CONTEXT.md 14.3. 줄이지 못하면 그대로 저장하고, 큰 이미지는 4 MiB 한도에서 빠진다), 출력에 글 `Displayed image saved to: <경로> [<형식>]`과 이미지를 **이 순서로** 넣는다. 잘못된 입력은 `invalid image input: display() expects raw base64, a data URL, or image bytes (jpeg, png, gif or webp).` |
| `helper` | `{t, f, fn, args: []}`. `f` = 프레임 키(`""` = 주 프레임, `"f1"`…) | 보조 스크립트의 JSON(2.2) | 함수별(4장) | 6장. 모르는 함수는 `Unknown page helper function: <fn>` |
| `frame.child` | `{t, f, ref}` 또는 `{t, f, chain}`. 부모 프레임에서 찾은 iframe 요소 | `{f: "f2"}` 또는 `null`(프레임이 없거나 아직 안 붙음) | none | 6.2 |
| `frame.offset` | `{t, f}` | `{x, y}`: 프레임 `f`의 화면 원점이 페이지 뷰포트에서 있는 자리 | none | 6.3. `f`가 `""`면 `{x: 0, y: 0}` |
| `snap.swap` | `{t, key, url, tree}` | 직전 값 `{key, url, tree}` 또는 `null` | none | 탭 행의 "마지막 스냅숏"을 새 값으로 바꾸고 직전 값을 준다. 비교(옵션 키·주소가 같을 때만 diff)는 머리말이 한다. 탭의 주소가 바뀌면 지워도 된다(머리말이 `url`로 다시 걸러서 결과는 같다) |
| `page.navigate` | `{t, url, timeout}` | `{url}` 또는 `{errorText}` | modify | 금지 주소 가드(계약 7장) → `Page.navigate`. 응답(커밋)까지 기다린다. `errorText`(예: `net::ERR_NAME_NOT_RESOLVED`)는 값으로 돌려준다(머리말이 `page.goto: <errorText> at <url>`로 던진다). 목적지 주소로도 판정하는 쪽을 권한다. 로드 상태 대기는 머리말이 한다. 커밋 뒤 초점 에뮬레이션을 껐다 켠다(측정문서 10.3) |
| `page.history` | `{t, delta: -1\|1}` | `{url}` 또는 `{none: true}`(갈 곳 없음) | modify | `Page.getNavigationHistory` → `Page.navigateToHistoryEntry` |
| `page.reload` | `{t}` | `{url}` | modify | `Page.reload` |
| `page.evaluate` | 페이지: `{t, f: "", fn\|expr, arg?, world: "main"\|"isolated", userGesture}`. 요소: `{t, f, chain, fn, arg?, all?}` | 페이지: `{v?}`. 요소: 보조 스크립트의 JSON | modify | 6.4. 페이지에서 던진 오류는 `Evaluation failed: <설명 첫 줄>` |
| `page.screenshot` | `{t, type: "png"\|"jpeg"\|"webp", fullPage, quality?, timeout?, clip?: {x, y, width, height}, path?}` | `{data: <base64>, mime, path?: <저장한 절대 경로>}` | read (+ `path`가 있으면 그 경로에 `file` 쓰기) | `Page.captureScreenshot {format, quality, clip: {…, scale: 1}, captureBeyondViewport: fullPage}`. 전체 페이지는 16,384 px 텍스처 한도에 맞춘다. `timeout`(없으면 CDP 30초)을 넘으면 `TimeoutError`. **전체 페이지가 실패하면 머리말이 `fullPage: false`로 한 번 더 부르고** `[system] full-page screenshot failed; returned viewport fallback.`을 낸다(권한 거절은 다시 부르지 않는다). `path`: 상대 경로의 첫 마디가 `artifacts`·`attachments`·`tmp`면 세션 폴더 기준(명세 3.12). `/tmp/…`는 머리말이 `tmp/…`로 바꿔 보낸다. **호스트는 세션 폴더 안의 경로만 받는다**(밖이면 `page.screenshot: "<경로>" is outside the session folder. Save screenshots below tmp/ or artifacts/.`). 결과의 `path`는 모델에게 보이는 절대 경로다 |
| `page.console` | `{t, clear?: true}` | `[{type, text, ts}]`(최대 1,000건) 또는 `{}` | none | 탭에 붙은 뒤의 `Runtime.consoleAPICalled`·`Log.entryAdded`를 탭별로 1,000건 보관 |
| `input.mouse` | `{t, f?, type: "move"\|"down"\|"up"\|"click"\|"wheel", x, y, button, clickCount, modifiers, delay?, deltaX?, deltaY?}`. `f`가 있으면 `x`·`y`는 그 프레임의 좌표 | `{}` | modify | 6.3으로 페이지 좌표로 바꾼 뒤 `Input.dispatchMouseEvent`. `click` = `mouseMoved` → (`mousePressed` → `delay` → `mouseReleased`)를 `clickCount`번(`clickCount` 1, 2, …). `mouseMoved`의 응답은 1초까지만 기다린다(측정문서 10.3) |
| `input.keys` | `{t, seq: [{type: "keyDown"\|"rawKeyDown"\|"keyUp", key, code, vk, modifiers, text?, location?}], delay}` | `{}` | modify | 차례로 `Input.dispatchKeyEvent {type, key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers, text, unmodifiedText: text, location}`. `delay`는 누름과 뗌 사이(ms). `modifiers` 비트: Alt 1, Control 2, Meta 4, Shift 8. `seq`는 64개까지면 충분하다 |
| `input.text` | `{t, f?, text}` | `{}` | modify | `Input.insertText {text}`(초점이 있는 요소에 들어간다. `f`는 참고용) |
| `input.tap` | `{t, f, x, y, modifiers}` | `{}` | modify | `Input.dispatchTouchEvent`(`touchStart` → `touchEnd`). **확인하지 못한 메서드다.** 안 되면 `click`과 같게 한다 |
| `tabs.open` | `{url, anchor: targetId\|null}`(주소는 머리말이 `https://`를 붙여 놓았다) | `{tab, warning?}` | modify(목적지 주소로) | 금지 주소 가드 → 기준 탭 옆에 비활성으로 만들기(주소 `about:blank#naru-agent-<번호>`인 빈 탭. 내장 확장이 이 주소를 보고 그룹에 넣는다) → `owned`·`open_tab`으로 등록·활성화 → 그룹 편입을 기다림(3초까지. 실패하면 `warning`에 문구를 실어 보낸다. 머리말이 `[warning] `을 붙여 낸다) → `Page.navigate`(`errorText`면 `openTab: <errorText> at <주소>`로 실패하고 만든 탭을 닫는다). `stable` 대기(5초)는 머리말이 하고, 그 뒤에 실패하면 머리말이 `tabs.close`를 부른다 |
| `tabs.close` | `{t}` | `{detached: bool}` | none | `owned`는 닫고, `borrowed`는 떼기만 한다(`detached: true`). 이 작업으로 닫은 탭에는 `tab.closed` 사건을 보내지 않아도 된다 |
| `tabs.list` | `{}` | `[{targetId, url, title, active, windowId}]` | none | 프로필의 열린 탭(붙이지 않는다). 숨은 REPL 문맥과 브라우저 자체의 페이지(나루 화면, 새 탭, `chrome://`)는 목록에 없다 |
| `tabs.attach` | `{targetId}` | `{tab}`(`borrowed`·`attachment`) | none | `Tab … belongs to a different browser profile.` 브라우저 자체의 페이지는 `Tab … shows a page of the browser itself and cannot be attached.` |
| `tabs.attachActive` | `{}` | `{tab}` | none | `No active browser tab is available to attach.` |

## 4. 보조 스크립트 함수 표

호출: `Runtime.callFunctionOn {executionContextId, functionDeclaration: "function(n,a){const h=globalThis.__naruHelper;if(!h)return \"__NO_HELPER__\";return h.call(n,a)}", arguments: [{value: fn}, {value: args}], returnByValue: true, awaitPromise: true}`. 값은 JSON 문자열 `{"ok":true,"v":…}` / `{"ok":false,"e":{name, message}}`. `"__NO_HELPER__"`면 주입하고 다시 부른다.

`chain` = 선택자 사슬(머리말이 만든다). 단계: `{k:"ref", ref:"e12", shown:"f1e12"}` · `{k:"css", s}`(`:has-text("…")` 포함 가능) · `{k:"text", text\|re, exact?}` · `{k:"role", role, name?\|re?, exact?, checked?, disabled?, expanded?, pressed?, selected?, level?, includeHidden?}` · `{k:"label", text\|re, exact?}` · `{k:"nth", n}`(-1 = 마지막) · `{k:"hasText", text\|re}`. `re` = `{source, flags}`. `n` = 맞은 요소 수(1이 아니면 값이 없다. 기다림·strict 오류는 머리말이 한다).

| 함수 | 인수 | 결과 | 분류 |
| --- | --- | --- | --- |
| `pageState` | — | `{url, title, readyState, quietMs, navigating, viewport: {width, height}, scroll: {x, y}, dpr}`. `quietMs` = 마지막 DOM 변화(스타일 속성 제외) 뒤 지난 시간, `navigating` = 다른 문서로의 이동이 3초 안에 시작됨 | none |
| `snapshot` | `{interactive, showHidden, maxDepth, ref?, shownRef?, selector?: chain, selectorText?, prefix, header, cap}` | `{tree, refs: {ref: {role, name}}, frames: [{slot, ref}], url, title, truncated}`. `tree` 안의 줄 `<들여쓰기>\u0001F<slot>`이 자식 프레임이 들어갈 자리다(머리말이 채운다) | read |
| `snapshotHeader` | `{interactive, showHidden}` | 맨 위 안내 줄과 `- title: "…" [url=…]` | none |
| `content` | — | 문서의 HTML | read |
| `count` | `chain` | 수 | none |
| `read` | `chain, what, arg?`. `what`: `textContent`·`innerText`·`innerHTML`·`inputValue`·`getAttribute`·`isChecked`·`isDisabled`·`isEditable`·`isEnabled`·`isVisible`·`isHidden`·`boundingBox` | `{n, v?}` | none |
| `waitState` | `chain, "attached"\|"detached"\|"visible"\|"hidden"` | `{ok, n}`(한 번의 판정) | none |
| `checkedState` | `chain` | `{n, checked: true\|false\|"mixed", radio}` | none |
| `actionable` | `chain, {force?, position?, enabled?}` | `{state: "ok", x, y, box, retargeted}` · `{state: "missing"\|"strict", n}` · `{state: "hidden"\|"disabled"\|"moving"}` · `{state: "obscured", message}`. 화면에 들여오고(스크롤) 클릭 지점의 적중 요소를 본다 | modify |
| `focus` · `blur` · `scrollIntoView` | `chain` | `{n}` | modify |
| `selectOption` | `chain, 값\|{value?, label?, index?}\|배열` | `{n, state: "done", values}` · `{n, state: "hidden"\|"disabled"}` | modify |
| `dispatchEvent` | `chain, type, init` | `{n}` | modify |
| `fillPrepare` | `chain, value` | `{n, state: "insert"}`(초점을 주고 기존 값을 선택함. 이어서 머리말이 `input.text`를 부른다) · `{state: "done"}`(날짜·색·범위 입력이거나 빈 값: 이미 넣었다) · `{state: "hidden"\|"disabled"\|"readonly"}` | modify |
| `rect` | `chain, margin` | `{n, visible, x, y, width, height}`(`locator.screenshot`의 자를 영역. 스크롤한다) | read |
| `annotate` · `unannotate` | `{prefix}` / — | 그린 라벨 수 / 지웠는지 | read |

호스트만 부르는 것(`helper` 작업으로는 받지 않는다. `call`을 거치지 않고 `globalThis.__naruHelper.<이름>`으로 직접):

| 함수 | 쓰임 |
| --- | --- |
| `evaluate(chain, fn, arg)` · `evaluateAll(chain, fn, arg)` | 6.4. 값은 JSON 문자열(약속) |
| `elementFor(chain)` | 요소 하나(`returnByValue: false`로 불러 `objectId`를 얻는다). 6.2 |

오류 문구(보조 스크립트가 낸다): `Ref "e12" is stale — the element was removed or the page changed. Take a new snapshot and retry.`(`RefStaleError`) · `Selector "…" matched no elements on page.` · `Element with ref '…' not found. It may have been removed from the page. Take a snapshot without 'ref' to get fresh refs.` · `Snapshot produced duplicate refs: …` · `Element is obscured by another element` · `Element is obscured at click point` · `Element is not receiving pointer events` · `Locator selector must be a non-empty string. Take a fresh snapshot and verify the ref exists.` 스냅숏 한도 문구 ` ... [snapshot truncated at 16 KiB; narrow it with { interactive: true }, selector or ref]`는 보조 스크립트(`cap` 기본값)와 머리말(프레임을 합친 뒤) 양쪽에 있다.

## 5. 사건(`__naruEvent`, `__naruBeginRun`의 `events`)

실행 중이면 `__naruEvent`로 바로, **유휴 중이면 호스트가 쌓아 두었다가 다음 `__naruBeginRun`의 `events`로** 준다(머리말은 실행 밖의 출력을 버린다).

| `type` | 나머지 | 머리말이 하는 일 |
| --- | --- | --- |
| `line` | `{text}` | 그 글을 출력에 넣는다. `[system] …`·`[warning] …`·`[error] page event listener threw: …` 등 호스트가 다 만든 줄 |
| `tab.updated` | `{tab: {targetId, url?, title?, viewport?}}` | 캐시한 주소·제목을 고친다(`page.url()`은 캐시를 읽는다). 추적 탭의 주 프레임 주소·제목이 바뀔 때 보낸다 |
| `tab.closed` | `{targetId}` | `tabs`에서 뺀다. 현재 탭이었으면 `page`를 마지막 탭으로(`[system] tab closed. \`page\` is changed to the last tab: 제목 (주소)`), 없으면 `null`로(`[system] last tab closed. \`page\` is now null. call openTab(url) to open a new one.`) |
| `popup` | `{tab, opener}` | `tabs`에 더하고(`page`는 그대로) `[system] popup opened: 제목 (주소). \`page\` is unchanged; explicitly access it via \`tabs[i]\` or switch it with \`page = tabs[i];\``. 호스트는 그 전에 탭 표에 등록해 둔다 |
| `dialog` | `{targetId, kind: "alert"\|"confirm"\|"prompt"\|"beforeunload", message, defaultValue?}` | `[system] \`page\` showed a confirm dialog: "…". options: [OK] [Cancel]. auto-accepted (OK).` 꼴의 줄(현재 탭이 아니면 `` `tabs[i]` ``). 수락(`Page.handleJavaScriptDialog {accept: true}`)은 호스트가 이미 했다 |

세션이 실행 중일 때 활성 탭이 밖에서 닫히면 보내는 시스템 메시지(`tab_lifecycle`)와 팝업 붙이기 실패 경고(`[warning] Failed to attach popup … Use listBrowserTabs() and attachBrowserTab(targetId) to retry explicitly.`는 `line`으로)는 호스트가 만든다.

## 6. 탭 쪽 구현

### 6.1 격리 세계와 주입

프레임마다 `Page.createIsolatedWorld {frameId, worldName: "naru-agent"}` → `Runtime.evaluate {expression: <page-helper.js 전문>, contextId, returnByValue: true}`(`"installed"`). 문서가 바뀌면 문맥이 사라진다: `Cannot find context with specified id`·`Execution context was destroyed`·`"__NO_HELPER__"`를 보면 그 프레임의 문맥을 버리고 다시 만든다. **10회, 200 ms 간격**(명세 3.8)까지 되풀이하고 그래도 안 되면 그 오류를 돌려준다. 주 프레임의 문서가 바뀌면 그 탭의 프레임 표(6.2)도 비운다. 새 문맥의 등록부는 비어 있으므로 옛 ref는 `RefStaleError`가 된다(명세 3.5).

### 6.2 프레임 키

ref의 앞머리 `f1`은 호스트가 탭마다 매기는 번호다. `frame.child`는 부모의 ref 또는 locator 선택 경로를 받는다.

1. 부모 프레임에서 `elementFor(chain, true)`로 소유 요소를 찾는다. 일치 항목이 없으면 `null`이고, 여러 개이거나 일반 요소이면 오류다.
2. `DOM.describeNode {objectId}` → `node.frameId`(같은 프로세스의 iframe에서 확인했다). 없으면 `null`.
3. 그 `frameId`에 키가 있으면 그것을, 없으면 `f<다음 번호>`를 매겨 `{frameId, 세션}`과 함께 적는다. 같은 탭에서 이전 문서의 키를 재사용하지 않는다.

다른 사이트 iframe(OOPIF)은 `Target.setAutoAttach {flatten: true}`로 붙은 세션의 `targetInfo`와 `DOM.getFrameOwner`로 짝을 찾는다(측정문서 10.2). **이번에 OOPIF는 재지 않았다.**

### 6.3 좌표

보조 스크립트의 좌표는 그 프레임의 뷰포트 기준이다. 페이지 좌표 = 프레임 좌표 + 프레임 원점. 프레임 원점은 부모 세션에서 `DOM.getFrameOwner {frameId}` → `DOM.getContentQuads {backendNodeId}`의 첫 사각형의 왼쪽 위(내용 상자, 테두리 제외)다. 같은 프로세스의 겹친 iframe은 이 값이 이미 페이지 기준이고, OOPIF 경계를 넘을 때는 경계마다 더한다. 입력은 프레임 세션이 아니라 페이지 세션에 보낸다.

### 6.4 `page.evaluate`

- 페이지, 함수(`a.fn`): `Runtime.evaluate {expression: "(" + fn + ")(" + JSON(arg) + ")", awaitPromise: true, returnByValue: true, userGesture}`. `arg`가 없으면 `()`. `world: "isolated"`면 주 프레임의 격리 세계 `contextId`를 준다.
- 페이지, 식(`a.expr`): `Runtime.evaluate {expression: expr, …}`.
- 요소(`a.chain`): 프레임 `a.f`의 격리 세계에서

  ```
  Runtime.callFunctionOn {executionContextId, awaitPromise: true, returnByValue: true, userGesture,
    functionDeclaration: "function(chain, arg){return globalThis.__naruHelper." + (all ? "evaluateAll" : "evaluate") + "(chain, (" + fn + "), arg)}",
    arguments: [{value: chain}, {value: arg}]}
  ```

  함수 소스를 선언 안에 끼워 CDP가 컴파일하게 한다(페이지 CSP와 무관). 값은 JSON 문자열 `{"ok":true,"v":{"n":1,"v":…}}`이고 `helper`처럼 그대로 끼워 답한다.
- `exceptionDetails`가 있으면(문법 오류, 직렬화 실패 포함) `Evaluation failed: <exception.description 첫 줄>`.
- 값은 JSON으로 옮길 수 있는 것만 온다(`undefined`는 `v` 없음, DOM 노드·`Map`·`BigInt`는 `{}`이거나 오류).

### 6.5 입력과 초점

실행을 시작할 때 쓰는 탭에 `Emulation.setFocusEmulationEnabled {enabled: true}`, 끝날 때 끈다. 주 프레임의 문서가 바뀐 뒤 첫 입력 전에는 껐다 켠다(측정문서 10.3). `Page.bringToFront`는 쓰지 않는다.

## 7. 시간 제한을 맡는 쪽

| 항목 | 값 | 맡는 쪽 |
| --- | --- | --- |
| REPL 한 번 | 120초(승인 대기 중 멈춤) | 호스트 |
| CDP 명령 하나 | 30초 → `CDP command timeout: <메서드>`(`TimeoutError`) | 호스트 |
| 보조 스크립트 주입 재시도 | 10회 × 200 ms | 호스트 |
| 팝업 자동 붙이기 유예 | 실행 끝 뒤 2초 | 호스트 |
| 오류 뒤 탭 재동기화 | 3초 | 호스트 |
| `page.navigate`의 커밋 대기 | `a.timeout`(기본 30,000) | 호스트(넘으면 `TimeoutError`) |
| 이동 뒤 로드 상태(`goto`·`goBack`·`reload`·`waitForLoadState`) | 30초, 100 ms마다 `pageState` | 머리말 |
| `waitForURL` | 30초, 100 ms마다 | 머리말 |
| locator 대기·읽기·`waitForSelector` | 3초, 0·20·50·100·100·500 ms 간격 | 머리말 |
| 클릭 가능 대기 | 5초(같은 간격). "obscured"는 0·100·200 ms 뒤 다시 | 머리말 |
| `openTab`의 `stable`, `networkidle`·`load` 대신 | 5초(실패는 무시) | 머리말 |
| 동작 뒤 안정 대기 | 3초까지(실패는 무시) | 머리말 |
| `screenshot`의 `timeout` | 인수 | 호스트 |

머리말의 대기는 `helper {fn: "pageState"}`·`waitState`·`actionable`을 되풀이해 부르는 것이다(보조 스크립트 안에서 오래 기다리지 않는다. 문서가 바뀌어도 다음 호출에 다시 주입하면 된다).

## 8. 정한 것

명세에 없거나 [미확인]이어서 정한 것이다. Playwright의 공개된 동작에 맞췄고, 문구는 모델에게 가는 것이라 영어다.

**출력**
- `console.log(a, b)`의 인수는 공백으로 잇고, 호출 하나가 조각 하나다(조각은 줄바꿈으로 이어진다). 깊이 6 표현은 Node의 `inspect`를 본떴다(72자 넘으면 여러 줄, 배열 100개·속성 200개까지, getter는 부르지 않음).
- `display`는 문자열(base64·data URL)과 바이트만 받는다(`{base64Image}` 객체는 받지 않는다). 오류 문구의 끝은 `… or image bytes (jpeg, png, gif or webp).`
- `tree`를 자르는 코드의 경고는 메서드별 한 줄: `[system][warning] DO NOT USE tree.slice() to cut a snapshot: the cut hides elements and breaks refs. console.log(snapshotObject) prints the diff; narrow with { interactive: true }, selector or ref instead.`(`substring`·`split`도 같은 꼴. `substr`는 `substring`으로 센다)
- 기다리지 않은 약속이 거절되면 `[warning] unhandled promise rejection (missing await?): <이름>: <메시지>`를 낸다(나루 추가. 실행이 끝나며 생긴 `AbortError`는 내지 않는다).
- 오류 글의 스택은 `repl.js:`가 든 줄만 남긴다. 문자열을 던지면 `Error: <문자열>`.

**전역**
- `console`은 `log`만 가진다. `page`·`tabs`는 고칠 수 없는 접근자라서 `let page = …`는 V8이 `Identifier 'page' has already been declared`로 막는다(안내 문구가 붙는다). `tabs`에 대입하면 오류.
- `page.screenshot`의 값은 `Uint8Array`의 하위 형(`toString("base64")`·`toString("hex")` 지원)이다. `Buffer`가 생기면(R3b) 바꾼다.
- `getTabByTargetId`는 동기이고 없으면 `null`. `page.url()`·`viewportSize()`는 캐시를 읽는 동기 함수다(`tab.updated`, `pageState`, 이동 결과로 고친다).
- `locator.elementHandle()`과 `fileChooser.element()`는 해당 문서의 실제 요소를 가리킨다. `dispose()`는 그 핸들 하나를 해제한다. 요소가 다른 요소로 교체되거나 문서가 바뀌면 이전 핸들은 사용할 수 없다. 문서당 256개까지 유지한다.
- `page.openPopupUrl(url)`은 세션이 연 탭에서 팝업을 열고 그 Page를 반환한다. 여는 페이지와 목적지의 변경 권한을 확인한다. `page.grantNotificationPermission()`은 Chromium의 사이트 알림 권한 요청을 사용한다. 브라우저에서 허용해야 성공한다.
- `await installPageScript(skillName, scriptName, tab = page)`로 해당 탭의 문서에 묶인 읽기 함수를 얻는다. 활성 스킬의 `SKILL.md`를 같은 세션이 읽어야 하고 `pageScripts`에 이름이 있어야 한다. 지원하는 함수는 `table-data`와 `document-outline`이다. 페이지 이동 뒤에는 다시 설치한다.
- 가리는 전역: 계약 2.2의 목록 + `WebTransport`·`WebSocketStream`·`SharedWorker`·`BroadcastChannel`·`RTCPeerConnection`·`caches`·`cookieStore`·파일 선택기·`Notification`·`PaymentRequest`, `navigator.serviceWorker`·`clipboard`·`credentials`·`usb`·`hid`·`serial`·`bluetooth`·`geolocation`·`mediaDevices`·`storage`·`locks`, `document.write`·`writeln`·`open`·`close`·`execCommand`·`cookie`·`domain`. `document` 자체는 지울 수 없다(창의 고정 속성).

**이동과 대기**
- 로드 상태: `commit` = `Page.navigate`의 응답, `interactive`·`domcontentloaded` = `readyState`가 `loading`이 아님, `load` = `complete`, `stable` = `loading`이 아니고 DOM이 500 ms 조용함, `networkidle` = `complete` + DOM 500 ms 조용함(네트워크는 보지 않는다).
- 클릭·더블클릭·탭·`press`·`selectOption`·`dragTo` 뒤에는 "다른 문서로 떠나는 중이 아니고, `loading`이 아니고, DOM이 250 ms 조용함"을 3초까지 기다린다(실패해도 오류가 아니다). 프롬프트의 "클릭은 상호작용 가능·DOM 안정까지 기다린다"에 해당한다. **조용한 시간은 동작 뒤부터 센다**: 먼저 250 ms를 기다린 다음 `pageState`를 본다(호스트 통합 때 고침. 동작 직후에는 페이지가 아직 반응하지 않아 "이미 조용함"으로 보였고, `fetch` 뒤에 바뀌는 화면을 같은 호출의 스냅숏이 놓쳤다).
- `goto`는 스킴이 없으면 `https://`를 붙이고 `null`을 돌려준다. 시간 초과 문구: `page.goto: Timeout 30000ms exceeded waiting for "interactive" at <url>`, `page.waitForLoadState: Timeout <N>ms exceeded waiting for "<state>".`, `page.waitForURL: Timeout <N>ms exceeded waiting for <패턴> (now at <주소>)`.
- `waitForLoadState("networkidle"|"load")`의 안내: `[system] this is redundant wait: actions and openTab already wait for the page to be interactive and stable. "<state>" is replaced by "stable" with a 5s limit.`
- `waitForURL`의 문자열은 그대로 일치(끝의 `/` 하나 차이는 봐준다), `*`가 있으면 glob(`**` = 아무 글자, `*` = `/` 아닌 글자).

**locator**
- 요소가 여럿이면 `locator.<메서드>: strict mode violation: Locator@… resolved to N elements. Use .first(), .nth(n) or a ref from a fresh snapshot.`(Playwright의 strict 방식). `count`·`all`·`evaluateAll`·`waitFor`·`isVisible`/`isHidden`(0개일 때)은 예외.
- 읽기는 요소가 붙을 때까지 3초 기다리고 `locator.<메서드>: timed out after 3000ms waiting for Locator@… to be attached`. 동작에서 요소가 끝내 없으면 같은 꼴(5000ms), 있는데 준비가 안 되면 `Element did not become clickable in time`. 무효 ref는 기다리지 않고 바로 `RefStaleError`(`isVisible`·`count`도).
- "moving"은 준비 대기(5초) 안에서 다시 본다: 보조 스크립트가 직전 호출 때의 사각형과 비교한다(페이지 안 타이머를 쓰지 않는다). "obscured"만 0·100·200 ms 재시도를 한다.
- 대상 바꾸기: 체크박스·라디오가 보이지 않거나(투명·크기 0) 자기 자리에서 적중되지 않으면 보이는 `<label>`로. 역할이 `listitem`이고 자신이 상호작용 요소가 아니며 안쪽 컨트롤이 정확히 하나면 그 컨트롤로.
- `locator.evaluate`·`evaluateAll`은 **격리 세계**에서 돈다(DOM은 같고 페이지의 전역은 보이지 않는다). `page.evaluate`는 기본이 페이지의 세계. 문자열은 `function`·화살표 함수 꼴이면 함수로, 아니면 식으로 본다.
- `fill`: `color`·`date`·`time`·`datetime-local`·`month`·`range`·`week`는 값을 직접 넣고 `input`·`change`를 낸다. 빈 값은 선택 뒤 지운다. `<label>`은 그 컨트롤로 넘긴다.
- `type`/`pressSequentially`: 미국 자판에 있는 글자는 키 이벤트로, 없는 글자(한글 등)는 `Input.insertText`로. `press`의 모르는 이름은 `Unknown key: "…"`, `ControlOrMeta`는 `Control`.
- `page.$`·`$$`·`$$eval`의 경고: `[warning] page.$() is deprecated here; use page.locator(selector). Returning a locator for the first match (null when nothing matches).` 등. `$`는 locator 또는 `null`, `$$`는 locator 배열.
- `page.frameLocator(selector)`와 `locator.contentFrame()`는 작업할 때마다 현재 iframe을 찾아 자식 문서에 CSS·역할·글·라벨 선택자를 적용한다. `await page.frames()`는 읽기 권한으로 `frameInfo`를 조회하며, 주 프레임부터 부모·자식 순으로 반환한다. 기존 스냅숏 ref도 쓸 수 있다.
- 세션에서 연 탭은 같은 REPL 호출 안에서 `const ready = page.waitForEvent('download')`를 클릭 전에 등록할 수 있다. 다운로드의 최초 주소와 최종 주소에 대한 `download` 권한이 허용되고 저장이 끝나면 `const file = await ready`로 받는다. `file.suggestedFilename()`은 정리한 파일명, `await file.path()`는 `artifacts/` 아래의 세션 상대 경로다. 사용자 탭에서 등록하거나 승인이 거절되면 오류를 반환한다.
- `page.on`, `once`, `off`, `waitForEvent`는 한 REPL 호출 안에서 `popup`, `dialog`, `close`를 받는다. 팝업은 새 Page, 대화상자는 이미 처리한 종류·메시지·기본값, 닫힘은 닫힌 Page를 전달한다.

**스냅숏**
- 숨김: `aria-hidden="true"`, `display: none`, `content-visibility`로 가려진 것(닫힌 `details`), `<input type=hidden>`은 하위까지, `visibility: hidden`은 자신만(보이는 자식은 나온다). 크기 0·투명은 숨김이 아니다.
- 역할: 명시 `role`의 첫 유효 토큰, 없으면 태그별 암묵 역할. 이름 없는 `section`·`form`, 구획 안의 `header`·`footer`, 글자 수준 요소(`span`·`b`·`em`·`code`…), `p`, `tbody` 등은 래퍼로 보고 버린다(문단은 글로 합쳐진다). 블록 경계에서 글을 나눈다.
- 이름: `aria-labelledby` → `aria-label` → 고유 규칙(`label`, `alt`, `value`, `legend`, `caption`, `figcaption`, svg `title`, iframe `title`/`name`) → 내용(button·link·heading·cell 등) → `title` → `placeholder`. 이름과 같은 글 자식은 다시 찍지 않는다. `placeholder`가 이름과 같으면 `[placeholder=…]`를 찍지 않는다.
- 상호작용 요소: 링크·버튼·입력·`select`·`textarea`·`summary`·편집 가능 영역·`tabindex ≥ 0`·`onclick` 류 속성·`cursor: pointer`(부모가 pointer가 아닐 때).
- 값: 입력란의 현재 값은 글 자식으로(`- textbox "Email" [ref=e8]: "a@b.c"`), 비밀번호는 `•`(12개까지). `[checked=mixed]`. `[size=가로x세로]`는 `canvas`·`iframe`·`video`(테두리 포함). `[selected]`는 `aria-selected`.
- 200자 자르기는 글 조각에만(이름은 자르지 않는다). 16 KiB는 UTF-8 바이트이고 글자 중간에서 자르지 않는다.
- interactive: 상호작용 요소·역할과 iframe만(글 없음). 이름이 없는 클릭 가능 블록은 자기 글(100자까지)을 보여 준다.
- 주소 줄이기: `utm_*`·`gclid`·`fbclid` 등 추적 인수를 빼고 128자(넘으면 127자 + `…`).
- diff: 줄 단위. 머리 줄 `# snapshot diff: N line(s) added (+), M removed (-); unmarked lines are unchanged parents. Read .tree for the full snapshot.` 뒤에 `+ `·`- `·`  `(바뀌지 않은 부모 줄)로 시작하는 줄. 같으면 `[no changes since the previous snapshot]`. diff가 트리보다 짧을 때만 쓴다. `annotatedScreenshot`의 스냅숏은 diff 기준을 바꾸지 않는다(등록부는 바꾼다).
- `refs` = `{ref: {role, name}}`.
- 프레임 번호는 호스트가 매긴다(6.2).

**탭**
- `[warning] N tabs are open. Close tabs you do not need.`(5개 이상), `✔︎ Attached the browser tab and set it active: tabs[i], page → 제목 (주소)`(붙이기), `page is now [tabs[i]: 제목 (주소)]`(`bringToFront`), 팝업 줄의 가운데 `. \`page\` is unchanged; `, 대화상자 줄의 `alert`(`options: [OK]`)·`prompt`(`auto-accepted with default value "…"`)·`beforeunload`(`options: [Leave] [Stay]. auto-accepted (Leave).`) 변형.
- `/tmp` 경로 경고: `[warning] "<경로>" is outside the session folder; the screenshot was saved to the session tmp folder instead: <저장 경로>`.
- `tabs.close`·`tabs.list`·`tabs.attach*`는 판정 없음(명세에 검사가 없다).

## 9. 하지 않은 것, 확인하지 못한 것

- **OOPIF(다른 사이트 iframe)**: JS 층만으로는 재지 않았다. 호스트 통합 뒤 실제 앱에서 확인했다(11장).
- **`input.tap`의 CDP**(`Input.dispatchTouchEvent`), **`Page.captureScreenshot`의 `captureBeyondViewport`·16,384 한도**, **`Page.getNavigationHistory`**는 시험용 참조 호스트로 한 번씩 불러 본 수준이다(`tap`은 부르지 않았다).
- iframe이 부모 문서에서 가려졌는지는 보지 않는다(프레임 안에서만 적중 요소를 본다).
- CSS 선택자는 그림자 경계를 한 선택자 안에서 넘지 못한다(각 트리 안에서 맞춘다. 열린 그림자 루트는 모두 뒤진다). 닫힌 그림자 루트는 보이지 않는다.
- `networkidle`은 네트워크를 보지 않는다(위 정의).
- 세션 설정 `takeScreenshotOnEverySnapshot`(스냅숏마다 `./tmp/screenshot-<시각>.webp`)은 넣지 않았다. 호스트가 `snap.swap`에서 할 수 있다.
- `sleep`의 "Blocked: sleeping to poll task …" 거절은 하위 에이전트 단계(R9)의 것이라 없다.
- 백그라운드 탭(보이지 않는 탭)에서의 보조 스크립트 동작은 초점 에뮬레이션을 켠 탭에서만 봤다.
- 릴리스 빌드에서는 재지 않았다.

## 10. 시험

```
node --test tests/cef-repl/*.test.cjs        머리말 단위 시험(가짜 호스트 tests/cef-repl/fake-host.cjs, 가짜 시계)
node tests/cef-repl/browser-live.cjs         실제 브라우저: 보조 스크립트 직접 주입(A), 한도·CSP, 머리말 + 참조 호스트(B)
```

`tests/cef-repl/ref-host.cjs`는 이 문서의 작업을 디버그 포트의 CDP로 구현한 **시험용 참조 호스트**다(권한·시간 제한·출력 한도 없음). 작업마다 어떤 CDP를 어떤 순서로 부르는지의 예로 읽을 수 있다.

## 11. 호스트 구현(2026-11-13)

이 문서의 작업은 `src/agent_rt/browser/`(작업·권한·실행 흐름·탭 표)와 `cef-host/src/repl.rs`(숨은 문맥)·`rt_engine.rs`(엔진 연결)가 구현한다. 세 파일(`prelude.js`·`page-helper.js`·`ops.json`)은 컴파일 때 `include_str!`로 들어간다.

| 항목 | 구현 |
| --- | --- |
| 엔진 경계 | `agent_rt::browser::engine::BrowserEngine`. 요청마다 번호가 있고 응답은 `Reply` 사건 하나다(`create_context`·`send`·`list_tabs`·`open_tab`·`group_tab`). 사건: `Cdp`(문맥·추적 탭의 원문 이벤트)·`ContextGone`·`Popup`·`TabClosed`·`TabTitle`·`NavigationBlocked` |
| 작업 처리 | 실행을 부른 스레드가 `bindingCalled`를 하나씩 순서대로 처리한다(머리말이 동시에 여러 작업을 보내도 차례로 답한다). 엔진의 사건은 엔진 스레드에서 기다림 없이 처리한다(대화상자 수락, 탭 표 고치기, 머리말에 알리기 또는 다음 실행용으로 쌓기) |
| 숨은 문맥 | 계약 2.2 그대로. `executionContextsCleared`가 오면 머리말을 다시 넣고 다음 `events` 앞에 안내 줄을 넣는다. 끊기(`Runtime.terminateExecution`)가 2초 안에 답하지 않으면 문맥을 닫고 다음 실행에서 새로 만든다 |
| 시간 제한 | 표(7장)대로. CDP 명령의 제한은 실행의 남은 시간으로 자른다. 시간 초과 결과는 `Error: TimeoutError: The code did not finish within <N> seconds and was stopped.` + `[timed out while running: <코드 앞 120자>...]` |
| 탭 그룹 | 엔진이 `about:blank#naru-agent-<번호>`로 탭을 만든다 → 내장 확장(`background.js`)이 `tabs.onCreated`/`onUpdated`에서 그 주소를 보고 `에이전트 탭` 그룹에 넣는다 → `POST /v1/agent-tab-group {marker, ok, error?}`로 호스트에 알린다. 그 그룹의 탭이 연 탭은 확장이 같은 그룹에 넣는다 |
| 금지 주소 | `page.navigate`·`page.history`·`tabs.open`의 목적지와 `tabs.attach`의 대상, 추적 탭의 주 프레임 이동과 팝업(`OnBeforeBrowse`·`OnBeforePopup`)에 `agent_url_policy::allowed_agent_url`. `owned` 탭은 항상, `borrowed` 탭은 실행 중에만 가드한다. 막힌 이동은 `[system] Navigation to <주소> is not allowed in Naru.` 줄 |
| 초점 에뮬레이션 | 실행에서 처음 쓰는 탭에 켜고 실행이 끝나면 끈다. 주 문서가 바뀌면(`loaderId`) 다음 입력 전에 껐다 켠다. `Page.navigate` 뒤에는 바로 껐다 켠다 |
| 저장 | `session.json`의 `tabs`(행: `target_id`·`url`·`title`·`ownership`·`source`·`viewport`·`icon_url`·`last_snapshot`)와 `active_tab`. 실행이 끝날 때 쓴다. 유휴 중의 변화(탭 닫힘 등)는 다음 실행 때 쓴다. 앱을 다시 켜면 `targetId`가 바뀌므로 표의 탭은 열린 탭과 대조해 없는 것을 버린다 |

실제 앱에서 확인한 것(`node tests/cef-repl-live.cjs`): 백그라운드 탭 열기와 그 탭에서의 신뢰 입력(사용자의 활성 탭은 그대로), 스냅숏·diff, 스크린샷·`display`, 탭 그룹, 숨은 문맥이 탭·창 목록에 없음, 시간 제한, 금지 주소(목적지와 페이지가 시작한 이동), 대화상자 자동 수락, 같은 사이트 iframe과 **다른 사이트 iframe(OOPIF)**의 스냅숏과 ref 클릭(신뢰 입력), 사용자 탭 붙이기와 떼기, 대화 삭제 때 `owned` 탭 닫기, 깨끗한 종료.

남은 것:

- **팝업**: CEF는 팝업을 새 창으로 열고 확장(`popup-tabs.js`)이 연 탭 옆으로 옮긴다. 에이전트가 일하는 중인 세션 탭(`Watch.working`)이 탭을 요청하면 호스트가 그 요청을 `agent_tab`으로 기억하고(`popups.rs`), 확장은 옮긴 뒤 원래 앞에 있던 탭을 다시 앞에 두며 창을 앞으로 가져오지 않는다. 그래서 활성 탭은 바뀌지 않는다(`node tests/cef-repl-live.cjs --popup`으로 확인). 남은 것: 옮기기 전 잠깐 새 창이 보인다. 창 기능을 준 진짜 팝업 창은 창으로 남는다.
- **금지 주소에 있는 탭**: 탭을 쓰는 호스트 작업은 그 탭이 지금 보이는 주소도 본다(`handlers.rs`의 `workable`). `http(s)`인데 `allowed_agent_url`이 아니거나 `chrome:`·`chrome-extension:`·`chrome-untrusted:`·`devtools:`·`file:`·`view-source:`이면 `Tab <id> shows a page of the browser itself. The agent does not work on such a page.`로 거절한다. 빈 문서, 로드 실패 페이지(`chrome-error:`), 페이지가 만든 문서(`data:`·`blob:`)는 그대로 둔다.
- `input.tap`(`Input.dispatchTouchEvent`), 전체 페이지 캡처, `page.history`는 가짜 엔진의 단위 시험만 있다.
- 유휴 자동 닫기(15분)와 그 설정, `takeScreenshotOnEverySnapshot`은 없다.


### 폴더 목록

`fs.readdir(path)`는 세션의 `attachments`, `artifacts`, `tmp` 또는 그 하위 폴더의 항목 이름을 정렬해 문자열 배열로 돌려준다(작업 `fs.readdir`, 분류 `file`: 그 폴더의 파일 읽기 권한을 검사한다). 경로는 `..`·절대 경로·`:`·제어 문자·링크·재해석 지점을 받지 않고 폴더여야 한다. 링크·재해석 지점, 다운로드 임시 폴더(`tmp/download-*`), 세션 상태 파일, 일반 파일/폴더가 아닌 항목은 목록에서 뺀다. 한 폴더당 검사하는 항목은 1000개, 표시하는 이름은 합계 64 KiB까지이며 한도를 넘으면 오류다. 절대 경로나 다른 파일 API는 주지 않는다.

### 파일 입력 선택

`locator.setInputFiles(path | paths[] | null)`, `page.setInputFiles(selector, path | paths[] | null)`은 세션의 `attachments/`, `artifacts/`, `tmp/` 아래 일반 파일을 네이티브 파일 입력에 고른다. 배열은 최대 32개이고 두 개 이상은 `multiple` 입력에서만 고른다. `null`과 빈 배열은 선택을 지운다. 기존 파일 읽기 및 브라우저 조작 권한을 모두 검사하며, 다른 주소의 중첩 프레임도 그 주소를 확인한다. 브라우저 내부 페이지, 링크, 폴더, 세션 상태 파일은 받을 수 없다. 모델에는 실제 OS 절대 경로나 CDP 요소 핸들을 주지 않는다.

나루는 파일 선택만 설정한다. 제출 버튼 조작이나 전송 요청은 하지 않는다. 웹사이트 자체가 파일 선택 변경을 감지해 즉시 전송할 수 있으므로, 그런 페이지에서는 파일을 고르는 것으로 사이트에 파일을 제공하게 된다.

`page.waitForEvent('filechooser')`, `on`, `once`, `off`는 세션 소유 탭에서 열린 선택창을 구독한다. REPL 실행이 끝나면 구독을 해제한다. 이벤트 객체는 `isMultiple()`과 `setFiles(세션 경로 | 배열 | null)`을 제공한다. `setFiles`는 한 번 사용할 수 있으며 실제 파일 입력이 열어 준 선택창에 적용한다.

`fs.readFile(path[, encoding])`과 `fs.writeFile(path, data[, encoding])`은 세션 안에 있는 일반 파일에 읽기 또는 쓰기 권한을 적용한다. 기본 읽기 형식은 `Uint8Array`, 문자열 쓰기의 기본 인코딩은 UTF-8이다. `utf8`, `utf-8`, `base64`를 문자열이나 `{encoding}`으로 받는다. 유효한 경로와 부모 폴더, 파일당 1 MiB 한도, 원자적 파일 교체 동작은 [R3 REPL 문서](../../docs/CEF_R3_REPL.md#파일-선택창과-세션-파일-읽기쓰기)에 적었다.

### 세션 파일 조작과 페이지 출력

`fs.stat`·`fs.lstat`·`fs.access`·`fs.mkdir`·`fs.copyFile`·`fs.rename`·`fs.unlink`·`fs.rm`은 호스트가 세션 상대 경로와 파일 권한을 확인한다. JS가 경로를 조합해 보내더라도 호스트에서 다시 해석한다.

`page.pdf`와 `page.videoFrame`은 지정한 문서의 읽기 권한을 확인한다. 녹화는 세션 소유 탭에서만 가능하다. PDF 저장 및 `page.saveVideo`에는 세션 파일 쓰기 권한도 필요하다. `page.fetch`는 같은 출처의 GET·HEAD와 페이지 읽기·네트워크 권한을 요구한다. [호출 예제](../../docs/CEF_R3_REPL.md#세션-파일-관리와-페이지-내보내기)
