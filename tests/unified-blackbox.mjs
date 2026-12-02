// Windows integration contracts across code tools, the execution service and the plugin's one MCP connection.
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { NativeStdioMcpClient } from './shell-blackbox/client.mjs'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const executable = resolve(process.env.AGYRS_UNIFIED_BIN || join(root, 'target/release/agyrs.exe'))
const options = { skip: process.platform !== 'win32', timeout: 45_000 }
const original = 'original\n'
const edited = 'edited\n'

async function connect(testContext) {
  const dir = mkdtempSync(join(tmpdir(), 'agyrs-unified-test-'))
  const state = join(dir, 'state')
  mkdirSync(state)
  writeFileSync(join(dir, 'subject.txt'), original)
  const client = new NativeStdioMcpClient({ name: 'unified-cross-engine', version: '1' })
  testContext.after(async () => {
    try { await client.close() } finally {
      rmSync(dir, { recursive: true, force: true, maxRetries: 8, retryDelay: 100 })
    }
  })
  await client.connect({
    command: executable,
    args: ['mcp', '--workspace', dir],
    cwd: dir,
    env: {
      ...process.env,
      LOCALAPPDATA: state,
      XDG_STATE_HOME: state,
      AGYRS_MAX_INLINE_BYTES: '9800',
      AGYRS_SHELL_STRUCTURED_CONTENT: '1',
      AGYRS_SHELL_COMPACT_DEFAULT: '0',
    },
  })
  return { client, dir, audit: join(state, 'agyrs-shell', 'audit.jsonl') }
}

function editRequest(dir, extra = {}) {
  return {
    cwd: dir,
    edits: [{ path: 'subject.txt', hunks: [{ target: 'original', replacement: 'edited' }] }],
    ...extra,
  }
}

function call(client, name, args) {
  return client.callTool({ name, arguments: args })
}

function text(result) {
  return result.content.map(entry => entry.text || '').join('\n')
}

async function shell(client, name, args) {
  const result = await call(client, name, args)
  assert.equal(Boolean(result.isError), false, text(result))
  return result.structuredContent || JSON.parse(text(result))
}

async function until(check, budget, label) {
  const stop = performance.now() + budget
  for (;;) {
    const found = check()
    if (found) return found
    assert.ok(performance.now() < stop, label)
    await delay(10)
  }
}

function readPids(dir) {
  try { return JSON.parse(readFileSync(join(dir, 'pids.json'), 'utf8')) } catch { return null }
}

function pidAlive(pid) {
  try {
    process.kill(pid, 0)
    return true
  } catch (err) {
    if (err.code === 'ESRCH') return false
    throw err
  }
}

function createTreeFixture(dir) {
  writeFileSync(join(dir, 'tree.cjs'), [
    "const fs = require('node:fs')",
    "const { spawn } = require('node:child_process')",
    "const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 60000)'], { stdio: 'ignore', windowsHide: true })",
    "child.once('spawn', () => fs.writeFileSync('pids.json', JSON.stringify([process.pid, child.pid])))",
    "setInterval(() => {}, 60000)",
  ].join('\n'))
}

test('a failed edit verification exposes all original bytes, one launch and the committed effects', options, async t => {
  const { client, dir, audit } = await connect(t)
  const logBytes = 8 * 1024 * 1024 + 37_111
  const rootCause = '\nerror: original build failed on the final record\n'
  writeFileSync(join(dir, 'produce.cjs'), [
    "const fs = require('node:fs')",
    "fs.appendFileSync('launches.txt', 'once\\n')",
    'process.stdout.write(Buffer.alloc(' + logBytes + ', 120))',
    'process.stdout.write(' + JSON.stringify(rootCause) + ')',
    'process.exitCode = 23',
  ].join('\n'))
  createTreeFixture(dir)
  const active = await shell(client, 'job_start', { command: 'node tree.cjs', cwd: dir })
  assert.ok(active.job_id, JSON.stringify(active))
  await until(() => readPids(dir), 8000, 'background job did not start')

  const changed = await call(client, 'apply_edits', editRequest(dir, {
    verify: 'node produce.cjs', rollbackOnVerifyFail: false, maxVerifyChars: 300,
  }))
  assert.equal(Boolean(changed.isError), false, text(changed))
  assert.match(text(changed), /\[effects: applied — edits committed; do NOT re-apply, fix forward\]/)
  assert.ok(Buffer.byteLength(text(changed)) <= 9800)
  const logId = changed.structuredContent?.log_id
  assert.match(logId || '', /^log-/)
  assert.ok(text(changed).includes(logId))
  assert.equal(readFileSync(join(dir, 'subject.txt'), 'utf8'), edited)
  assert.equal(readFileSync(join(dir, 'launches.txt'), 'utf8'), 'once\n')

  const total = logBytes + Buffer.byteLength(rootCause)
  const expected = createHash('sha256').update(Buffer.alloc(logBytes, 120)).update(rootCause).digest('hex')
  const received = createHash('sha256')
  let offset = 0
  let finalPage
  while (offset < total) {
    const page = await shell(client, 'log_read', {
      log_id: logId, stream: 'stdout', offset_bytes: offset, compact: false,
      options: { tail_bytes: 65_536, strip_ansi: false },
    })
    assert.equal(page.exit_code, 23)
    assert.equal(page.stdout_bytes, total)
    assert.equal(page.stdout_offset, offset)
    assert.ok(page.next_offset > offset && page.next_offset <= total)
    assert.equal(Buffer.byteLength(page.stdout), page.next_offset - offset)
    received.update(page.stdout)
    offset = page.next_offset
    finalPage = page.stdout
  }
  assert.equal(received.digest('hex'), expected)
  assert.ok(finalPage.endsWith(rootCause))
  const background = await shell(client, 'job_list', { status: 'running' })
  assert.ok(background.jobs.some(job => job.job_id === active.job_id))
  await client.close()
  const records = readFileSync(audit, 'utf8').trim().split(/\r?\n/).map(row => JSON.parse(row))
  const launches = records.filter(row => row.tool === 'apply_edits.verify' && row.phase === 'start')
  assert.equal(launches.length, 1, JSON.stringify(records))
  assert.ok(records.some(row => row.audit_id === launches[0].audit_id && row.phase === 'finish' && row.exit_code === 23))
})

