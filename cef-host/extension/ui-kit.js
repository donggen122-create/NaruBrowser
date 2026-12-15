// The kit page (ui-kit.html): every base component of ui.css in the states the screens will use.
// Static samples, not connected to the host. DOM is built with createElement only.
(function () {
  "use strict";
  const I = window.NaruIcons;
  const M = window.NaruMenu;

  function el(tag, cls, kids, attrs) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    for (const [name, value] of Object.entries(attrs || {})) node.setAttribute(name, value);
    for (const kid of [].concat(kids === undefined ? [] : kids)) node.appendChild(typeof kid === "string" ? document.createTextNode(kid) : kid);
    return node;
  }
  const ic = (name, size) => I.icon(document, name, { size: size || 16 });
  const btn = (cls, kids, attrs) => el("button", cls, kids, { type: "button", ...(attrs || {}) });
  const iconBtn = (name, label, cls) => btn("ui-button ui-button--icon " + (cls || ""), [ic(name)], { "aria-label": label });
  const text = (cls, value) => { const node = el("span", cls); node.textContent = value; return node; };
  const para = (cls, value) => { const node = el("p", cls); node.textContent = value; return node; };

  function section(title, parts) {
    return el("section", "ui-kit-section", [para("ui-kit-h", title), ...parts]);
  }
  const stage = (kids, cls) => el("div", "ui-kit-stage" + (cls ? " " + cls : ""), kids);
  const note = (value) => para("ui-kit-note", value);
  const cell = (caption, node, cls) => el("div", "ui-kit-cell" + (cls ? " " + cls : ""), [node, note(caption)]);

  // ---- tokens ------------------------------------------------------------------------------------

  function swatches() {
    const groups = [
      ["바탕", ["canvas", "surface", "sidebar", "sunken"]],
      ["글", ["ink", "muted", "faint"]],
      ["선·상태", ["line", "line-strong", "hover", "selected", "focus"]],
      ["강조", ["accent", "accent-ink", "link"]],
      ["뜻이 있는 색", ["danger", "danger-bg", "ok", "ok-bg", "warn", "warn-bg"]],
    ];
    const kids = [];
    for (const [name, tokens] of groups) {
      kids.push(para("ui-caption", name));
      const grid = el("div", "ui-kit-swatches");
      for (const token of tokens) {
        const chip = el("div", "ui-kit-chip");
        chip.style.background = "var(--" + token + ")";
        grid.appendChild(el("div", "ui-kit-swatch", [chip, el("b", "", ["--" + token])]));
      }
      kids.push(grid);
    }
    return kids;
  }
  function typeScale() {
    const rows = [
      ["ui-kit-t-xl", "나루 새 탭 제목", "xl 26"],
      ["ui-kit-t-lg", "화면 제목과 큰 구역", "lg 17 · 600"],
      ["ui-kit-t-md", "본문과 입력창의 글입니다. 가나다라 ABC abc 123", "md 15"],
      ["ui-kit-t-sm", "도구 줄, 메뉴, 단추의 글입니다. 가나다라 ABC abc 123", "sm 13"],
      ["ui-kit-t-xs", "딱지, 시각, 보조 설명 12:30 PM", "xs 12"],
    ];
    return rows.map(([cls, sample, size]) => el("p", "ui-kit-type " + cls, [sample + "  ", el("small", "", [size])]));
  }

  // ---- buttons -----------------------------------------------------------------------------------

  function buttons() {
    const set = (disabled) => [
      btn("ui-button", ["글 단추"], disabled ? { disabled: "" } : {}),
      btn("ui-button ui-button--outline", ["테두리 단추"], disabled ? { disabled: "" } : {}),
      btn("ui-button ui-button--icon is-soft", [ic("plus")], { "aria-label": "추가", ...(disabled ? { disabled: "" } : {}) }),
      btn("ui-button ui-button--solid is-round", [ic("arrow-up")], { "aria-label": "보내기", ...(disabled ? { disabled: "" } : {}) }),
      btn("ui-button ui-button--solid", ["확인"], disabled ? { disabled: "" } : {}),
      btn("ui-button ui-button--danger", [ic("trash"), "삭제"], disabled ? { disabled: "" } : {}),
    ];
    return [
      stage([
        el("div", "ui-kit-stack", [
          cell("보통: 글 · 테두리 · 둥근 아이콘 · 강조(둥근, 글) · 위험한 동작은 글만 붉게", el("div", "ui-kit-pair", set(false))),
          cell("쓸 수 없음", el("div", "ui-kit-pair", set(true))),
          cell("아이콘 단추(투명, 올리면 회색) · 작은 단추 · 딱지와 단축키", el("div", "ui-kit-pair", [
            iconBtn("close", "닫기"), iconBtn("dots", "더 보기"), iconBtn("copy", "복사", "ui-button--sm"), iconBtn("side-panel", "옆 패널로 보내기"),
            text("ui-badge", "딱지"), text("ui-badge ui-badge--danger", "오류"), text("ui-badge ui-badge--warn", "승인 대기"), text("ui-badge ui-badge--ok", "완료"),
            text("ui-badge ui-badge--count", "2"), text("ui-kbd", "Ctrl+↵"), text("ui-kbd", "Esc"),
          ])),
        ]),
      ]),
    ];
  }

  // ---- menus -------------------------------------------------------------------------------------

  const PLUS_ITEMS = () => [
    { id: "permission", label: "권한", icon: "shield", meta: "가드", submenu: [
      { id: "read-only", label: "읽기 전용", role: "radio", checked: false },
      { id: "guard", label: "가드", role: "radio", checked: true },
      { id: "full-access", label: "전체 접근", role: "radio", checked: false },
      { type: "separator" },
      { id: "global", label: "전역 설정", external: true },
    ] },
    { id: "projects", label: "프로젝트", icon: "project", submenu: [{ label: "프로젝트 없음", role: "radio", checked: true }] },
    { type: "separator" },
    { id: "upload", label: "사진·파일 올리기", icon: "paperclip" },
    { id: "folder", label: "폴더 첨부", icon: "folder" },
    { id: "tab", label: "열린 탭 추가", icon: "tab" },
  ];
  const MODELS = ["GPT-5.5", "GPT-5.4", "GPT-5.4 mini", "GPT-5.3 Codex", "GPT-5.2", "GPT-5.2 Codex", "GPT-5.1", "GPT-5.1 mini", "GPT-5", "o4 mini"];
  const FULL_ITEMS = () => [
    { type: "heading", label: "구역 제목" },
    { id: "a", label: "아이콘이 있는 항목", icon: "file", hint: "Ctrl+N" },
    { id: "b", label: "고른 항목", icon: "image", role: "radio", checked: true },
    { id: "c", label: "쓸 수 없는 항목", icon: "image", disabled: true },
    { id: "d", label: "하위 메뉴가 있는 항목", icon: "folder", submenu: [{ label: "하위 항목" }] },
    { id: "e", label: "스위치 항목", type: "switch", checked: true },
    { type: "separator" },
    { id: "f", label: "바깥으로 나가는 항목", external: true },
    { id: "g", label: "삭제", icon: "trash", danger: true },
  ];

  function composerTools(opts) {
    const kids = [
      btn("ui-button ui-button--icon is-soft ui-button--sm", [ic("plus")], { "aria-label": "추가", "data-role": "kit-plus" }),
      btn("ui-tool", [ic("skip"), text("ui-tool-label", "먼저 묻기"), el("span", "ui-tool-chev", [ic("chevron-down", 12)])], { "aria-label": "확인 방식" }),
      btn("ui-tool", [ic("project"), text("ui-tool-label", "프로젝트"), el("span", "ui-tool-chev", [ic("chevron-down", 12)])], { "aria-label": "프로젝트" }),
      el("span", "ui-spacer"),
      btn("ui-tool ui-tool--model", [ic("sparkle"), text("ui-tool-label", "GPT-5.5"), el("span", "ui-tool-chev", [ic("chevron-down", 12)])], { "aria-label": "모델" }),
    ];
    if (opts.running) kids.push(btn("ui-button ui-button--solid is-round", [ic("stop")], { "aria-label": "멈추기" }));
    else kids.push(btn("ui-button ui-button--solid is-round", [ic("arrow-up")], { "aria-label": "보내기", ...(opts.empty ? { disabled: "" } : {}) }));
    return el("div", "ui-composer-tools", kids);
  }
  function chip(icon, name, sub) {
    return el("span", "ui-chip", [ic(icon), text("ui-chip-name", name), ...(sub ? [text("ui-chip-sub", sub)] : []), btn("ui-chip-close", [ic("close", 12)], { "aria-label": name + " 빼기" })]);
  }
  function imageChip(name, sub) {
    return el("span", "ui-chip ui-chip--image", [el("span", "ui-chip-thumb"), text("ui-chip-name", name), text("ui-chip-sub", sub), btn("ui-chip-close", [ic("close", 12)], { "aria-label": name + " 빼기" })]);
  }
  function composer(opts = {}) {
    const input = el("textarea", "ui-composer-input", [], { rows: "2", placeholder: opts.running ? "이어서 지시하기" : "나루에게 일을 맡기거나 무엇이든 물어보세요", "aria-label": "나루에게 보낼 글" });
    if (opts.value) input.value = opts.value;
    const kids = [];
    if (opts.chips) kids.push(el("div", "ui-composer-chips", opts.chips));
    kids.push(input, composerTools(opts));
    return el("div", "ui-composer", kids);
  }
  // A card that takes the place of the text input, with the tool row below it.
  function composerWith(card) {
    return el("div", "ui-composer", [card, composerTools({ empty: true })]);
  }

  function menus() {
    const open = el("div", "ui-kit-open", [
      M.render(document, PLUS_ITEMS(), { openSubmenu: "permission", label: "추가 메뉴" }),
      composer({ empty: true }),
    ]);
    const live = btn("ui-button ui-button--outline", [ic("sparkle"), "모델 고르기", ic("chevron-down", 12)], { "data-role": "kit-live-menu" });
    const models = MODELS.map((name, index) => ({ id: "m" + index, label: name, role: "radio", group: "model", checked: index === 0 }));
    const menu = M.create(document, {
      trigger: live, placement: "bottom-start", label: "모델",
      items: [{ type: "search", placeholder: "모델 검색", label: "모델 검색" }, ...models, { type: "separator" }, { id: "settings", label: "설정", external: true }],
    });
    live.addEventListener("click", () => menu.toggle());
    const full = M.render(document, FULL_ITEMS(), { label: "모든 항목" });
    return [
      stage([cell("메뉴를 열어 둔 모습: 입력창의 + 메뉴와 열린 권한 하위 메뉴", open)]),
      stage([el("div", "ui-kit-flow", [
        cell("눌러서 여는 메뉴: 검색 칸과 고른 표시, 키보드(↑ ↓ Home End Enter, → ←, Esc)", el("div", "ui-kit-live", [live, menu.panel])),
        cell("모든 종류의 항목", full),
      ])]),
    ];
  }

  // ---- composer ----------------------------------------------------------------------------------

  function composers() {
    return [
      stage([el("div", "ui-kit-stack", [
        cell("비어 있음: 보내기는 쓸 수 없음", el("div", "ui-kit-w-composer", [composer({ empty: true })])),
        cell("글이 있음", el("div", "ui-kit-w-composer", [composer({ value: "이번 주 회의록을 정리해서 요약해 줘" })])),
        cell("첨부 셋: 파일, 폴더, 그림", el("div", "ui-kit-w-composer", [composer({
          value: "첨부한 자료를 읽어 줘",
          chips: [chip("file", "회의 메모.md", "1.2KB"), chip("folder", "분기 보고서", "폴더"), imageChip("화면 그림.png", "640×400")],
        })])),
        cell("실행 중: 보내기 자리가 멈추기", el("div", "ui-kit-w-composer", [composer({ running: true })])),
        cell("좁은 너비(360px): 도구 줄이 아이콘만 남음", el("div", "ui-kit-w-narrow", [composer({ chips: [chip("file", "회의 메모.md", "1.2KB")] })])),
      ])]),
    ];
  }

  // ---- the three cards ---------------------------------------------------------------------------

  function choice(num, label, end, active, desc) {
    const kids = [text("ui-choice-num", num + "."), text("ui-choice-label", label)];
    if (desc) kids.push(text("ui-choice-desc", desc));
    kids.push(el("span", "ui-choice-end", end));
    return btn("ui-choice" + (active ? " is-active" : ""), kids);
  }
  function boxChoice(label, on, multiple, desc) {
    const box = el("span", "ui-choice-box" + (on ? " is-on" : ""), on ? [ic("check", 12)] : []);
    return btn("ui-choice" + (on ? " is-active" : ""), [box, text("ui-choice-label", label), ...(desc ? [text("ui-choice-desc", desc)] : [])]);
  }
  function approvalCard() {
    return el("div", "ui-composer-card", [
      para("ui-card-title", "이 동작을 허용할까요?"),
      el("div", "ui-request", [ic("file"), text("", "파일 쓰기"), text("ui-request-target", "D:\\…\\자료\\outside.txt")]),
      el("div", "ui-choices", [
        choice(1, "허용", [text("ui-kbd", "Ctrl+↵")], true),
        choice(2, "거절", [text("ui-kbd", "Esc")], false),
      ]),
      el("label", "ui-check", [el("input", "", [], { type: "checkbox" }), "이 동작은 다시 묻지 않기"]),
    ]);
  }
  function questionCard() {
    return el("div", "ui-composer-card", [
      el("div", "ui-question", [
        el("p", "ui-question-head", ["어느 색이 좋아요? ", text("", "하나만 고르기")]),
        el("div", "ui-choices", [choice(1, "빨강", [], true, "따뜻한 색"), choice(2, "파랑", [], false)]),
      ]),
      el("div", "ui-question", [
        el("p", "ui-question-head", ["무엇을 더할까요? ", text("", "여러 개 고르기")]),
        el("div", "ui-choices", [boxChoice("표", true), boxChoice("그림", false), boxChoice("요약", true, true, "맨 위에 한 문단")]),
      ]),
      el("div", "ui-card-actions", [btn("ui-button", ["건너뛰기"]), btn("ui-button ui-button--solid", ["보내기"])]),
    ]);
  }
  function confirmCard() {
    return el("div", "ui-composer-card", [
      para("ui-card-title", "메일 보내기"),
      para("ui-card-text", "김 과장에게 이번 주 회의 요약을 보냅니다. 보낸 뒤에는 취소할 수 없습니다."),
      el("div", "ui-picture", [], { role: "img", "aria-label": "보낼 화면의 미리보기 자리" }),
      el("div", "ui-card-actions", [btn("ui-button ui-button--outline", ["취소"]), btn("ui-button ui-button--solid", ["확인"])]),
    ]);
  }
  function cards() {
    return [stage([el("div", "ui-kit-flow", [
      cell("승인: 번호 선택지, 단축키 딱지, 다시 묻지 않기", el("div", "ui-kit-w-narrow", [composerWith(approvalCard())])),
      cell("질문: 질문 둘(하나만 · 여러 개)", el("div", "ui-kit-w-narrow", [composerWith(questionCard())])),
      cell("최종 확인: 제목, 설명, 그림 자리", el("div", "ui-kit-w-narrow", [composerWith(confirmCard())])),
    ])])];
  }

  // ---- conversation pieces -----------------------------------------------------------------------

  function diffLine(kind, num, code) {
    return el("div", "ui-diff-line " + kind, [text("ui-diff-num", String(num)), text("ui-diff-code", code)]);
  }
  function conversation() {
    const toolLine = (icon, label, extra) => el("div", "ui-tool-line", [ic(icon), text("", label), ...(extra || [])]);
    const flow = el("div", "ui-kit-stack ui-kit-w-conv", [
      para("ui-stamp", "오늘 오전 10:28"),
      el("div", "ui-bubble", ["example.com을 열어 제목을 읽고, 바탕 화면 폴더에 파일로 저장해 줘"]),
      btn("ui-fold", ["12초 동안 작업함", ic("chevron-right", 12)], { "aria-expanded": "false" }),
      el("div", "ui-kit-stack ui-kit-stack--tight", [
        toolLine("globe", "example.com 여는 중", [text("ui-badge ui-badge--danger", "오류")]),
        toolLine("eye", "파일 1개 읽음"),
        el("div", "ui-thumb-card", [el("div", "ui-thumb-page", [el("div", "ui-thumb-line is-title"), el("div", "ui-thumb-line"), el("div", "ui-thumb-line"), el("div", "ui-thumb-line"), el("div", "ui-thumb-line is-short")])]),
        toolLine("terminal", "명령 2개 실행함"),
        toolLine("file", "파일 쓰기", [text("ui-link", "naru-ui-test.txt"), ic("chevron-down", 12)]),
        el("div", "ui-card", [
          el("div", "ui-card-head", [text("ui-card-name", "naru-ui-test.txt"), el("span", "ui-card-end", [text("ui-diff-add", "+2"), text("ui-diff-del", "−0"), iconBtn("copy", "복사", "ui-button--sm")])]),
          el("div", "ui-diff-body", [diffLine("is-add", 1, "Example Domain"), diffLine("is-add", 2, "이 도메인은 예시에 쓰입니다"), diffLine("", 3, "")]),
        ]),
      ]),
      el("p", "ui-prose", ["제목을 읽어 ", el("code", "", ["Example Domain"]), "이라는 이름으로 저장했습니다."]),
      el("div", "", [para("ui-caption", "만든 파일"), el("div", "ui-card ui-file-card", [ic("file"), text("ui-card-name", "naru-ui-test.txt"), el("span", "ui-card-end", [btn("ui-button ui-button--outline ui-button--sm", ["열기"])])])]),
      el("div", "ui-meta", [iconBtn("copy", "답 복사", "ui-button--sm"), text("", "오전 10:30")]),
    ]);
    return [stage([flow])];
  }

  // ---- sidebar -----------------------------------------------------------------------------------

  function sidebar() {
    const row = (icon, label, cls, end) => btn("ui-row" + (cls ? " " + cls : ""), [...(icon ? [ic(icon)] : []), text("ui-row-label", label), ...(end ? [el("span", "ui-row-end", end)] : [])]);
    const side = el("nav", "ui-sidebar", [
      el("div", "ui-row ui-row-static", [text("ui-row-label", ""), iconBtn("search", "검색", "ui-button--sm"), iconBtn("sidebar", "사이드바 접기", "ui-button--sm")]),
      row("new-chat", "새 대화"),
      para("ui-section-title", "대화"),
      row(null, "이번 주 회의록 정리", "is-selected"),
      row(null, "여행 일정 짜기", "", [el("span", "ui-spinner", [], { role: "status", "aria-label": "실행 중" })]),
      row(null, "견적서 확인", "", [el("span", "ui-dot", [], { role: "img", "aria-label": "승인 대기" })]),
      row(null, "자료 폴더 정리"),
      el("div", "ui-sidebar-foot", [
        row("list", "작업", "", [text("ui-badge ui-badge--count", "2")]),
        row("clock", "루틴"),
        row("gear", "설정"),
      ]),
    ]);
    return [stage([cell("구역 제목, 새 대화, 고른 줄, 실행 중(도는 표시), 승인 대기(점), 아래의 작업 · 루틴 · 설정", side)])];
  }

  // ---- settings ----------------------------------------------------------------------------------

  function settings() {
    const option = (label, desc, selected) => btn("ui-option" + (selected ? " is-selected" : ""), [el("span", "ui-radio"), el("span", "ui-setting-text", [el("div", "ui-setting-title", [label]), el("div", "ui-setting-desc", [desc])])], { role: "radio", "aria-checked": selected ? "true" : "false" });
    const switchRow = (title, desc, on) => el("div", "ui-setting", [el("div", "ui-setting-text", [el("div", "ui-setting-title", [title]), el("div", "ui-setting-desc", [desc])]), btn("ui-switch" + (on ? " is-on" : ""), [], { role: "switch", "aria-checked": on ? "true" : "false", "aria-label": title })]);
    const col = el("div", "ui-kit-stack ui-kit-stack--loose ui-kit-w-settings", [
      el("label", "ui-field", [text("ui-field-label", "작업 이름"), el("input", "ui-input", [], { type: "text", placeholder: "예: 주간 보고 정리" }), text("ui-field-hint", "목록에 보이는 이름입니다")]),
      switchRow("알림 받기", "작업이 끝나거나 승인이 필요할 때 알립니다", true),
      switchRow("끝나면 창 앞으로 가져오기", "꺼 두면 알림만 표시합니다", false),
      el("div", "ui-kit-stack ui-kit-stack--tight", [
        option("읽기 전용", "이 작업의 폴더 안에서만 일합니다", false),
        option("가드", "다른 폴더에 접근하기 전에 묻습니다", true),
        option("전체 접근", "이 컴퓨터 어디든 읽고 쓸 수 있습니다", false),
      ]),
      el("div", "ui-kit-stack", [
        el("div", "ui-row ui-row-static", [ic("folder"), text("ui-row-label", "D:\\자료\\분기 보고서"), btn("ui-button ui-button--sm", ["빼기"])]),
        btn("ui-button ui-button--outline", [ic("plus"), "폴더 더하기…"]),
      ]),
      el("div", "ui-notice", [ic("warning"), el("div", "ui-notice-text", ["연결하지 못했습니다. 잠시 뒤 다시 시도해 주세요."]), btn("ui-button ui-button--sm", ["다시 시도"])]),
      el("div", "ui-notice ui-notice--warn", [ic("info"), el("div", "ui-notice-text", ["오늘 쓸 수 있는 한도를 모두 썼습니다. 내일 오전 9시에 다시 열립니다."])]),
    ]);
    return [stage([col])];
  }

  function iconSheet() {
    const grid = el("div", "ui-kit-icons", I.names.map((name) => el("div", "ui-kit-icon", [ic(name, 20), text("", name)])));
    return [stage([grid])];
  }

  const root = document.getElementById("kit");
  if (!root) return;
  root.appendChild(para("ui-kit-title", "나루 부품 견본"));
  root.appendChild(para("ui-kit-lead", "화면을 짜기 전에 기준(색, 글자, 간격, 모서리)과 기본 부품을 한 곳에서 봅니다. 밝은 테마와 어두운 테마가 같은 부품을 씁니다."));
  root.appendChild(section("색", swatches()));
  root.appendChild(section("글자 크기", [stage(typeScale())]));
  root.appendChild(section("단추", buttons()));
  root.appendChild(section("메뉴", menus()));
  root.appendChild(section("입력창", composers()));
  root.appendChild(section("입력창을 대신하는 카드", cards()));
  root.appendChild(section("대화 흐름", conversation()));
  root.appendChild(section("사이드바", sidebar()));
  root.appendChild(section("설정", settings()));
  root.appendChild(section("아이콘", iconSheet()));
})();
