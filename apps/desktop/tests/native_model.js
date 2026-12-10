async function runModelProbe(port, phase) {
  const get = id => document.getElementById(id);
  const address = `https://127.0.0.1:${port}/`;
  const reopening = phase === 'model-reopen';
  let stage = 'model-start';
  async function wait(name, predicate) {
    stage = name;
    const start = Date.now();
    while (!predicate()) {
      if (Date.now() - start > 9000) throw new Error();
      await new Promise(resolve => setTimeout(resolve, 35));
    }
  }
  function edit(id, value) {
    const field = get(id);
    const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), 'value').set;
    setter.call(field, value);
    field.dispatchEvent(new Event(field.tagName === 'SELECT' ? 'change' : 'input', {bubbles:true}));
  }
  const buttons = () => [...document.querySelectorAll('.suggestions button')];
  try {
    const locale = reopening ? 'zh-CN' : 'en';
    if (!get(reopening ? 'option-zh' : 'option-en').checked || document.documentElement.lang !== locale) {
      languageRouteTest.select(locale);
      await wait('model-language', () => languageRouteTest.ready());
    }
    get('continue').click();
    await wait('model-presets', () => get('model-service')?.options.length === 4 && get('model-key')?.type === 'password');
    if (get('model-service').value !== 'relay' || get('model-key').value !== '') throw new Error();
    if (reopening) {
      await wait('model-reopen-choice', () => get('model-address').value === address &&
        get('key-hint').textContent.includes('留空') && document.body.textContent.includes('manual-chat-only'));
    } else {
      get('model-discover').click();
      await wait('model-missing-address', () => get('model-error')?.textContent.includes('HTTPS'));
      edit('model-address', 'not-an-address');
      edit('model-key', 'sk-test-model-window');
      get('model-discover').click();
      await wait('model-invalid-address', () => get('model-error')?.textContent.includes('HTTPS'));
      edit('model-service', 'openai');
      await wait('model-key-cleared', () => !get('model-address') && !get('relay-disclosure') && get('model-key').value === '');
      edit('model-service', 'relay');
      await wait('model-switch-relay', () => get('model-address')?.value === '');
      edit('model-address', address);
      edit('model-key', 'sk-test-model-window');
    }
    get('model-discover').click();
    await wait('model-discovery', () => buttons().length === 8 && get('model-id')?.value ===
      (reopening ? 'manual-chat-only' : 'fixture-01'));
    if (!reopening) {
      edit('model-search', 'fixture-09');
      await wait('model-local-search', () => buttons().length === 1 && buttons()[0].textContent === 'fixture-09');
      buttons()[0].click();
      await wait('model-pick', () => get('model-id').value === 'fixture-09');
      edit('model-id', 'manual-chat-only');
      get('model-check').click();
      await wait('model-four-checks', () => document.querySelectorAll('.check-results dd').length === 4 &&
        document.querySelector('.check-results dd').textContent.includes('Chat only') && !get('model-save')?.disabled);
      if (phase === 'model-save') {
        get('model-save').click();
        await wait('model-published', () => get('model-saved')?.textContent === 'Model saved' && !get('model-key'));
        get('folder-next').click();
        await wait('model-folder-step', () => get('folder-title')?.textContent === 'Choose a working folder' && !!get('folder-pick'));
        get('folder-back').click();
        await wait('model-return-from-folder', () => get('model-address')?.value === address && get('model-key')?.value === '');
      }
    }
    get('back').click();
    await wait('model-back', () => !!get(reopening ? 'option-zh' : 'option-en')?.checked);
    window.modelProbeResult = 'passed';
  } catch {
    window.modelProbeResult = stage === 'model-presets' && get('language-panel') ? 'model-still-on-language' : stage;
  }
}
