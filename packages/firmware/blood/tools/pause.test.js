import { expect } from 'bun:test'
import { replay, test } from './simulator.js'

const labels = row => row.labels.map(hit => hit.text)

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
