import { expect } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fromStdin, replay, snapshots, test } from './simulator.js'

const labels = row => row.labels.map(hit => hit.text)

function assertTypography(row) {
  expect(row.rgb565_crc32).toMatch(/^[0-9a-f]{8}$/)
  expect(row.labels.length).toBeGreaterThan(0)
  const seen = new Set()
  const byRow = new Map()
  for (const hit of row.labels) {
    expect(hit.text.length).toBeGreaterThan(0)
    expect(hit.x).toBeGreaterThanOrEqual(0)
    expect(hit.x).toBeLessThan(240)
    expect(hit.y).toBeGreaterThanOrEqual(0)
    expect(hit.y).toBeLessThan(320)
    const key = `${hit.x},${hit.y}`
    expect(seen.has(key)).toBe(false)
    seen.add(key)
    const list = byRow.get(hit.y) ?? []
    list.push(hit)
    byRow.set(hit.y, list)
  }
  for (const hits of byRow.values()) {
    hits.sort((a, b) => a.x - b.x)
    for (let i = 1; i < hits.length; i++) {
      expect(hits[i].x).toBeGreaterThan(hits[i - 1].x)
    }
  }
}

test('swipes inspect a paused ride and leave laps, resume and finish to ride controls', async () => {
  const rows = await replay('pause', '--ride', '--card', '@empty')
  const [last, lap, pause, stats, main, wrapped, climb, again, riding, auto, hill, grid, resumed, ask, done] = rows
  expect(last).toMatchObject({ phase: 'recording', page: 'climb', laps: 0 })
  expect(lap).toMatchObject({ phase: 'recording', page: 'main', laps: 1 })
  expect(labels(lap)).toContain('LAP 1 00:00 --W')
  for (const row of [pause, wrapped, again]) {
    expect(labels(row)).toEqual(expect.arrayContaining(['Paused', 'END', 'RESUME']))
  }
  for (const [row, page, label] of [[stats, 'detail', 'NP W'], [main, 'main', 'SPEED KM/H'], [climb, 'climb', 'CLIMB']]) {
    expect(row).toMatchObject({ phase: 'paused', page, active_ms: pause.active_ms, slots: pause.slots })
    expect(labels(row)).toEqual(expect.arrayContaining([label, 'PAUSED']))
    expect(labels(row)).not.toContain('END')
  }
  expect(riding).toMatchObject({ phase: 'recording', page: 'climb' })
  expect(labels(auto)).toContain('Ride to resume')
  for (const [row, page] of [[hill, 'climb'], [grid, 'detail']]) {
    expect(row).toMatchObject({ phase: 'auto_paused', page, active_ms: auto.active_ms, slots: auto.slots })
    expect(labels(row)).toContain('AUTO PAUSED')
  }
  expect(resumed).toMatchObject({ phase: 'recording', page: 'detail' })
  expect(labels(resumed)).toContain('AUTO RESUME')
  expect(ask.phase).toBe('confirm')
  expect(labels(ask)).toContain('End ride?')
  expect(done).toMatchObject({ phase: 'done', laps: 1, rides: 1, fault: null })
})

