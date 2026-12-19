function diagnosticFailureReason(shown) {
  if (/^The work folder|^工作文件夹/.test(shown)) return 'changed';
  if (/^This version|^此版本/.test(shown)) return 'platform';
  if (shown.startsWith('We couldn’t confirm the save.') || shown.startsWith('无法确认保存结果。')) return 'unknown';
  return 'other';
}

async function runOrganizer(port, phase, supportsDiagnostics) {
  const diagnostics = phase.startsWith('organizer-diagnostics-');
  const zh = phase === 'organizer-zh' || phase === 'organizer-diagnostics-zh';
  const advice = phase === 'organizer-advice' || diagnostics;
  const partialUndo = phase === 'organizer-partial-undo';
  const parallelReads = phase === 'organizer-parallel-reads';
  const get = id => document.getElementById(id);
  const all = selector => [...document.querySelectorAll(selector)];
  let stage = 'organizer-start';
  window.organizerStage = stage;
  const wakeWaiters = new Set();
  const wakeOrganizer = () => {
    for (const wake of [...wakeWaiters]) wake();
  };
  function registerWake(wake) {
    wakeWaiters.add(wake);
    window.__organizerWake = wakeOrganizer;
    return () => {
      wakeWaiters.delete(wake);
      if (wakeWaiters.size === 0 && window.__organizerWake === wakeOrganizer) {
        delete window.__organizerWake;
      }
    };
  }
  async function wait(name, check, interval = 35) {
    stage = name;
    window.organizerStage = stage;
    const start = Date.now();
    if (check()) return;
    await new Promise((resolve, reject) => {
      let settled = false;
      let timer;
      let observer;
      let unregisterWake = () => {};
      const cleanup = () => {
        settled = true;
        observer?.disconnect();
        for (const event of ['focusin', 'focusout', 'input', 'change', 'close']) {
          document.removeEventListener(event, recheck, true);
        }
        window.removeEventListener('hashchange', recheck);
        if (timer !== undefined) clearTimeout(timer);
        unregisterWake();
      };
      const fail = error => {
        if (settled) return;
        cleanup();
        reject(error);
      };
      const schedule = elapsed => {
        if (timer !== undefined) clearTimeout(timer);
        timer = setTimeout(() => {
          timer = undefined;
          recheck();
        }, Math.min(interval, Math.max(0, 10000 - elapsed)));
      };
      const recheck = () => {
        if (settled) return;
        const elapsed = Date.now() - start;
        if (elapsed > 10000) {
          fail(Error());
          return;
        }
        try {
          if (check()) {
            cleanup();
            resolve();
            return;
          }
        } catch (error) {
          fail(error);
          return;
        }
        schedule(elapsed);
      };
      observer = new MutationObserver(recheck);
      observer.observe(document.documentElement || document, {
        subtree: true,
        childList: true,
        attributes: true,
        characterData: true,
      });
      for (const event of ['focusin', 'focusout', 'input', 'change', 'close']) {
        document.addEventListener(event, recheck, true);
      }
      window.addEventListener('hashchange', recheck);
      unregisterWake = registerWake(recheck);
      schedule(Date.now() - start);
    });
  }
  async function checkpoint(name) {
    window.__organizerWake?.();
    stage = name;
    window.organizerStage = stage;
    window.organizerStatus = name;
    window.__organizerWake?.();
    await wait(name, () => window.organizerAck === name);
    window.__organizerWake?.();
    window.organizerStatus = 'waiting';
    window.__organizerWake?.();
  }
  function edit(id,value) {
    const element = get(id);
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element),'value').set.call(element,value);
    element.dispatchEvent(new Event('input',{bubbles:true}));
  }
  const verifyMemory = phase === 'organizer-en' || phase === 'organizer-zh';
  const originalMemory = zh ? '扩展名使用初版偏好。' : 'Use the initial extension preference.';
  const updatedMemory = zh ? '扩展名按蓝色备忘。' : 'Use the blue extension preference.';
  const memoryRow = () => document.querySelector('.memory-row .chat-text');
  async function openMemory() {
    await wait('memory-open', () => get('memory-open')?.disabled === false);
    get('memory-open').click();
    await wait('memory-dialog', () => get('memory-title')?.textContent === (zh ? '已保存的记忆' : 'Saved memories') &&
      get('memory-content') && document.activeElement === get('memory-title'));
  }
  async function closeMemory() {
    get('memory-close').click();
    await wait('memory-close', () => !get('memory-title') && document.activeElement === get('memory-open'));
  }
  async function checkJobs() {
    const labels = zh
      ? {loading: '正在加载任务…', empty: '当前没有后台任务。', refresh: '刷新', stop: '紧急停止'}
      : {loading: 'Loading jobs…', empty: 'There are no background jobs.', refresh: 'Refresh', stop: 'Emergency stop'};
    const findButton = (dialog, label) => [...dialog.querySelectorAll('button')]
      .find(button => button.textContent.trim() === label);
    const jobsDialog = () => get('jobs-title')?.closest('dialog');
    let sawLoading = false, emptyBeforeLoading = false;
    const observer = new MutationObserver(() => {
      const current = jobsDialog();
      if (!current?.open) return;
      if (current.querySelector('[role="status"]')?.textContent === labels.loading) sawLoading = true;
      if (current.textContent.includes(labels.empty) && !sawLoading) emptyBeforeLoading = true;
    });
    observer.observe(document.body, {subtree: true, childList: true, characterData: true});
    get('jobs-open').click();
    await wait('organizer-jobs-dialog-open', () => !!jobsDialog()?.open, 1);
    observer.disconnect();
    const dialog = jobsDialog();
    if (!dialog) {
      throw Error();
    }
    if (document.activeElement !== get('jobs-title')) {
      stage = 'organizer-jobs-heading-focus';
      throw Error();
    }
    if (!sawLoading || emptyBeforeLoading) {
      stage = 'organizer-jobs-initial-loading';
      throw Error();
    }
    await wait('organizer-jobs-empty-state', () => dialog.isConnected &&
      dialog.querySelector('[role="status"]')?.textContent === '' && dialog.textContent.includes(labels.empty));
    const refresh = findButton(dialog, labels.refresh);
    const emergencyStop = findButton(dialog, labels.stop);
    if (!refresh || !emergencyStop) throw Error();
    refresh.click();
    await wait('organizer-jobs-refresh-focus', () => document.activeElement === get('jobs-title') && !refresh.disabled &&
      dialog.textContent.includes(labels.empty));
    emergencyStop.click();
    await wait('organizer-jobs-emergency-stop-focus', () => document.activeElement === get('jobs-title') && !emergencyStop.disabled &&
      dialog.textContent.includes(labels.empty));
    findButton(dialog, zh ? '返回' : 'Back').click();
    await wait('organizer-jobs-close-focus', () => !get('jobs-title') && document.activeElement === get('jobs-open'));
  }
  async function checkInboxDrafts() {
    const candidate = text => all('.memory-inbox-row').find(row => row.querySelector('.chat-text')?.textContent === text);
    const startEdit = async () => {
      candidate('Inbox sample A').querySelector('[data-inbox-edit]').click();
      await wait('inbox-edit-focus', () => get('memory-inbox-content')?.value === 'Inbox sample A' &&
        document.activeElement === get('memory-inbox-content'));
      edit('memory-inbox-content', 'Unsaved candidate draft');
    };
    await wait('inbox-two-candidates', () => all('.memory-inbox-row').length === 2);
    await startEdit();
    for (const enabled of [false, true]) {
      get('memory-auto-extract').focus();
      get('memory-auto-extract').click();
      await wait('inbox-toggle-preserves-draft', () => get('memory-auto-extract')?.disabled === false &&
        get('memory-auto-extract').checked === enabled &&
        get('memory-inbox-content')?.value === 'Unsaved candidate draft' &&
        document.activeElement === get('memory-auto-extract'));
    }
    candidate('Inbox sample B').querySelector('[data-inbox-dismiss]').click();
    await wait('inbox-unrelated-dismiss-preserves-draft', () => all('.memory-inbox-row').length === 1 &&
      get('memory-inbox-content')?.value === 'Unsaved candidate draft' &&
      document.activeElement === get('memory-inbox-content'));
    get('memory-inbox-content').closest('form').querySelector('button[type="button"]').click();
    await wait('inbox-cancel-edit', () => !get('memory-inbox-content') && document.activeElement === get('memory-title'));
    await startEdit();
    document.querySelector('[data-memory-edit]').click();
    await wait('inbox-saved-edit-exclusive', () => !get('memory-inbox-content') &&
      get('memory-content')?.value === updatedMemory && document.activeElement === get('memory-content'));
    get('memory-content').closest('form').querySelector('button[type="button"]').click();
    await startEdit();
    document.querySelector('[data-memory-delete]').click();
    await wait('inbox-delete-exclusive', () => !get('memory-inbox-content') &&
      document.querySelector('[data-memory-confirm]') &&
      document.activeElement?.textContent === (zh ? '保留记忆' : 'Keep memory'));
    document.activeElement.click();
    await wait('inbox-delete-kept', () => !document.querySelector('[data-memory-confirm]'));
    await startEdit();
    edit('memory-inbox-content', 'Inbox edited sample');
    document.querySelector('[data-inbox-save]').click();
    await wait('inbox-edited-confirmed', () => all('.memory-inbox-row').length === 0 &&
      !get('memory-inbox-content') && all('.memory-row').length === 2 &&
      document.activeElement === get('memory-title'));
    const confirmed = all('.memory-row').find(row => row.querySelector('.chat-text')?.textContent === 'Inbox edited sample');
    confirmed.querySelector('[data-memory-delete]').click();
    await wait('inbox-confirmed-delete', () => !!confirmed.querySelector('[data-memory-confirm]'));
    confirmed.querySelector('[data-memory-confirm]').click();
    await wait('inbox-confirmed-removed', () => all('.memory-row').length === 1 && memoryRow()?.textContent === updatedMemory);
  }
  async function addAndEditMemory() {
    await openMemory();
    if (!get('memory-empty') || get('memory-scope').value !== 'workspace') throw Error();
    edit('memory-content', 'password: synthetic-example');
    get('memory-save').click();
    await wait('memory-filter', () => get('memory-title').closest('dialog').querySelector('[role="alert"]')?.textContent ===
      (zh ? '这段文字可能包含敏感信息，请移除后再保存。' : 'This text appears to contain sensitive information. Remove it before saving.') &&
      !!get('memory-empty'));
    edit('memory-content', originalMemory);
    get('memory-save').click();
    await wait('memory-save', () => memoryRow()?.textContent === originalMemory && get('memory-content').value === '');
    document.querySelector('[data-memory-edit]').click();
    await wait('memory-edit', () => get('memory-content').value === originalMemory && document.activeElement === get('memory-content'));
    edit('memory-content', updatedMemory);
    get('memory-save').click();
    await wait('memory-edit-saved', () => memoryRow()?.textContent === updatedMemory && get('memory-content').value === '');
    document.querySelector('[data-memory-edit]').click();
    await wait('memory-replace-mode', () => get('archive-previous')?.checked === false);
    get('archive-previous').click();
    await wait('memory-replace-disabled', () => get('memory-save').disabled &&
      get('memory-save').textContent === (zh ? '替换' : 'Replace'));
    edit('memory-content', zh ? '扩展名按紫色备忘。' : 'Use the violet extension preference.');
    await wait('memory-replace-ready', () => !get('memory-save').disabled);
    get('memory-save').click();
    await wait('memory-replaced', () => all('.memory-row').length === 1 &&
      memoryRow()?.textContent === (zh ? '扩展名按紫色备忘。' : 'Use the violet extension preference.') && !get('archive-previous'));
    document.querySelector('[data-memory-edit]').click();
    await wait('memory-replace-reset', () => get('archive-previous')?.checked === false);
    get('archive-previous').click();
    edit('memory-content', updatedMemory);
    await wait('memory-replace-back-ready', () => !get('memory-save').disabled);
    get('memory-save').click();
    await wait('memory-replaced-back', () => memoryRow()?.textContent === updatedMemory && !get('archive-previous'));
    await checkInboxDrafts();
    await closeMemory();
  }
  async function removeMemory() {
    await openMemory();
    if (memoryRow()?.textContent !== updatedMemory) throw Error();
    document.querySelector('[data-memory-delete]').click();
    await wait('memory-confirm-delete', () => document.querySelector('[data-memory-confirm]') &&
      document.activeElement?.textContent === (zh ? '保留记忆' : 'Keep memory'));
    document.activeElement.click();
    await wait('memory-keep', () => !document.querySelector('[data-memory-confirm]') && memoryRow()?.textContent === updatedMemory);
    document.querySelector('[data-memory-delete]').click();
    await wait('memory-delete-button', () => !!document.querySelector('[data-memory-confirm]'));
    document.querySelector('[data-memory-confirm]').click();
    await wait('memory-deleted', () => !!get('memory-empty') && !memoryRow());
    await closeMemory();
  }
  const files = ['a.jpg','b.jpg','c.pdf','d.txt','e.txt'];
  const expected = files.flatMap(name => [name, name.split('.')[1] + '/' + name]);
  const paths = selector => all(selector).map(item => item.textContent.replaceAll('\\','/'));
  const title = zh ? '文件夹对话' : 'Folder conversation';
  try {
    const locale = zh ? 'zh-CN' : 'en';
    const radio = zh ? 'option-zh' : 'option-en';
    if (!get(radio).checked || document.documentElement.lang !== locale) {
      languageRouteTest.select(locale);
    }
    await wait('organizer-language', () => get(radio).checked && document.documentElement.lang === locale &&
      get('continue')?.disabled === false);
    await inspectDashboard(wait,zh,[]);
    get('continue').click();
    await wait('organizer-model', () => get('model-address') && get('model-key'));
    edit('model-address',`https://127.0.0.1:${port}/`);
    edit('model-key','sk-test-model-window');
    get('model-discover').click();
    await wait('organizer-discover', () => get('model-id')?.value ===
      (parallelReads ? 'organizer-parallel-reads' : advice ? 'organizer-advice' : 'organizer-tools'));
    get('model-check').click();
    await wait('organizer-check', () => get('model-save') && !get('model-save').disabled);
    get('model-save').click();
    await wait('organizer-save', () => !!get('folder-next'));
    get('folder-next').click();
    await wait('organizer-picker', () => !!get('folder-pick'));
    get('folder-pick').click();
    await wait('organizer-enter', () => get('chat-title')?.textContent === title &&
      document.activeElement === get('chat-title') && all('.chat-examples button').length === 3);
    if (document.querySelector('.pending-task,.task-report')) throw Error();
    if (!supportsDiagnostics) {
      get('chat-diagnostics').click();
      await wait('organizer-diagnostics-disabled', () => get('diagnostics-export')?.disabled &&
        !location.hash && document.activeElement === get('diagnostics-title') &&
        get('diagnostics-status')?.textContent === (zh ? '此版本不支持在当前平台导出诊断。未保存 ZIP。' :
          'This version doesn’t support diagnostic exports on this platform. No ZIP was saved.'));
      get('diagnostics-back').click();
      await wait('organizer-diagnostics-return', () => document.activeElement === get('chat-diagnostics'));
    }
    if (!document.querySelector('.boundary')?.textContent.includes('THALION.md')) throw Error();
    if (verifyMemory) {
      await checkJobs();
      await addAndEditMemory();
    }
    const examples = all('.chat-examples button');
    if (!diagnostics && examples[0].textContent !== (advice ? 'How do I sort files myself?' : zh ? '按类型整理文件' : 'Sort files by type')) throw Error();
    if (parallelReads) {
      edit('chat-message', 'List the four directories.');
      get('chat-send').click();
      await wait('organizer-parallel-results', () => !!document.querySelector('.task-outcome') &&
        document.body.textContent.includes('Four directory results received in order.'));
      if (document.querySelector('dialog,.undo-moves,.task-report .move-list') || all('.task-outcome').length !== 1) throw Error();
      await inspectDashboard(wait,zh,[2]);
      window.organizerStatus = 'passed';
      return;
    }
    if (diagnostics) {
      const open = async () => {
        get('chat-diagnostics').click();
        await wait('organizer-diagnostics-open', () => get('diagnostics-export')?.disabled === false &&
          get('diagnostics-title').textContent === (zh ? '诊断' : 'Diagnostics') &&
          document.activeElement === get('diagnostics-title') && get('chat-title').closest('section').hidden &&
          /^#diagnostics-settings-[1-9][0-9]*$/.test(location.hash) && get('diagnostics-status').textContent === '');
      };
      const close = async () => {
        get('diagnostics-back').click();
        await wait('organizer-diagnostics-back', () => !location.hash &&
          !get('chat-title').closest('section').hidden && document.activeElement === get('chat-diagnostics'));
      };
      const receipt = async (stage, message) => {
        const previous = get('diagnostics-status').textContent;
        get('diagnostics-export').click();
        await wait('organizer-diagnostics-' + stage, () => get('diagnostics-status').textContent !== '' &&
          get('diagnostics-status').textContent !== previous && get('diagnostics-export').disabled === false);
        const shown = get('diagnostics-status').textContent;
        if (shown !== message) {
          const reason = diagnosticFailureReason(shown);
          window.organizerStatus = `organizer-diagnostics-${stage}-${reason}`;
          throw Error();
        }
      };
      await open();
      const first = location.hash;
      await checkpoint('before-export');
      const exportDiagnostics = () => window.__TAURI_INTERNALS__.invoke('export_diagnostics');
      const delayed = exportDiagnostics();
      await wait('organizer-diagnostics-picker', () => window.diagnosticsPickerWaiting === true);
      if ((await exportDiagnostics()).kind !== 'busy') {
        window.organizerStatus = 'organizer-diagnostics-concurrent';
        throw Error();
      }
      await close();
      const outside = await exportDiagnostics();
      if (outside.kind !== 'not_saved' || outside.reason !== 'changed') {
        window.organizerStatus = 'organizer-diagnostics-outside';
        throw Error();
      }
      await open();
      const revoked = await delayed;
      if (location.hash === first || revoked.kind !== 'not_saved' || revoked.reason !== 'changed' ||
          get('diagnostics-status').textContent !== '') {
        window.organizerStatus = 'organizer-diagnostics-revocation';
        throw Error();
      }
      await checkpoint('export-revoked');
      const staged = exportDiagnostics();
      await wait('organizer-diagnostics-stage', () => window.diagnosticsStageWaiting === true);
      await checkpoint('export-staged');
      await close();
      await open();
      const discarded = await staged;
      if (discarded.kind !== 'not_saved' || discarded.reason !== 'changed' || get('diagnostics-status').textContent !== '') {
        window.organizerStatus = 'organizer-diagnostics-stage-revoke';
        throw Error();
      }
      await checkpoint('export-stage-revoked');
      await receipt('cancel', zh ? '已取消导出。' : 'Export canceled.');
      await checkpoint('export-cancelled');
      await close();
      examples[0].click();
      await wait('organizer-advice', () => !!document.querySelector('.task-outcome') && !get('chat-diagnostics').disabled);
      await open();
      if (location.hash === first) throw Error();
      await receipt('occupied', zh ? '该名称已被占用。请为 ZIP 选择一个新文件名。' : 'That name is already in use. Choose a new .zip name.');
      await checkpoint('export-occupied');
      await receipt('save', zh ? '诊断 ZIP 已保存。' : 'The diagnostic ZIP was saved.');
      await checkpoint('export-saved');
      await close();
      if (all('.task-outcome').length !== 1) throw Error();
      window.organizerStatus = 'passed';
      return;
    }
    examples[0].click();
    if (!advice) {
      for (const approved of [false,true]) {
        if (approved) { edit('chat-message',zh ? '再次整理文件。' : 'Sort the files again.'); get('chat-send').click(); }
        await wait('organizer-preview', () => get('refuse-moves') && document.activeElement === get('refuse-moves') &&
          JSON.stringify(paths('dialog .move-list bdi')) === JSON.stringify(expected));
        await checkpoint(approved ? 'before-approve' : 'before-refuse');
        get(approved ? 'approve-moves' : 'refuse-moves').click();
        await wait('organizer-finish', () => !document.querySelector('dialog[open]') && all('.task-outcome').length === (approved ? 2 : 1));
        if (!approved) {
          if (document.querySelector('.undo-moves') || !document.body.textContent.includes(zh ? '未获批准的移动没有执行' : 'were not approved were not performed')) throw Error();
          await checkpoint('refused');
          if (verifyMemory) await removeMemory();
        }
      }
      await wait('organizer-result', () => JSON.stringify(paths('.task-report .move-list bdi')) === JSON.stringify(expected) &&
        !!document.querySelector('.undo-moves') && all('.task-report .usage-report dd').some(item => item.textContent === '44'));
      await checkpoint('moved');
      await inspectDashboard(wait,zh,[3,3]);
      get('chat-back').click();
      await wait('organizer-stay', () => document.activeElement === document.querySelector('dialog [data-default]'));
      document.querySelector('dialog [data-default]').click();
      document.querySelector('.undo-moves').click();
      if (partialUndo) {
        const report = () => all('.task-report').at(-1);
        const restored = count => report().querySelector('[role="status"] p')?.textContent ===
          `Files restored this time: ${count}.`;
        const conflicts = () => paths('.task-report [role="status"] li bdi');
        for (const [count, name] of [[4, 'partial'], [0, 'blocked-again']]) {
          await wait(`organizer-${name}`, () => restored(count) && conflicts().includes('c.pdf') &&
            conflicts().includes('pdf/c.pdf') && report().textContent.includes('changed files are not overwritten') &&
            report().querySelector('.undo-moves:not([disabled])')?.textContent === 'Retry undo');
          await checkpoint(name);
          report().querySelector('.undo-moves').click();
        }
        await wait('organizer-last-file', () => restored(1) && !conflicts().length &&
          !report().querySelector('.undo-moves'));
      } else {
        await wait('organizer-undo', () => !document.querySelector('.undo-moves') && document.body.textContent.includes(
          zh ? '本次已恢复的文件数：5。' : 'Files restored this time: 5.'));
      }
      await checkpoint('restored');
      edit('chat-message',zh ? '再列出移动清单。' : 'Show the moves again.');
      get('chat-send').click();
      await wait('organizer-stop-preview', () => !!get('refuse-moves') && document.activeElement === get('refuse-moves'));
      const stop = all('dialog button').find(button => button.textContent === (zh ? '停止任务' : 'Stop task'));
      stop.click();
      await wait('organizer-stopped', () => all('.task-outcome').length === 3 &&
        all('.task-outcome').at(-1).textContent.includes(zh ? '已停止' : 'stopped') && !document.querySelector('dialog,.undo-moves'));
      await checkpoint('stopped');
    } else {
      await wait('organizer-advice', () => !!document.querySelector('.task-outcome'));
      if (!document.querySelector('.task-report')?.textContent.includes('Project notes were truncated at 4 KiB.')) throw Error();
      if (document.querySelector('dialog,.undo-moves,.task-report .move-list') || !document.body.textContent.includes('Reviewed.')) throw Error();
      await inspectDashboard(wait,zh,[1]);
    }
    get('chat-back').click();
    await wait('organizer-return', () => !!get('folder-pick') && document.activeElement === get('folder-title'));
    get('folder-pick').click();
    await wait('organizer-fresh', () => get('chat-title')?.textContent === title && all('.chat-examples button').length === 3 &&
      !document.querySelector('.task-report,.undo-moves'));
    if (verifyMemory) {
      edit('chat-message', zh ? '记住：password: synthetic-example' : 'Remember: password: synthetic-example');
      get('chat-send').click();
      await wait('local-memory-blocked', () => !!document.querySelector('.conversation-panel [role="alert"]') && !get('chat-send').disabled);
      const preference = zh ? '行程使用蓝色标题' : 'Use blue calendar headings';
      edit('chat-message',(zh ? '记住：' : 'Remember: ') + preference);
      get('chat-send').click();
      await wait('local-memory-saved', () => get('memory-receipt')?.textContent === (zh ?
        '已记在此文件夹下。这条消息没有发送给模型。' : 'Saved for this folder. This message was not sent to the model.') && !get('chat-message').value);
      if (document.querySelector('.task-report,.pending-task')) throw Error();
      await openMemory();
      if (all('.memory-row').length !== 1 || memoryRow()?.textContent !== preference) throw Error();
      await closeMemory();
    }
    window.organizerStatus = 'passed';
  } catch {
    if (!window.organizerStatus?.startsWith('organizer-diagnostics-')) {
      window.organizerStatus = stage === 'organizer-model' && get('language-panel') ? 'organizer-still-on-language' : stage;
    }
  } finally {
    wakeWaiters.clear();
    delete window.__organizerWake;
  }
}
