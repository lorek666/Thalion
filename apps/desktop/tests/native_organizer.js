async function runOrganizer(port, phase) {
  const diagnostics = phase.startsWith('organizer-diagnostics-');
  const zh = phase === 'organizer-zh' || phase === 'organizer-diagnostics-zh';
  const advice = phase === 'organizer-advice' || diagnostics;
  const partialUndo = phase === 'organizer-partial-undo';
  const get = id => document.getElementById(id);
  const all = selector => [...document.querySelectorAll(selector)];
  let stage = 'organizer-start';
  async function wait(name, check) {
    stage = name;
    const start = Date.now();
    while (!check()) {
      if (Date.now() - start > 10000) throw Error();
      await new Promise(resolve => setTimeout(resolve, 35));
    }
  }
  async function checkpoint(name) {
    window.organizerStatus = name;
    await wait(name, () => window.organizerAck === name);
    window.organizerStatus = 'waiting';
  }
  function edit(id,value) {
    const element = get(id);
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element),'value').set.call(element,value);
    element.dispatchEvent(new Event('input',{bubbles:true}));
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
    get('continue').click();
    await wait('organizer-model', () => get('model-address') && get('model-key'));
    edit('model-address',`https://127.0.0.1:${port}/`);
    edit('model-key','sk-test-model-window');
    get('model-discover').click();
    await wait('organizer-discover', () => get('model-id')?.value === (advice ? 'organizer-advice' : 'organizer-tools'));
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
    const examples = all('.chat-examples button');
    if (!diagnostics && examples[0].textContent !== (advice ? 'How do I sort files myself?' : zh ? '按类型整理文件' : 'Sort files by type')) throw Error();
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
          const reason = /^The work folder|^工作文件夹/.test(shown) ? 'changed' :
            /^This version|^此版本/.test(shown) ? 'platform' : /^We couldn’t confirm|^无法确认/.test(shown) ? 'unknown' : 'other';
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
        }
      }
      await wait('organizer-result', () => JSON.stringify(paths('.task-report .move-list bdi')) === JSON.stringify(expected) &&
        !!document.querySelector('.undo-moves') && all('.task-report .usage-report dd').some(item => item.textContent === '44'));
      await checkpoint('moved');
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
      if (document.querySelector('dialog,.undo-moves,.task-report .move-list') || !document.body.textContent.includes('Reviewed.')) throw Error();
    }
    get('chat-back').click();
    await wait('organizer-return', () => !!get('folder-pick') && document.activeElement === get('folder-title'));
    get('folder-pick').click();
    await wait('organizer-fresh', () => get('chat-title')?.textContent === title && all('.chat-examples button').length === 3 &&
      !document.querySelector('.task-report,.undo-moves'));
    window.organizerStatus = 'passed';
  } catch {
    if (!window.organizerStatus?.startsWith('organizer-diagnostics-')) {
      window.organizerStatus = stage === 'organizer-model' && get('language-panel') ? 'organizer-still-on-language' : stage;
    }
  }
}
