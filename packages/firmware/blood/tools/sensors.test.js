import { expect } from 'bun:test'
import { fromStdin, replay, snapshots, test } from './simulator.js'

const streams = 'a50c6ff10410f10100000000960049f6a50c6ff10410f102000000009600cb2ea50c6ff10410f1032efb159c9a007f1f'
const meter = 'a50c6ff10410f3030b070001c30fef8a'
const end = 'a50c6ff10410f30300000000000041ab'

test('a saved BLE profile starts on ride boot and forget survives a second boot', () => {
  const rows = snapshots(`0 BLE SELECT HRS 50756c7365 -
10 SHOW
100 BOOT
200 PEER NOTIFY 0089
220 SHOW
300 BLE DISCONNECT
360 SHOW
380 BLE RECONNECT
490 PEER NOTIFY 0091
510 SHOW
600 BLE FORGET
700 TICK
700 SHOW
800 BOOT
900 SHOW
`, '--ride')
  expect(rows.map(r => r.ble_sensor)).toEqual(['idle', 'connected', 'idle', 'connected', 'idle', 'idle'])
  expect(rows.map(r => r.heart_bpm)).toEqual([null, 137, null, 145, null, null])
  expect(rows[1].settings_source).toBe('Current')
  expect(rows[4].save).toBe('Saved')
  expect(JSON.stringify(rows)).not.toContain('Pulse')
})

test('invalid selections and flash errors reject a sensor change without echoing the peer', () => {
  const bad = fromStdin('0 BLE SELECT HRS 7769746868656c64 bad\n', '--ride')
  expect(bad.exitCode).not.toBe(0)
  expect(bad.stderr.toString()).not.toContain('7769746868656c64')
  const cut = fromStdin('0 FAIL SETTINGS BODY\n1 BLE SELECT CSC 5370696e -\n', '--ride')
  expect(cut.exitCode).toBe(2)
  expect(cut.stderr.toString()).toContain('FAILED')
  expect(cut.stderr.toString()).not.toContain('5370696e')
})
const open = `100 RX ${streams}
3000 RX ${streams}
3100 DOWN 50 125
3150 UP`

function labels(row) {
  return row.labels.map(label => label.text)
}

test('the rider sees a low BLE strap battery until the peer disconnects', () => {
  const trace = `0 BLE SENSOR CONNECT HR Pulse
50 PEER BATTERY 17
100 PEER NOTIFY 0089
200 DOWN 120 4
250 DOWN 120 70
280 UP
300 SHOW
400 BLE SENSOR DISCONNECT
500 SHOW
`
  const [live, gone] = snapshots(trace, '--ride')
  const [good, disconnected] = snapshots(trace.replace('BATTERY 17', 'BATTERY 90'), '--ride')
  expect(live.sheet).toBe(true)
  expect(live.ble_battery_percent).toBe(17)
  expect(good.ble_battery_percent).toBe(90)
  expect(gone.ble_battery_percent).toBeNull()
  expect(labels(live)).toContain('Sensors')
  expect(live.rgb565_crc32).not.toBe(good.rgb565_crc32)
  expect(gone.rgb565_crc32).toBe(disconnected.rgb565_crc32)
})

test('a live BLE strap cannot supply a saved ANT+ strap with a reading or battery', () => {
  const [live, gone] = snapshots(`0 BLE SENSOR CONNECT HR Pulse
50 PEER BATTERY 17
100 PEER NOTIFY 0089
200 DOWN 50 125
250 UP
300 SHOW
400 BLE SENSOR DISCONNECT
500 SHOW`)
  expect(live).toMatchObject({ heart_bpm: 137, ble_battery_percent: 17 })
  expect(live.sensors.rows[1]).toMatchObject({ kind: 'Heart', connected: false, reading: null, battery: null })
  expect(gone.heart_bpm).toBeNull()
  expect(live.rgb565_crc32).toBe(gone.rgb565_crc32)
})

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
    expect(labels(failed)).toContain('SCAN FAILED - RETRY')
    expect(scanning.sensors.page).toBe('Searching')
    expect(labels(scanning)).toEqual(expect.arrayContaining(['SEARCHING', 'WAKE A SENSOR']))
    expect(labels(empty)).toContain('NO SENSORS FOUND')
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
  expect(labels(lost)).toContain('MOVE FOCUS FIRST')
  expect(labels(confirmed)).toContain('RADIO LOST - REBOOT')
  for (const row of [lost, confirmed]) {
    expect(row).toMatchObject({ sensors: { page: 'Failed', count: 0 }, options: { edited: false } })
  }
})

