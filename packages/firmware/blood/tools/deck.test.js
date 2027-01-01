import { expect } from 'bun:test'
import { replay, snapshots, test } from './simulator.js'

const flags = ['--ride', '--card', '@empty']
const labels = row => row.labels.map(hit => hit.text)

test('a first fix inserts Map before Workout and inspection wraps through Pause', async () => {
  const rows = await replay('deck', ...flags)
  const [home, start, main, stats, climb, course, empty, trail, map, day, pause, inspect, workout, wrapped] = rows
  expect(home).toMatchObject({ phase: 'home', page: 'workout' })
  expect([start, main, stats, climb, course, empty].map(row => row.page))
    .toEqual(['workout', 'main', 'detail', 'climb', 'course', 'workout'])
  expect(labels(stats)).toContain('NP W')
  expect(empty.map.crumbs).toBe(0)
  expect(trail).toMatchObject({ page: 'workout', map: { crumbs: 1 } })
  expect(map.page).toBe('map')
  expect(day).toMatchObject({ page: 'map', options: { light: true } })
  expect(day.rgb565_crc32).not.toBe(map.rgb565_crc32)
  for (const row of [pause, wrapped]) expect(labels(row)).toContain('RESUME')
  expect(inspect).toMatchObject({ phase: 'paused', page: 'map' })
  expect(workout).toMatchObject({ phase: 'paused', page: 'workout' })
})

test('MOVE skips missing pages and idle Home stays still', () => {
  const cases = [
    ['', ['main', 'detail', 'climb']],
    ['310 COURSE DEMO', ['course', 'main', 'detail', 'climb']],
    ['310 WORKOUT VO2', ['workout', 'main', 'detail', 'climb']],
  ]
  for (const [setup, pages] of cases) {
    const moves = pages.map((_, i) => `${340 + i * 10} MOVE\n${345 + i * 10} SHOW`)
    const [home, idle, ...ride] = snapshots(`0 OPTION DISPLAY SAVER
0 SHOW
300 SHOW
${setup}
320 ACT
330 SHOW
${moves.join('\n')}
`, ...flags)
    expect(idle.frames).toBe(home.frames)
    expect(ride.map(row => row.page)).toEqual([...pages, pages[0]])
  }
})
