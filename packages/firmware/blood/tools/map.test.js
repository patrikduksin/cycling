import { expect } from 'bun:test'
import { readFile } from 'node:fs/promises'
import { test, replay, fromStdin } from './simulator.js'

const flags = ['--ride', '--terrain', '../terrain/tests/data/farellones.terrain']
const labels = row => row.labels.map(hit => hit.text)

test('the first view can straddle the pack edge, and the map survives loss of GPS', async () => {
  const [start, moving, dark, day, lost, main, saved] = await replay('map', ...flags)
  expect(start).toMatchObject({ page: 'map', map: { crumbs: 1, ahead_m: 306, direct_m: 0 } })
  expect(start.map.streets).toBeGreaterThan(0)
  expect(labels(start)).toContain('AT START')
  expect(moving.map.guide.heading).toBe(857)
  expect(moving.map.ahead_m).toBe(314)
  expect(dark.map).toMatchObject({ direct_m: 244, trail_m: 245 })
  expect(labels(dark)).toContain('TO START')
  expect(day.map).toEqual(dark.map)
  expect(day.rgb565_crc32).not.toBe(dark.rgb565_crc32)
  expect(lost.map).toMatchObject({
    streets: day.map.streets, crumbs: day.map.crumbs, guide: null, direct_m: null, trail_m: null,
  })
  expect(labels(lost)).toContain('GPS LOST')
  expect(labels(lost)).not.toContain('TO START')
  expect(main).toMatchObject({ page: 'main', map: { streets: 0 } })
  expect(saved).toMatchObject({ phase: 'done', fault: null, rides: 3, medium: 'emmc' })

  const trace = await readFile('scenarios/map.trace', 'utf8')
  const last = trace.slice(0, trace.indexOf('11100 MOVE')).replace(/^\d+ SHOW\n/gm, '') + '11000 SHOW\n'
  const only = fromStdin(last, ...flags)
  expect(only.exitCode).toBe(0)
  expect(JSON.parse(only.stdout.toString())).toEqual(lost)
})

test('the map still shows the recorded trail without a street pack', async () => {
  const [, , moving, , lost, , saved] = await replay('map', '--ride', '--card', '@demo')
  expect(moving.map).toMatchObject({ streets: 0, direct_m: 244, trail_m: 245 })
  expect(labels(moving)).toContain('TRAIL')
  expect(labels(lost)).toContain('GPS LOST')
  expect(saved).toMatchObject({ phase: 'done', fault: null, rides: 3 })
})
