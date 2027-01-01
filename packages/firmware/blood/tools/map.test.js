import { expect } from 'bun:test'
import { readFile } from 'node:fs/promises'
import { test, replay, fromStdin } from './simulator.js'

const flags = ['--ride', '--terrain', '../terrain/tests/data/farellones.terrain']
const labels = row => row.labels.map(hit => hit.text)

const noFix = 'NMEA $GNRMC,120000.00,V,,,,,,,010127,,,N*65'

function mapRide(trace) {
  const result = fromStdin(trace, ...flags)
  expect(result.exitCode, result.stderr.toString()).toBe(0)
  return result.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
}

test('a cold map finishes the committed view when NO FIX interrupts the first RMC', async () => {
  const trace = await readFile('scenarios/map.trace', 'utf8')
  const start = trace.slice(0, trace.indexOf('110 MOVE'))
  const [reference] = mapRide(start + '110 MOVE\n900 SHOW\n')
  for (const [events, generation] of [
    ['101 NMEA $GNGGA,120000.00,,,,,0,00,99.99,,,,,,*7B\n110 MOVE', 0],
    [`110 MOVE\n160 ${noFix}`, 1],
  ]) {
    const [first, lost] = mapRide(start + events + '\n900 SHOW\n9000 SHOW\n')
    expect(first.terrain.generation).toBe(generation)
    expect(first.map.streets).toBe(reference.map.streets)
    expect(first.map.guide).toEqual(reference.map.guide)
    expect(first.rgb565_crc32).not.toBe(reference.rgb565_crc32)
    expect(lost.map).toMatchObject({ streets: first.map.streets, guide: null })
  }
})

test('nearby streets stay visible while the forecast catches up after GPS loss', async () => {
  const trace = await readFile('scenarios/map.trace', 'utf8')
  const start = trace.slice(0, trace.indexOf('1100 NMEA'))
  const [, next, last] = trace.match(/NMEA .+/g)
  const [first, turning, moving, ready, lost] = mapRide(start + `15400 ${next}
15410 SHOW
15412 ${noFix}
15490 ${last}
15500 SHOW
15502 ${noFix}
16210 SHOW
23000 SHOW
`)
  expect(turning.terrain.status).toBe('Working')
  expect(turning.map.streets).toBe(first.map.streets)
  expect(moving.map.trail_m).toBe(73)
  expect(moving.map.streets).toBeGreaterThan(0)
  expect(ready.map.streets).toBeGreaterThan(first.map.streets)
  expect(lost.map).toMatchObject({ streets: ready.map.streets, guide: null })
})

test('a new ride hides streets from the old origin before lookahead runs', async () => {
  const trace = await readFile('scenarios/map.trace', 'utf8')
  const start = trace.slice(0, trace.indexOf('1100 NMEA'))
  const [first, restarted, settled] = mapRide(start + `1100 ACT
1100 MOVE
1100 ACT
1100 ACT
1100 NMEA $GNRMC,123519.00,A,4807.038,N,01131.000,E,022.4,084.4,230394,,,A*4C
1100 ACT
1100 MOVE
1100 MOVE
1100 SHOW
1200 SHOW
`)
  expect(first.map.streets).toBeGreaterThan(0)
  expect(restarted.page).toBe('map')
  expect(settled.terrain.status).toBe('OffMap')
  expect(restarted.rgb565_crc32).toBe(settled.rgb565_crc32)
})

test('the first view can straddle the pack edge, and the map survives loss of GPS', async () => {
  const [start, moving, dark, day, lost, main, saved] = await replay('map', ...flags)
  expect(start).toMatchObject({ page: 'map', map: { crumbs: 1, ahead_m: 306, direct_m: 0 } })
  expect(start.map.streets).toBeGreaterThan(0)
  expect(labels(start)).toContain('DRAWS AS YOU RIDE')
  expect(moving.map.guide.heading).toBe(857)
  expect(moving.map.ahead_m).toBe(314)
  expect(dark.map).toMatchObject({ direct_m: 244, trail_m: 245 })
  expect(labels(dark)).not.toContain('DRAWS AS YOU RIDE')
  expect(day.map).toEqual(dark.map)
  expect(day.rgb565_crc32).not.toBe(dark.rgb565_crc32)
  expect(lost.map).toMatchObject({
    streets: day.map.streets, crumbs: day.map.crumbs, guide: null, direct_m: null, trail_m: null,
  })
  expect(labels(lost)).toContain('GPS')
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
  expect(moving.map.crumbs).toBeGreaterThan(1)
  expect(labels(lost)).toContain('GPS')
  expect(saved).toMatchObject({ phase: 'done', fault: null, rides: 3 })
})