test('a missing meter retries and reconnects without another selection', async () => {
  const setup = (await Bun.file('scenarios/pairing.trace').text()).split('14700 RX')[0]
  const [two, one, live] = snapshots(`${setup}14700 DOWN 50 125
14750 UP
35650 SHOW
36700 SHOW
37700 RX a50c6ff10401170b0700020300001c83
37720 RX a50c6ff1040b1000005a0000c7009540
37750 SHOW`, '--ride').slice(-3)
  expect([two, one].map(r => r.sensors.rows[0].retry_seconds)).toEqual([2, 1])
  for (const row of [two, one]) expect(labels(row)).toContain('Not found yet')
  expect(labels(live)).toContain('Live')
  expect(live.power_w).toBe(199)
})

test('quick taps cannot zero or forget and a drag across actions confirms neither', () => {
  const [earlyZero, earlyForget, crossed, confirmed] = snapshots(`0 MOVE
500 ACT
1000 ACT
1100 DOWN 180 284
1150 UP
1150 SHOW
1200 DOWN 60 284
1250 UP
1300 DOWN 180 284
1350 UP
1350 SHOW
2300 DOWN 115 284
2350 DOWN 124 284
2400 UP
2400 SHOW
2500 DOWN 180 284
2550 UP
2550 SHOW`)
  expect(earlyZero.sensors).toMatchObject({ page: 'Detail', zero: 'Idle' })
  for (const row of [earlyForget, crossed]) {
    expect(row.sensors.page).toBe('Forget')
    expect(row.options.edited).toBe(false)
  }
  expect(confirmed.sensors.page).toBe('Saved')
  expect(confirmed.options.edited).toBe(true)
})

