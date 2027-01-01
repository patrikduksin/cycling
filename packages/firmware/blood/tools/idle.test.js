import { expect } from 'bun:test'
import { replay, snapshots, test } from './simulator.js'

const labels = row => row.labels.map(label => label.text)

test('Home waits for a supply report, warns for 30 seconds, then consumes the wake gesture', async () => {
  const [unknown, before, warning, two, one, asleep, dark, awake, confirm, cancel, sleep, wake, ride] =
    await replay('auto-standby', '--ride')
  for (const row of [unknown, before]) {
    expect(row).toMatchObject({ standby: 'Awake', backlight: 10 })
    expect(labels(row)).toContain('Ride')
  }
  expect(warning.backlight).toBe(100)
  expect(labels(warning)).toEqual(['Standby in', '30', 'SECONDS', 'Tap to stay awake'])
  expect(labels(two)).toContain('2')
  expect(labels(one)).toContain('1')
  expect(asleep).toMatchObject({ standby: 'Sheet', backlight: 100 })
  expect(labels(asleep)).toEqual(['STANDBY', '64%', 'TAP TO WAKE'])
  expect(dark).toMatchObject({ standby: 'Black', backlight: 0, labels: [] })
  expect(labels(confirm)).toEqual(['Standby?', 'Tap to wake', 'Cancel', 'Sleep', 'BACK', 'ACT'])
  expect(sleep.standby).toBe('Sheet')
  for (const row of [awake, cancel, wake]) {
    expect(row).toMatchObject({ standby: 'Awake', phase: 'home', slots: 0, sheet: false, backlight: 100 })
    expect(labels(row)).toContain('Ride')
  }
  expect(ride.phase).toBe('recording')
})

test('BACK cancels, timeout disarms ACT and a swipe across the buttons cannot confirm', () => {
  const [cancel, drag, edge, expired, sleep, awake] = snapshots(`0 BACK
100 BACK
100 SHOW
200 BACK
250 DOWN 50 270
280 DOWN 170 270
300 UP
300 SHOW
8190 SHOW
8200 ACT
8200 SHOW
8300 BACK
8400 ACT
8400 SHOW
8500 BACK
8500 SHOW
`)
  for (const row of [cancel, expired, awake]) {
    expect(row).toMatchObject({ phase: 'home', standby: 'Awake' })
    expect(labels(row)).toContain('Ride')
  }
  for (const row of [drag, edge]) expect(labels(row)).toContain('Standby?')
  expect(sleep.standby).toBe('Sheet')
})

test('USB cancels the countdown and unplugging starts a fresh period, even with dimming disabled', () => {
  const [plugged, before, warn, kept, tap] = snapshots(`0 DIM 0
0 POWER_STATUS 1
900000 POWER_STATUS 0
1800000 SHOW
1800010 POWER_STATUS 2
2670000 SHOW
2670010 SHOW
2700010 ACT
2700010 SHOW
3570020 DOWN 100 250
3570070 UP
3570070 SHOW
`, '--ride')
  for (const row of [plugged, before, kept, tap]) {
    expect(row).toMatchObject({ standby: 'Awake', phase: 'home', slots: 0 })
    expect(labels(row)).toContain('Ride')
  }
  expect(labels(warn)).toContain('30')
})

test('a fix anchors movement across the date line and only more than 2700 units resets idle', () => {
  const [edge, moved, warning] = snapshots(`0 POWER_STATUS 1
0 GPS_FIX 0 1799999000 1 1 0
870000 GPS_FIX 700 -1799999000 2 1 0
870000 SHOW
900000 GPS_FIX 701 -1799999000 3 1 0
900000 SHOW
1770000 SHOW
`, '--ride')
  expect(labels(edge)).toContain('30')
  expect(labels(moved)).toContain('Ride')
  expect(labels(warning)).toContain('30')
})

test('bench mode, held input, settings, radio work and an open ride inhibit automatic standby', () => {
  const [bench] = snapshots('0 POWER_STATUS 1\n900000 SHOW\n')
  const [hold, sheet, radio, paused] = snapshots(`0 POWER_STATUS 1
0 DOWN 120 4
900000 SHOW
900010 DOWN 120 80
900020 UP
1800020 SHOW
1800030 ACTIVITY
1800040 BACK
1800050 WIFI JOIN WPA3 6775657374 73796e746865746963
1800080 AIR JOINED
1800100 AIR ADDRESS
2700100 ACTIVITY
2700110 BACK
2700120 SHOW
2700130 WIFI DISCONNECT
2700200 ACT
2700210 ACT
3600210 SHOW
`, '--ride')
  for (const row of [bench, hold, sheet, radio, paused]) {
    expect(row.standby).toBe('Awake')
    expect(labels(row)).not.toContain('Standby in')
    expect(labels(row)).not.toContain('Standby?')
  }
  expect(sheet.sheet).toBe(true)
  expect(radio.wifi.link).toBe('Address')
  expect(paused.phase).toBe('paused')
})

