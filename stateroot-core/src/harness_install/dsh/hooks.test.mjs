import assert from 'node:assert/strict'
import { mkdir, mkdtemp, writeFile, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { setTimeout as delay } from 'node:timers/promises'
import { apply } from './hooks.mjs'

// Exercise the installed plugin's real subprocess/stdin/stdout boundary.
// Node runs the fixture named `hook`, so this also works without shell scripts
// or executable-mode support on Windows. No provider or live profile is used.
async function fixture(t, mode = {}) {
  const cwd = await mkdtemp(join(tmpdir(), 'stateroot-dsh-hooks-'))
  await writeFile(join(cwd, 'mode.json'), JSON.stringify(mode))
  await writeFile(join(cwd, 'hook'), `
const fs = require('node:fs')
const mode = JSON.parse(fs.readFileSync('mode.json', 'utf8'))
const event = process.argv[2]
let input = ''
process.stdin.on('data', chunk => input += chunk)
process.stdin.on('end', () => {
  const payload = JSON.parse(input)
  const finish = () => {
    let calls = []
    try { calls = fs.readFileSync('calls.jsonl', 'utf8').trim().split('\\n').filter(Boolean).map(JSON.parse) } catch {}
    fs.appendFileSync('calls.jsonl', JSON.stringify({ event, payload }) + '\\n')
    if (event === 'session_start') {
      if (mode.failStart === 'always' || (mode.failStart === 'once' && !calls.some(c => c.event === event))) process.exitCode = 1
      else {
        process.stdout.write('SESSION-DIGEST' + (mode.frame ? process.env.STATEROOT_DSH_FRAME : ''))
        if (mode.frame) setTimeout(() => fs.writeFileSync('finished', 'done'), 800)
      }
    }
    if (event === 'user_prompt_submit' && mode.fallback) process.stdout.write('FALLBACK-DIGEST')
    if (event === 'post_compaction') process.stdout.write('COMPACTION-DIGEST')
    if (event === 'tool_failure' && mode.failCapture) process.exitCode = 1
    if (event === 'tool_failure' && mode.softCapture) process.stderr.write('capture could not be persisted')
  }
  setTimeout(finish, event === 'post_compaction' ? 80 : event === 'post_tool_use' ? 50 : 0)
})
`)
  const handlers = new Map()
  const warnings = []
  apply({ on: (event, handler) => handlers.set(event, handler), logger: { warn: text => warnings.push(text) } }, { command: process.execPath })
  const session = { id: 'fixture-session', header: { cwd } }
  const pre = (step = 1, signal = new AbortController().signal) => {
    const messages = [{ role: 'user', content: [{ type: 'text', text: 'Keep working' }] }]
    return handlers.get('agent/pre-step')({ agent: { session }, step, messages, signal }, async () => ({ kind: 'enter', messages }))
  }
  const calls = async () => {
    try { return (await readFile(join(cwd, 'calls.jsonl'), 'utf8')).trim().split('\n').filter(Boolean).map(JSON.parse) }
    catch { return [] }
  }
  const stop = (current = session) => handlers.get('agent/turn-stopping')({ agent: { session: current } })
  t.after(async () => {
    await handlers.get('session/disposed')(session)
    await rm(cwd, { recursive: true, force: true })
  })
  return { handlers, session, pre, calls, stop, warnings }
}

const digests = decision => decision.messages.filter(message => message.source?.kind === 'stateroot')

test('failed initial delivery retries, and prompt fallback is actually injected', async t => {
  const retry = await fixture(t, { failStart: 'once' })
  assert.equal(digests(await retry.pre()).length, 0)
  assert.equal(digests(await retry.pre())[0].content[0].text, 'SESSION-DIGEST')
  assert.equal(digests(await retry.pre()).length, 0, 'successful delivery is not repeated')
  assert.equal((await retry.calls()).filter(call => call.event === 'session_start').length, 2)
  assert.ok(retry.warnings.some(text => text.includes('session_start')))

  const fallback = await fixture(t, { failStart: 'always', fallback: true })
  assert.equal(digests(await fallback.pre())[0].content[0].text, 'FALLBACK-DIGEST')
  const prompt = (await fallback.calls()).find(call => call.event === 'user_prompt_submit')
  assert.equal(prompt.payload.prompt, 'Keep working')

  const unavailable = await fixture(t, { failStart: 'always' })
  for (let step = 1; step <= 6; step++) await unavailable.pre(step)
  assert.equal((await unavailable.calls()).filter(call => call.event === 'session_start').length, 2)
})

test('a flushed DSH context arrives once while post-output maintenance is running', async t => {
  const f = await fixture(t, { frame: true })
  const decisions = await Promise.all([f.pre(2), f.pre(3)])
  assert.deepEqual(decisions.flatMap(digests).map(m => m.content[0].text), ['SESSION-DIGEST'])
  const finished = join(f.session.header.cwd, 'finished')
  await assert.rejects(readFile(finished), { code: 'ENOENT' })
  for (let i = 0; i < 60 && !(await readFile(finished).catch(() => null)); i++) await delay(50)
  assert.equal(await readFile(finished, 'utf8'), 'done')
  assert.equal((await f.calls()).filter(c => c.event === 'session_start').length, 1)
})

test('compaction reanchors on the next step of the same turn, even while the hook is pending', async t => {
  const f = await fixture(t)
  assert.equal(digests(await f.pre()).length, 1)
  f.handlers.get('session/event')(f.session, { type: 'compaction/end' })
  const next = await f.pre(2)
  assert.equal(digests(next)[0].content[0].text, 'COMPACTION-DIGEST')
  assert.equal(digests(await f.pre(3)).length, 0)
})

test('full tool evidence and native call identity arrive before the closing boundary', async t => {
  const f = await fixture(t)
  const result = { isError: false, content: [{ type: 'text', text: 'x'.repeat(12000) + 'TAIL-CANARY' }] }
  f.handlers.get('tools/result')({ agent: { session: f.session }, callId: 'native-call-1', name: 'read_file', arguments: { path: 'test.txt' } }, result)
  await f.stop()
  const calls = await f.calls()
  assert.deepEqual(calls.map(call => call.event), ['post_tool_use', 'stop'])
  assert.deepEqual(calls[0].payload.tool_response, result)
  assert.equal(calls[0].payload.tool_call_id, 'native-call-1')
})

test('bursts queue beyond the process limit instead of losing events', async t => {
  const f = await fixture(t)
  const sessions = Array.from({ length: 9 }, (_, index) => ({ id: `burst-${index}`, header: f.session.header }))
  for (const session of sessions) {
    f.handlers.get('tools/result')({ agent: { session }, callId: session.id, name: 'read_file', arguments: {} }, { isError: false, content: [] })
  }
  await Promise.all(sessions.map(session => f.stop(session)))
  const captures = (await f.calls()).filter(call => call.event === 'post_tool_use')
  assert.equal(captures.length, 9)
  assert.equal(new Set(captures.map(call => call.payload.tool_call_id)).size, 9)
  assert.deepEqual(f.warnings, [])
})

test('tool failures use their native boundary and failed capture is visible', async t => {
  const f = await fixture(t, { failCapture: true })
  f.handlers.get('tools/result')({ agent: { session: f.session }, name: 'failed_tool', arguments: {} }, { isError: true, content: [] })
  await f.stop()
  assert.deepEqual((await f.calls()).map(call => call.event), ['tool_failure', 'stop'])
  assert.ok(f.warnings.some(text => text.includes('tool_failure')))
  const soft = await fixture(t, { softCapture: true })
  soft.handlers.get('tools/result')({ agent: { session: soft.session }, name: 'failed_tool', arguments: {} }, { isError: true, content: [] })
  await soft.stop()
  assert.ok(soft.warnings.some(text => text.includes('capture could not be persisted')))
})

test('an idle DSH agent wakes on peer mail and acknowledges after native admission', async t => {
  const f = await fixture(t)
  const { cwd } = f.session.header
  await mkdir(join(cwd, 'pending'))
  await writeFile(join(cwd, 'pending', 'exchange.json'), '{}')
  await writeFile(join(cwd, 'peer'), `
const fs = require('node:fs')
if (process.argv[2] === 'join') process.stdout.write(JSON.stringify({
  peer: { address: 'receiver', harness: 'dsh', session: 'fixture-session' }, inbox_directory: require('node:path').resolve('pending')
}))
if (process.argv[2] === 'receive') {
  process.stdout.write(JSON.stringify({ thread: 'exchange', to: 'receiver', notice: 'Peer update' }) + '\\n')
  let ack = ''
  process.stdin.on('data', data => ack += data)
  process.stdin.on('end', () => {
    if (ack === 'exchange\\n') {
      fs.unlinkSync('pending/exchange.json')
      fs.writeFileSync('ack', ack)
    }
  })
}
`)
  const messages = []
  f.session.deriveMessages = () => messages
  let admit
  const followup = new Promise(resolve => {
    f.handlers.get('agent/created')({
      agent: { session: f.session, status: 'idle', followup(message) {
        admit = () => {
          messages.push(message)
          f.handlers.get('session/event')(f.session, { type: 'user/message', data: message })
        }
        resolve(message)
      }},
    })
  })
  const message = await Promise.race([
    followup,
    delay(4000, undefined, { ref: false }).then(() => { throw new Error('no idle wake') }),
  ])
  assert.equal(message.content[0].text, 'Peer update')
  await assert.rejects(readFile(join(cwd, 'ack')))
  admit()
  let ack
  for (let attempt = 0; attempt < 40 && !ack; attempt++) {
    await delay(25)
    ack = await readFile(join(cwd, 'ack'), 'utf8').catch(() => undefined)
  }
  assert.equal(ack, 'exchange\n')
  assert.equal(messages.length, 1)
})

test('busy DSH accepts steering while an ordinary follow-up awaits presentation', async t => {
  const f = await fixture(t)
  const { cwd } = f.session.header
  const pending = join(cwd, 'pending')
  await mkdir(pending)
  await writeFile(join(cwd, 'peer'), `
const fs = require('node:fs')
const thread = process.argv.at(-1)
const mode = thread === 'steer' ? 'steer' : 'followup'
if (process.argv[2] === 'join') process.stdout.write(JSON.stringify({
  peer: { address: 'receiver', harness: 'dsh', session: 'fixture-session' }, inbox_directory: require('node:path').resolve('pending'),
  receive_modes: true, receive_thread: true, receive_attempts: true
}))
if (process.argv[2] === 'receive' && fs.existsSync('pending/'+thread+'.json')) {
  const uncertain = fs.existsSync('attempt-'+thread)
  process.stdout.write(JSON.stringify({ thread, to: 'receiver', notice: thread, mode, uncertain })+'\\n')
  require('node:readline').createInterface({input: process.stdin}).on('line', line => {
    const ack = JSON.parse(line)
    if (ack.stage === 'attempting') {
      fs.writeFileSync('attempt-'+thread, line)
      process.stdout.write(JSON.stringify({thread, stage:'attempting'})+'\\n')
    } else {
      fs.unlinkSync('pending/'+thread+'.json')
      fs.writeFileSync('ack-'+thread, line)
    }
  })
}
`)
  const admitted = []
  const offers = new Map()
  await writeFile(join(cwd, 'attempt-abandoned'), 'uncertain')
  await writeFile(join(pending, 'abandoned.json'), '{}')
  f.session.deriveMessages = () => admitted
  const agent = {
    session: f.session, status: 'running',
    followup: message => {
      assert.equal(message.source.mode, 'followup')
      offers.set(message.content[0].text, message)
    },
    steer: message => {
      assert.equal(message.source.mode, 'steer')
      offers.set(message.content[0].text, message)
    },
  }
  f.handlers.get('agent/created')({ agent })
  for (const mode of ['followup', 'steer']) {
    await writeFile(join(pending, mode + '.json'), '{}')
    for (let i = 0; !offers.has(mode) && i < 160; i++) await delay(25)
    assert.equal(offers.get(mode)?.content[0].text, mode)
    await assert.rejects(readFile(join(cwd, 'ack-' + mode)))
  }
  assert.equal(offers.has('abandoned'), false, 'an uncertain older offer cannot block or duplicate a later follow-up')
  for (const mode of ['steer', 'followup']) {
    const message = offers.get(mode)
    admitted.push(message)
    f.handlers.get('session/event')(f.session, { type: 'user/message', data: message })
    let receipt
    for (let i = 0; !receipt && i < 80; i++) {
      await delay(25)
      receipt = await readFile(join(cwd, 'ack-' + mode), 'utf8').catch(() => undefined)
    }
    assert.deepEqual(JSON.parse(receipt), { thread: mode, mode, native_id: message.id })
  }
})
