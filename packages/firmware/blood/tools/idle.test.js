import { expect } from 'bun:test'
import { replay, snapshots, test } from './simulator.js'

const labels = row => row.labels.map(label => label.text)

test('Home waits for a supply report, warns for 30 seconds and submits once after drawing the farewell', async () => {
  const [unknown, before, warning, two, one, start, half, end, preparing, sent, later] =
    await replay('auto-standby', '--ride')
  for (const row of [unknown, before]) {
    expect(row).toMatchObject({ standby: 'Awake', backlight: 10 })
    expect(labels(row)).toContain('Ride')
  }
  expect(warning.backlight).toBe(100)
  expect(labels(warning)).toEqual(['TURNING OFF IN', '30', 'SECONDS', 'PRESS ANY BUTTON', 'TO STAY ON'])
  expect(labels(two)).toContain('2')
  expect(labels(one)).toContain('1')
  for (const row of [start, half, end]) {
    expect(labels(row)).toContain('TURNING OFF')
    expect(row.transition.state).toBe('Idle')
  }
  expect(new Set([start, half, end].map(row => row.rgb565_crc32)).size).toBe(3)
  expect(preparing.transition).toMatchObject({ sequence: 1, state: 'Quiescing', operation: 'Shutdown' })
  expect(sent.transition).toMatchObject({ state: 'Submitted', ready: false })
  expect(later.transition).toMatchObject({ sequence: 1, state: 'Uncertain', failure: 'CompletionUnobservable' })
})