test('standby settles a recent on-bike edit without committing a temporary USB option', () => {
  const [asleep, rebooted] = snapshots(`0 SOUNDS OFF
10 DOWN 120 4
50 DOWN 120 80
60 UP
70 MOVE
80 BACK
90 BACK
100 ACT
100 SHOW
110 POWER WAKE
120 BOOT
130 SHOW
`, '--ride')
  expect(asleep).toMatchObject({ standby: 'Sheet', save: 'Saved', options: { brightness: 90, sounds: false } })
  expect(rebooted.options).toMatchObject({ brightness: 90, sounds: true, edited: false })
})

test('a lit confirmation accepts touch after the dim delay and a held switch cancels the warning', () => {
  const [lit, sleep, hold] = snapshots(`0 IDLE 1 10
10 BACK
3000 SHOW
3010 DOWN 170 270
3050 UP
3050 SHOW
3100 POWER WAKE
3100 POWER_STATUS 1
903100 BUTTON 2 4
903100 SHOW
`, '--ride')
  expect(lit.backlight).toBe(100)
  expect(sleep.standby).toBe('Sheet')
  expect(hold).toMatchObject({ standby: 'Awake', phase: 'home', slots: 0 })
  expect(labels(hold)).toContain('Ride')
})

test('a volatile ride inhibits automatic standby and survives a manual sleep and wake', () => {
  const [idle, sleep, wake] = snapshots(`0 POWER_STATUS 1
10 ACT
20 ACT
30 BACK
40 ACT
50 ACT
900070 SHOW
900080 ACTIVITY
900090 BACK
900100 ACT
900100 SHOW
900110 POWER WAKE
900110 SHOW
`, '--ride')
  expect(idle.standby).toBe('Awake')
  expect(sleep.standby).toBe('Sheet')
  expect(wake.standby).toBe('Awake')
  for (const row of [idle, sleep, wake]) {
    expect(row).toMatchObject({ medium: 'ram', phase: 'home', slots: 3, rides: 1 })
  }
})

test('an uncertain settings write leaves the edit available on wake', () => {
  const [wake] = snapshots(`10 DOWN 120 4
50 DOWN 120 80
60 UP
70 MOVE
80 BACK
90 BACK
90 FAIL SETTINGS COMMIT
100 ACT
110 POWER WAKE
120 SHOW
`, '--ride')
  expect(wake).toMatchObject({ standby: 'Awake', save: 'Uncertain', options: { brightness: 90, edited: true } })
})

test('finishing from the stats page returns to Ride with the Home standby controls', () => {
  const [detail, home, prompt, sheet] = snapshots(`0 AUTO OFF
0 ACT
300 MOVE
500 ACT
650 DOWN 190 190
720 DOWN 40 170
730 UP
750 SHOW
800 ACT
1000 ACT
1200 MOVE
1500 ACT
2000 ACT
2010 SHOW
2400 BACK
2450 SHOW
2700 ACT
2800 SHOW
`, '--ride', '--card', '@empty')
  expect(detail).toMatchObject({ phase: 'paused', page: 'detail' })
  expect(home).toMatchObject({ phase: 'home', page: 'main', rides: 1 })
  expect(labels(prompt)).toContain('Standby?')
  expect(sheet).toMatchObject({ phase: 'home', standby: 'Sheet', rides: 1 })
})

test('only an explicit wake or an operating reason leaves charging standby', async () => {
  const [lit, dark, quiet, pending, restored, running, firstPress] =
    await replay('charging', '--ride')
  expect(lit).toMatchObject({ standby: 'Sheet', companion_power: 'Charging', phase: 'home' })
  expect(labels(lit)).toContain('CHARGING')
  for (const row of [dark, quiet, pending]) {
    expect(row).toMatchObject({ standby: 'Black', backlight: 0, companion_power: 'Charging' })
  }
  for (const row of [restored, running]) {
    expect(row).toMatchObject({ standby: 'Awake', phase: 'home', companion_power: 'Waiting' })
  }
  expect(firstPress.phase).toBe('recording')
  const [home] = snapshots(`3000 TICK
3110 RX a50c6ff10410e2020000ff0400ffd4e0
3250 RX a50c6ff10410e2020000ff0500ffe4d7
3300 SHOW`, '--ride')
  expect(home).toMatchObject({ standby: 'Awake', phase: 'home', companion_power: 'Waiting' })
})

test('charging wake consumes the whole gesture and waits for a quiet UART window', () => {
  for (const press of ['ACT', 'DOWN 120 250']) {
    const [standby, noisy, awake, ready] = snapshots(`3000 TICK
3110 RX a50c6ff10410e2020000ff0400ffd4e0
3120 RX a50c6ff1040052000000740e1500048ea50c6ff10410f00200000000000055db
3140 SHOW
3150 ${press}
3150 RX LOSS
3150 SHOW
3170 SHOW
3200 UP
3220 SHOW`, '--ride')
    expect(standby.standby).toBe('Sheet')
    expect(noisy.companion_power).toBe('Charging')
    expect(awake.companion_power).toBe('Waiting')
    expect(ready).toMatchObject({ standby: 'Awake', phase: 'home', slots: 0 })
  }
})
