'use strict';

/** @param {any} root */
(function (root) {
  const r = /** @type {any} */ (root);
  const ID = /^[A-Za-z0-9_-]{1,64}$/;
  const validId = value => typeof value === 'string' && ID.test(value);
  const SECRET = /^[A-Za-z0-9_-]{43}$/;
  const TERMINAL = new Set(['completed', 'cancelled', 'expired']);
  const RECEIVED_LINK = Symbol('reviewedLink');
  const RECEIVED_TARGET_PROFILE = Symbol('receivedTargetProfile');
  const STAGED_CARD = Symbol('stagedCard');
  const own = (object, key) => Object.hasOwn(object, key);

  function connection(endpoint, account, token, role) {
    const url = new URL(endpoint);
    const local = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
    if (!(url.protocol === 'https:' || (local && url.protocol === 'http:')) ||
        url.username || url.password || url.pathname !== '/' || url.search || url.hash)
      throw Error('HTTPS 서버 주소 또는 로컬 HTTP 주소를 입력하세요.');
    if (!validId(account)) throw Error('계정 ID를 확인하세요.');
    if (!['sender', 'receiver'].includes(role)) throw Error('연결 역할을 선택하세요.');
    const parts = token.split('.');
    const device = role === 'receiver' ? parts[0] : '';
    if (role === 'receiver' ? !(parts.length === 2 && validId(device) && SECRET.test(parts[1])) : !SECRET.test(token))
      throw Error(role === 'receiver' ? '기기 ID와 비밀값을 점으로 연결한 토큰을 입력하세요.' : '관리자 토큰을 확인하세요.');
    return { endpoint: url.origin, account_id: account, token, role, device };
  }

  function validLink(link) {
    if (typeof link !== 'string' || link.length > 4096 || /[\\\p{White_Space}\p{Cc}\p{Cf}\p{Cs}]/u.test(link)) return false;
    const authority = /^https?:\/\/([^/?#]+)/i.exec(link)?.[1];
    if (!authority || authority.includes('@')) return false;
    try {
      const url = new URL(link);
      return Boolean(url.hostname) && !url.username && !url.password;
    } catch { return false; }
  }

  function linkReceipt(result) {
    return result?.outcome === 'completed' &&
      (result?.kind === 'share_link' || result?.kind === 'open_url') &&
      Object.keys(result).length === 2;
  }

  function isProfileMismatch(targetProfileId, activeProfileId) {
    return Boolean(targetProfileId && targetProfileId !== activeProfileId);
  }

  const receivedLinkOf = job => job?.[RECEIVED_LINK] || null;
  const receivedTargetProfileOf = job => job?.[RECEIVED_TARGET_PROFILE] || null;
  const stagedCardOf = job => job?.[STAGED_CARD] || null;

  // Accept only these payload shapes. Other server queue clients can
  // submit arbitrary JSON, including unknown operations and extra arguments.
  function supported(p) {
    if (!p || typeof p !== 'object' || Array.isArray(p) || !own(p, 'kind')) return false;
    const keys = Object.keys(p);
    if (p.kind === 'device_info') return keys.length === 1;
    if (p.kind === 'count_text') {
      return keys.length === 2 && own(p, 'text') && typeof p.text === 'string' &&
        p.text.length <= 4096 && !/(?![\t\n\r])\p{Cc}|\p{Cf}/u.test(p.text);
    }
    if (p.kind === 'share_link') {
      return keys.length === 2 && own(p, 'url') && validLink(p.url);
    }
    if (p.kind === 'open_url') {
      if (!own(p, 'url') || !validLink(p.url)) return false;
      if (keys.length === 2) return true;
      if (keys.length === 3 && own(p, 'profile_id')) {
        return p.profile_id === null || p.profile_id === undefined || validId(p.profile_id);
      }
      return false;
    }
    return false;
  }

  function client(config, env) {
    const key = JSON.stringify(['naru-remote-tasks-v1', config.endpoint, config.account_id, config.role, config.device]);
    const load = () => JSON.parse(env.store.getItem(key) || '{}');
    const save = data => env.store.setItem(key, JSON.stringify(data));
    const locked = fn => env.lock(key, () => fn(load()));
    const seconds = () => Math.floor(env.now() / 1000);
    const readActiveProfileId = active => {
      if (typeof active?.activeProfileId === 'string' && validId(active.activeProfileId)) {
        return active.activeProfileId;
      }
      const fromEnv = typeof env.activeProfileId === 'function' ? env.activeProfileId() : env.activeProfileId;
      return typeof fromEnv === 'string' && validId(fromEnv) ? fromEnv : null;
    };

    async function request(operation, fields = {}) {
      const reply = await env.command({ type: 'naru_device_request', endpoint: config.endpoint,
        account_id: config.account_id, token: config.token, operation, ...fields });
      if (!reply?.ok) throw Error(reply?.error || '서버에 연결할 수 없습니다.');
      if (!Number.isInteger(reply.status) || reply.status < 200 || reply.status >= 300) {
        const error = /** @type {any} */ (Error('서버 요청에 실패했습니다 (HTTP ' + reply.status + ').'));
        error.status = reply.status;
        throw error;
      }
      return reply.status === 204 ? null : reply.body;
    }

    async function executor(action, fields = {}) {
      const payload = { type: 'naru_remote_executor', action, ...fields };
      const reply = typeof env.executor === 'function'
        ? await env.executor(payload)
        : await env.command(payload);
      if (!reply?.ok) throw Error(reply?.error || '원격 명령 실행기를 확인할 수 없습니다.');
      return reply;
    }

    function verify(job, id, target) {
      if (!job || job.id !== id || job.target !== target ||
          !['queued', 'claimed', 'completed', 'cancelled', 'expired'].includes(job.status))
        throw Error('작업의 ID, 대상 기기 또는 상태가 일치하지 않습니다.');
      return job;
    }

    async function sendPending(state) {
      const p = state.pending;
      if (!p) throw Error('재시도할 전송이 없습니다.');
      let job;
      try {
        job = verify(await request('command_enqueue', {
          command_id: p.id, body: { target: p.target, payload: p.payload },
        }), p.id, p.target);
        if ((p.payload.kind === 'share_link' || p.payload.kind === 'open_url') &&
            (!supported(job.payload) || job.payload.url !== p.payload.url)) {
          throw Error('서버에 저장된 링크 주소가 보낸 주소와 일치하지 않습니다.');
        }
      } catch (error) {
        // A missing or revoked device, an invalid body or a conflicting ID
        // was definitively rejected. A transport failure remains retryable.
        if ([400, 404, 409, 413, 422].includes(error.status)) {
          delete state.pending;
          save(state);
        }
        throw error;
      }
      state.last = { id: job.id, target: job.target };
      delete state.pending;
      save(state);
      return job;
    }

    async function current(state) {
      try {
        return await request('command_get', { command_id: state.active.id });
      } catch (error) {
        // The server prunes old finished/expired commands. Release that
        // local lease so it cannot permanently block the device's inbox.
        if (error.status !== 404) throw error;
        delete state.active;
        save(state);
        return null;
      }
    }

    async function settle(state, job) {
      const active = state.active;
      verify(job, active.id, config.device);
      if (TERMINAL.has(job.status)) {
        const isLinkPayload = supported(job.payload) &&
          (job.payload.kind === 'share_link' || job.payload.kind === 'open_url');
        const targetProfileId = job.payload?.kind === 'open_url' && validId(job.payload.profile_id)
          ? job.payload.profile_id : null;
        const activeProfileId = readActiveProfileId(active);
        const blockedByProfile = isProfileMismatch(targetProfileId, activeProfileId);
        const receivedLink = job.status === 'completed' && linkReceipt(active.result) &&
          linkReceipt(job.result) && isLinkPayload &&
          job.payload.kind === job.result.kind &&
          job.payload.url === active.reviewedLink &&
          !blockedByProfile ? active.reviewedLink : null;
        delete state.active;
        save(state);
        if (!receivedLink && !targetProfileId) return job;
        const decorated = { ...job };
        if (receivedLink) decorated[RECEIVED_LINK] = receivedLink;
        if (targetProfileId) decorated[RECEIVED_TARGET_PROFILE] = targetProfileId;
        return decorated;
      }
      if (job.status !== 'claimed' || job.lease?.claim_id !== active.claim ||
          !Number.isSafeInteger(job.lease.expires_at)) throw Error('현재 수신 lease가 일치하지 않습니다.');
      if (job.lease.expires_at <= seconds()) throw Error('승인 시간이 지났습니다. 수신 상태를 다시 확인하세요.');
      return job;
    }

    async function publish(state, job) {
      const active = state.active;
      const result = active.result;
      try {
        const done = verify(await request('command_complete', {
          command_id: job.id, body: { claim_id: active.claim, result },
        }), job.id, config.device);
        if (done.status === 'cancelled') {
          await executor('cancel', { command_id: job.id });
          return settle(state, done);
        }
        if (done.status !== 'completed') throw Error('서버가 작업 완료를 확인하지 않았습니다.');
        return settle(state, done);
      } catch (error) {
        if (error.status !== 409 && error.status !== 410) throw error;
        if (error.status === 410) {
          await executor('cancel', { command_id: job.id });
          delete state.active;
          save(state);
          return { ...job, status: 'expired' };
        }
        const latest = await request('command_get', { command_id: job.id });
        if (latest?.status === 'cancelled' || latest?.status === 'expired') {
          await executor('cancel', { command_id: job.id });
        }
        return settle(state, latest);
      }
    }

    return {
      pendingSend: () => Boolean(load().pending),
      pendingLink() {
        const p = load().pending;
        return (p?.payload?.kind === 'share_link' || p?.payload?.kind === 'open_url') &&
          supported(p.payload) ? p : null;
      },
      lastSent: () => load().last || null,
      async devices() {
        const body = await request('device_list');
        if (!Array.isArray(body?.devices)) throw Error('기기 목록을 읽을 수 없습니다.');
        return body.devices.filter(d => validId(d?.id) && d.revoked === false);
      },
      send(target, payload) {
        return locked(async state => {
          if (state.pending) throw Error('이전 전송의 결과를 먼저 확인하세요.');
          if (!validId(target) || !supported(payload)) throw Error('작업과 대상 기기를 확인하세요.');
          const { devices } = await request('device_list');
          if (!devices?.some(d => d.id === target && d.revoked === false)) throw Error('연결된 대상 기기를 선택하세요.');
          state.pending = { id: env.id(), target, payload };
          save(state); // Persist the key and exact body before an uncertain write.
          return sendPending(state);
        });
      },
      retry: () => locked(sendPending),
      inspect(id) {
        if (!validId(id)) throw Error('작업 ID를 확인하세요.');
        return request('command_get', { command_id: id });
      },
      async cancel(id) {
        if (!validId(id)) throw Error('작업 ID를 확인하세요.');
        const cancelled = await request('command_cancel', { command_id: id });
        await executor('cancel', { command_id: id });
        return cancelled;
      },
      receive() {
        return locked(async state => {
          if (!state.active) {
            state.active = { claim: env.id() };
            save(state);
          }
          const active = state.active;
          const job = active.id ? await current(state) :
            await request('command_claim', { body: { claim_id: active.claim } });
          if (!job) {
            delete state.active;
            save(state);
            return null;
          }
          if (!validId(job.id) || job.target !== config.device) throw Error('다른 기기의 작업입니다.');
          if (!active.id) { active.id = job.id; save(state); }
          if (job.status === 'cancelled') {
            await executor('cancel', { command_id: job.id });
            return settle(state, job);
          }
          const settled = await settle(state, job);
          if (!state.active) return settled;
          if (own(active, 'result')) return publish(state, settled);

          const remainingSecs = Math.max(1, Math.min(120, Math.floor(settled.lease.expires_at - seconds())));
          const senderLabel = typeof settled.sender_device_label === 'string'
            ? settled.sender_device_label
            : (typeof settled.sender === 'string' ? settled.sender : '계정 관리자');
          const stageReply = await executor('stage', {
            command_id: settled.id,
            claim_id: active.claim,
            sender_device_label: senderLabel,
            payload: settled.payload,
            lease_remaining_secs: remainingSecs,
          });

          if (stageReply.staged === true) {
            const card = stageReply.card;
            if (!card || typeof card !== 'object' || card.command_id !== settled.id ||
                card.claim_id !== active.claim || typeof card.approval_nonce !== 'string' || !card.approval_nonce) {
              throw Error('원격 명령 승인 카드 형식이 올바르지 않습니다.');
            }
            if (typeof card.active_profile_id === 'string' && validId(card.active_profile_id)) {
              active.activeProfileId = card.active_profile_id;
              save(state);
            }
            return { ...settled, [STAGED_CARD]: card };
          }
          if (stageReply.code === 'cancelled_by_sender') {
            delete state.active;
            save(state);
            return { ...settled, status: 'cancelled' };
          }
          if (stageReply.code === 'duplicate_completed_claim') {
            if (!stageReply.cached_result || typeof stageReply.cached_result !== 'object') {
              throw Error('완료된 작업 결과를 복원할 수 없습니다.');
            }
            active.result = stageReply.cached_result;
            save(state);
            return publish(state, settled);
          }
          if (stageReply.code === 'unsupported') {
            active.result = stageReply.server_report && typeof stageReply.server_report === 'object'
              ? stageReply.server_report
              : { outcome: 'rejected', reason: 'unsupported' };
            save(state);
            return publish(state, settled);
          }
          if (stageReply.code === 'busy') {
            throw Error('대기 중인 원격 작업이 가득 찼습니다. 잠시 후 다시 확인하세요.');
          }
          throw Error('원격 명령 실행기 응답을 확인할 수 없습니다.');
        });
      },
      decide(shown, allow) {
        return locked(async state => {
          const a = state.active;
          if (!a || !shown || a.id !== shown.id || a.claim !== shown.lease?.claim_id)
            throw Error('수신 상태가 바뀌었습니다. 다시 확인하세요.');
          const card = stagedCardOf(shown);
          const fresh = await current(state);
          if (!fresh) throw Error('서버에서 작업 보관 기간이 끝났습니다.');
          if (fresh.status === 'cancelled') {
            await executor('cancel', { command_id: fresh.id });
            return settle(state, fresh);
          }
          const job = await settle(state, fresh);
          if (!state.active) return job;
          if (JSON.stringify(job.payload) !== JSON.stringify(shown.payload))
            throw Error('작업 내용이 바뀌었습니다. 다시 확인하세요.');
          const p = job.payload;
          if (allow && !supported(p)) throw Error('이 기기가 지원할 수 없는 작업입니다.');

          const activeProfileId = (typeof card?.active_profile_id === 'string' && validId(card.active_profile_id))
            ? card.active_profile_id : readActiveProfileId(a);
          const targetProfileId = p?.kind === 'open_url' && validId(p.profile_id) ? p.profile_id : null;
          if (allow && (card?.profile_mismatch === true || isProfileMismatch(targetProfileId, activeProfileId))) {
            throw Error('다른 프로필(' + targetProfileId + ') 대상 작업이므로 이 프로필에서 승인할 수 없습니다.');
          }

          if (!own(a, 'result')) {
            if (!card || typeof card.approval_nonce !== 'string' || !card.approval_nonce) {
              throw Error('승인 카드가 준비되지 않았습니다. 작업을 다시 확인하세요.');
            }
            const reply = await executor('resolve', {
              command_id: job.id,
              claim_id: a.claim,
              approval_nonce: card.approval_nonce,
              allow: Boolean(allow),
            });
            if (reply.code === 'cancelled_by_sender') {
              delete state.active;
              save(state);
              return { ...job, status: 'cancelled' };
            }
            if (reply.code !== 'resolved' || !reply.result || typeof reply.result !== 'object') {
              throw Error('원격 명령 실행 결과를 확인할 수 없습니다.');
            }
            a.result = reply.result;
            if (typeof reply.active_profile_id === 'string' && validId(reply.active_profile_id)) {
              a.activeProfileId = reply.active_profile_id;
            }
            const effectiveActiveProfile = readActiveProfileId(a);
            const resolvedTargetProfile = typeof reply.target_profile_id === 'string' && validId(reply.target_profile_id)
              ? reply.target_profile_id : targetProfileId;
            if (allow && reply.result.outcome === 'completed' && linkReceipt(reply.result) &&
                validLink(reply.reviewed_link) &&
                !isProfileMismatch(resolvedTargetProfile, effectiveActiveProfile)) {
              a.reviewedLink = reply.reviewed_link;
            }
            save(state); // Re-send exactly this result after a lost response.
          }
          return publish(state, job);
        });
      },
    };
  }

  const labels = {
    device_info: '나루 버전과 지원 작업',
    count_text: '텍스트 글자 수',
    share_link: '다른 기기에 웹 링크 보내기',
    open_url: '다른 기기에서 웹 링크 열기',
  };
  const statuses = { queued: '대기 중', claimed: '수신 기기 확인 중', completed: '완료', cancelled: '취소됨', expired: '승인 시간 만료' };
  function renderResult(job) {
    if (!job) return '대기 중인 작업이 없습니다.';
    const prefix = job.id + ' · ' + job.target + ' · ';
    if (job.status !== 'completed') return prefix + (statuses[job.status] || '상태 확인 필요');
    const res = job.result;
    if (res?.outcome === 'rejected') return prefix + (res.reason === 'unsupported' ? '지원하지 않는 작업으로 거절됨' : '사용자가 거절함');
    if (linkReceipt(res)) return prefix + (res.kind === 'open_url' ? '대상 기기에서 링크 열기를 승인함' : '대상 기기에서 링크를 받음');
    if (res?.kind === 'count_text' && Number.isInteger(res.count)) return prefix + '완료 · ' + res.count + '자';
    if (res?.kind === 'device_info') return prefix + '나루 ' + String(res.version).slice(0, 80) + ' · ' +
      (Array.isArray(res.capabilities) ? res.capabilities.map(k => labels[k] || '기타').join(', ') : '');
    return prefix + '완료';
  }

  function leaseExpiresAtMs(job) {
    const card = stagedCardOf(job);
    const serverMs = Number.isSafeInteger(job?.lease?.expires_at) ? job.lease.expires_at * 1000 : 0;
    const cardMs = Number.isSafeInteger(card?.lease_expires_at_ms) ? card.lease_expires_at_ms : serverMs;
    return serverMs && cardMs ? Math.min(serverMs, cardMs) : (cardMs || serverMs);
  }

  /** @param {any} doc @param {any} [overrides] */
  function mount(doc, overrides = {}) {
    const host = /** @type {any} */ ({ ...r, ...overrides });
    const $ = id => doc.getElementById(id);
    let api, mode, shown, receivedLink, receivedTargetProfile, lastActiveProfileId, working = false;
    const env = {
      store: host.localStorage,
      id: () => host.crypto.randomUUID(),
      now: () => (typeof host.now === 'function' ? host.now() : Date.now()),
      lock: (key, fn) => host.navigator.locks.request(key, fn),
      command: body => host.naruApi.command(body),
      activeProfileId: overrides.activeProfileId,
    };

    function isTrustedUserGesture(event) {
      return event?.isTrusted === true && host.navigator?.userActivation?.isActive === true;
    }

    function cardProfileMismatch(job) {
      const card = stagedCardOf(job);
      if (card?.profile_mismatch === true) return true;
      const targetProfile = card?.target_profile_id ||
        (job?.payload?.kind === 'open_url' && validId(job.payload.profile_id) ? job.payload.profile_id : null);
      const activeProfile = card?.active_profile_id || lastActiveProfileId || null;
      return isProfileMismatch(targetProfile, activeProfile);
    }

    function buttons() {
      $('connect').disabled = working || !!api;
      $('disconnect').disabled = working || !api;
      $('connection-inputs').disabled = working || !!api;
      $('send-controls').disabled = working;
      $('receive-controls').disabled = working;
      $('send').disabled = !$('target').value || Boolean(api?.pendingSend());
      $('retry').hidden = !api?.pendingSend();
      const pending = api?.pendingLink();
      $('pending-link').hidden = !pending;
      $('pending-link').textContent = pending ? pending.target + ' · ' + pending.payload.url : '';
      $('read').disabled = !validId($('sent-id').value);
      $('cancel').disabled = !validId($('sent-id').value);
      const expiresMs = leaseExpiresAtMs(shown);
      const remainingMs = expiresMs - env.now();
      const canAnswer = shown?.status === 'claimed' && remainingMs > 0;
      if (shown?.status === 'claimed') {
        $('expiry').textContent = remainingMs > 0
          ? '남은 승인 시간: ' + Math.ceil(remainingMs / 1000) + '초 (' +
            new Date(expiresMs).toLocaleTimeString('ko-KR') + '까지)'
          : '승인 시간이 만료되었습니다. 수신 상태를 다시 확인하세요.';
      }
      const mismatch = cardProfileMismatch(shown);
      $('allow').disabled = !canAnswer || !supported(shown?.payload) || mismatch;
      $('reject').disabled = !canAnswer;
      if ($('open-link')) {
        const linkBlocked = isProfileMismatch(receivedTargetProfile, lastActiveProfileId);
        $('open-link').disabled = working || !validLink(receivedLink) || linkBlocked;
      }
    }
    function act(fn) {
      return async event => {
        event?.preventDefault();
        if (working) return;
        working = true;
        buttons();
        $('error').textContent = '';
        try { await fn(event); } catch (error) { $('error').textContent = String(error.message || error); }
        finally { working = false; buttons(); }
      };
    }
    async function targets() {
      const devices = await api.devices();
      const selected = $('target').value;
      const OptionCtor = host.Option || globalThis.Option;
      $('target').replaceChildren(new OptionCtor('대상 기기 선택', ''));
      for (const device of devices) $('target').add(new OptionCtor((device.label || device.id) + ' (' + device.id + ')', device.id));
      if (devices.some(d => d.id === selected)) $('target').value = selected;
    }
    function displayIncoming(job) {
      shown = job;
      const card = stagedCardOf(job);
      if (typeof card?.active_profile_id === 'string' && validId(card.active_profile_id)) {
        lastActiveProfileId = card.active_profile_id;
      }
      $('received').textContent = renderResult(job);
      receivedLink = receivedLinkOf(job);
      receivedTargetProfile = receivedTargetProfileOf(job);
      const linkBlocked = isProfileMismatch(receivedTargetProfile, lastActiveProfileId);
      if (linkBlocked) receivedLink = null;
      $('received-link').hidden = !receivedLink;
      $('received-url').textContent = receivedLink || '';
      $('link-opened').textContent = '';
      const waiting = job?.status === 'claimed';
      $('decision').hidden = !waiting;
      $('task-text').textContent = '';
      if ($('task-sender')) $('task-sender').textContent = '';
      if ($('task-profile')) {
        $('task-profile').hidden = true;
        $('task-profile').textContent = '';
        $('task-profile').classList?.remove('profile-warning');
      }
      if (!waiting) return;
      const p = job.payload;
      const kind = supported(p) ? p.kind : null;
      const isUrlKind = kind === 'share_link' || kind === 'open_url';
      $('task-kind').textContent = labels[kind] || '지원하지 않는 작업';
      if ($('task-sender')) {
        $('task-sender').textContent = '보낸 기기: ' + (card?.sender_device_label || '계정 관리자');
      }
      const targetProfile = card?.target_profile_id ||
        (kind === 'open_url' && validId(p.profile_id) ? p.profile_id : null);
      const mismatch = cardProfileMismatch(job);
      if ($('task-profile') && targetProfile) {
        $('task-profile').hidden = false;
        $('task-profile').textContent = mismatch
          ? '대상 프로필: ' + targetProfile + ' (현재 프로필: ' + (lastActiveProfileId || '알 수 없음') + ' — 다른 프로필 대상이므로 열 수 없습니다)'
          : '대상 프로필: ' + targetProfile;
        $('task-profile').classList?.toggle('profile-warning', mismatch);
      }
      $('task-text').hidden = !isUrlKind && kind !== 'count_text';
      $('task-text').dir = isUrlKind ? 'ltr' : 'auto';
      $('task-text').textContent = (isUrlKind || kind === 'count_text') && typeof card?.full_text_or_url === 'string'
        ? card.full_text_or_url
        : (isUrlKind ? p.url : kind === 'count_text' ? p.text : '');
      $('allow').textContent = isUrlKind ? '링크 받기' : '승인하고 실행';
      buttons();
    }
    function displaySent(job) {
      $('sent-id').value = job.id;
      $('sent').textContent = renderResult(job);
      const link = (job.payload?.kind === 'share_link' || job.payload?.kind === 'open_url') &&
        supported(job.payload) ? job.payload.url : '';
      $('sent-url').hidden = !link;
      $('sent-url').textContent = link;
    }
    $('connect-form').addEventListener('submit', act(async () => {
      const c = connection($('endpoint').value.trim(), $('account').value.trim(), $('token').value.trim(), $('role').value);
      const next = client(c, env);
      api = next; mode = c.role;
      try {
        if (mode === 'sender') {
          await targets();
          $('sent-id').value = api.lastSent()?.id || '';
        } else {
          displayIncoming(await api.receive());
        }
      } catch (error) { api = null; throw error; }
      $('token').value = '';
      $('connected').textContent = c.account_id + ' · ' + (mode === 'receiver' ? c.device + ' 수신' : '관리자 전송');
      $('sender').hidden = mode !== 'sender';
      $('receiver').hidden = mode !== 'receiver';
    }));
    $('disconnect').addEventListener('click', act(async () => {
      api = null; shown = null; receivedLink = null; receivedTargetProfile = null; lastActiveProfileId = null; mode = null;
      for (const id of ['token', 'sent-id', 'input-text', 'input-url']) $(id).value = '';
      for (const id of ['connected', 'sent', 'received', 'task-sender', 'task-profile', 'task-text', 'expiry', 'sent-url', 'received-url', 'link-opened']) {
        if ($(id)) $(id).textContent = '';
      }
      $('target').replaceChildren();
      for (const id of ['sender', 'receiver', 'decision', 'task-profile', 'sent-url', 'received-link']) {
        if ($(id)) $(id).hidden = true;
      }
    }));
    $('role').addEventListener('change', () => {
      $('token').value = '';
      $('connect').textContent = $('role').value === 'sender' ? '연결' : '연결하고 작업 받기';
      $('token-label').textContent = $('role').value === 'sender' ? '관리자 토큰' : '기기 토큰 (기기 ID.비밀값)';
    });
    $('devices').addEventListener('click', act(targets));
    $('target').addEventListener('change', buttons);
    $('sent-id').addEventListener('input', buttons);
    $('kind').addEventListener('change', () => {
      $('text-label').hidden = $('kind').value !== 'count_text';
      $('url-label').hidden = $('kind').value !== 'share_link';
    });
    $('send').addEventListener('click', act(async () => {
      const kind = $('kind').value;
      const payload = { kind };
      if (kind === 'count_text') payload.text = $('input-text').value;
      if (kind === 'share_link') {
        payload.url = $('input-url').value;
        if (!validLink(payload.url)) throw Error('사용자 정보나 공백이 없는 HTTP 또는 HTTPS 주소를 입력하세요.');
      }
      displaySent(await api.send($('target').value, payload));
    }));
    $('retry').addEventListener('click', act(async () => displaySent(await api.retry())));
    $('read').addEventListener('click', act(async () => displaySent(await api.inspect($('sent-id').value))));
    $('cancel').addEventListener('click', act(async () => displaySent(await api.cancel($('sent-id').value))));
    $('receive').addEventListener('click', act(async () => displayIncoming(await api.receive())));
    for (const [id, allow] of [['allow', true], ['reject', false]]) {
      $(id).addEventListener('click', act(async event => {
        if (!isTrustedUserGesture(event)) return;
        if (!shown || shown.status !== 'claimed' || leaseExpiresAtMs(shown) <= env.now()) return;
        if (allow && cardProfileMismatch(shown)) {
          throw Error('다른 프로필 대상 작업이므로 이 프로필에서 승인할 수 없습니다.');
        }
        displayIncoming(await api.decide(shown, Boolean(allow)));
      }));
    }
    $('open-link').addEventListener('click', act(async event => {
      if (!isTrustedUserGesture(event)) return;
      if (mode !== 'receiver' || !validLink(receivedLink)) return;
      if (isProfileMismatch(receivedTargetProfile, lastActiveProfileId)) {
        throw Error('다른 프로필 대상 링크이므로 이 프로필에서 열 수 없습니다.');
      }
      $('link-opened').textContent = '';
      await host.chrome.tabs.create({ url: receivedLink, active: true });
      $('link-opened').textContent = '새 탭을 열었습니다.';
    }));
    const timerId = (host.setInterval || r.setInterval)(() => { if (shown?.status === 'claimed') buttons(); }, 1000);
    buttons();
    return {
      refreshButtons: buttons,
      destroy: () => { if (typeof host.clearInterval === 'function') host.clearInterval(timerId); },
    };
  }

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = { client, connection, mount, receivedLinkOf, receivedTargetProfileOf, stagedCardOf, supported };
  }
  if (r.document) mount(r.document);
})(globalThis);
