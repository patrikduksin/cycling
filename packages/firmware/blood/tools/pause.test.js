import { expect } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fromStdin, replay, snapshots, test } from './simulator.js'

const labels = row => row.labels.map(hit => hit.text)

test('swipes inspect a paused ride and leave laps, resume and finish to ride controls', async () => {
  const rows = await replay('pause', '--ride', '--card', '@empty')
  const [last, lap, pause, climb, main, wrapped, map, again, riding, auto, trail, hill, resumed, ask, done] = rows
  expect(last).toMatchObject({ phase: 'recording', page: 'map', laps: 0 })
  expect(lap).toMatchObject({ phase: 'recording', page: 'main', laps: 1 })
  expect(labels(lap)).toContain('LAP 1 00:00 --W')
  for (const row of [pause, wrapped, again]) {
    expect(labels(row)).toEqual(expect.arrayContaining(['Paused', 'END', 'RESUME']))
  }
  for (const [row, page, label] of [[climb, 'climb', 'ASCENT M'], [main, 'main', 'SPD KM/H'], [map, 'map', 'NO GPS YET']]) {
    expect(row).toMatchObject({ phase: 'paused', page, active_ms: pause.active_ms, slots: pause.slots })
    expect(labels(row)).toEqual(expect.arrayContaining([label, 'PAUSED 5M LEFT']))
    expect(labels(row)).not.toContain('END')
  }
  expect(riding).toMatchObject({ phase: 'recording', page: 'map' })
  expect(labels(auto)).toContain('Ride on to resume')
  for (const [row, page] of [[trail, 'map'], [hill, 'climb']]) {
    expect(row).toMatchObject({ phase: 'auto_paused', page, active_ms: auto.active_ms, slots: auto.slots })
    expect(labels(row)).toContain('PAUSED 5M LEFT')
  }
  expect(resumed).toMatchObject({ phase: 'recording', page: 'climb' })
  expect(labels(resumed)).toContain('AUTO RESUME')
  expect(ask.phase).toBe('confirm')
  expect(labels(ask)).toContain('End ride?')
  expect(done).toMatchObject({ phase: 'done', laps: 1, rides: 1, fault: null })
  const roomy = await replay('pause')
  for (const index of [3, 4, 6]) expect(labels(roomy[index])).toContain('PAUSED')
  for (const index of [10, 11]) expect(labels(roomy[index])).toContain('AUTO PAUSED')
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
      '11000 ACT',
      '13000 ACT',
      '16000 SHOW',
      '16100 LIGHT ON',
      '16200 SHOW',
      '16300 LIGHT OFF',
      '17000 ACT',
      '17100 WHEEL 0',
      '20100 SHOW',
      '21100 MOVE',
      '23100 BACK',
      '24100 SHOW',
      '25100 MOVE',
      '26100 ACT',
      '26200 SHOW',
    ].join('\n') + '\n'

    const rows = snapshots(trace, '--ride', '--card', '@empty', '--fit', fit)
    const [firstPause, secondDark, secondLight, autoPaused, takenOver, done] = rows

    expect(firstPause).toMatchObject({ phase: 'paused', paused_ms: 8000, active_ms: 2000 })
    expect(labels(firstPause)).toEqual(expect.arrayContaining(['Paused', 'for 00:08']))

    expect(secondDark).toMatchObject({ phase: 'paused', paused_ms: 12000, active_ms: 4000 })
    expect(labels(secondDark)).toEqual(expect.arrayContaining(['Paused', 'for 00:03']))
    expect(labels(secondDark)).not.toContain('for 00:12')

    expect(secondLight).toMatchObject({ phase: 'paused', paused_ms: 12200 })
    expect(labels(secondLight)).toEqual(expect.arrayContaining(['Paused', 'for 00:03']))
    expect(secondLight.rgb565_crc32).not.toBe(secondDark.rgb565_crc32)

    expect(autoPaused).toMatchObject({ phase: 'auto_paused', paused_ms: 15000 })
    expect(labels(autoPaused)).toEqual(expect.arrayContaining(['Auto paused', 'Ride on to resume']))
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

    const [norDark, norLight] = snapshots(baseFinish, '--ride', '--internal', '@blank')
    for (const row of [norDark, norLight]) {
      expect(row).toMatchObject({ phase: 'done', medium: 'internal', fault: null })
      expect(labels(row)).toEqual(expect.arrayContaining(['Ride saved', 'Internal storage', '15%', 'Home', 'ANY KEY OR TAP']))
      expect(labels(row)).not.toContain('DONE · ACT HOME')
    }
    expect(norLight.rgb565_crc32).not.toBe(norDark.rgb565_crc32)

    const [ramDark, ramLight] = snapshots(baseFinish, '--ride')
    for (const row of [ramDark, ramLight]) {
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
    const overflow = '0 UTC 1798761600000\n0 BATTERY 15\n0 WHEEL 6000\n0 ACT\n7100 SHOW\n7200 LIGHT ON\n7300 SHOW\n'
    const fullRun = fromStdin(overflow, '--load', nearlyFull)
    expect(fullRun.exitCode, fullRun.stderr.toString()).toBe(0)
    const [fullDark, fullLight] = fullRun.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
    for (const row of [fullDark, fullLight]) {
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

test('paused ride signs still open Map without exposing the pause buttons', async () => {
  const trace = await Bun.file('scenarios/map-course.trace').text()
  const start = trace.slice(0, trace.indexOf('7050 SHOW'))
  for (const [phase, pause] of [
    ['paused', '7010 ACT\n7100 DOWN 180 170\n7160 DOWN 40 170\n7190 UP\n'],
    ['auto_paused', '7010 AUTO ON\n7020 WHEEL 0\n'],
  ]) {
    const resume = '8030 DOWN 180 270\n8040 UP\n'
    const [sign, map] = snapshots(start + pause + resume + '8050 SHOW\n8100 DOWN 100 60\n8150 UP\n8200 SHOW\n', '--ride')
    expect(sign).toMatchObject({ phase, page: 'main' })
    expect(labels(sign)).toContain('50')
    expect(map).toMatchObject({ phase, page: 'map' })
    expect(labels(map)).toContain('50')
  }
})

test('paused ride pages keep the radar strip and proximity alarm', async () => {
  const trace = await Bun.file('scenarios/radar.trace').text()
  for (const [phase, pause] of [['paused', '9900 ACT'], ['auto_paused', '9850 AUTO ON\n9900 WHEEL 0']]) {
    const inspect = pause + '\n11000 DOWN 180 170\n11060 DOWN 40 170\n11090 UP\n'
    const row = snapshots('0 OPTION SOUNDS OFF\n' + trace.replace('11200 RX', inspect + '11200 RX'), '--ride')[1]
    expect(row).toMatchObject({ phase, sound: { pattern: 22, submitted_ms: 11200 } })
    expect(row.labels.find(hit => hit.text === 'SPD KM/H').x).toBe(38)
  }
})
