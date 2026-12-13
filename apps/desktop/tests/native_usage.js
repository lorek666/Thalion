async function inspectDashboard(wait, zh, tasks) {
  const get = id => document.getElementById(id);
  const calls = tasks.length === 0 ? 0 : tasks.reduce((sum, n) => sum + n, 0);
  await wait('organizer-usage-open', () => get('usage-open')?.disabled === false);
  get('usage-open').click();
  await wait('organizer-usage-dialog', () => get('usage-title')?.textContent === (zh ? 'Token 用量看板' : 'Token usage dashboard')
    && document.activeElement === get('usage-title'));
  const value = (row, field) => row.querySelector('[data-metric="' + field + '"] dd strong')?.textContent;
  const rows = () => [...document.querySelectorAll('.usage-group')];
  for (const axis of ['session','task','model']) {
    const select = get('usage-' + axis);
    if (select.getAttribute('aria-pressed') !== 'true') select.click();
    const expected = axis === 'task' ? tasks : calls ? [calls] : [];
    await wait('organizer-usage-' + axis, () => select.getAttribute('aria-pressed') === 'true' &&
      (expected.length ? rows().length === expected.length && rows().every((row,index) =>
        value(row,'input') === String(39 * expected[index]) && value(row,'output') === String(5 * expected[index])
        && value(row,'total') === String(44 * expected[index]) && Number(value(row,'estimated')?.replaceAll(',','')) > 0
        && value(row,'cache') === (zh ? '无法计算' : 'Not available')
        && row.querySelector('[data-metric="input"] small')?.textContent === (zh ?
          '已记录 ' + expected[index] + ' / ' + expected[index] + ' 次' : 'Calls with data: ' + expected[index] + '/' + expected[index]))
      : !!get('usage-empty')));
    if (axis === 'model' && calls && rows()[0].querySelector('h3 bdi')?.textContent !==
      (calls === 1 ? 'organizer-advice' : calls === 2 ? 'organizer-parallel-reads' : 'organizer-tools')) throw Error();
  }
  get('usage-refresh').click();
  await wait('organizer-usage-refresh', () => get('usage-refresh').disabled === false &&
    (calls ? rows().length === 1 && value(rows()[0],'total') === String(44 * calls) : !!get('usage-empty')));
  get('usage-close').click();
  await wait('organizer-usage-close', () => !get('usage-title') && document.activeElement === get('usage-open'));
}