test('only an unexpired ACT confirms shutdown, never touch or a held switch', () => {
  const [cancel, drag, tap, edge, expired, turning, kept, refused] = snapshots(`0 BACK
100 BACK
100 SHOW
200 BACK
250 DOWN 50 270
280 DOWN 170 270
300 UP
300 SHOW
500 DOWN 180 300
530 UP
530 SHOW
8190 SHOW
8200 ACT
8200 SHOW
8300 BACK
8400 ACT
8400 SHOW
8500 BACK
8500 SHOW
8910 SHOW`)
  for (const row of [cancel, expired, refused]) {
    expect(row).toMatchObject({ phase: 'home', standby: 'Awake' })
    expect(labels(row)).toContain('Ride')
  }
  for (const row of [drag, tap, edge]) expect(labels(row)).toEqual(['TURN OFF', 'RIDES ARE SAVED'])
  for (const row of [turning, kept]) expect(labels(row)).toContain('TURNING OFF')
  expect(refused.power_message).toBe('CANNOT TURN OFF')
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

test('turning off settles a recent on-bike edit without committing a temporary USB option', () => {
  const [asleep, rebooted] = snapshots(`0 SOUNDS OFF
10 DOWN 120 4
50 DOWN 120 80
60 UP
70 MOVE
80 BACK
90 BACK
100 ACT
600 TICK
600 SHOW
610 BOOT
620 SHOW
`, '--ride')
  expect(asleep).toMatchObject({ standby: 'Awake', save: 'Saved', options: { brightness: 90, sounds: false } })
  expect(rebooted.options).toMatchObject({ brightness: 90, sounds: true, edited: false })
})

test('a lit confirmation ignores touch after dimming and a held switch cancels the warning', () => {
  const [lit, sleep, hold] = snapshots(`0 IDLE 1 10
10 BACK
3000 SHOW
3010 DOWN 170 270
3050 UP
3050 SHOW
3100 BACK
3100 POWER_STATUS 1
903100 BUTTON 2 4
903100 SHOW
`, '--ride')
  expect(lit.backlight).toBe(100)
  expect(labels(sleep)).toContain('TURN OFF')
  expect(hold).toMatchObject({ standby: 'Awake', phase: 'home', slots: 0 })
  expect(labels(hold)).toContain('Ride')
})

test('a volatile ride blocks automatic and manual shutdown and timer sleep', () => {
  const [idle, prompt, kept, sleep, off] = snapshots(`0 POWER_STATUS 1
10 ACT
20 ACT
30 BACK
40 ACT
50 ACT
900070 SHOW
900080 ACTIVITY
900090 BACK
900090 SHOW
900100 ACT
900100 SHOW
900110 POWER SLEEP
900110 SHOW
900120 POWER SHUTDOWN AFTER 100
900120 SHOW
`, '--ride')
  expect(labels(idle)).toContain('Ride')
  expect(labels(prompt)).toEqual(['TURN OFF', 'SYNC RIDE FIRST'])
  for (const row of [idle, kept, sleep, off]) {
    expect(row).toMatchObject({ medium: 'ram', phase: 'home', slots: 3, rides: 1, unsaved: 1, standby: 'Awake' })
  }
  for (const row of [sleep, off]) expect(row.power_reply).toBe('UNSYNCED')
})

test('a failed on-bike save prevents shutdown once per edit and the notice expires', () => {
  const [refused, expired, submitted] = snapshots(`100 RX a50c6ff10410f10100000000960049f6a50c6ff10410f102000000009600cb2ea50c6ff10410f1032efb159c9a007f1f
3100 DOWN 120 4
3140 DOWN 120 80
3150 UP
3160 MOVE
3170 BACK
3180 BACK
3190 FAIL SETTINGS COMMIT
3200 ACT
3710 SHOW
7730 SHOW
7800 BACK
8100 ACT
8610 SHOW`, '--ride')
  expect(refused).toMatchObject({ power_message: 'CHANGES NOT SAVED', save: 'Uncertain',
    transition: { sequence: 0 }, options: { brightness: 90, edited: true } })
  expect(labels(refused)).toContain('CHANGES NOT SAVED')
  expect(expired.power_message).toBeNull()
  expect(submitted.transition).toMatchObject({ state: 'Quiescing', sequence: 1, operation: 'Shutdown' })
})

test('finishing from Climb returns to Ride with the Home standby controls', () => {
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
  expect(detail).toMatchObject({ phase: 'paused', page: 'climb' })
  expect(home).toMatchObject({ phase: 'home', page: 'main', rides: 1 })
  expect(labels(prompt)).toContain('TURN OFF')
  expect(sheet).toMatchObject({ phase: 'home', rides: 1 })
  expect(labels(sheet)).toContain('TURNING OFF')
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
4820 ${press}
4820 RX LOSS
4820 SHOW
4840 SHOW
4870 UP
4890 SHOW`, '--ride')
    expect(standby.standby).toBe('Sheet')
    expect(noisy.companion_power).toBe('Charging')
    expect(awake.companion_power).toBe('Waiting')
    expect(ready).toMatchObject({ standby: 'Awake', phase: 'home', slots: 0 })
  }
})
test('a sealed full ride allows manual and idle power off from either Home focus', () => {
  const [end, prompt, focused, warning, farewell] = snapshots(`0 POWER_STATUS 1
0 ACT
330000 SHOW
330100 ACT
330200 BACK
330200 SHOW
330300 BACK
330400 MOVE
330500 BACK
330500 SHOW
330600 BACK
1201000 SHOW
1230700 SHOW
`, '--ride', '--card', '@empty')
  expect(end).toMatchObject({ phase: 'done', fault: 'MediaError.Full', unsaved: 0 })
  expect(prompt.page).toBe('main')
  expect(focused.page).toBe('detail')
  for (const row of [prompt, focused]) expect(labels(row)).toContain('TURN OFF')
  expect(labels(warning)).toContain('TURNING OFF IN')
  expect(labels(farewell)).toContain('TURNING OFF')
})

test('an uncertain start needs recovery, but cannot trap the rider at Home', () => {
  const [error, ask, off] = snapshots(`0 FAIL INTERNAL ACK
0 ACT
50 SHOW
200 BACK
250 SHOW
300 ACT
450 SHOW
`, '--ride', '--internal', '@blank')
  expect(error).toMatchObject({ phase: 'home', fault: 'MediaError.Write' })
  expect(labels(ask)).toContain('TURN OFF')
  expect(labels(off)).toContain('TURNING OFF')
})
