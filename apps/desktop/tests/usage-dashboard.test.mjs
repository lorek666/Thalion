import assert from 'node:assert/strict';
import test from 'node:test';
import {createUsageDashboard, parseUsagePage} from '../src/usage-dashboard.ts';

const key = session => ({by:'session',session});
const sum = (tokens,reports = 1) => ({tokens,reports});
const group = (key, changes = {}) => ({
  key,calls:2,actual:{input:sum('9007199254740993'),output:sum('0',2)},
  estimated_input:sum('13',2),cache_hit:null,...changes,
});
const empty = {groups:[],next:null};

test('dashboard keeps exact sums, actual zero, missing fields and eligible cache coverage distinct', () => {
  const row = group(key('one'),{cache_hit:{fraction:0,reports:1}});
  const page = {groups:[row],next:null};
  assert.deepEqual(parseUsagePage('session',page),page);
  const other = {by:'task',session:'s',task:null};
  assert.deepEqual(parseUsagePage('task',{groups:[group(other)],next:null}).groups[0].key,other);
  for (const changes of [
    {calls:0},{actual:{input:sum('01')}},{actual:{output:sum(9007199254740992)}},
    {actual:{input:sum('1',3)}},{actual:{input:sum('1',0)}},{estimated_input:sum('-1')},
    {cache_hit:{fraction:Infinity,reports:1}},{cache_hit:{fraction:-1,reports:1}},
    {key:{by:'model',model:'m',provider:'p'}},
  ]) assert.throws(() => parseUsagePage('session',{groups:[{...row,...changes}],next:null}));
  assert.throws(() => parseUsagePage('session',{groups:[],next:key('no-row')}));
  assert.throws(() => parseUsagePage('session',{groups:[row],next:key('other')}));
  assert.throws(() => parseUsagePage('session',{groups:Array(21).fill(row),next:null}));
});

function fixture() {
  const requests = [], views = [];
  const dashboard = createUsageDashboard((command,args) => new Promise((resolve,reject) => {
    assert.equal(command,'read_usage_dashboard');
    requests.push({args,resolve,reject});
  }), view => views.push(view));
  return {dashboard, requests, views, last:() => views.at(-1)};
}

test('group switches and closing discard late successes and failures without calling a model', async () => {
  const {dashboard,requests,views,last} = fixture();
  assert.equal(requests.length,0);
  const first = dashboard.load('session'), second = dashboard.load('model');
  assert.deepEqual(requests.map(row => row.args),[{axis:'session',after:null},{axis:'model',after:null}]);
  requests[1].resolve(empty);
  await second;
  requests[0].reject(Error('old'));
  await first;
  assert.equal(last().axis,'model');
  assert.deepEqual(last().page,empty);
  const third = dashboard.refresh();
  dashboard.dispose();
  const count = views.length;
  requests[2].resolve({groups:[group(key('wrong axis'))],next:null});
  await third;
  await dashboard.load('task');
  assert.equal(requests.length,3);
  assert.equal(views.length,count);
});

test('next and previous use whole composite cursors; a failed page can be retried or left', async () => {
  const {dashboard,requests,last} = fixture();
  const lastKey = {by:'model',provider:'p',model:'same-name'};
  const first = dashboard.load('model');
  requests[0].resolve({groups:[group(lastKey)],next:lastKey});
  await first;
  const next = dashboard.next();
  await dashboard.next();
  assert.equal(requests.length,2);
  assert.deepEqual(requests[1].args,{axis:'model',after:lastKey});
  requests[1].reject(Error('unavailable'));
  await next;
  assert.equal(last().status,'error');
  assert.equal(last().canPrevious,true);
  const retry = dashboard.refresh();
  assert.deepEqual(requests[2].args,requests[1].args);
  requests[2].resolve(empty);
  await retry;
  const back = dashboard.previous();
  assert.deepEqual(requests[3].args,{axis:'model',after:null});
  requests[3].resolve(empty);
  await back;
  assert.equal(last().canPrevious,false);
});
