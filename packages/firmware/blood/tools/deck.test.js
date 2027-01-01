import { expect } from 'bun:test'
import { replay, snapshots, test } from './simulator.js'

const flags = ['--ride', '--card', '@empty']
const labels = row => row.labels.map(hit => hit.text)

test('the deck stays fixed across a first fix and inspection wraps through Pause', async () => {
  const rows = await replay('deck', ...flags)
  const [home, start, main, climb, cold, again, empty, trail, map, day, pause, inspect, wrapped, workout] = rows
  expect(home).toMatchObject({ phase: 'home', page: 'workout' })
  expect([start, main, climb, cold, again, empty].map(row => row.page))
    .toEqual(['workout', 'main', 'climb', 'map', 'workout', 'workout'])
  expect(labels(main)).toContain('NP W')
  expect(labels(cold)).toContain('NO GPS YET')
  expect(empty.map.crumbs).toBe(0)
  expect(trail).toMatchObject({ page: 'workout', map: { crumbs: 1 } })
  expect(map.page).toBe('map')
  expect(day).toMatchObject({ page: 'map', options: { light: true } })
  expect(day.rgb565_crc32).not.toBe(map.rgb565_crc32)
  for (const row of [pause, wrapped]) expect(labels(row)).toContain('RESUME')
  expect(inspect).toMatchObject({ phase: 'paused', page: 'map' })
  expect(workout).toMatchObject({ phase: 'paused', page: 'workout' })
})

test('only a workout changes the ride pages and idle Home stays still', () => {
  const cases = [
    ['', ['main', 'climb', 'map']],
    ['310 COURSE DEMO', ['main', 'climb', 'map']],
    ['310 WORKOUT VO2', ['workout', 'main', 'climb', 'map']],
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
