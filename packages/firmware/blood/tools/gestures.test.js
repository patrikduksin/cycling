import { expect } from 'bun:test'
import { replay, snapshots, test } from './simulator.js'

test('only a clean horizontal ride swipe turns a page, on release', async () => {
  const [home, tap, short, diagonal, lost, held, next, back, done, sheet, closed, returned] =
    await replay('gestures', '--ride', '--card', '@empty')
  for (const row of [home, returned]) {
    expect(row).toMatchObject({ phase: 'home', page: 'main', sheet: false })
  }
  for (const row of [tap, short, diagonal, lost, held, back]) {
    expect(row).toMatchObject({ phase: 'recording', page: 'main', laps: 0 })
  }
  const [moved] = snapshots('0 ACT\n100 MOVE\n110 SHOW', '--ride', '--card', '@empty')
  expect(moved.page).not.toBe('main')
  expect(next).toMatchObject({ phase: 'recording', page: moved.page, laps: 0 })
  for (const row of [done, closed]) {
    expect(row).toMatchObject({ phase: 'done', sheet: false, rides: 1 })
  }
  expect(sheet).toMatchObject({ phase: 'done', sheet: true })
})

test('a button changing the Home page cancels a held Ride tap', () => {
  const [changed, lifted] = snapshots(`0 DOWN 90 250
50 MOVE
60 SHOW
100 UP
110 SHOW`, '--ride')
  expect(changed.page).not.toBe('main')
  expect(lifted).toMatchObject({ phase: 'home', page: changed.page, slots: 0 })
})
