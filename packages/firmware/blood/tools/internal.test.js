import { expect } from 'bun:test'
import { mkdtemp, rm, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test, replay, fromStdin } from './simulator.js'
import { withPhone } from './phone.js'

function run(trace, input, ...args) {
  const result = fromStdin(trace, '--ride', '--internal', input, ...args)
  expect(result.exitCode, result.stderr.toString()).toBe(0)
  return result.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
}

test('NOR recovers a ride once and exports only the recorded prefix', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-nor-'))
  try {
    const disk = join(dir, 'disk')
    const slots = join(dir, 'slots')
    const fit = join(dir, 'ride.fit')
    const rows = await replay('ride-boot', '--ride', '--internal', '@blank',
      '--save-internal', disk, '--save', slots, '--fit', fit)
    expect(rows.map(r => [r.phase, r.slots, r.rides, r.internal.recovered])).toEqual([
      ['home', 0, 0, null], ['recording', 2, 0, null], ['home', 3, 1, 1],
      ['home', 3, 1, null], ['done', 7, 2, null],
    ])
    expect(rows.every(r => r.medium === 'internal' && r.fault === null)).toBe(true)
    expect(rows.at(-1).labels.map(l => l.text)).toContain('Internal storage')
    expect(Bun.file(disk).size).toBe(1024 * 1024)
    expect((await stat(disk)).mode & 0o777).toBe(0o600)
    const prefix = await Bun.file(slots).bytes()
    const bytes = await Bun.file(disk).bytes()
    expect(prefix.length).toBe(7 * 256)
    expect(Buffer.compare(prefix, bytes.subarray(0, prefix.length))).toBe(0)
    expect(bytes.subarray(prefix.length).every(b => b === 255)).toBe(true)
    const copy = join(dir, 'copy.fit')
    const [reopened] = run('0 SHOW\n', disk, '--fit', copy)
    expect(reopened.internal).toMatchObject({ rides: 2, used: 7, open: false, issue: null })
    expect(Buffer.compare(await Bun.file(fit).bytes(), await Bun.file(copy).bytes())).toBe(0)

    for (const [offset, issue] of [[4, 'Foreign'], [256 + 53, 'Invalid']]) {
      const damaged = Uint8Array.from(bytes)
      damaged[offset] ^= 1
      await Bun.write(disk, damaged)
      const saved = join(dir, issue)
      const [bad] = run('0 ACT\n1000 SHOW\n', disk, '--save-internal', saved)
      expect(bad).toMatchObject({ medium: 'ram', internal: { issue } })
      expect(Buffer.compare(damaged, await Bun.file(saved).bytes())).toBe(0)
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('NOR torn programs are consumed, a committed start is closed once, eMMC stays primary', async () => {
  for (const cut of ['BODY', 'COMMIT', 'ACK']) {
    const trace = `0 FAIL INTERNAL ${cut}\n0 ACT\n0 SHOW\n20 BOOT\n40 TICK\n40 SHOW\n60 BOOT\n100 SHOW\n`
    const [failed, recovered, next] = run(trace, '@blank')
    expect(failed.fault).toBe('MediaError.Write')
    const saved = cut === 'ACK'
    expect(recovered.internal).toMatchObject({
      used: saved ? 2 : 1, rides: saved ? 1 : 0, invalid: saved ? 0 : 1,
      open: false, recovered: saved ? 1 : null, issue: null,
    })
    expect(next.internal).toEqual({ ...recovered.internal, recovered: null })
    expect(fromStdin(trace, '--ride', '--card', '@demo', '--internal', '@blank').exitCode).not.toBe(0)
  }
})

test('a returning card still closes the interrupted NOR ride, then takes new starts', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-return-'))
  try {
    const disk = join(dir, 'open')
    const next = join(dir, 'closed')
    const [open] = run('0 ACT\n3000 SHOW\n', '@blank', '--save-internal', disk)
    expect(open.internal.open).toBe(true)
    const [boot, recording] = run('0 SHOW\n1 ACT\n2000 SHOW\n', disk,
      '--card', '@demo', '--save-internal', next)
    expect(boot).toMatchObject({ medium: 'emmc', internal: { open: false, rides: 1, recovered: 1 } })
    expect(recording.phase).toBe('recording')
    expect(recording.internal).toEqual(boot.internal)
    const [again] = run('0 SHOW\n', next)
    expect(again).toMatchObject({ medium: 'internal', internal: { rides: 1, recovered: null, issue: null } })
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('a phone merges durable journals by start time and never recovers an open ride', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-phone-library-'))
  try {
    const sim = process.env.BLOOD_SIM
    const raw = join(dir, 'card')
    const disk = join(dir, 'internal')
    const fit = join(dir, 'latest.fit')
    await replay('ride-boot', '--ride', '--internal', '@blank', '--save-internal', disk, '--fit', fit)
    const card = ['scenarios/recent.trace', '--card', '@demo', '--save', raw]
    for (const args of [card, ['--load', raw]]) {
      await withPhone([sim, ...args, '--internal', disk, '--activity', 'recent'], async request => {
        const { activities } = await (await request('/api/activities')).json()
        expect(activities.map(r => r.id)).toEqual(['b11-4', 'i3-2', 'b7-3', 'i0-1', 'b3-2', 'b0-1'])
        const saved = await request('/api/activities/i3-2.fit')
        expect(saved.status).toBe(200)
        expect(saved.headers.has('X-Receipt')).toBe(false)
        expect(Buffer.compare(Buffer.from(await saved.arrayBuffer()), await Bun.file(fit).bytes())).toBe(0)
        expect((await request('/api/activities/i3-1.fit')).status).toBe(404)
      })
    }
    run('0 ACT\n3000 SHOW\n', '@blank', '--save-internal', disk)
    const bytes = await Bun.file(disk).bytes()
    const open = [sim, '--phone', '--internal', disk, '--card', '@demo']
    const refused = Bun.spawnSync(open, { stdin: 'ignore' })
    expect(refused.exitCode).toBe(2)
    expect(refused.stderr.toString()).toContain('internal journal needs recovery')
    expect(Buffer.compare(bytes, await Bun.file(disk).bytes())).toBe(0)
  } finally { await rm(dir, { recursive: true, force: true }) }
})

test('a full card seals its prefix and only verified NOR continues the same ride', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-continue-'))
  try {
    const card = join(dir, 'card')
    const disk = join(dir, 'internal')
    // Seven slots used, START, 73 batches of four samples, one terminal.
    const trace = '0 UTC 1798761600000\n0 ACT\n1000 BACK\n290000 WHEEL 8000\n294000 SHOW\n295000 SHOW\n300000 SHOW\n'
    const [before, moved, running, saved] = run(trace + '301000 ACT\n301100 BACK\n301200 ACT\n301300 SHOW\n',
      '@blank', '--card', '@demo', '--save-card', card, '--save-internal', disk)
    expect(before).toMatchObject({ medium: 'emmc', slots: 81, rides: 2, fault: null, laps: 1 })
    expect(before.moved).toBe(false)
    expect(before.labels.map(l => l.text)).toContain('REC 0M LEFT')
    expect(moved).toMatchObject({ medium: 'internal', moved: true, phase: 'recording', active_ms: 295000,
      internal: { used: 1, open: true }, startup: { fallback: 'Full' }, fault: null })
    expect(running).toMatchObject({ active_ms: 300000, phase: 'recording', laps: 1, fault: null })
    for (const step of [moved, running]) {
      expect(step.labels.map(l => l.text)).toContain('RECORDING INT')
      expect(step.labels.map(l => l.text)).not.toContain('REC 0M LEFT')
    }
    expect(running.distance_mm).toBeGreaterThanOrEqual(before.distance_mm)
    expect(saved).toMatchObject({ medium: 'internal', phase: 'done', active_ms: 301000, rides: 1, fault: null })
    const bytes = Buffer.from(await Bun.file(disk).bytes())
    const end = (saved.slots - 1) * 256
    expect(bytes[5]).toBe(1)
    expect(bytes.readBigUInt64LE(16)).toBe(0n)
    expect(bytes[end + 5]).toBe(5)
    expect(bytes.readBigUInt64LE(end + 16)).toBe(6000n)
    const bulk = Buffer.from(await Bun.file(card).bytes())
    const last = (18 + 81) * 512 + 32
    expect(bulk[last + 5]).toBe(7)
    expect(bulk.readBigUInt64LE(last + 16)).toBe(295000n)
    expect(run('0 SHOW\n', disk, '--card', card)[0]).toMatchObject({
      internal: { open: false, recovered: null, rides: 1, issue: null },
      startup: { recovered: null, fallback: 'Full' },
    })

    const foreign = join(dir, 'foreign')
    bytes[4] ^= 1
    await Bun.write(foreign, bytes)
    const decline = '300 BACK\n1000 ACT\n295000 SHOW\n296000 SHOW\n301000 SHOW\n'
    const [, full, stopped] = run(decline, foreign, '--card', '@demo', '--save-internal', join(dir, 'untouched'))
    expect(full).toMatchObject({ medium: 'emmc', phase: 'done', fault: 'MediaError.Full',
      internal: { issue: 'Foreign' }, slots: 82, rides: 3, active_ms: 295000 })
    expect(stopped.active_ms).toBe(full.active_ms)
    expect(Buffer.compare(bytes, await Bun.file(join(dir, 'untouched')).bytes())).toBe(0)
  } finally { await rm(dir, { recursive: true, force: true }) }
})

test('a persistent fallback reports recording, pause, automatic pause and failed writes', () => {
  const rows = run(`0 AUTO ON
0 ACT
100 WHEEL 5500
2100 SHOW
2200 ACT
2250 DOWN 180 170
2310 DOWN 40 170
2340 UP
2350 SHOW
2400 ACT
2500 WHEEL 0
3600 DOWN 180 170
3660 DOWN 40 170
3690 UP
3700 SHOW
3800 WHEEL 5500
8000 FAIL INTERNAL COMMIT
14000 SHOW
`, '@blank')
  const labels = rows.map(r => r.labels.map(l => l.text))
  expect(rows.every(row => row.moved === false)).toBe(true)
  expect(labels[0]).toContain('RECORDING INT')
  expect(labels[1]).toContain('PAUSED INT')
  expect(labels[2]).toContain('AUTO PAUSED INT')
  expect(labels[3]).toContain('STORAGE ERROR')
  expect(labels[3]).not.toContain('RECORDING INT')
})
