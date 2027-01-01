import { expect } from 'bun:test'
import { replay, test } from './simulator.js'

const labels = row => row.labels.map(hit => hit.text)

test('tap the ride sign, swipe back to the course and follow the same course in preview and ride mode', async () => {
  const ride = await replay('map-course', '--ride')
  const preview = await replay('map-course')
  const [main, turn, course, map, leaving, off, rejoined, lost, back] = ride
  expect(ride.map(row => row.page)).toEqual([
    'main', 'map', 'course', 'map', 'map', 'map', 'map', 'map', 'main',
  ])
  for (const row of [main, turn, course, map, leaving, rejoined]) {
    expect(row.navigation).toMatchObject({ following: true, glyph: 'Right' })
    expect(labels(row)).toContain('TURN RIGHT')
  }
  expect(labels(turn)).toContain('50 m')
  expect(off.map).toEqual(leaving.map)
  expect(off.navigation).toMatchObject({ sign: 'OffCourse', distance: '100' })
  expect(labels(off)).toEqual(expect.arrayContaining(['OFF COURSE', '100 m', 'TO START', 'TRAIL']))
  expect(labels(off)).not.toContain('TURN RIGHT')
  expect(labels(rejoined)).toContain('80 m')
  expect(labels(rejoined)).not.toContain('OFF COURSE')
  expect(lost.map.guide).toBeNull()
  expect(lost.navigation.sign).toBe('None')
  expect(labels(lost)).toContain('GPS LOST')
  for (const text of ['TURN RIGHT', 'OFF COURSE', 'TO START']) expect(labels(lost)).not.toContain(text)
  expect(back.phase).toBe('recording')
  const frames = rows => rows.filter(row => row.page === 'map').map(row => row.rgb565_crc32)
  expect(frames(ride)).toEqual(frames(preview))
})
