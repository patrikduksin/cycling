import { expect } from 'bun:test'
import { readFile } from 'node:fs/promises'
import { snapshots, test } from './simulator.js'

const labels = row => row.labels.map(hit => hit.text)
const press = 'RX a50c6ff1041049010000000001803a43'
const held = 'RX a50c6ff104104901000000000480cfbc'
const release = 'RX a50c6ff104104901000000000580fe8f'

function move(at, during = '') {
  let trace = `${at} ${press}\n` + during
  for (let i = 1; i <= 18; i++) trace += `${at + i * 100} ${i % 2 ? held : press}\n`
  return trace + `${at + 1900} ${release}\n`
}

test('holding MOVE restores the page, marks once and plays three notes without a lap', () => {
  const rows = snapshots('0 ACT\n' + move(100) + '2000 SHOW\n2200 SHOW\n2700 SHOW\n3600 SHOW\n')
  expect(rows.slice(0, 3).map(row => row.sound.submitted_ms)).toEqual([1600, 2100, 2600])
  for (const row of rows.slice(0, 3)) {
    expect(row).toMatchObject({ phase: 'recording', page: 'main', laps: 0, sound: { pattern: 0 } })
    expect(labels(row)).toContain('MARK 1')
  }
  expect(labels(rows.at(-1))).not.toContain('MARK 1')
})

test('a Home mark restores Today and its feedback ends when the workout starts', () => {
  const [marked, started] = snapshots(move(100) + '2000 SHOW\n2100 ACT\n2200 SHOW\n', '--ride', '--card', '@training')
  expect(labels(marked)).toContain('MARK 1')
  expect(started.page).toBe('workout')
  expect(labels(started)).not.toContain('MARK 1')
})

test('release, UART loss, checksum failure and wake prevent a MOVE hold', () => {
  for (const end of [release, 'RX LOSS', 'RX a50c6ff104104901000000000480cf00']) {
    const [row] = snapshots('0 ACT\n' + move(100).replace(`1500 ${press}`, `1500 ${end}`) + '2100 SHOW\n')
    expect(row.page).toBe('climb')
    expect(labels(row)).not.toContain('MARK 1')
  }
  const [wake] = snapshots('0 DIM 1\n' + move(1100) + '3000 SHOW\n')
  expect(wake.page).toBe('main')
  expect(labels(wake)).not.toContain('MARK 1')
})

test('MOVE extends only the timed or distance step that was running at press', () => {
  const ride = at => snapshots('0 ACT\n' + move(at) + `${at + 1900} SHOW\n`, '--ride', '--card', '@training')[0]
  const timed = ride(100)
  expect(timed.page).toBe('workout')
  expect(labels(timed)).toEqual(expect.arrayContaining(['1:08', '+1 MIN']))
  expect(labels(ride(9000))).toContain('1.00')
  expect(labels(ride(10100))).toEqual(expect.arrayContaining(['1.50', '+0.5 KM']))
})

test('signs open Map and either hold stops directions while keeping the route and trail', async () => {
  const trace = await readFile('scenarios/map-course.trace', 'utf8')
  const start = trace.slice(0, trace.indexOf('7250 DOWN'))
  for (const taps of ['', '7050 MOVE\n']) {
    const [before, after] = snapshots(start.replace('7050 SHOW', taps + '7050 SHOW'), '--ride')
    expect(before.navigation.glyph).toBe('Right')
    expect(labels(before)).toContain('50')
    expect(after.page).toBe('map')
  }
  for (const hold of [move(7300), '7300 DOWN 100 150\n8300 UP\n']) {
    const [,, stopped, ...later] = snapshots(start + hold + '9300 SHOW\n' + trace.slice(trace.indexOf('10000 NMEA')), '--ride')
    expect(stopped.page).toBe('map')
    expect(labels(stopped)).toEqual(expect.arrayContaining(['COURSE OFF', 'GPS']))
    for (const row of later) {
      expect(row).toMatchObject({ course_total_m: 700, navigation: { following: false, sign: 'None' } })
      expect(row.sound.submitted_ms).toBe(stopped.sound.submitted_ms)
    }
  }
  for (const lost of ['7500 TOUCH LOSS', '7500 DOWN 130 150\n7600 DOWN 100 150']) {
    const row = snapshots(start + `7300 DOWN 100 150\n${lost}\n8400 UP\n8500 SHOW\n`, '--ride').at(-1)
    expect(row).toMatchObject({ page: 'map', navigation: { following: true } })
  }
})

test('a pause during a MOVE mark keeps the pause screen and restores the underlying page', () => {
  const start = '0 AUTO ON\n0 WHEEL 5000\n0 ACT\n200 ACT\n300 DOWN 180 170\n360 DOWN 40 170\n390 UP\n500 ACT\n'
  for (const [phase, pause] of [['paused', '1050 ACT\n'], ['auto_paused', '1050 WHEEL 0\n']]) {
    const hold = move(1000, pause)
    const [marked, inspected] = snapshots(start + hold + '3000 SHOW\n3100 DOWN 180 170\n3160 DOWN 40 170\n3190 UP\n3200 SHOW\n')
    expect(marked.phase).toBe(phase)
    expect(labels(marked)).toEqual(expect.arrayContaining(['MARK 1', 'END', 'RESUME']))
    expect(inspected).toMatchObject({ phase, page: 'main' })
    expect(labels(inspected)).toContain('SPD KM/H')
  }
})