test('paused timer counts only the current pause across inspection, confirm, resume and auto-pause takeover', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-pause-'))
  try {
    const fit = join(dir, 'multi.fit')
    const trace = [
      '0 UTC 1798761600000',
      '0 AUTO ON',
      '0 WHEEL 5000',
      '0 ACT',
      // First manual pause at 2000ms: inspect via swipe, Confirm -> Back, then inspect timer at 10000ms (8s).
      '2000 ACT',
      '4000 DOWN 180 170',
      '4040 DOWN 40 170',
      '4080 UP',
      '6000 DOWN 40 170',
      '6040 DOWN 180 170',
      '6080 UP',
      '7000 MOVE',
      '9000 BACK',
      '10000 SHOW',
      // Resume at 11000ms (first pause = 9000ms), then pause again at 13000ms.
      '11000 ACT',
      '13000 ACT',
      '16000 SHOW',
      '16100 LIGHT ON',
      '16200 SHOW',
      '16300 LIGHT OFF',
      // Resume at 17000ms (second pause = 4000ms, cumulative = 13000ms), then auto-pause at 18100ms.
      '17000 ACT',
      '17100 WHEEL 0',
      '20100 SHOW',
      // Take over auto-pause via Confirm -> Back: current pause continues from 18100ms (6s at 24100ms).
      '21100 MOVE',
      '23100 BACK',
      '24100 SHOW',
      // Finish at 26100ms (third pause = 8000ms, cumulative = 21000ms).
      '25100 MOVE',
      '26100 ACT',
      '26200 SHOW',
    ].join('\n') + '\n'

    const rows = snapshots(trace, '--ride', '--card', '@empty', '--fit', fit)
    const [firstPause, secondDark, secondLight, autoPaused, takenOver, done] = rows
    for (const row of rows) assertTypography(row)

    expect(firstPause).toMatchObject({ phase: 'paused', paused_ms: 8000, active_ms: 2000 })
    expect(labels(firstPause)).toEqual(expect.arrayContaining(['Paused', 'for 00:08']))

    expect(secondDark).toMatchObject({ phase: 'paused', paused_ms: 12000, active_ms: 4000 })
    expect(labels(secondDark)).toEqual(expect.arrayContaining(['Paused', 'for 00:03']))
    expect(labels(secondDark)).not.toContain('for 00:12')

    expect(secondLight).toMatchObject({ phase: 'paused', paused_ms: 12200 })
    expect(labels(secondLight)).toEqual(expect.arrayContaining(['Paused', 'for 00:03']))
    expect(secondLight.rgb565_crc32).not.toBe(secondDark.rgb565_crc32)

    expect(autoPaused).toMatchObject({ phase: 'auto_paused', paused_ms: 15000 })
    expect(labels(autoPaused)).toEqual(expect.arrayContaining(['Auto paused', 'Ride to resume']))
    expect(labels(autoPaused).some(t => t.startsWith('for '))).toBe(false)

    expect(takenOver).toMatchObject({ phase: 'paused', paused_ms: 19000 })
    expect(labels(takenOver)).toEqual(expect.arrayContaining(['Paused', 'for 00:06']))
    expect(labels(takenOver)).not.toContain('for 00:19')

    expect(done).toMatchObject({ phase: 'done', active_ms: 5100, paused_ms: 21000, rides: 1, fault: null })
    expect(labels(done)).toEqual(expect.arrayContaining(['Ride saved', '00:21', 'Home', 'ANY KEY OR TAP']))
    expect(labels(done)).not.toContain('DONE · ACT HOME')
    expect((await Bun.file(fit).bytes()).length).toBeGreaterThan(0)
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('done screen honestly reflects durable, internal, volatile RAM and full storage across light/dark and dismisses on any key or tap', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-done-'))
  try {
    const baseFinish = [
      '0 UTC 1798761600000',
      '0 BATTERY 15',
      '0 WHEEL 6000',
      '0 ACT',
      '3000 ACT',
      '3100 MOVE',
      '3200 ACT',
      '3300 SHOW',
      '3400 LIGHT ON',
      '3500 SHOW',
    ].join('\n') + '\n'

    // Durable card (eMMC) + dismissal via BACK, MOVE, ACT and touch tap.
    const cardTrace = baseFinish + [
      '3600 BACK',
      '3700 SHOW',
      '4000 ACT', '5000 ACT', '5100 MOVE', '5200 ACT', '5300 MOVE', '5400 SHOW',
      '6000 ACT', '7000 ACT', '7100 MOVE', '7200 ACT', '7300 ACT', '7400 SHOW',
      '8000 ACT', '9000 ACT', '9100 MOVE', '9200 ACT',
      '9300 DOWN 120 120', '9350 UP', '9400 SHOW',
    ].join('\n') + '\n'
    const [cardDark, cardLight, afterBack, afterMove, afterAct, afterTap] =
      snapshots(cardTrace, '--ride', '--card', '@empty')
    for (const row of [cardDark, cardLight]) {
      assertTypography(row)
      expect(row).toMatchObject({ phase: 'done', medium: 'emmc', fault: null })
      expect(labels(row)).toEqual(expect.arrayContaining(['Ride saved', '15%', 'Home', 'ANY KEY OR TAP']))
      expect(labels(row)).not.toContain('DONE · ACT HOME')
      const titleHit = row.labels.find(h => h.text === 'Ride saved')
      const batHit = row.labels.find(h => h.text === '15%')
      expect(titleHit.x).toBeLessThan(batHit.x)
    }
    expect(cardLight.rgb565_crc32).not.toBe(cardDark.rgb565_crc32)
    for (const home of [afterBack, afterMove, afterAct, afterTap]) {
      expect(home.phase).toBe('home')
    }

    // Durable internal NOR.
    const [norDark, norLight] = snapshots(baseFinish, '--ride', '--internal', '@blank')
    for (const row of [norDark, norLight]) {
      assertTypography(row)
      expect(row).toMatchObject({ phase: 'done', medium: 'internal', fault: null })
      expect(labels(row)).toEqual(expect.arrayContaining(['Ride saved', 'Internal storage', '15%', 'Home', 'ANY KEY OR TAP']))
      expect(labels(row)).not.toContain('DONE · ACT HOME')
    }
    expect(norLight.rgb565_crc32).not.toBe(norDark.rgb565_crc32)

    // Unsaved volatile RAM (--ride with no persistent media).
    const [ramDark, ramLight] = snapshots(baseFinish, '--ride')
    for (const row of [ramDark, ramLight]) {
      assertTypography(row)
      expect(row).toMatchObject({ phase: 'done', medium: 'ram', fault: null })
      expect(labels(row)).toEqual(expect.arrayContaining(['Sync to save', 'RAM only · unsaved', '15%', 'Home', 'ANY KEY OR TAP']))
      expect(labels(row)).not.toContain('Ride saved')
      expect(labels(row)).not.toContain('DONE · ACT HOME')
    }
    expect(ramLight.rgb565_crc32).not.toBe(ramDark.rgb565_crc32)

    // Partial write / storage full via a near-full raw slot file (torn slot at 32764 leaves 3 free slots).
    const nearlyFull = join(dir, 'nearly-full.bin')
    const slots = Buffer.alloc(32765 * 256, 255)
    slots.set([82, 73, 68, 69, 2], 32764 * 256)
    await Bun.write(nearlyFull, slots)
    const fullRun = fromStdin(baseFinish, '--load', nearlyFull)
    expect(fullRun.exitCode, fullRun.stderr.toString()).toBe(0)
    const [fullDark, fullLight] = fullRun.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
    for (const row of [fullDark, fullLight]) {
      assertTypography(row)
      expect(row).toMatchObject({ phase: 'done', fault: 'MediaError.Full' })
      expect(labels(row)).toEqual(expect.arrayContaining(['Not all saved', 'Storage full', '15%', 'Home', 'ANY KEY OR TAP']))
      expect(labels(row)).not.toContain('Ride saved')
      expect(labels(row)).not.toContain('DONE · ACT HOME')
      const titleHit = row.labels.find(h => h.text === 'Not all saved')
      const batHit = row.labels.find(h => h.text === '15%')
      expect(titleHit.x).toBeLessThan(batHit.x)
    }
    expect(fullLight.rgb565_crc32).not.toBe(fullDark.rgb565_crc32)
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