test('lost input blocks a settled Forget, and a fresh tap cancels it', () => {
  const [blocked, cancelled, detail] = snapshots(`0 MOVE
500 ACT
1000 ACT
1400 MOVE
1600 RX LOSS
2500 ACT
2500 SHOW
2600 DOWN 60 284
2650 UP
2650 SHOW
3000 ACT
3000 SHOW`)
  expect(blocked.sensors.page).toBe('Forget')
  expect(labels(blocked)).toEqual(expect.arrayContaining(['Forget power meter?', 'BACK', 'FORGET']))
  expect(blocked.options.edited).toBe(false)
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
  const [added, saved] = snapshots(`${await twoMeters()}15700 ACT
15700 SHOW
16100 BACK
16100 SHOW`, '--ride').slice(-2)
  expect(labels(added)).toContain('1 ADDED')
  expect(added.sensors.rows).toMatchObject([{ transmission: 1, active: true }])
  expect(saved.sensors).toMatchObject({
    page: 'Saved', count: 2, focus: 1,
    rows: [{ transmission: 2, active: false }, { transmission: 1, active: true }],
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
  expect(refused.sensors.page).toBe('RetryFailed')
  expect(dismissed.sensors.page).toBe('Failed')
  expect(labels(dismissed)).toContain('SCAN FAILED - RETRY')
  expect(closed).toMatchObject({ sensors: null, phase: 'home' })
  expect(ride.phase).toBe('recording')
})

function antFrame(group, payload) {
  const bytes = Uint8Array.from([0xa5, 12, 0x6f, 0xf1, 4, group, ...payload, 0, 0])
  let crc = 0
  for (let i = 0; i < 14; i++) {
    crc ^= bytes[i] << 8
    for (let bit = 0; bit < 8; bit++) {
      crc = (crc & 0x8000) === 0 ? (crc << 1) & 0xffff : ((crc << 1) ^ 0x1021) & 0xffff
    }
  }
  bytes[14] = crc & 0xff
  bytes[15] = crc >> 8
  return Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('')
}

test('a changing signal reorders discoveries while ACT keeps its peer and additions fold above the next choice', () => {
  const found = (kind, id, rssi) => antFrame(16, [0xf3, 3, kind, id, 0, 1, rssi, 15])
  const [order, changed, first, second, saved, rebooted] = snapshots(`${open}
3250 RX ${found(11, 1, -85)}
3260 RX ${found(120, 2, -60)}
3270 RX ${found(122, 3, -75)}
3280 RX ${found(123, 4, -52)}
3300 SHOW
3400 DOWN 120 80
3450 RX ${found(11, 1, -55)}
3500 UP
3500 SHOW
3600 ACT
3600 SHOW
3650 DOWN 120 70
3700 UP
4000 ACT
4000 SHOW
4400 BACK
4400 SHOW
6500 TICK
6600 BOOT
6700 RX ${streams}
9600 RX ${streams}
9700 DOWN 50 125
9750 UP
9800 SHOW`, '--ride')
  expect(order.sensors.rows.map(r => [r.number, r.bars])).toEqual([[2, 4], [4, 4], [3, 2], [1, 1]])
  expect(order.sensors.focus).toBe(3)
  expect(changed.options.edited).toBe(false)
  expect(changed.sensors.focus).toBe(0)
  expect(labels(first)).toEqual(expect.arrayContaining(['1 ADDED', 'BACK WHEN DONE']))
  expect(first.sensors.rows[0]).toMatchObject({ number: 1, new: true })
  expect(labels(second)).toContain('2 ADDED')
  expect(second.sensors.focus).toBe(2)
  expect(second.sensors.rows.map(r => r.number)).toEqual([1, 2, 4, 3])
  expect(saved.sensors).toMatchObject({ page: 'Saved', count: 2, focus: 1 })
  expect(rebooted.sensors.rows.map(r => r.number)).toEqual([1, 2])
})

test('the Nearby move cue scrolls five rows and a tap pairs the displayed peer', () => {
  const candidates = Array.from({ length: 6 }, (_, i) =>
    `${3250 + i * 10} RX ${antFrame(16, [0xf3, 3, 11, i + 1, 0, 1, -60, 15])}`).join('\n')
  const [last, added] = snapshots(`${open}
${candidates}
3400 MOVE
3800 MOVE
4200 MOVE
4600 MOVE
5000 DOWN 52 280
5050 UP
5100 SHOW
5200 DOWN 120 52
5250 UP
5300 SHOW`, '--ride')
  expect(last.sensors.focus).toBe(5)
  expect(last.sensors.rows.map(r => r.number)).toEqual([2, 3, 4, 5, 6])
  expect(added.sensors.rows[0]).toMatchObject({ number: 2, new: true })
  expect(labels(added)).toContain('1 ADDED')
})

test('the search line retries with a result still listed and retains additions', () => {
  const heart = antFrame(16, [0xf3, 3, 120, 8, 0, 1, -60, 15])
  const [done, retry, found] = snapshots(`${open}
3250 RX ${meter}
3260 RX ${heart}
9300 RX ${end}
9400 ACT
9400 SHOW
9500 DOWN 110 40
9550 UP
9600 SHOW
9700 RX ${antFrame(1, [0x17, 11, 7, 0, 1, 3, 0, 0])}
9800 RX ${heart}
9800 SHOW`, '--ride')
  expect(done.sensors.count).toBe(2)
  expect(labels(done)).toContain('TAP TO SEARCH')
  expect(retry.sensors).toMatchObject({ page: 'Searching', count: 1 })
  expect(labels(retry)).toContain('1 ADDED')
  expect(found.sensors.rows.map(row => row.number)).toEqual([7, 8])
})

test('a meter displays its own reading and maker, then loses the value on silence', () => {
  const twin = antFrame(16, [0xf3, 3, 11, 8, 0, 1, -60, 15])
  const [search, waiting, live, detail, lost] = snapshots(`${open}
3250 RX ${meter}
3260 RX ${twin}
9300 RX ${end}
9400 ACT
9800 ACT
10200 BACK
10300 SHOW
10400 RX ${antFrame(1, [0x17, 11, 7, 0, 1, 4, 0, 0])}
10500 RX ${antFrame(1, [0x17, 11, 8, 0, 1, 3, 0, 0])}
10500 SHOW
10600 RX ${antFrame(11, [0x50, 0, 0, 0, 7, 1, 0, 0])}
10700 RX ${antFrame(11, [0x10, 0, 0, 90, 0, 0, 199, 0])}
10700 SHOW
10800 ACT
10800 SHOW
13800 SHOW`, '--ride')
  expect(search.sensors.rows[0].reading).toBeNull()
  expect(waiting.sensors.rows[1].state).toBe('WaitingForData')
  expect(labels(live)).toEqual(expect.arrayContaining(['Favero', 'Power 7', '199', 'W', 'New · Live']))
  expect(live.sensors.rows.map(row => row.reading)).toEqual([null, 199])
  expect(labels(detail)).toEqual(expect.arrayContaining(['Power meter', '199', 'W', 'Live', 'ID 8 · ANT+', 'ZERO', 'FORGET']))
  expect(labels(lost)).toEqual(expect.arrayContaining(['Data lost', '--']))
  expect(labels(lost)).not.toContain('199')
})

test('failed settings commits stay visible in Nearby and the saved list', () => {
  const [nearby, saved] = snapshots(`${open}
3250 RX ${meter}
3300 ACT
3400 FAIL SETTINGS COMMIT
5400 SHOW
5500 BACK
5500 SHOW`, '--ride')
  for (const row of [nearby, saved]) {
    expect(row.options.edited).toBe(true)
    expect(labels(row)).toContain('NOT SAVED')
  }
})

test('ANT+ battery reports show in sensor list, detail and sheet glance, and clear on loss or channel switch', () => {
  const powerLow = antFrame(11, [0x52, 0xff, 0x02, 0, 0, 0, 0x80, 0x42])
  const powerGood = antFrame(11, [0x52, 0xff, 0x02, 0, 0, 0, 0x00, 0x23])
  const hrCrit = antFrame(120, [0x87, 0xff, 0x33, 0x52, 0, 0, 1, 140])
  const powerConnect = antFrame(1, [0x17, 11, 0x34, 0x12, 5, 3, 0, 0])
  const hrConnect = antFrame(1, [0x17, 120, 0x34, 0x12, 5, 3, 0, 0])
  const [sheetOffline, sheetLive, listDark, detailDark, forgetDark, listLight, sheetLight, sheetLost] = snapshots(`100 RX ${streams}
3000 RX ${streams}
3050 DOWN 120 4
3100 DOWN 120 70
3120 UP
3130 SHOW
3150 ANT CONNECT POWER
3160 RX ${powerConnect}
3170 ANT CONNECT HR
3180 RX ${hrConnect}
3190 RX ${powerLow}
3200 RX ${hrCrit}
3210 SHOW
3220 DOWN 120 112
3240 UP
3260 SHOW
3620 ACT
3640 SHOW
4000 MOVE
4020 SHOW
4400 BACK
4800 BACK
5200 BACK
5250 LIGHT ON
5300 DOWN 120 4
5340 DOWN 120 70
5360 UP
5380 DOWN 120 112
5400 UP
5420 RX ${powerGood}
5440 SHOW
5800 BACK
5850 DOWN 120 4
5890 DOWN 120 70
5910 UP
5915 SHOW
5920 RX LOSS
5940 SHOW`)

  expect(sheetOffline.sheet).toBe(true)
  expect(labels(sheetOffline)).toContain('Sensors')
  expect(sheetLive.rgb565_crc32).not.toBe(sheetOffline.rgb565_crc32)

  expect(listDark.sensors.page).toBe('Saved')
  expect(listDark.sensors.rows[0].battery).toEqual({ status: 'Low', volts_tenths: 25 })
  expect(listDark.sensors.rows[1].battery).toEqual({ status: 'Critical', volts_tenths: 22 })
  expect(listDark.sensors.rows[2].battery).toBeNull()
  expect(labels(listDark)).toEqual(expect.arrayContaining(['Battery Low', 'Batt. Critical']))

  expect(detailDark.sensors.page).toBe('Detail')
  expect(detailDark.sensors.rows[0].battery).toEqual({ status: 'Low', volts_tenths: 25 })
  expect(labels(detailDark)).not.toContain('BATTERY LOW · 2.5V')
  expect(forgetDark.sensors.page).toBe('Forget')
  expect(labels(forgetDark)).not.toContain('BATTERY LOW · 2.5V')
  expect(labels(forgetDark)).not.toContain('2.5V')

  expect(listLight.sensors.rows[0].battery).toEqual({ status: 'Good', volts_tenths: 30 })
  expect(labels(listLight)).toEqual(expect.arrayContaining(['Live · 3.0 V', 'Batt. Critical']))

  expect(sheetLost.sheet).toBe(true)
  expect(labels(sheetLost)).toContain('Sensors')
  expect(sheetLost.rgb565_crc32).not.toBe(sheetLight.rgb565_crc32)
})

test('a BLE battery level belongs to the active peer and refreshes independently', async () => {
  const rows = await replay('sensor-battery')
  expect(rows.map(row => row.ble_battery_percent)).toEqual([17, 17, 90, null, null])
  expect(rows.at(-1).cadence_rpm).toBe(60)
})

test('one background scan promotes the spare meter and the next boot connects to it', async () => {
  const channel = (tx, status) => antFrame(1, [0x17, 11, 7, 0, tx, status, 0, 0])
  const power = antFrame(11, [0x10, 0, 0, 90, 0, 0, 199, 0])
  const spare = antFrame(16, [0xf3, 3, 11, 7, 0, 2, 195, 15])
  const [first, switched, saved, rebooted] = snapshots(`${await twoMeters()}15700 ACT
16100 BACK
17900 TICK
18000 BOOT
18100 RX ${streams}
21000 RX ${streams}
21100 RX ${channel(1, 3)}
21120 RX ${power}
21200 SHOW
51200 RX ${channel(1, 4)}
51300 RX ${spare}
57300 RX ${end}
57400 RX ${channel(2, 3)}
57420 RX ${power}
57440 ACTIVITY
57500 DOWN 50 125
57550 UP
57600 SHOW
59500 TICK
59500 SHOW
59600 BOOT
59700 RX ${streams}
62600 RX ${streams}
62700 RX ${channel(2, 3)}
62720 RX ${power}
62800 DOWN 50 125
62850 UP
62900 SHOW`, '--ride').slice(-4)
  expect(first.power_w).toBe(199)
  for (const row of [switched, rebooted]) {
    expect(row.power_w).toBe(199)
    expect(row.sensors).toMatchObject({
      count: 2,
      rows: [{ transmission: 2, active: true, connected: true }, { transmission: 1, active: false, connected: false }],
    })
  }
  expect(switched.options.edited).toBe(true)
  expect(saved.options.edited).toBe(false)
  expect(saved.save).toBe('Saved')
})

for (const light of ['ON', 'OFF']) {
  test(`Home shows ANT+ battery warnings only while fresh with LIGHT ${light}`, () => {
    const home = status => snapshots(`0 LIGHT ${light}
100 RX ${streams}
3000 RX ${streams}
3100 ANT CONNECT POWER
3110 RX ${antFrame(1, [0x17, 11, 0x34, 0x12, 5, 3, 0, 0])}
3120 RX ${antFrame(11, [0x10, 0, 0, 90, 0, 0, 199, 0])}
3130 RX ${antFrame(11, [0x52, 0xff, 2, 0, 0, 0, 0x80, status])}
4100 SHOW
7100 SHOW
7200 RX ${antFrame(11, [0x10, 0, 0, 90, 0, 0, 199, 0])}
8100 SHOW
8200 RX LOSS
9100 SHOW`).map(row => row.rgb565_crc32)
    const good = home(0x22)
    const low = home(0x42)
    const critical = home(0x52)
    for (const i of [0, 2]) expect(new Set([good[i], low[i], critical[i]]).size).toBe(3)
    for (const i of [1, 3]) expect(new Set([good[i], low[i], critical[i]]).size).toBe(1)
  })
}
