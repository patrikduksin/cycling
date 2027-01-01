import { expect } from 'bun:test'
import { snapshots, test } from './simulator.js'

const streams = 'a50c6ff10410f10100000000960049f6a50c6ff10410f102000000009600cb2ea50c6ff10410f1032efb159c9a007f1f'
const meter = 'a50c6ff10410f3030b070001c30fef8a'
const end = 'a50c6ff10410f30300000000000041ab'
const open = `100 RX ${streams}
3000 RX ${streams}
3100 DOWN 50 125
3150 UP`

function labels(row) {
  return row.labels.map(label => label.text)
}

for (const input of ['ACT', 'tap']) {
  test(`nearby retries a failed or empty search by ${input} and Back cancels`, () => {
    const retry = at => input === 'ACT' ? `${at} ACT` : `${at} DOWN 180 295\n${at + 40} UP`
    const [failed, scanning, empty, found, closed] = snapshots(`100 RX ${streams}
200 DOWN 50 125
250 UP
250 SHOW
3000 RX ${streams}
${retry(3100)}
3200 SHOW
3600 ACT
9300 RX ${end}
9300 SHOW
${retry(9400)}
9500 RX ${meter}
9500 SHOW
9900 BACK
10000 RX ${meter}
15500 RX ${end}
15500 SHOW`, '--ride')
    expect(labels(failed)).toEqual(expect.arrayContaining(['Search failed', 'ACT Retry']))
    expect(scanning.sensors.page).toBe('Searching')
    expect(labels(scanning)).not.toContain('ACT Retry')
    expect(labels(empty)).toEqual(expect.arrayContaining(['No sensors found', 'ACT Retry']))
    expect(found.sensors.rows).toMatchObject([{ kind: 'Power', number: 7 }])
    expect(closed).toMatchObject({ sensors: null, options: { edited: false }, phase: 'home' })
  })
}

test('UART loss cancels a held candidate and blocks reuse of an uncertain scan', () => {
  const [lost, confirmed] = snapshots(`${open}
3250 RX ${meter}
3300 DOWN 120 80
3320 RX LOSS
3350 UP
3800 ACT
3800 SHOW
4200 MOVE
4600 ACT
4600 SHOW`, '--ride')
  expect(labels(lost)).toContain('INPUT LOST - MOVE OR TAP')
  expect(labels(confirmed)).not.toContain('INPUT LOST - MOVE OR TAP')
  for (const row of [lost, confirmed]) {
    expect(row).toMatchObject({ sensors: { page: 'Failed', count: 0 }, options: { edited: false } })
    expect(labels(row)).toContain('Restart to search')
    expect(labels(row)).not.toContain('ACT Retry')
  }
})

test('a saved meter shows its retry countdown and reconnects without another selection', async () => {
  const setup = (await Bun.file('scenarios/pairing.trace').text()).split('14700 RX')[0]
  const [two, one, live] = snapshots(`${setup}14700 DOWN 50 125
14750 UP
35650 SHOW
36700 SHOW
37700 RX a50c6ff10401170b0700020300001c83
37720 RX a50c6ff1040b1000005a0000c7009540
37750 SHOW`, '--ride').slice(-3)
  expect(labels(two)).toContain('RETRY IN 2s')
  expect(labels(one)).toContain('RETRY IN 1s')
  expect(labels(live)).toContain('CONNECTED')
  expect(live.power_w).toBe(199)
})

test('lost input blocks a settled Forget, and a fresh tap cancels it', () => {
  const [blocked, cancelled, detail] = snapshots(`0 MOVE
500 ACT
1000 ACT
1400 MOVE
1600 RX LOSS
2500 ACT
2500 SHOW
2600 DOWN 120 190
2650 UP
2650 SHOW
3000 ACT
3000 SHOW`)
  expect(blocked.sensors.page).toBe('Forget')
  expect(labels(blocked)).toContain('INPUT LOST - MOVE OR TAP')
  expect(labels(cancelled)).not.toContain('INPUT LOST - MOVE OR TAP')
  expect([cancelled.sensors.page, detail.sensors.page]).toEqual(['Detail', 'Detail'])
  expect(detail.options.edited).toBe(false)
})

async function twoMeters() {
  const setup = (await Bun.file('scenarios/pairing.trace').text()).split('14750 DOWN')[0]
  return `${setup}14800 DOWN 50 125
14840 UP
14900 MOVE
15300 ACT
15400 RX a50c6ff10410f3030b070002c30fbfd3
15400 SHOW
15500 RX ${meter}
15500 SHOW
`
}

test('nearby skips a live saved meter and Back restores Add without changing it', async () => {
  const [empty, found, back, reopened] = snapshots(`${await twoMeters()}15700 BACK
15700 SHOW
16100 ACT
16100 SHOW`, '--ride').slice(-4)
  expect(empty.sensors).toMatchObject({ page: 'Searching', count: 0 })
  expect(found.sensors.rows).toMatchObject([{ number: 7, transmission: 1 }])
  expect(back.sensors).toMatchObject({ page: 'Saved', focus: 1, rows: [{ connected: true }] })
  expect(back.power_w).toBe(199)
  expect(reopened.sensors).toMatchObject({ page: 'Searching', count: 0 })
})

test('ACT pairs the displayed transmission when the first discovery is already saved', async () => {
  const added = snapshots(`${await twoMeters()}15700 ACT
15700 SHOW`, '--ride').at(-1)
  expect(added.sensors).toMatchObject({
    page: 'Saved', count: 2,
    rows: [{ transmission: 1, active: true }, { transmission: 2, active: false }],
  })
})

test('Back dismisses a refused retry before leaving Sensors, keeping ACT available for the ride', () => {
  const [refused, dismissed, closed, ride] = snapshots(`0 MOVE
400 ACT
800 ACT
800 SHOW
1200 BACK
1200 SHOW
1600 BACK
1600 SHOW
2000 ACT
2000 SHOW`, '--ride')
  expect(labels(refused)).toContain('Retry failed')
  expect(labels(dismissed)).toContain('ACT Retry')
  expect(closed).toMatchObject({ sensors: null, phase: 'home' })
  expect(ride.phase).toBe('recording')
})
