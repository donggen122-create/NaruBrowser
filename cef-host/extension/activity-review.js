(function (root) {
  'use strict';

  const LIMIT = 8_000;
  const isoDate = (day) => new Date(day * 86_400_000).toISOString().slice(0, 10);

  function reviewPrompt(days, from, to) {
    if (!from || !to || from > to) return '';
    const totals = { domain: new Map(), app: new Map() };
    const dates = [];
    for (const { day, entries } of days) {
      const date = isoDate(day);
      if (date < from || date > to) continue;
      let domains = 0, apps = 0;
      for (const { kind, name, count } of entries) {
        totals[kind].set(name, (totals[kind].get(name) || 0) + count);
        if (kind === 'domain') domains += count;
        else apps += count;
      }
      if (domains || apps) dates.push(`${date}  사이트 ${domains}회, 앱 ${apps}회`);
    }
    if (!dates.length) return '';
    const lines = [
      '다음 나루 활동 집계에서 자주 활성화한 출처와 날짜별 특징을 한국어로 간단히 요약해 주세요. 활성화 횟수로 사용 시간이나 작업 내용을 추정하지 마세요.',
      '', `기간 (UTC)  ${from} ~ ${to}`, '', '날짜별 활성화 횟수', ...dates.sort(),
    ];
    for (const [kind, label] of [['domain', '사이트별 합계'], ['app', 'Windows 앱별 합계']]) {
      if (!totals[kind].size) continue;
      lines.push('', label);
      const sorted = [...totals[kind]].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0], 'ko'));
      for (const [name, count] of sorted) lines.push(`${name}  ${count}회`);
    }
    return lines.join('\n');
  }

  function mount(doc, readView, openDraft) {
    const get = (key) => doc.getElementById('activity-review-' + key);
    const dialog = get('dialog'), from = get('from'), to = get('to');
    const prompt = get('prompt'), status = get('status'), open = get('open'), cancel = get('cancel');
    let days = [], original = '', busy = false;

    function controls(note = '') {
      const length = Array.from(prompt.value || '').length;
      const tooLong = length > LIMIT;
      open.disabled = busy || !original || !prompt.value.trim() || tooLong;
      prompt.disabled = busy || !original;
      from.disabled = to.disabled = cancel.disabled = busy;
      status.textContent = note || (tooLong ? `초안이 ${length.toLocaleString('ko-KR')}자입니다. 기간이나 내용을 줄여 8,000자 이내로 맞춰 주세요.` : '');
    }
    function preview(note) {
      original = reviewPrompt(days, from.value, to.value);
      prompt.value = original;
      controls(note || (!original ? '기록이 있는 날짜 범위를 선택해 주세요.' : ''));
    }
    for (const input of [from, to]) input.addEventListener('change', () => preview());
    prompt.addEventListener('input', () => controls());
    cancel.addEventListener('click', () => { if (!busy) dialog.close(); });
    dialog.addEventListener('cancel', (event) => { if (busy) event.preventDefault(); });
    dialog.addEventListener('close', () => {
      days = [];
      original = prompt.value = status.textContent = '';
    });
    open.addEventListener('click', async () => {
      if (open.disabled || busy) return;
      busy = true;
      controls('최신 집계를 확인하는 중입니다.');
      try {
        days = (await readView()).days;
        if (original !== reviewPrompt(days, from.value, to.value)) {
          preview('기록이 변경되어 초안을 다시 만들었습니다. 보낼 내용을 확인해 주세요.');
          return;
        }
        controls('대화 입력창을 여는 중입니다.');
        if (await openDraft(prompt.value)) dialog.close();
        else status.textContent = '초안을 대화에 열지 못했습니다. 이곳에서 다시 시도할 수 있습니다.';
      } catch {
        status.textContent = '집계나 대화 연결 상태를 확인하지 못했습니다. 다시 시도해 주세요.';
      } finally {
        busy = false;
        controls(status.textContent);
      }
    });
    return { show(view) {
      if (dialog.open || !view.days.length) return;
      days = view.days;
      const dates = days.map(({ day }) => isoDate(day)).sort();
      for (const input of [from, to]) {
        input.min = dates[0];
        input.max = input.value = dates.at(-1);
      }
      preview();
      dialog.showModal();
    } };
  }

  const api = { mount, reviewPrompt };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.NaruActivityReview = api;
})(globalThis);
