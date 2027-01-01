import { expect } from 'bun:test'
import { snapshots, test } from './simulator.js'

const labels = row => row.labels.map(hit => hit.text)
const notices = row => labels(row).filter(text =>
  /^(RECORDING|RESUMED|RIDE SAVED|SYNC TO SAVE|RIDE RECOVERED|STORAGE NOT READY|AUTO PAUSE OFF|REC \d+M LEFT)$/.test(text))

test('start and resume last two seconds, missing speed counts only the first eight active seconds', () => {
  for (const automatic of ['ON', 'OFF']) {
    const rows = snapshots(`0 OPTION DISPLAY SAVER
0 AUTO ${automatic}
0 ACT
1999 TICK
1999 SHOW
2000 TICK
2000 SHOW
2020 WHEEL 0
2020 SHOW
2100 WHEEL ?
2100 SHOW
2200 GPS 4000
2200 SHOW
2300 GPS ?
2300 SHOW
2500 ACT
2500 SHOW
10500 ACT
12499 TICK
12499 SHOW
12500 TICK
12500 SHOW
15999 TICK
15999 SHOW
16000 TICK
16000 SHOW
`)
    expect(rows.map(notices)).toEqual([
      ['RECORDING'], ['AUTO PAUSE OFF'], [], ['AUTO PAUSE OFF'], [], ['AUTO PAUSE OFF'],
      [], ['RESUMED'], ['AUTO PAUSE OFF'], ['AUTO PAUSE OFF'], [],
    ])
    expect(labels(rows[0])).toContain('RAM ONLY')
    expect(rows[2].frames).toBe(rows[1].frames + 1)
    expect(rows[3].frames).toBe(rows[2].frames + 1)
    expect(rows[2].rgb565_crc32).not.toBe(rows[3].rgb565_crc32)
  }
})

test('only committed card and internal rides say saved, RAM needs sync', () => {
  for (const [message, ...args] of [
    ['RIDE SAVED', '--ride', '--card', '@empty'],
    ['RIDE SAVED', '--ride', '--internal', '@blank'],
    ['SYNC TO SAVE', '--ride'],
  ]) {
    const rows = snapshots(`0 ACT
3000 ACT
3200 BACK
3400 ACT
3400 SHOW
5399 TICK
5399 SHOW
5400 TICK
5400 SHOW
6000 ACT
6000 SHOW
`, ...args)
    expect(rows.map(r => r.phase)).toEqual(['done', 'done', 'done', 'home'])
    expect(rows.map(notices)).toEqual([[message], [message], [], []])
    expect(rows[2].rgb565_crc32).not.toBe(rows[1].rgb565_crc32)
  }
})

test('a refused start explains the fault at Home and a failed terminal write never claims a save', () => {
  const refused = snapshots(`0 FAIL COMMIT
0 ACT
0 SHOW
2000 TICK
2000 SHOW
2100 ACT
2100 SHOW
`)
  expect(refused.every(r => r.phase === 'home' && r.fault === 'MediaError.Write')).toBe(true)
  expect(refused.map(notices)).toEqual([['STORAGE NOT READY'], [], ['STORAGE NOT READY']])
  expect(labels(refused[0])).toContain('Storage fault')

  for (const fault of ['COMMIT', 'ACK']) {
    const [failed] = snapshots(`0 ACT
3000 ACT
3200 BACK
3300 FAIL INTERNAL ${fault}
3400 ACT
3400 SHOW
`, '--ride', '--internal', '@blank')
    expect(failed).toMatchObject({ phase: 'confirm', fault: 'MediaError.Write' })
    expect(notices(failed)).toEqual([])
    expect(labels(failed)).toContain('STORAGE FAULT')
  }
})

test('boot announces recovery once, even though the startup report persists', () => {
  for (const args of [['--ride', '--card', '@empty'], ['--ride', '--internal', '@blank'], []]) {
    const rows = snapshots(`0 ACT
4000 TICK
10000 BOOT
10000 SHOW
11999 TICK
11999 SHOW
12000 TICK
12000 SHOW
13000 ACT
13000 SHOW
`, ...args)
    expect(rows.map(notices)).toEqual([
      ['RIDE RECOVERED'], ['RIDE RECOVERED'], [], [args.length ? 'RECORDING' : 'RESUMED'],
    ])
  }
})

test('remaining minutes count buffered samples and yield to laps, battery and ride alerts', () => {
  const rows = snapshots(`0 OPTION HR_HIGH 155
0 BATTERY 80
0 ACT
0 HR 170
2000 HR 170
2000 SHOW
2100 BACK
2100 SHOW
4000 HR 170
4100 TICK
4100 SHOW
4200 BATTERY 5
4200 SHOW
6000 HR 170
8000 HR 170
10000 HR 170
10000 SHOW
19000 TICK
19000 SHOW
20000 TICK
20000 SHOW
`, '--ride', '--card', '@empty')
  expect(rows.map(notices)).toEqual([
    ['REC 5M LEFT'], [], ['REC 5M LEFT'], [], [], ['REC 5M LEFT'], ['REC 4M LEFT'],
  ])
  expect(labels(rows[1])).toContain('LAP 1 00:02 --W')
  expect(labels(rows[3])).toContain('CHARGE SOON 5%')
  expect(labels(rows[4])).toContain('HR HIGH 170')
  expect(rows[5].slots).toBe(rows[6].slots)
})
