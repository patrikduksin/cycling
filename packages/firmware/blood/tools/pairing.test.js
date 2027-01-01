import { expect } from 'bun:test'
import { readFile } from 'node:fs/promises'
import { fromStdin, replay, test } from './simulator.js'

const flags = ['--ride', '--card', '@demo']
const states = rows => rows.map(row => row.phone)
const compare = n => ({ Compare: { 0: n } })
const text = row => row.labels.map(label => label.text)

function run(source, ...args) {
  const result = fromStdin(source, ...args)
  expect(result.stderr.toString()).toBe('')
  expect(result.exitCode).toBe(0)
  return result.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
}

const open = `0 DOWN 120 4
30 DOWN 120 70
45 UP
100 DOWN 85 206
125 UP
`

test('only an explicit match for the displayed number opens the phone session', async () => {
  const rows = await replay('phone', ...flags)
  expect(states(rows)).toEqual([
    null, 'Waiting', compare(42), compare(42), compare(12345), compare(12345),
    'Approved', 'Serving', 'Closed', null, 'Waiting', null,
  ])
  expect(text(rows[0])).toContain('Sync with phone')
  expect(text(rows[2])).toContain('000042')
  expect(text(rows[4])).toContain('012345')
  expect(text(rows[6])).not.toContain('012345')
  expect(rows.slice(0, -1).every(row => row.phase === 'home' && row.rides === 2)).toBe(true)
  expect(rows.at(-1)).toMatchObject({ phase: 'recording', medium: 'emmc', fault: null })

  const trace = await readFile('scenarios/phone.trace', 'utf8')
  const once = trace.split('2450 AIR')[0].replace(/^\d+ SHOW\n/gm, '') + '2420 SHOW\n'
  expect(run(once, ...flags)).toEqual([rows[6]])
})

test('an expired or interrupted offer never turns ACT into a ride start', () => {
  const rows = run(open + `200 AIR PHONE 123456
1100 ACT
1200 SHOW
60125 ACT
60140 SHOW
60300 BACK
60400 SHOW
`, ...flags)
  expect(states(rows)).toEqual([compare(123456), 'Expired', null])
  expect(rows.every(row => row.phase === 'home' && row.rides === 2)).toBe(true)
  const lost = run(open + `200 AIR PHONE 000042
1250 DOWN 170 270
1270 TOUCH LOSS
1290 UP
1300 SHOW
1400 BACK
1450 SHOW
`, ...flags)
  expect(states(lost)).toEqual([compare(42), null])
})

test('a failed attempt can reopen without reusing the previous approval', () => {
  const rows = run(open + `200 AIR PHONE 000000
1250 ACT
1300 SHOW
1350 AIR PHONE ERROR
1400 SHOW
1450 BACK
1500 DOWN 120 4
1530 DOWN 120 70
1545 UP
1600 DOWN 85 206
1625 UP
1650 SHOW
1700 AIR PHONE 000000
1720 ACT
1730 SHOW
2800 ACT
2810 SHOW
`, ...flags)
  expect(states(rows)).toEqual(['Approved', 'Failed', 'Waiting', compare(0), 'Approved'])
})

test('an empty card, a busy radio and a bench build never advertise rider sync', () => {
  expect(run(open + '180 SHOW\n', '--ride', '--card', '@empty')[0].phone).toBe('Empty')
  expect(run('0 WIFI JOIN WPA3 6775657374 73796e746865746963\n' + open + '180 SHOW\n', ...flags)[0].phone).toBe('Busy')
  const bench = run(open + '180 SHOW\n')[0]
  expect(bench.phone).toBeNull()
  expect(bench.sheet).toBe(false)
})
