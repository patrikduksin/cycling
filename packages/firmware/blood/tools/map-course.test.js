import { expect } from 'bun:test'
import { readFile } from 'node:fs/promises'
import { replay, snapshots, test } from './simulator.js'

const labels = row => row.labels.map(hit => hit.text)

test('joining announces the course once for four seconds from the matching fix', async () => {
  const trace = await readFile('scenarios/map-course.trace', 'utf8')
  const start = trace.slice(0, trace.indexOf('7050 SHOW')).replace('6000 NMEA', '5990 SHOW\n6000 NMEA')
  const [approaching, joined, last, expired] = snapshots(
    start.replace('7000 NMEA', '6000 SHOW\n7000 NMEA') + '9990 SHOW\n10000 SHOW\n', '--ride')
  expect(labels(approaching)).not.toContain('FOLLOWING COURSE')
  for (const row of [joined, last]) expect(labels(row)).toContain('FOLLOWING COURSE')
  expect(labels(expired)).not.toContain('FOLLOWING COURSE')
})

test('tap the ride sign, swipe back to Climb and follow the same course in preview and ride mode', async () => {
  const ride = await replay('map-course', '--ride')
  const preview = await replay('map-course')
  const [main, turn, climb, map, leaving, off, rejoined, lost, back] = ride
  expect(ride.map(row => row.page)).toEqual([
    'main', 'map', 'climb', 'map', 'map', 'map', 'map', 'map', 'main',
  ])
  for (const row of [main, turn, climb, map, leaving, rejoined]) {
    expect(row.navigation).toMatchObject({ following: true, glyph: 'Right' })
    expect(labels(row)).toEqual(expect.arrayContaining([row.navigation.distance, 'M']))
  }
  expect(labels(turn)).toContain('50')
  expect(off.map).toEqual(leaving.map)
  expect(off.navigation).toMatchObject({ sign: 'OffCourse', distance: '100' })
  expect(labels(off)).toEqual(expect.arrayContaining(['TURN BACK', '100', 'NOT SAVED']))
  expect(labels(preview[5])).toEqual(expect.arrayContaining(['TURN BACK', '100', '0.50', 'KM']))
  expect(labels(off)).not.toContain('50')
  expect(labels(rejoined)).toContain('80')
  expect(labels(rejoined)).not.toContain('TURN BACK')
  expect(lost.map.guide).toBeNull()
  expect(lost.navigation.sign).toBe('None')
  expect(labels(lost)).toEqual(expect.arrayContaining(['GPS', 'NOT SAVED']))
  expect(labels(preview[7])).toEqual(expect.arrayContaining(['GPS', '0.59', 'KM']))
  for (const text of ['80', 'TURN BACK', 'M']) expect(labels(lost)).not.toContain(text)
  expect(back.phase).toBe('recording')
  for (const row of [main, turn, climb, map]) expect(labels(row)).toContain('FOLLOWING COURSE')
  for (const row of [leaving, off, rejoined]) expect(labels(row)).not.toContain('FOLLOWING COURSE')
  // The live RAM journal needs the bottom strip for the unsaved warning.
  const aboveNotice = row => row.labels.filter(label => label.y < 288)
  for (const [i, row] of ride.entries()) {
    if (row.page !== 'map') continue
    expect(row.map).toEqual(preview[i].map)
    if (row.at_ms >= 10000) {
      expect(aboveNotice(row)).toEqual(aboveNotice(preview[i]))
      expect(labels(row)).toContain('NOT SAVED')
      expect(row.rgb565_crc32).not.toBe(preview[i].rgb565_crc32)
    }
  }
})
