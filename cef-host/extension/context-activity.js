(function (root) {
  'use strict';

  const r = /** @type {any} */ (root);

  const SOURCE_LIMIT = 32;
  const DAY_MS = 86_400_000;
  const SOURCES = {
    domain: { key: 'domains', label: '도메인', example: 'example.com' },
    app: { key: 'apps', label: '앱', example: 'notepad.exe' },
  };
  const DELETE_LABELS = { today: '오늘(UTC)', '7d': '오늘(UTC)을 포함한 최근 7일', all: '모든 날짜' };
  const DELETE_CHOICES = { today: '오늘', '7d': '최근 7일', all: '전체 기록' };
  const RETENTION_CHOICES = [1, 7, 30].map((days) => ({ id: String(days), label: `${days}일` }));
  const SETTINGS_HASH = '#settings-context';

  /**
   * @typedef {object} SettingsContext
   * @property {Pick<typeof import('./settings-ui.js'), 'createRow' | 'createSwitch' | 'createSelect' | 'createModal'>} ui
   * @property {typeof import('./settings-catalog.js').ROW_BY_ID} rows
   * @property {HTMLElement} main
   * @property {(id: string) => HTMLElement} section
   * @property {AbortSignal} signal
   * @property {(cleanup: () => void) => void} own
   * @property {Window} win
   * @property {(available: boolean) => void} setOcrAvailable
   */
  /** @typedef {{ success?: string, savedDraft?: boolean }} MutationOptions */
  /** @typedef {(text: string, error: boolean) => void} MutationFeedback */

  function configuration(view) {
    return { domains: [...view.domains], apps: [...view.apps], retention_days: view.retention_days };
  }

  function sameSources(left, right) {
    return left.length === right.length && left.every((name) => right.includes(name));
  }

  // Carry only the user's edits forward when another settings page changes the saved configuration.
  function rebaseDraft(previous, draft, next) {
    const carry = (key) => {
      const removed = previous[key].filter((name) => !draft[key].includes(name));
      const added = draft[key].filter((name) => !previous[key].includes(name));
      return [...new Set([...next[key].filter((name) => !removed.includes(name)), ...added])];
    };
    return {
      domains: carry('domains'),
      apps: carry('apps'),
      retention_days: draft.retention_days === previous.retention_days ? next.retention_days : draft.retention_days,
    };
  }

  function sourceName(kind, value) {
    const trimmed = value.trim();
    if (kind === 'app') {
      const name = trimmed.toLowerCase();
      if (name.length <= 4 || name.startsWith('.') || !name.endsWith('.exe') || /[<>:"/\\|?*\p{Cc}]/u.test(name)) return null;
      const utf8 = new TextEncoder();
      return utf8.encode(trimmed).length <= 255 && utf8.encode(name).length <= 255 ? name : null;
    }
    if (/[^\x00-\x7f]/u.test(trimmed)) return null;
    const name = trimmed.replace(/\.$/u, '').toLowerCase();
    const labels = name.split('.');
    if (labels.length === 4 && labels.every((label) => /^(?:0|[1-9]\d{0,2})$/u.test(label) && Number(label) <= 255)) return name;
    if (/^(?:\d+|0x[0-9a-f]*)$/u.test(labels.at(-1))) return null;
    return name.length <= 253 && labels.every((label) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/u.test(label)) ? name : null;
  }

  /**
   * @param {(text: string) => boolean | Promise<boolean>} [openReviewDraft]
   * @param {SettingsContext | null} [settings]
   */
  function mount(doc, api, chrome, openReviewDraft = (text) => root.NaruActivityDraft.open(chrome, text), settings = null) {
    const get = (id) => doc.getElementById(`activity-${id}`);
    const dialog = get('confirm');
    const edit = Object.fromEntries(Object.entries(SOURCES).map(([kind, source]) => [kind, {
      ...source, form: get(`${kind}-form`), input: get(`${kind}-input`), action: get(`add-${kind}`),
      cancel: get(`cancel-${kind}`), list: get(source.key), empty: get(`${source.key}-empty`), target: null,
    }]));
    const retention = get('retention');
    const status = get('status');
    const toggle = get('toggle');
    const retry = get('retry');
    const save = get('save');
    const reset = get('reset');
    const refresh = get('refresh');
    const reviewApi = typeof module === 'object' && module.exports ? require('./activity-review.js') : root.NaruActivityReview;
    const review = settings ? null : reviewApi.mount(doc, () => request({ op: 'view' }), openReviewDraft);
    const summaryApi = typeof module === 'object' && module.exports ? require('./activity_summary.js') : root.NaruActivitySummary;
    const summaryMount = get('summary-mount');
    const summaryCtrl =
      !settings && summaryMount && summaryApi && typeof api?.activityDigest === 'function'
        ? summaryApi.createActivitySummaryController({
            win: root,
            doc,
            container: summaryMount,
            requestDigest: (payload) => api.activityDigest(payload),
            requestSettings: (payload) =>
              typeof api?.contextActivity === 'function'
                ? api.contextActivity(payload)
                : api('POST', '/v1/context-activity', payload).then((res) => res?.json ?? res),
            getRevision: () => (view && typeof view.revision === 'string' ? view.revision : null),
            onSettingsChanged: (nextView) => {
              if (nextView && typeof nextView.revision === 'string' && Array.isArray(nextView.domains)) {
                applyView(nextView, false);
              }
            },
            onSendDraft: (text) => openReviewDraft(text),
          })
        : null;
    if (summaryCtrl) {
      void summaryCtrl.refreshOcrSettings?.();
    }
    const collectionMessage = get('collection-message');
    const settingsMessage = get('settings-message');
    const reportMessage = get('report-message');
    const deleteButtons = Object.keys(DELETE_LABELS).map((range) => [range, get(`delete-${range}`)]);
    let view = null;
    let draft = null;
    let pending = false;
    let current = false;
    let confirmation = null;
    // Visibility refreshes and late replies belong to the mounted protected page.
    const disposed = () => settings?.signal.aborted;
    const settingsControls = settings ? makeSettingsControls() : null;
    const collectionFeedback = settingsControls
      ? (text) => settingsControls.enabledRow.setError(text || collectionIssue(view))
      : (text, error) => message(collectionMessage, text, error);
    const settingsFeedback = (text, error) => message(settingsMessage, text, error);
    const reportFeedback = (text, error) => message(reportMessage, text, error);

    function message(element, text, error = false) {
      if (element.textContent !== text) element.textContent = text;
      if (error) element.setAttribute('data-error', '');
      else element.removeAttribute('data-error');
    }

    function makeSettingsControls() {
      const { ui, rows, main, section, own, win, setOcrAvailable } = /** @type {SettingsContext} */ (settings);
      const loadState = doc.createElement('div');
      loadState.className = 'activity-load-state';
      loadState.hidden = true;
      const loadStatus = doc.createElement('p');
      loadStatus.className = 'sync-status';
      loadStatus.setAttribute('role', 'status');
      const loadRetry = action('다시 시도', () => load());
      loadState.append(loadStatus, loadRetry);
      main.appendChild(loadState);

      const collection = section('context-collection');
      const card = doc.createElement('div');
      card.className = 'ui-settings-card';
      collection.appendChild(card);
      const enabled = ui.createSwitch(doc, {
        label: rows['context-enabled'].label, disabled: true,
        async onChange(next) {
          await setEnabled(next);
          return Boolean(view?.enabled);
        },
      });
      const enabledRow = addRow(card, 'context-enabled', enabled.el);

      const editorBody = doc.createElement('div');
      editorBody.className = 'activity-settings-editor';
      editorBody.append(get('source-editor'), get('editor-actions'));
      save.textContent = '저장';
      reset.textContent = '취소';
      const allowlist = action('편집', () => editor.open(allowlist));
      addRow(card, 'context-allowlist', allowlist);
      const editor = ui.createModal(doc, {
        title: rows['context-allowlist'].label, body: editorBody, cancelLabel: '닫기',
      });
      main.appendChild(editor.el);

      const ocr = ui.createSwitch(doc, {
        label: rows['context-ocr'].label, disabled: true,
        async onChange(next) {
          if (view?.ocr_available === true) {
            await mutate({ op: 'set_ocr_enabled', enabled: next, revision: view.revision }, ocrRow.setError);
          }
          return Boolean(view?.ocr_enabled);
        },
      });
      function requireOcrActivation(event) {
        if (!summaryApi.isTrustedActivation(event, win)) event.stopImmediatePropagation();
      }
      for (const type of ['click', 'pointerup']) {
        ocr.el.addEventListener(type, requireOcrActivation, true);
        own(() => ocr.el.removeEventListener(type, requireOcrActivation, true));
      }
      const ocrRow = ui.createRow(doc, rows['context-ocr'], { control: ocr.el });

      const storage = section('context-retention');
      const retentionSelect = ui.createSelect(doc, {
        label: rows['context-retention'].label, choices: RETENTION_CHOICES, value: '', disabled: true,
        onChange(days) {
          if (pending || !current) return;
          retentionRow.setError(null);
          const next = { ...configuration(view), retention_days: Number(days) };
          return configure(next, retentionRow.setError);
        },
      });
      const retentionRow = addRow(storage, 'context-retention', retentionSelect.el);

      const history = section('context-history');
      const deleteBody = doc.createElement('fieldset');
      deleteBody.className = 'activity-delete-ranges';
      const legend = doc.createElement('legend');
      legend.className = 'ui-sr-only';
      legend.textContent = '삭제할 기간';
      deleteBody.appendChild(legend);
      const rangeInputs = Object.entries(DELETE_CHOICES).map(([range, name]) => {
        const label = doc.createElement('label');
        const input = doc.createElement('input');
        input.type = 'radio';
        input.name = 'activity-delete-range';
        label.append(input, doc.createTextNode(name));
        deleteBody.appendChild(label);
        return { range, input };
      });
      const deleteWarning = doc.createElement('p');
      deleteWarning.className = 'sync-muted';
      deleteWarning.textContent = '날짜는 UTC 기준입니다. 삭제한 기록은 복구할 수 없습니다.';
      deleteBody.appendChild(deleteWarning);
      let deleteRevision;
      const deleteAction = action('기록 삭제', () => {
        if (pending || !current) return;
        deleteRevision = view.revision;
        deleteRow.setError(null);
        for (const { input, range } of rangeInputs) input.checked = range === 'today';
        deleteModal.open(deleteAction);
      });
      const deleteRow = addRow(history, 'clear-context-history', deleteAction);
      const deleteModal = ui.createModal(doc, {
        title: rows['clear-context-history'].label, body: deleteBody, danger: true, confirmLabel: '삭제',
        async onConfirm() {
          const selected = rangeInputs.find(({ input }) => input.checked);
          if (selected) await mutate({ op: 'delete', range: selected.range, revision: deleteRevision }, deleteRow.setError);
        },
      });
      main.appendChild(deleteModal.el);
      for (const control of [enabled, editor, ocr, retentionSelect, deleteModal]) own(control.dispose);

      function action(label, run) {
        const button = doc.createElement('button');
        button.type = 'button';
        button.className = 'ui-button ui-button--outline';
        button.textContent = label;
        button.addEventListener('click', run);
        return button;
      }
      function addRow(parent, id, control) {
        const row = ui.createRow(doc, rows[id], { control });
        parent.appendChild(row.el);
        return row;
      }
      function setView(next) {
        enabled.setValue(next.enabled);
        enabledRow.setError(collectionIssue(next));
        ocr.setValue(next.ocr_enabled === true);
        const ocrAvailable = next.ocr_available === true;
        setOcrAvailable(ocrAvailable);
        if (ocrAvailable) {
          if (!ocrRow.el.parentNode) card.appendChild(ocrRow.el);
        } else if (ocrRow.el.parentNode) card.removeChild(ocrRow.el);
        retentionSelect.setValue(String(next.retention_days));
        retentionRow.setDescription(`${next.retention_days}일`);
      }
      function setWritable(canWrite) {
        enabled.setDisabled(!canWrite);
        allowlist.disabled = !canWrite;
        ocr.setDisabled(!canWrite);
        retentionSelect.trigger.disabled = !canWrite;
        deleteAction.disabled = !canWrite;
        loadRetry.disabled = pending;
      }
      function showLoadError(text) {
        message(loadStatus, text, Boolean(text));
        loadState.hidden = !text;
      }
      return { enabledRow, editor, setView, setWritable, showLoadError };
    }

    function collectionIssue(state) {
      if (state.error) return state.error;
      if (!state.enabled || state.collecting) return '';
      return state.busy ? '다른 나루 프로필이 수집 중입니다.' : '수집을 시작하지 못했습니다.';
    }

    function dirty() {
      return draft && (draft.retention_days !== view.retention_days ||
        !sameSources(draft.domains, view.domains) || !sameSources(draft.apps, view.apps));
    }

    function inputPending() {
      return Object.values(edit).find((field) => field.target !== null || field.input.value.trim());
    }

    function renderControls() {
      const canWrite = current && !pending;
      if (settingsControls) {
        settingsControls.setWritable(canWrite);
      } else {
        toggle.disabled = !canWrite;
        toggle.textContent = view?.enabled ? '수집 일시 중지' : '수집 시작';
        retry.disabled = !canWrite;
        retry.hidden = !view?.enabled || view.collecting;
        refresh.disabled = pending;
        get('review').disabled = !canWrite || !view?.days.length;
        retention.disabled = pending || !draft;
        for (const [, button] of deleteButtons) button.disabled = !canWrite;
      }
      save.disabled = !canWrite || (!dirty() && !inputPending());
      reset.disabled = pending || (!dirty() && !inputPending());
      for (const field of Object.values(edit)) {
        field.input.disabled = pending || !draft;
        field.action.disabled = pending || !draft;
        field.cancel.disabled = pending;
        field.cancel.hidden = field.target === null;
        field.action.textContent = field.target === null ? `${field.label} 추가` : '편집 적용';
        for (const button of field.list.querySelectorAll('button')) button.disabled = pending;
      }
    }

    function beginEdit(field, name) {
      field.target = name;
      field.input.value = name;
      message(settingsMessage, '');
      renderControls();
      field.input.focus();
      field.input.select();
    }

    function clearInput(field) {
      field.target = null;
      field.input.value = '';
    }

    function renderSources(field) {
      const names = draft[field.key];
      const rows = names.map((name) => {
        const row = doc.createElement('li');
        const label = doc.createElement('span');
        label.textContent = name;
        const button = (text, run) => {
          const element = doc.createElement('button');
          element.type = 'button';
          element.className = 'sync-button';
          element.textContent = text;
          element.setAttribute('aria-label', `${name} ${text}`);
          element.addEventListener('click', run);
          return element;
        };
        row.append(label, button('편집', () => beginEdit(field, name)), button('빼기', () => {
          draft[field.key] = draft[field.key].filter((item) => item !== name);
          if (field.target === name) clearInput(field);
          renderSources(field);
          renderControls();
          field.input.focus();
        }));
        return row;
      });
      field.list.replaceChildren(...rows);
      field.list.hidden = !names.length;
      field.empty.hidden = !!names.length;
    }

    function renderView() {
      const state = view.collecting ? '이 프로필에서 수집 중입니다.' : view.busy ?
        '다른 나루 프로필이 수집 중입니다. 그 프로필에서 수집을 일시 중지한 뒤 이곳에서 다시 시도할 수 있습니다.' :
        view.enabled ? '수집을 시작하지 못했습니다. 다시 시도할 수 있습니다.' : '수집이 꺼져 있습니다.';
      message(status, view.error ? `${state} ${view.error}` : state, !!view.error);
      const counts = new Intl.NumberFormat('ko-KR');
      const rows = view.days.flatMap(({ day, entries }) => {
        const date = new Date(day * DAY_MS).toISOString().slice(0, 10);
        return entries.map(({ kind, name, count }) => {
          const row = doc.createElement('tr');
          for (const value of [date, kind === 'domain' ? '사이트' : 'Windows 앱', name, counts.format(count)]) {
            const cell = doc.createElement('td');
            cell.textContent = value;
            row.appendChild(cell);
          }
          return row;
        });
      });
      get('summary-rows').replaceChildren(...rows);
      get('summary').hidden = !rows.length;
      get('summary-empty').textContent = '저장된 활성화 기록이 없습니다.';
      get('summary-empty').hidden = !!rows.length;
    }

    function applyView(next, savedDraft) {
      const previousDraft = draft;
      draft = draft && !savedDraft ? rebaseDraft(view, draft, next) : configuration(next);
      view = next;
      current = true;
      summaryCtrl?.syncSettingsState?.(next);
      if (!settings) retention.value = String(draft.retention_days);
      for (const field of Object.values(edit)) {
        if (field.target !== null && !draft[field.key].includes(field.target)) field.target = null;
        if (!previousDraft || !sameSources(previousDraft[field.key], draft[field.key])) renderSources(field);
      }
      if (settingsControls) {
        settingsControls.showLoadError('');
        settingsControls.setView(next);
      } else {
        renderView();
      }
    }

    async function request(body) {
      const json = typeof api?.contextActivity === 'function'
        ? await api.contextActivity(body)
        : (await api('POST', '/v1/context-activity', body))?.json;
      if (!json?.ok || typeof json.revision !== 'string') {
        throw new Error(json?.error || '상황 인식 서비스에 연결하지 못했습니다.');
      }
      return json;
    }

    async function load(showFeedback = false) {
      if (pending || doc.hidden || disposed()) return;
      pending = true;
      renderControls();
      try {
        const next = await request({ op: 'view' });
        if (disposed()) return;
        applyView(next, false);
        if (showFeedback) message(reportMessage, '집계를 새로 불러왔습니다.');
      } catch {
        if (disposed()) return;
        current = false;
        if (settingsControls) {
          settingsControls.showLoadError('상황 인식 정보를 불러오지 못했습니다.');
        } else {
          const text = '상황 인식 정보를 불러오지 못했습니다. 새로 고침을 눌러 다시 시도해 주세요.';
          message(view ? reportMessage : status, text, true);
          if (!view) get('summary-empty').textContent = '집계를 불러오지 못했습니다.';
        }
      } finally {
        pending = false;
        if (!disposed()) renderControls();
      }
    }

    /**
     * @param {Record<string, unknown>} body
     * @param {MutationFeedback} feedback
     * @param {MutationOptions} [options]
     */
    async function mutate(body, feedback, { success = '', savedDraft = false } = {}) {
      if (pending || !current || disposed()) return false;
      pending = true;
      renderControls();
      try {
        const next = await request(body);
        try {
          Promise.resolve(chrome.runtime.sendMessage({ type: 'naru-context-activity-changed' })).catch(() => {});
        } catch { /* the worker may be restarting */ }
        if (disposed()) return false;
        applyView(next, savedDraft);
        feedback(success, false);
        return true;
      } catch (error) {
        if (disposed()) return false;
        current = false;
        try {
          const next = await request({ op: 'view' });
          if (disposed()) return false;
          applyView(next, false);
        } catch { /* require a refresh before another mutation */ }
        if (disposed()) return false;
        if (settingsControls) {
          feedback(error.message, true);
          if (!current) settingsControls.showLoadError('현재 설정을 불러오지 못했습니다.');
        } else {
          feedback(current ? `${error.message} 현재 설정을 불러왔습니다. 필요한 경우 다시 시도해 주세요.` :
            '요청 결과를 확인하지 못했습니다. 새로 고침을 눌러 현재 설정을 확인해 주세요.', true);
        }
        return false;
      } finally {
        pending = false;
        if (!disposed()) renderControls();
      }
    }

    function confirm(title, detail, label, run) {
      if (dialog.open) return;
      confirmation = run;
      dialog.returnValue = '';
      get('confirm-title').textContent = title;
      get('confirm-detail').textContent = detail;
      get('confirm-accept').textContent = label;
      dialog.showModal();
    }

    function finishConfirmation() {
      const run = confirmation;
      confirmation = null;
      if (dialog.returnValue === 'accept') return run?.();
    }
    dialog.addEventListener('close', finishConfirmation);
    settings?.own(() => {
      dialog.removeEventListener('close', finishConfirmation);
      if (dialog.open) dialog.close();
    });

    for (const [kind, field] of Object.entries(edit)) {
      field.form.addEventListener('submit', (event) => {
        event.preventDefault();
        if (!draft || pending) return;
        const name = sourceName(kind, field.input.value);
        const names = draft[field.key];
        if (!name) {
          message(settingsMessage, kind === 'domain' ? `사이트 주소에서 도메인만 입력해 주세요. 예시 ${field.example}` :
            `경로 없이 .exe로 끝나는 파일 이름을 입력해 주세요. 예시 ${field.example}`, true);
          field.input.focus();
          return;
        }
        if (name !== field.target && names.includes(name)) {
          message(settingsMessage, '허용 목록에 이미 있는 이름입니다.', true);
          return;
        }
        if (field.target === null && names.length >= SOURCE_LIMIT) {
          message(settingsMessage, `${field.label}은 최대 ${SOURCE_LIMIT}개까지 추가할 수 있습니다.`, true);
          return;
        }
        draft[field.key] = field.target === null ? [...names, name] : names.map((item) => item === field.target ? name : item);
        clearInput(field);
        renderSources(field);
        renderControls();
        message(settingsMessage, dirty() ? '허용 목록 변경을 적용하려면 설정을 저장하세요.' : '');
        field.input.focus();
      });
      field.cancel.addEventListener('click', () => {
        clearInput(field);
        renderControls();
        field.input.focus();
      });
      field.input.addEventListener('input', renderControls);
    }

    reset.addEventListener('click', () => {
      if (pending || !view) return;
      draft = configuration(view);
      if (!settings) retention.value = String(draft.retention_days);
      for (const field of Object.values(edit)) {
        clearInput(field);
        renderSources(field);
      }
      message(settingsMessage, '저장하지 않은 변경을 취소했습니다.');
      renderControls();
    });

    /**
     * @param {ReturnType<typeof configuration>} next
     * @param {MutationFeedback} feedback
     * @param {MutationOptions} [options]
     */
    function configure(next, feedback, { success, savedDraft } = {}) {
      const details = [];
      const removed = [
        ...view.domains.filter((name) => !next.domains.includes(name)),
        ...view.apps.filter((name) => !next.apps.includes(name)),
      ];
      if (removed.length) details.push(`허용 목록에서 빠지는 항목의 기록이 모두 삭제됩니다.\n${removed.join(', ')}`);
      if (next.retention_days < view.retention_days) details.push(`새 보관 기간(${next.retention_days}일) 이전의 기록이 삭제됩니다.`);
      const body = { op: 'configure', revision: view.revision, ...configuration(next) };
      const run = async () => {
        const saved = await mutate(body, feedback, { success, savedDraft });
        if (saved && savedDraft) settingsControls?.editor.close();
      };
      if (details.length) {
        confirm('기록을 삭제하고 설정을 저장할까요?', `${details.join('\n\n')}\n\n삭제한 기록은 복구할 수 없습니다.`, '삭제하고 저장', run);
      } else return run();
    }

    save.addEventListener('click', () => {
      if (pending || !current) return;
      const field = inputPending();
      if (field) {
        message(settingsMessage, '입력한 항목을 허용 목록에 추가하거나 편집을 적용한 뒤 저장해 주세요.', true);
        field.input.focus();
        return;
      }
      if (!dirty()) return;
      if (draft.domains.length > SOURCE_LIMIT || draft.apps.length > SOURCE_LIMIT) {
        message(settingsMessage, `사이트와 앱은 각각 ${SOURCE_LIMIT}개까지만 저장할 수 있습니다.`, true);
        return;
      }
      return configure(draft, settingsFeedback, { savedDraft: true, success: settings ? '' : '상황 인식 설정을 저장했습니다.' });
    });

    function setEnabled(enabled) {
      if (pending || !current) return;
      if (!settings && enabled && (dirty() || inputPending())) {
        message(collectionMessage, '저장하지 않은 변경이 있습니다. 허용 목록과 보관 기간을 저장한 뒤 수집할 수 있습니다.', true);
        return;
      }
      return mutate({ op: 'set_enabled', enabled, revision: view.revision }, collectionFeedback);
    }
    if (!settings) {
      retention.addEventListener('change', () => {
        draft.retention_days = Number(retention.value);
        renderControls();
      });
      toggle.addEventListener('click', () => setEnabled(!view?.enabled));
      retry.addEventListener('click', () => setEnabled(true));
      refresh.addEventListener('click', () => load(true));
      get('review').addEventListener('click', () => { if (current && !pending && view.days.length) review.show(view); });
      for (const [range, button] of deleteButtons) button.addEventListener('click', () => {
        if (pending || !current) return;
        const body = { op: 'delete', range, revision: view.revision };
        confirm('집계 기록을 삭제할까요?', `${DELETE_LABELS[range]}의 사이트와 앱 기록이 모두 삭제됩니다. 삭제한 기록은 복구할 수 없습니다.`,
          '기록 삭제', () => mutate(body, reportFeedback, { success: '선택한 기간의 집계 기록을 삭제했습니다.' }));
      });
    }
    function refreshOnVisibility() {
      if (!doc.hidden) return load();
    }
    doc.addEventListener('visibilitychange', refreshOnVisibility);
    settings?.own(() => doc.removeEventListener('visibilitychange', refreshOnVisibility));
    return load();
  }

  function start(win) {
    if (win.top !== win) return;
    const { document: doc, naruApi, chrome } = win;
    const management = doc.getElementById('activity-management');
    const integrated = win.location.hash === SETTINGS_HASH;
    let workspace;
    let ready;
    /** @type {(() => void) | null} */
    let cleanupStorage = null;
    if (integrated) {
      const ui = typeof module === 'object' && module.exports ? require('./settings-ui.js') : win.NaruSettingsUI;
      const catalog = typeof module === 'object' && module.exports ? require('./settings-catalog.js') : win.NaruSettingsCatalog;
      const target = doc.getElementById('activity-settings-root');
      target.hidden = false;
      doc.body.classList.add('ui-scope');
      let storage = null;
      if (chrome?.extension?.inIncognitoContext !== true) {
        try { storage = win.localStorage || null; } catch { storage = null; }
      }
      const availability = catalog.createAvailability({}, storage);
      workspace = ui.mount(target, {
        doc, win, chrome,
        isAvailable: availability.isAvailable,
        mountPage(_route, context) {
          ready = mount(doc, naruApi, chrome, undefined, {
            ...context, win, ui, rows: catalog.ROW_BY_ID,
            setOcrAvailable(available) {
              if (availability.set("windowsOcrAvailable", available)) workspace?.search.refresh();
            },
          });
        },
      });
      const onStorage = (event) => {
        if (availability.syncStorage(event)) workspace?.search.refresh();
      };
      win.addEventListener("storage", onStorage);
      cleanupStorage = () => win.removeEventListener("storage", onStorage);
      management.remove();
    } else {
      management.hidden = false;
      ready = mount(doc, naruApi, chrome);
    }
    // The two views have separate lifetimes even when history changes only the hash.
    win.addEventListener('hashchange', () => {
      if ((win.location.hash === SETTINGS_HASH) === integrated) return;
      cleanupStorage?.();
      workspace?.dispose();
      win.location.reload();
    });
    return ready;
  }

  if (typeof module === 'object' && module.exports) module.exports = { mount, start };
  else start(r);
})(globalThis);