for (const reason of ['timeout', 'cancel']) {
  for (const rollback of [true, false]) {
    test(reason + ' kills the verification subtree and respects rollbackOnVerifyFail=' + rollback, options, async t => {
      const { client, dir } = await connect(t)
      createTreeFixture(dir)
      const requestId = client.nextId
      const started = performance.now()
      const timeoutSec = reason === 'timeout' ? 3 : 30
      const request = call(client, 'apply_edits', editRequest(dir, {
        verify: 'node tree.cjs', verifyTimeoutSec: timeoutSec, rollbackOnVerifyFail: rollback,
      }))
      const pids = await until(() => readPids(dir), 8000, 'verification process tree did not launch')
      assert.equal(pids.length, 2)
      assert.ok(pids.every(pidAlive), 'both processes must exist before the termination event')
      let stopAt = started + timeoutSec * 1000
      if (reason === 'cancel') {
        stopAt = performance.now()
        await client.notification({ method: 'notifications/cancelled', params: { requestId, reason: 'cancel build' } })
      }
      const dead = until(() => pids.every(pid => !pidAlive(pid)), Math.max(1, stopAt + 2000 - performance.now()), 'tree survived two seconds past ' + reason)
      const [, result] = await Promise.all([dead, request])
      assert.equal(Boolean(result.isError), rollback, text(result))
      assert.match(text(result), rollback ? /\[effects: none\]/ : /\[effects: applied/)
      if (reason === 'timeout') assert.equal(result.structuredContent?.timed_out, true, text(result))
      assert.equal(readFileSync(join(dir, 'subject.txt'), 'utf8'), rollback ? original : edited)
    })
  }
}

test('Windows sharing violation reports the owning descendant, its session job and the original effects', options, async t => {
  const { client, dir } = await connect(t)
  writeFileSync(join(dir, 'hold.ps1'), [
    "$ErrorActionPreference = 'Stop'",
    "$f = [IO.File]::Open((Join-Path $PWD 'subject.txt'), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)",
    "try { [IO.File]::WriteAllText((Join-Path $PWD 'owner.pid'), [string]$PID); Start-Sleep -Seconds 30 } finally { $f.Dispose() }",
  ].join('\r\n'))
  const job = await shell(client, 'job_start', {
    cwd: dir, shell: 'bash',
    command: 'powershell.exe -NoProfile -NonInteractive -File hold.ps1; exit "$?"',
  })
  const owner = await until(() => {
    try { return Number(readFileSync(join(dir, 'owner.pid'), 'utf8')) } catch { return null }
  }, 8000, 'file lock did not open')
  const denied = await call(client, 'apply_edits', editRequest(dir))
  assert.equal(denied.isError, true, text(denied))
  assert.match(text(denied), /\[effects: none\]/)
  const evidence = denied.structuredContent?.file_locks?.find(item => item.pid === owner)
  assert.ok(evidence, text(denied))
  assert.ok(evidence.process_name)
  assert.equal(evidence.job_id, job.job_id)
  assert.ok(text(denied).includes(evidence.process_name) && text(denied).includes(String(owner)) && text(denied).includes(job.job_id))
  assert.equal(readFileSync(join(dir, 'subject.txt'), 'utf8'), original)
})

test('EOF reaps the live job subtree within two seconds and a fresh session has no running jobs', options, async t => {
  const { client, dir } = await connect(t)
  createTreeFixture(dir)
  const job = await shell(client, 'job_start', { command: 'node tree.cjs', cwd: dir })
  const pids = await until(() => readPids(dir), 8000, 'background processes did not start')
  assert.ok(job.job_id && pids.every(pidAlive))
  client.proc.stdin.end()
  await until(() => pids.every(pid => !pidAlive(pid)), 2000, 'job survived MCP EOF')
  await client.exitPromise
  const fresh = await connect(t)
  const list = await shell(fresh.client, 'job_list', { status: 'running' })
  assert.equal(list.running_total, 0)
  assert.deepEqual(list.jobs, [])
})
