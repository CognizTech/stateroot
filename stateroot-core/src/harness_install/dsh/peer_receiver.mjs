// StateRoot managed peer receiver. Native submission and proof
// come from the bound host; an accepted CLI handshake does not prove display.
import { execFile as peerExec, spawn as peerSpawn } from 'node:child_process'
import { watch as watchInbox, readFileSync as readLease, unlinkSync as dropLease } from 'node:fs'
import { readdir as readInbox, rename as publishLease, writeFile as writeLease, unlink as removeLease } from 'node:fs/promises'
import { randomUUID as leaseID } from 'node:crypto'
import { createInterface as readLines } from 'node:readline'

export async function registerPeerReceiver({ command, cwd, harness, session, current, recorded, admitted, effectiveMode, submit }) {
  const reg = await new Promise(resolve => {
    peerExec(command, ['peer', 'join', '--harness', harness, '--session', session, '--json'],
      { cwd, timeout: 8000, encoding: 'utf8', windowsHide: true }, (err, text) => {
        if (err) return resolve(undefined)
        try { resolve(JSON.parse(text)) } catch { resolve(undefined) }
      })
  })
  const to = reg?.peer?.address
  const directory = reg?.inbox_directory
  if (!to || !directory || reg.peer.harness !== harness || reg.peer.session !== session || !current()) return
  const attempts = !!(reg.receive_thread && reg.receive_attempts)
  const waiting = new Set()
  // New protocol releases the native admission claim before a long tool or
  // model call; legacy receivers keep it until their host records the input.
  const readers = !attempts && reg.receive_modes ? [{ mode: 'steer' }, { mode: 'followup' }] : [{}]
  let closed = false
  const active = () => !closed && current()

  function receive(reader, thread) {
    return new Promise(done => {
      const args = ['peer', 'receive', '--as', to]
      if (thread) args.push('--thread', thread)
      if (reader.mode) args.push('--mode', reader.mode)
      const child = peerSpawn(command, args, { cwd, windowsHide: true, stdio: ['pipe', 'pipe', 'ignore'] })
      reader.child = child
      child.on('error', () => {})
      child.stdin.on('error', () => {})
      const lines = readLines({ input: child.stdout })
      const timer = setTimeout(() => child.kill(), 8000)
      timer.unref()
      let offer
      function acknowledge(proof) {
        if (!active() || !offer || !child.stdin.writable || child.stdin.writableEnded || !proof) return false
        const ack = reg.receive_modes && proof.mode
          ? JSON.stringify({ thread: offer.thread, mode: proof.mode, native_id: proof.native_id })
          : offer.thread
        child.stdin.end(ack + '\n')
        return true
      }
      function submitOffer(mode) {
        if (!active()) { child.stdin.end(); return }
        submit(offer, mode, to)
        if (!acknowledge(recorded(offer.thread, to)) && attempts) child.stdin.end()
      }
      lines.once('line', line => {
        try {
          offer = JSON.parse(line)
          if (!active() || offer.to !== to || typeof offer.notice !== 'string' || typeof offer.thread !== 'string' ||
              (thread && offer.thread !== thread) || (reader.mode && reader.mode !== offer.mode)) {
            child.stdin.end()
            return
          }
          if (acknowledge(recorded(offer.thread, to))) return
          const nativeAttempt = admitted?.(offer.thread, to)
          const known = waiting.has(offer.thread) || offer.accepted || offer.uncertain || nativeAttempt
          waiting.add(offer.thread)
          if (known) {
            if (attempts && nativeAttempt && !offer.accepted && !offer.uncertain) {
              // Older native owners can have an issued marker from before the
              // shared CLI claim existed. Backfill uncertainty without another send.
              lines.once('line', () => child.stdin.end())
              child.stdin.write(JSON.stringify({thread: offer.thread, stage: 'attempting',
                mode: nativeAttempt.mode ?? offer.mode ?? 'followup'}) + '\n')
              return
            }
            clearTimeout(timer)
            if (attempts) child.stdin.end()
            return
          }
          const mode = effectiveMode(offer.mode === 'steer' ? 'steer' : 'followup')
          if (!attempts) {
            clearTimeout(timer)
            submitOffer(mode)
            return
          }
          // The same per-leg lock covers the issued-record write. A broken
          // pipe leaves an uncertain outcome until the host supplies proof.
          lines.once('line', confirmation => {
            clearTimeout(timer)
            try {
              const ack = JSON.parse(confirmation)
              if (ack.thread !== offer.thread || ack.stage !== 'attempting') throw Error('unexpected native claim')
              submitOffer(mode)
            } catch { child.stdin.end() }
          })
          child.stdin.write(JSON.stringify({thread: offer.thread, stage: 'attempting', mode}) + '\n')
        } catch { child.stdin.end() }
      })
      reader.check = () => offer && acknowledge(recorded(offer.thread, to))
      child.once('close', () => {
        clearTimeout(timer)
        lines.close()
        reader.child = reader.check = undefined
        if (!attempts && offer) reader.last = offer.thread
        done()
      })
    })
  }

  async function pump(reader) {
    if (!active()) return
    if (reader.running) { reader.check?.(); reader.dirty = true; return }
    reader.running = true
    try {
      const files = await readInbox(directory)
      if (!active()) return
      const pending = new Set(files.filter(file => file.endsWith('.json')).map(file => file.slice(0, -5)).sort())
      for (const thread of waiting) if (!pending.has(thread)) waiting.delete(thread)
      if (attempts) {
        for (const thread of pending) {
          if (!active()) break
          if (!waiting.has(thread) || recorded(thread, to)) await receive(reader, thread)
        }
      } else if (pending.size && (!pending.has(reader.last) || recorded(reader.last, to))) {
        await receive(reader)
      }
    } catch { /* The message remains in the local inbox. */ }
    finally {
      reader.running = false
      if (reader.dirty && active()) {
        reader.dirty = false
        setImmediate(() => pump(reader))
      }
    }
  }
  const changed = () => readers.forEach(reader => { void pump(reader) })
  let watcher
  try {
    watcher = watchInbox(directory, {persistent:false}, changed)
    watcher.on('error', () => watcher.close())
  } catch { /* A shared filesystem can lack watch support. */ }
  // Advertise only while this exact session owns an active inbox reader.
  // A crash expires naturally. No CLI launch per heartbeat.
  let updatingLease = false
  const lease = JSON.stringify({address:to, pid:process.pid, owner:leaseID()})
  function retireLease() {
    // Another reader can replace this lease while the session is closing.
    if (!reg.receiver_lease) return
    try {
      if (readLease(reg.receiver_lease, 'utf8') === lease) dropLease(reg.receiver_lease)
    } catch { /* Already gone or inaccessible. Freshness remains bounded. */ }
  }
  async function heartbeat() {
    if (!active() || updatingLease || !reg.receiver_lease) return
    updatingLease = true
    const temp = reg.receiver_lease + '.' + leaseID()
    try {
      await writeLease(temp, lease, {flag:'wx',mode:0o600})
      if (!active()) { await removeLease(temp); return }
      await publishLease(temp, reg.receiver_lease)
      if (!active()) retireLease()
    } catch { await removeLease(temp).catch(() => {}) }
    finally { updatingLease = false }
  }
  const leaseTimer = setInterval(heartbeat, 15000)
  leaseTimer.unref()
  void heartbeat()
  const interval = setInterval(changed, 5000)
  interval.unref()
  changed()
  return { address: to, changed, close() {
    closed = true
    clearInterval(interval)
    clearInterval(leaseTimer)
    retireLease()
    watcher?.close()
    for (const reader of readers) reader.child?.stdin.end()
  } }
}
