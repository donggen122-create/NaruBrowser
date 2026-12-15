// Shared by the settings document and the protected documents' navigation.
(function (root) {
  "use strict";

  const MEMORY_PAGES = Object.freeze(["memory", "memory-history", "context-awareness", "memory-configure"]);
  const PROTECTED_PATHS = Object.freeze({
    passwords: "vault.html#settings-passwords",
    "context-awareness": "context-activity.html#settings-context",
  });
  const EXTENSIONS_LINK = Object.freeze({ label: "확장 프로그램", icon: "external", href: "settings.html#extensions" });

  /** @typedef {{id: string, label: string, icon: string, title?: string, href?: string, detail?: boolean, parent?: string, tabs?: readonly Page[], children?: readonly Page[]}} Page */
  /** @param {string} id @param {string} label @param {string} icon @param {Omit<Page, 'id'|'label'|'icon'>} options @returns {Readonly<Page>} */
  const page = (id, label, icon, options = {}) => Object.freeze({ id, label, icon, ...options });
  const group = (id, label, pages) => Object.freeze({ id, label, pages: Object.freeze(pages) });
  const MEMORY_CHILDREN = Object.freeze([
    page("memory", "개요", "list", { detail: true }),
    page("memory-history", "기록", "clock", { detail: true }),
    page("context-awareness", "상황 인식", "activity", { href: PROTECTED_PATHS["context-awareness"] }),
    page("memory-configure", "설정", "gear", { title: "메모리 설정" }),
  ]);
  const PLUGIN_TABS = Object.freeze([page("skills", "스킬", "sparkle"), page("mcp", "MCP 서버", "plug")]);
  const GROUPS = Object.freeze([
    group("browser", "시작과 화면", [page("general", "기본 및 시작", "gear"), page("appearance", "화면 및 모양", "appearance"),
      page("mini-popup", "미니 팝업", "side-panel")]),
    group("shield", "정보 보호", [page("privacy", "방패 및 개인정보", "shield"),
      page("passwords", "비밀번호 금고", "lock", { href: PROTECTED_PATHS.passwords })]),
    group("chat", "AI와 대화", [page("models", "AI 모델", "model"),
      page("agents", "에이전트 및 권한", "sparkle"), page("archived-chats", "보관된 대화", "archive")]),
    group("workspace", "작업과 기억", [page("projects", "프로젝트", "folder"), page("routines", "루틴", "clock"),
      page("memory", "기억 및 컨텍스트", "memory", { children: MEMORY_CHILDREN })]),
    group("tools", "도구 연결", [page("plugins", "스킬 및 MCP", "plug", { tabs: PLUGIN_TABS, detail: true }),
      page("channels", "채널", "chat"), page("developers", "CLI 및 개발자", "terminal")]),
  ]);
  const SITE_PERMISSIONS = page("site-permissions", "사이트 권한", "shield", { parent: "privacy" });
  const PAGES = Object.freeze({
    ...Object.fromEntries(GROUPS.flatMap(({ pages }) => pages.flatMap((entry) =>
      (entry.children || [entry]).map((child) => [child.id, child])))),
    [SITE_PERMISSIONS.id]: SITE_PERMISSIONS,
  });

  const SHORTCUTS = [
    ["new_tab", "새 탭"], ["close_tab", "탭 닫기"], ["restore_closed_tab", "닫은 탭 다시 열기"],
    ["focus_address_bar", "주소창 선택"], ["reload_page", "새로고침"], ["navigate_back", "뒤로"],
    ["navigate_forward", "앞으로"], ["find_in_page", "페이지에서 찾기"], ["find_next", "다음 일치 항목"],
    ["find_previous", "이전 일치 항목"], ["dismiss_overlay", "오버레이 닫기"], ["toggle_side_panel", "사이드 패널"],
    ["open_device_search", "기기 검색"], ["open_mini_popup", "미니 팝업"], ["switch_previous_tab", "직전 탭"],
    ["switch_split_pane", "분할 창 전환"], ["open_in_private_window", "새 비공개 창"],
  ];
  const SHORTCUT_LABELS = Object.freeze(SHORTCUTS.map(([, label]) => label));

  /** @typedef {{id: string, label: string, controlType: string, description?: string | null, searchAliases?: string[], featureCondition?: string, descriptionSlot?: string, shortcutCommand?: string}} RowSpec */
  /** @type {Array<{id: string, pageId: string, title: string|null, tabId?: string, detail?: boolean}>} */
  const sections = [];
  /** @type {Array<Readonly<{id: string, pageId: string, sectionId: string, sectionTitle: string|null, label: string, description: string|null, descriptionSlot: string|null, controlType: string, searchAliases: readonly string[], featureCondition: string|null, mountTarget: string, testId: string, tabId?: string, detail?: boolean, shortcutCommand?: string}>>} */
  const rows = [];
  /** @param {string} pageId @param {string} id @param {string|null} title @param {RowSpec[]} specs @param {string} [tabId] @param {boolean} [detail] */
  function section(pageId, id, title, specs, tabId, detail = false) {
    sections.push(Object.freeze({ id, pageId, title, tabId, detail }));
    for (const spec of specs) {
      const { id: rowId, label, controlType, description = null, descriptionSlot = null,
        searchAliases = [], featureCondition = null, shortcutCommand } = spec;
      rows.push(Object.freeze({ id: rowId, pageId, sectionId: id, sectionTitle: title, label, description,
        descriptionSlot, controlType, searchAliases: Object.freeze(searchAliases), featureCondition, detail,
        mountTarget: `settings-row-${rowId}`, testId: `settings-${rowId}`, tabId, shortcutCommand }));
    }
  }

  section("general", "default-browser", null, [
    { id: "set-default-browser", label: "기본 브라우저로 설정", controlType: "button", featureCondition: "canSetDefaultBrowser" },
  ]);
  section("general", "preferences", "기본 설정", [
    { id: "default-search-engine", label: "기본 검색 엔진", controlType: "select", description: "주소창에서 검색할 때 사용합니다.", searchAliases: ["search engine", "검색엔진"] },
    { id: "new-tab-mode", label: "새 탭 모드", controlType: "segment", description: "새 탭을 검색 또는 질문 모드로 엽니다." },
    { id: "startup-pages", label: "시작 페이지", controlType: "link", description: "브라우저를 열 때 표시할 탭과 새 탭 구성을 정합니다.", searchAliases: ["startup", "온 스타트업", "시작"] },
    { id: "screenshots", label: "스크린샷", controlType: "switch", description: "오른쪽 클릭 메뉴에서 현재 페이지를 캡처합니다.", searchAliases: ["screenshot", "화면 캡처"] },
    { id: "preferred-languages", label: "기본 언어", controlType: "modal", descriptionSlot: "preferredLanguages",
      searchAliases: ["languages"] },
    { id: "spellcheck", label: "맞춤법 검사", controlType: "switch", description: "입력할 때 맞춤법을 검사합니다.",
      searchAliases: ["spellcheck"] },
  ]);
  section("general", "browser-import", "가져오기", [
    { id: "import-bookmarks", label: "북마크 가져오기", controlType: "link", description: "다른 브라우저의 북마크를 가져옵니다." },
    { id: "import-browser", label: "다른 브라우저에서 가져오기", controlType: "link", description: "북마크, 방문 기록, 사이트 권한을 가져옵니다." },
  ]);
  section("general", "about-naru", "나루 정보", [
    { id: "browser-version", label: "브라우저", controlType: "value", descriptionSlot: "browserVersion", searchAliases: ["버전", "version"] },
    { id: "check-for-updates", label: "업데이트 확인", controlType: "button", descriptionSlot: "updateStatus", searchAliases: ["update"] },
  ]);
  section("appearance", "appearance-options", null, [
    { id: "theme", label: "테마", controlType: "select", description: "나루의 테마를 선택합니다.", searchAliases: ["theme", "다크 모드"] },
    { id: "default-zoom", label: "확대 비율", controlType: "select", searchAliases: ["zoom", "배율"] },
    { id: "default-font-size", label: "기본 글꼴 크기", controlType: "number", searchAliases: ["글꼴 크기", "font size"] },
    { id: "sidebar-bookmarks", label: "사이드바 맞춤설정", controlType: "menu", description: "탭 위에 표시할 항목을 선택합니다.", searchAliases: ["사이드바 북마크"] },
    { id: "sidebar-recent-chats", label: "사이드바의 최근 대화", controlType: "select", description: "사이드바에 표시할 최근 대화 수입니다." },
  ]);
  section("appearance", "tab-options", "탭", [
    { id: "tab-switch-order", label: "탭 전환 순서", controlType: "select", description: "탭을 전환할 때의 순서를 선택합니다.", searchAliases: ["MRU"] },
    { id: "new-tab-position", label: "새 탭 위치", controlType: "select", description: "사이드바에서 새 탭이 추가될 위치입니다." },
  ]);
  section("appearance", "keyboard-shortcuts", "키보드 단축키", [
    ...SHORTCUTS.map(([shortcutCommand, label]) => ({ id: `shortcut-${shortcutCommand.replaceAll("_", "-")}`, label, controlType: "shortcut", shortcutCommand })),
    { id: "reset-shortcuts", label: "기본값으로 복원", controlType: "button" },
    { id: "extension-shortcuts", label: "확장 실행 단축키", controlType: "link", searchAliases: ["확장 단축키"] },
  ]);
  section("privacy", "ad-blocking", "나루 방패 (광고·추적기 차단)", [
    { id: "ad-tracker-blocking", label: "광고 및 추적기 차단", controlType: "switch", searchAliases: ["adblock", "나루 방패"] },
    { id: "manage-filters", label: "필터 관리", controlType: "disclosure", descriptionSlot: "activeFilters" },
  ]);
  section("privacy", "browsing-history", "방문 기록", [
    { id: "clear-browsing-data", label: "방문 기록 삭제", controlType: "link", description: "이 프로필에서 삭제할 방문 기간을 선택합니다",
      searchAliases: ["history", "인터넷 사용 기록 삭제"] },
    { id: "view-browsing-history", label: "방문 기록 보기", controlType: "link", searchAliases: ["history"] },
  ]);
  section("privacy", "privacy-options", "개인정보", [
    { id: "site-settings", label: "사이트 설정", controlType: "link", description: "알림, 카메라, 마이크, 위치, 클립보드 권한을 관리합니다.", searchAliases: ["사이트 권한"] },
    { id: "third-party-cookies", label: "서드 파티 쿠키", controlType: "select", description: "사이트의 삽입 콘텐츠, 광고, 추적에 사용됩니다.",
      featureCondition: "thirdPartyCookies", searchAliases: ["third-party cookies", "타사 쿠키"] },
  ]);
  section("agents", "chat", "채팅", [
    { id: "tab-change-chat", label: "탭 전환 시 대화", controlType: "segment", description: "탭을 바꿀 때 새 대화를 시작하거나 현재 대화를 유지합니다." },
    { id: "follow-up-behavior", label: "후속 메시지", controlType: "segment", description: "실행 중인 작업에 메시지를 대기시키거나 바로 전달합니다.", searchAliases: ["queue", "steer", "대기열", "바로 전달"] },
    { id: "task-notifications", label: "작업 알림", controlType: "group", description: "나루가 비활성 상태일 때 작업 알림을 받습니다.", searchAliases: ["확인 요청", "작업 완료", "루틴 완료"] },
    { id: "completion-sound", label: "완료 소리", controlType: "group", description: "작업이 끝나거나 확인이 필요할 때 소리를 냅니다." },
  ]);
  section("agents", "access", "접근 권한", [
    { id: "default-permission-mode", label: "접근 권한", controlType: "segment", description: "에이전트의 읽기 및 쓰기 권한입니다.", searchAliases: ["읽기 전용", "가드", "전체 접근"] },
  ]);
  section("agents", "file-permissions", "파일 권한", [
    { id: "readable-folders", label: "읽기 허용 폴더", controlType: "list" },
    { id: "writable-folders", label: "쓰기 허용 폴더", controlType: "list" },
  ]);
  section("agents", "tool-permissions", "도구 권한", [{ id: "tool-permissions", label: "도구 권한", controlType: "list" }]);
  section("projects", "project-list", null, [
    { id: "create-project", label: "만들기", controlType: "button" },
    { id: "archived-projects", label: "보관됨", controlType: "disclosure" },
  ]);
  section("projects", "project-details", null, [
    { id: "project-appearance", label: "개인 설정", controlType: "group" },
    { id: "project-folder", label: "연결 폴더", controlType: "group", description: "이 프로젝트의 연결 폴더입니다." },
    { id: "project-instructions", label: "지침", controlType: "text" },
    { id: "project-files", label: "파일", controlType: "list" },
    { id: "project-chats", label: "대화", controlType: "list" },
    { id: "project-routines", label: "루틴", controlType: "list" },
  ], undefined, true);
  section("models", "providers", "공급자", [
    { id: "subscription-providers", label: "구독", controlType: "list", searchAliases: ["ChatGPT", "Claude"] },
    { id: "api-providers", label: "API", controlType: "list", searchAliases: ["OpenAI API", "Anthropic API", "Gemini API"] },
    { id: "local-provider", label: "로컬", controlType: "group", searchAliases: ["로컬 모델"] },
  ]);
  section("models", "work-model", "작업 모델", [
    { id: "default-model", label: "기본 모델", controlType: "select", description: "새 대화에 사용할 모델을 선택합니다.", searchAliases: ["default model"] },
  ]);
  section("plugins", "skill-list", null, [
    { id: "personal-skills", label: "내 스킬", controlType: "list", searchAliases: ["skills"] },
    { id: "builtin-skills", label: "내장 스킬", controlType: "list" },
  ], "skills");
  section("plugins", "mcp-list", null, [
    { id: "mcp-servers", label: "서버", controlType: "list", searchAliases: ["stdio", "Streamable HTTP"] },
    { id: "mcp-presets", label: "프리셋", controlType: "list" },
  ], "mcp");
  section("plugins", "skill-details", null, [
    { id: "skill-name", label: "이름", controlType: "text" },
    { id: "skill-description", label: "설명", controlType: "text" },
    { id: "skill-instructions", label: "지침", controlType: "text" },
  ], "skills", true);
  section("memory", "memory-overview", null, [
    { id: "add-memory", label: "기억 추가", controlType: "modal" },
    { id: "memory-import", label: "가져오기", controlType: "button" },
    { id: "memory-trash", label: "휴지통", controlType: "disclosure" },
  ]);
  section("memory-history", "memory-history", null, [{ id: "run-memory-cleanup", label: "지금 정리", controlType: "button" }]);
  section("memory-configure", "memory-policy", null, [
    { id: "memory-enabled", label: "메모리 사용", controlType: "switch", description: "대화에서 기억을 생성하고 사용합니다." },
    { id: "episodic-memory-enabled", label: "일화 기억 사용", controlType: "switch", featureCondition: "separateEpisodicConsent" },
    { id: "episodic-retention", label: "일화 기억 보관 기간", controlType: "select", description: "일별 관찰 기록을 보관할 기간입니다." },
  ]);
  section("context-awareness", "context-collection", "수집", [
    { id: "context-enabled", label: "상황 인식 사용", controlType: "switch", description: "허용한 사이트와 앱의 활동을 이 기기에 기록합니다." },
    { id: "context-allowlist", label: "허용 목록", controlType: "list", description: "이 목록의 사이트와 앱만 기록합니다." },
    { id: "context-ocr", label: "화면 텍스트 인식", controlType: "switch", description: "허용한 Windows 앱에서 텍스트를 읽습니다.", searchAliases: ["OCR"], featureCondition: "windowsOcrAvailable" },
  ]);
  section("context-awareness", "context-retention", null, [{ id: "context-retention", label: "보관 기간", controlType: "select", descriptionSlot: "contextRetention" }]);
  section("context-awareness", "context-history", "기록", [{ id: "clear-context-history", label: "기록 삭제", controlType: "modal" }]);
  section("passwords", "vault", "나루 금고", [
    { id: "enroll-vault", label: "금고 설정", controlType: "button", featureCondition: "vaultNeedsEnrollment" },
    { id: "unlock-vault", label: "잠금 해제", controlType: "button", description: "금고 설정을 관리하려면 잠금을 해제하세요.", featureCondition: "vaultLocked" },
    { id: "open-vault", label: "금고 열기", controlType: "link", featureCondition: "vaultUnlocked" },
    { id: "lock-vault", label: "지금 잠그기", controlType: "button", featureCondition: "vaultUnlocked" },
  ]);
  section("passwords", "password-options", "일반", [{ id: "vault-auto-lock", label: "자동 잠금", controlType: "select", description: "사용하지 않는 동안 금고를 다시 잠급니다." }]);
  section("passwords", "vault-data", "데이터 관리", [
    { id: "import-passwords", label: "가져오기", controlType: "modal", description: "다른 서비스의 비밀번호를 가져옵니다." },
    { id: "export-vault", label: "내보내기", controlType: "button", description: "암호화된 나루 백업 파일을 저장합니다." },
    { id: "restore-vault", label: "백업 복원", controlType: "modal" },
  ]);
  section("routines", "my-routines", "내 루틴", [
    { id: "create-routine", label: "만들기", controlType: "button" },
    { id: "routine-timezone", label: "시간대", controlType: "select" },
  ]);
  section("routines", "routine-details", null, [
    { id: "routine-name", label: "이름", controlType: "text" },
    { id: "routine-prompt", label: "프롬프트", controlType: "text" },
    { id: "routine-schedule", label: "일정", controlType: "group" },
    { id: "routine-project", label: "프로젝트", controlType: "select" },
    { id: "routine-access", label: "접근 권한", controlType: "select" },
    { id: "routine-run-history", label: "실행 기록", controlType: "list" },
  ], undefined, true);
  section("channels", "messengers", "메신저", [{ id: "add-channel", label: "추가", controlType: "button", searchAliases: ["Slack", "Telegram", "Discord", "일반 웹훅"] }]);
  section("channels", "channel-details", null, [
    { id: "channel-connection", label: "연결", controlType: "group" },
    { id: "channel-project", label: "프로젝트", controlType: "select" },
    { id: "channel-senders", label: "허용된 발신자", controlType: "list" },
    { id: "channel-replies", label: "답장", controlType: "list" },
    { id: "channel-disconnect", label: "연결 해제", controlType: "button" },
  ], undefined, true);
  section("developers", "naru-cli", null, [
    { id: "naru-cli", label: "나루 CLI", controlType: "card", description: "Codex와 Claude Code에서 나루 브라우저 작업을 실행합니다.", searchAliases: ["사용법 열기", "명령 복사"] },
  ]);
  section("developers", "developer-settings", "설정", [
    { id: "save-cli-sessions", label: "세션 저장", controlType: "switch", description: "CLI와 MCP에서 시작한 세션을 대화 목록에 보관합니다." },
    { id: "default-cli-profile", label: "기본 프로필", controlType: "select", description: "마지막으로 사용한 프로필 또는 지정한 프로필을 사용합니다." },
  ]);
  section("developers", "developer-mcp", "스킬 및 MCP", [
    { id: "external-mcp-enabled", label: "나루 MCP 서버 사용", controlType: "switch" },
    { id: "external-mcp-config", label: "MCP 서버 설정 방법", controlType: "disclosure", searchAliases: ["구성 복사"] },
  ]);
  section("developers", "developer-faq", "자주 묻는 질문", [
    { id: "cli-faq", label: "나루 CLI는 어떻게 사용하나요?", controlType: "faq" },
    { id: "cli-mcp-faq", label: "CLI와 MCP는 어떻게 다른가요?", controlType: "faq" },
  ]);
  section("mini-popup", "mini-popup-options", "어디서든 나루와 대화하기", [
    { id: "mini-popup-enabled", label: "미니 팝업 사용", controlType: "switch", description: "단축키로 어디서든 미니 팝업을 엽니다." },
    { id: "mini-popup-shortcut", label: "키보드 단축키", controlType: "shortcut", shortcutCommand: "open_mini_popup", featureCondition: "miniPopupEnabled" },
    { id: "reset-mini-popup-shortcut", label: "기본값으로 복원", controlType: "button", featureCondition: "miniPopupEnabled" },
  ]);
  section("archived-chats", "archived-chat-list", null, [
    { id: "archived-chat-list", label: "보관된 대화", controlType: "list", description: "보관한 대화는 삭제할 때까지 여기에 남습니다." },
  ]);

  const ROWS = Object.freeze(rows);
  const SECTIONS = Object.freeze(sections);
  const ROW_BY_ID = Object.freeze(Object.fromEntries(ROWS.map((row) => [row.id, row])));
  const FAQ_ANSWERS = Object.freeze({
    "cli-faq": "naru-cli exec로 작업을 시작하고 naru-cli sessions list로 대화를 확인합니다.",
    "cli-mcp-faq": "CLI는 터미널에서 사용합니다. MCP는 연결한 앱에서 나루 도구를 호출합니다.",
  });
  const CARD_DESCRIPTIONS = Object.freeze({ "mini-popup-options": "단축키로 나루를 열어 대화를 시작합니다." });

  /** @param {string} legacySection @param {string | null} [legacyTarget] */
  const compat = (legacySection, legacyTarget = null) => Object.freeze({ legacySection, legacyTarget });
  const COMPAT_ROUTES = Object.freeze({
    conversations: compat("conversations"), devices: compat("devices"),
    extensions: compat("extensions"), "devices-extensions": compat("devices", "extensions-panel"),
    downloads: compat("general", "durable-download-handoff"), profiles: compat("profiles"),
    import: compat("import"), migration: compat("migration"),
    "agent-controls": compat("agents"), "memory-tools": compat("memory"),
  });
  /** @type {Readonly<Record<string, {pageId: string, sectionId?: string, tabId?: string, rowId?: string}>>} */
  const ALIASES = Object.freeze({
    access: Object.freeze({ pageId: "agents", sectionId: "access" }),
    accounts: Object.freeze({ pageId: "models", sectionId: "providers" }),
    skills: Object.freeze({ pageId: "plugins", tabId: "skills" }),
    mcp: Object.freeze({ pageId: "plugins", tabId: "mcp" }),
    permissions: Object.freeze({ pageId: "privacy" }),
    "browser-data": Object.freeze({ pageId: "privacy", sectionId: "browsing-history" }),
    about: Object.freeze({ pageId: "general", sectionId: "about-naru", rowId: "browser-version" }),
  });

  /** Resolves only fixed page/section/tab identifiers. `compat` is dispatched by the legacy owner. */
  function resolveRoute(hash = "") {
    const [path, query] = String(hash).replace(/^#/, "").split("?", 2);
    const [id, subpath, target] = path.split("/");
    if (!subpath && Object.hasOwn(COMPAT_ROUTES, id)) return { kind: "compat", id, href: `settings.html#${id}`, ...COMPAT_ROUTES[id] };
    const alias = !subpath && Object.hasOwn(ALIASES, id) ? ALIASES[id] : null;
    const pageId = alias ? alias.pageId : Object.hasOwn(PAGES, id) ? id : "general";
    const entry = PAGES[pageId];
    const tabId = entry.tabs?.find((tab) => tab.id === (alias?.tabId || subpath))?.id || entry.tabs?.[0].id;
    const sectionId = alias?.sectionId || SECTIONS.find((part) => !part.detail && part.pageId === pageId && part.tabId === tabId && part.id === (entry.tabs ? target : subpath))?.id;
    const fragment = [pageId, tabId, sectionId].filter(Boolean).join("/");
    const origin = pageId === "site-permissions" ? new URLSearchParams(query).get("origin") : null;
    const suffix = origin ? `?origin=${encodeURIComponent(origin)}` : "";
    return { kind: "page", pageId, tabId, sectionId, rowId: alias?.rowId,
      href: entry.href || `settings.html#${fragment}${suffix}`, replace: Boolean(alias), ...(origin ? { origin } : {}) };
  }

  const MAX_RESULTS = 12;
  const HANGUL_TRAILING = "\u0000ᄀᄁᆪᄂᆬᆭᄃᄅᆰᆱᆲᆳᆴᆵᆶᄆᄇᆹᄉᄊᄋᄌᄎᄏᄐᄑᄒ";
  /** Restores a trailing consonant after compatibility Jamo normalization, then folds accents. */
  function normalizeSearch(text = "") {
    return String(text).normalize("NFKC").replace(/([가-힣])([ᄀ-ᄒ])(?![ᅡ-ᅵ])/g, (match, syllable, lead) => {
      const trailing = HANGUL_TRAILING.indexOf(lead);
      const base = syllable.charCodeAt(0);
      return trailing > 0 && (base - 0xac00) % 28 === 0 ? String.fromCharCode(base + trailing) : match;
    }).normalize("NFD").replace(/\p{M}+/gu, "").normalize("NFC").toLowerCase().trim().replace(/\s+/g, " ");
  }

  function matchScore(word, value) {
    if (word === value) return 120;
    const words = value.split(/[^\p{L}\p{N}]+/u);
    if (words.includes(word)) return 105;
    if (value.startsWith(word)) return 90 - Math.min(value.length - word.length, 20) * 0.25;
    if (words.some((part) => part.startsWith(word))) return 80;
    const offset = value.indexOf(word);
    return offset < 0 ? 0 : 65 - Math.min(offset, 20) * 0.5;
  }

  const pagePath = (pageId, tabId) => {
    const entry = PAGES[pageId];
    const tab = entry.tabs?.find((candidate) => candidate.id === tabId);
    if (tab) return `${entry.label} / ${tab.label}`;
    if (MEMORY_PAGES.includes(pageId)) return `기억 및 컨텍스트 / ${entry.label}`;
    return entry.label;
  };
  /** @type {ReadonlyArray<{id: string, kind: string, title: string, pageId: string, tabId?: string, sectionId?: string, rowId?: string, path: string, aliases?: readonly string[], description?: string, featureCondition?: string|null}>} */
  const searchItems = Object.freeze([
    ...Object.values(PAGES).map((entry) => ({ id: entry.id, kind: "page", title: entry.title || entry.label,
      pageId: entry.id, path: pagePath(entry.id) })),
    ...PLUGIN_TABS.map((tab) => ({ id: `plugins-${tab.id}`, kind: "tab", title: tab.label, pageId: "plugins",
      tabId: tab.id, path: pagePath("plugins", tab.id) })),
    ...SECTIONS.filter((part) => part.title && !part.detail).map((part) => ({ id: part.id, kind: "section", title: part.title,
      pageId: part.pageId, sectionId: part.id, tabId: part.tabId, path: pagePath(part.pageId, part.tabId) })),
    ...ROWS.filter((row) => !row.detail).map((row) => ({ id: row.id, kind: "row", title: row.label, pageId: row.pageId, sectionId: row.sectionId,
      tabId: row.tabId, rowId: row.id, path: pagePath(row.pageId, row.tabId), aliases: row.searchAliases,
      description: row.description || "", featureCondition: row.featureCondition })),
  ].map((item) => Object.freeze(item)));
  const index = searchItems.map((item) => {
    /** @type {Array<[string, number]>} */
    const fields = [[normalizeSearch(item.title), 3], [normalizeSearch(item.path), 1.5], [normalizeSearch(item.description), 1]];
    for (const alias of item.aliases || []) fields.push([normalizeSearch(alias), 2]);
    return { item, fields };
  });

  /** Returns destinations only. Dynamic row text is never indexed. */
  function search(query, isAvailable = (condition) => true) {
    const words = normalizeSearch(query).split(" ").filter(Boolean);
    if (!words.length) return [];
    const hits = [];
    for (const [order, { item, fields }] of index.entries()) {
      if (item.featureCondition && !isAvailable(item.featureCondition)) continue;
      const scores = words.map((word) => Math.max(...fields.map(([value, weight]) => matchScore(word, value) * weight)));
      if (scores.every(Boolean)) hits.push({ item, order, score: scores.reduce((sum, score) => sum + score, 0) });
    }
    return hits.sort((a, b) => b.score - a.score || a.order - b.order).slice(0, MAX_RESULTS).map(({ item }) => item);
  }

  /**
   * Maps a host preference state object to a UI support status, or null if invalid.
   * @param {{supported?: boolean, reason?: string} | null | undefined} state
   * @returns {{status: "supported"} | {status: "unsupported"} | {status: "managed" | "no-dictionary", reason: string} | null}
   */
  function preferenceSupport(state) {
    if (state?.supported === true) return { status: "supported" };
    switch (state?.reason) {
      case "managed": return { status: "managed", reason: "관리 정책에 따라 변경할 수 없습니다." };
      case "no_dictionaries": return { status: "no-dictionary", reason: "사용 가능한 맞춤법 사전이 없습니다." };
      case "unsupported":
      case "unregistered":
      case "type_mismatch":
      case "unsupported_value": return { status: "unsupported" };
      default: return null;
    }
  }

  const MINI_POPUP_STORAGE_KEY = "naru.settings.miniPopupEnabled";
  const MINI_POPUP_SEQ_KEY = "naru.settings.miniPopupEnabled.seq";

  /** @param {Storage | null | undefined} storage */
  function readMiniPopupRaw(storage) {
    try {
      const raw = storage?.getItem?.(MINI_POPUP_STORAGE_KEY);
      return typeof raw === "string" ? raw : "";
    } catch {
      return "";
    }
  }

  /** @param {Storage | null | undefined} storage */
  function readMiniPopupSeq(storage) {
    try {
      const raw = storage?.getItem?.(MINI_POPUP_SEQ_KEY);
      return typeof raw === "string" ? raw : "";
    } catch {
      return "";
    }
  }

  /** @param {Storage | null | undefined} storage */
  function readMiniPopupMirror(storage) {
    return readMiniPopupRaw(storage) === "1";
  }

  /** @param {Storage | null | undefined} storage @param {boolean} value */
  function writeMiniPopupMirror(storage, value) {
    try {
      if (!storage?.setItem) return;
      const prevSeq = Number.parseInt(readMiniPopupSeq(storage), 10);
      const nextSeq = Number.isFinite(prevSeq) && prevSeq >= 0 ? prevSeq + 1 : 1;
      storage.setItem(MINI_POPUP_SEQ_KEY, String(nextSeq));
      storage.setItem(MINI_POPUP_STORAGE_KEY, value ? "1" : "0");
    } catch { /* storage disabled */ }
  }

  /**
   * Creates a shared state-backed feature-availability store for rendering and search indexing.
   * @param {{
   *   canSetDefaultBrowser?: boolean,
   *   separateEpisodicConsent?: boolean,
   *   miniPopupEnabled?: boolean,
   *   thirdPartyCookies?: boolean,
   *   vaultNeedsEnrollment?: boolean,
   *   vaultLocked?: boolean,
   *   vaultUnlocked?: boolean,
   *   windowsOcrAvailable?: boolean
   * }} [initial]
   * @param {Storage | null} [storage]
   */
  function createAvailability(initial = {}, storage = null) {
    const state = {
      canSetDefaultBrowser: Boolean(initial.canSetDefaultBrowser),
      separateEpisodicConsent: initial.separateEpisodicConsent !== false,
      miniPopupEnabled: typeof initial.miniPopupEnabled === "boolean"
        ? initial.miniPopupEnabled
        : readMiniPopupMirror(storage),
      thirdPartyCookies: initial.thirdPartyCookies !== false,
      vaultNeedsEnrollment: Boolean(initial.vaultNeedsEnrollment),
      vaultLocked: Boolean(initial.vaultLocked),
      vaultUnlocked: Boolean(initial.vaultUnlocked),
      windowsOcrAvailable: Boolean(initial.windowsOcrAvailable),
    };
    /** @type {Record<string, number>} */
    const versions = Object.fromEntries(Object.keys(state).map((key) => [key, 0]));
    /** @param {string} condition @returns {number | string} */
    const tokenFor = (condition) => {
      if (!Object.hasOwn(versions, condition)) return 0;
      if (condition === "miniPopupEnabled" && storage) {
        return `${versions.miniPopupEnabled}:${readMiniPopupSeq(storage)}:${readMiniPopupRaw(storage)}`;
      }
      return versions[condition];
    };
    return {
      /** @param {string} condition */
      isAvailable(condition) {
        return Object.hasOwn(state, condition) ? state[condition] : false;
      },
      /**
       * @overload
       * @param {string} condition
       * @returns {number | string}
       */
      /**
       * @overload
       * @returns {Record<string, number | string>}
       */
      /** @param {string} [condition] @returns {any} */
      version(condition) {
        if (typeof condition === "string") return tokenFor(condition);
        return Object.fromEntries(Object.keys(versions).map((key) => [key, tokenFor(key)]));
      },
      /** @param {keyof typeof state} condition @param {boolean} value @param {{ ifUnchangedSince?: number | string }} [options] */
      set(condition, value, options) {
        if (!Object.hasOwn(state, condition)) return false;
        if (options && options.ifUnchangedSince !== undefined && tokenFor(condition) !== options.ifUnchangedSince) {
          if (condition === "miniPopupEnabled" && storage) {
            const live = readMiniPopupMirror(storage);
            if (state.miniPopupEnabled !== live) {
              state.miniPopupEnabled = live;
              versions.miniPopupEnabled += 1;
              return true;
            }
          }
          return false;
        }
        versions[condition] += 1;
        const next = Boolean(value);
        if (condition === "miniPopupEnabled") writeMiniPopupMirror(storage, next);
        if (state[condition] === next) return false;
        state[condition] = next;
        return true;
      },
      /**
       * @param {{ mini_popup_enabled?: boolean, settings?: { mini_popup_enabled?: boolean }, third_party_cookies?: { supported?: boolean, reason?: string } } | null | undefined} reply
       * @param {{ versions?: Record<string, number | string> }} [options]
       */
      applyControls(reply, options) {
        let changed = false;
        const expectedVersions = options?.versions;
        const mini = typeof reply?.mini_popup_enabled === "boolean"
          ? reply.mini_popup_enabled
          : typeof reply?.settings?.mini_popup_enabled === "boolean"
            ? reply.settings.mini_popup_enabled
            : null;
        if (mini !== null && this.set(
          "miniPopupEnabled",
          mini,
          expectedVersions?.miniPopupEnabled !== undefined
            ? { ifUnchangedSince: expectedVersions.miniPopupEnabled }
            : undefined,
        )) changed = true;
        const cookie = preferenceSupport(reply?.third_party_cookies);
        if (cookie && this.set(
          "thirdPartyCookies",
          cookie.status !== "unsupported",
          expectedVersions?.thirdPartyCookies !== undefined
            ? { ifUnchangedSince: expectedVersions.thirdPartyCookies }
            : undefined,
        )) changed = true;
        return changed;
      },
      /** @param {{ key?: string | null, newValue?: string | null } | null | undefined} [event] */
      syncStorage(event) {
        if (!storage) return false;
        if (event && event.key !== null && event.key !== MINI_POPUP_STORAGE_KEY) return false;
        versions.miniPopupEnabled += 1;
        const next = readMiniPopupMirror(storage);
        if (state.miniPopupEnabled === next) return false;
        state.miniPopupEnabled = next;
        return true;
      },
    };
  }

  const api = Object.freeze({ GROUPS, PAGES, ROWS, ROW_BY_ID, SECTIONS, MEMORY_PAGES, MEMORY_CHILDREN, PLUGIN_TABS,
    PROTECTED_PATHS, EXTENSIONS_LINK, SHORTCUT_LABELS, FAQ_ANSWERS, CARD_DESCRIPTIONS, COMPAT_ROUTES, ALIASES,
    resolveRoute, normalizeSearch, matchScore, search, MAX_RESULTS, preferenceSupport, createAvailability });
  if (typeof module === "object" && module.exports) module.exports = api;
  else (/** @type {any} */ (root)).NaruSettingsCatalog = api;
})(globalThis);
