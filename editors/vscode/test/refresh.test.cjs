const assert = require('node:assert/strict');
const test = require('node:test');
const { singleFlight } = require('../out/refresh');

test('timer, watcher and user refreshes share one pending run', async () => {
  let finish;
  let calls = 0;
  const refresh = singleFlight(() => { calls++; return new Promise(resolve => { finish = resolve; }); });
  const first = refresh();
  assert.equal(refresh(), first);
  assert.equal(refresh(), first);
  await Promise.resolve();
  assert.equal(calls, 1);
  finish('fresh');
  assert.equal(await first, 'fresh');
  const next = refresh();
  await Promise.resolve();
  assert.equal(calls, 2);
  finish('new');
  assert.equal(await next, 'new');
});

test('failure releases the refresh slot for recovery', async () => {
  let calls = 0;
  const refresh = singleFlight(async () => { if (++calls === 1) throw new Error('timeout'); return 'recovered'; });
  await assert.rejects(refresh(), /timeout/);
  assert.equal(await refresh(), 'recovered');
});

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { StoreReader, storeChange, readStore } = require('../out/storeReader');
const { StoreRefresh } = require('../out/refresh');

test('incremental refresh agrees with a cold read through edits, missed events and deletes', t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'stateroot-refresh-'));
  const file = rel => path.join(root, '.stateroot', rel);
  const read = fs.readFileSync;
  t.after(() => { fs.readFileSync = read; fs.rmSync(root, { recursive: true, force: true }); });
  for (const dir of ['roots','plans','todos/claude','memories','delegations']) fs.mkdirSync(file(dir), { recursive: true });
  const write = (rel, value) => fs.writeFileSync(file(rel), JSON.stringify(value));
  write('manifest.json', { name: 'Demo' });
  write('plans/p.json', { id: 'p', status: 'active' });
  write('todos/claude/t.json', { harness: 'claude', items: [{ content: 'TODO' }] });
  write('delegations/d.json', { id: 'd', status: 'running' });
  for (let i = 0; i < 90; i++) write('roots/' + i + '.json', { id: 'r' + i });
  const reader = new StoreReader();
  const refresh = (...changes) => reader.refresh({root, changes});
  // Hold a separate copy, just like the host on the other side of the worker.
  const state = structuredClone(refresh('*'));
  let reads = 0;
  fs.readFileSync = function(f, ...args) {
    if (String(f).endsWith('.json') && !String(f).endsWith('manifest.json')) reads++;
    return read.call(this, f, ...args);
  };
  write('plans/p.json', { id: 'p', status: 'closed' });
  Object.assign(state, refresh('plans/p.json'));
  assert.equal(state.plans[0].status, 'closed');
  assert.equal(reads, 1, 'changing one record reads only that record');
  assert.equal(storeChange(root, file('spool/segments/session.jsonl')), undefined);
  assert.equal(storeChange(root, file('local/capture-index/file.sqlite')), undefined);
  assert.equal(storeChange(root, file('delegations/log.log')), undefined);
  assert.equal(storeChange(root, file('local/projections/continuity.v1.json')), 'local/projections/continuity.v1.json');
  write('roots/new.json', { id: 'added' });
  fs.unlinkSync(file('roots/1.json'));
  write('delegations/d.json', { id: 'd', outcome: 'failed' });
  fs.writeFileSync(file('memories/episodic.jsonl'), JSON.stringify({ts:'today', harness:'尾'.repeat(8300)}) + '\n\n');
  Object.assign(state, refresh('*'));
  assert.equal(state.latestActivity.harness, '尾'.repeat(8300));
  assert.equal(state.storeDelegations[0].outcome, 'failed');
  assert.ok(state.roots.some(r => r.id === 'added'));
  assert.ok(!state.roots.some(r => r.id === 'r1'));
  assert.deepEqual(refresh('*'), {});
  fs.readFileSync = read;
  assert.deepEqual(state, readStore(root));
});

test('reader runs outside the host and coalesces events without losing a project switch', async t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'stateroot-worker-'));
  t.after(() => fs.rmSync(root, {recursive:true,force:true}));
  const other = path.join(root,'other');
  for (const dir of [root,other]) {
    fs.mkdirSync(path.join(dir,'.stateroot'),{recursive:true});
    fs.writeFileSync(path.join(dir,'.stateroot','manifest.json'),JSON.stringify({ name:path.basename(dir) }));
  }
  const patch = await new Promise((resolve,reject) => {
    const worker = new StoreRefresh((folder, data) => {
      if (folder !== other) reject(new Error('stale project'));
      else resolve(data);
    }, reject);
    t.after(() => worker.dispose());
    worker.request(root);
    worker.request(other);
    worker.request(other, undefined, ['manifest.json']);
  });
  assert.equal(patch.manifest.name,'other');
});
