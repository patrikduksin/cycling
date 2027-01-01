import { expect } from 'bun:test'
import { fromStdin, replay, snapshots, test } from './simulator.js'

test('the ride grid uses averaged watts, current zones and independently expiring sensors', async () => {
  const [live, changed, lost] = await replay('stats', '--ride', '--card', '@empty')
  const labels = row => row.labels.map(l => l.text)
  expect(live).toMatchObject({ page: 'main', power_w: 240, power_3s_w: 200 })
  expect(labels(live)).toEqual(expect.arrayContaining([
    'PWR 3S W', '200', 'Z4', 'HEART BPM', '144', 'Z2', '34.3', '91', 'GRADE', 'CLIMB M', 'DIST KM', 'NP W',
  ]))
  expect(labels(changed)).toContain('Z5')
  expect(labels(changed)).not.toContain('Z2')
  expect(labels(lost)).not.toContain('Z5')
  expect(labels(lost)).toContain('0.0')
})

test('physical presses debounce across buttons and a continuous back hold reboots', () => {
  const hold = Array.from({ length: 21 }, (_, i) => `${1000 + i * 500} BUTTON 0 4`).join('\n')
  const [pressed, held, paused, restarted] = snapshots(`0 BUTTON 2 1
100 BUTTON 0 1
100 SHOW
200 BUTTON 2 4
400 BUTTON 2 1
400 SHOW
410 BUTTON 2 5
500 BUTTON 2 1
500 SHOW
${hold}
11000 SHOW`, '--ride')
  expect(pressed).toMatchObject({ phase: 'recording', laps: 0 })
  expect(held.phase).toBe('recording')
  expect(paused.phase).toBe('paused')
  expect(restarted.phase).toBe('home')
})

test('GPS geometry, missing Doppler and loss preserve wheel priority', () => {
  const [fix, bad, lost, unknown, wheel] = snapshots(`0 GPS_FIX -123456789 987654321 1000 1 8000
0 SHOW
10 GPS_FIX -123456789 987654321 1000 0
10 SHOW
20 GPS_LOST
20 SHOW
30 GPS_FIX 0 0 2000 1
30 SHOW
40 WHEEL 9000
50 GPS_LOST
50 SHOW`)
  expect(fix).toMatchObject({ motion: 'gps', speed_mm_s: 8000, utc_ms: null })
  expect(bad.motion).toBe('gps_unknown')
  expect(lost.motion).toBe('lost')
  expect(unknown).toMatchObject({ motion: 'gps_unknown', speed_mm_s: null })
  expect(wheel).toMatchObject({ motion: 'wheel', speed_mm_s: 9000 })
})

test('received ANT data uses profile decoding and expires without UART peers', () => {
  const [live, expired] = snapshots(`0 ANT_PAGE 120 0000000000000096
0 ANT_PAGE 11 1000005A0000F000
0 ANT_PAGE 120 52000000000000ff
0 SHOW
3010 SHOW`, '--ride')
  expect(live).toMatchObject({ heart_bpm: 150, power_w: 240, cadence_rpm: 90 })
  expect(expired).toMatchObject({ heart_bpm: null, power_w: null, cadence_rpm: null })
})

test('a disconnect clears only its channel and breaks a wheel count interval', () => {
  const [disconnected, waiting, live] = snapshots(`0 ANT_PAGE 120 0000000000000096
0 ANT_PAGE 11 1000005A0000F000
0 ANT_PAGE 123 0000000000040100
1000 ANT_LOST 11
1000 ANT_LOST 123
1000 SHOW
1020 ANT_PAGE 123 0000000000080200
1020 SHOW
2020 ANT_PAGE 123 00000000000C0300
2020 SHOW`, '--ride')
  expect(disconnected).toMatchObject({ heart_bpm: 150, power_w: null, cadence_rpm: null })
  expect(waiting.speed_mm_s).toBeNull()
  expect(live.speed_mm_s).toBe(2136)
})

test('the sensor display on Home accepts buttons or a tap without starting a ride', () => {
  const [focus, opened, closed, tapped] = snapshots(`0 MOVE
0 SHOW
500 ACT
500 SHOW
1000 BACK
1000 SHOW
1500 DOWN 50 125
1540 UP
1540 SHOW`, '--ride')
  expect(focus).toMatchObject({ page: 'detail', phase: 'home', sensors: null, slots: 0 })
  for (const row of [opened, tapped]) {
    expect(row).toMatchObject({ phase: 'home', sensors: { page: 'Failed' }, slots: 0 })
  }
  expect(closed).toMatchObject({ phase: 'home', page: 'main', sensors: null })
})

test('level and power reports retain independent ages and optional voltage', () => {
  const [battery, charging] = snapshots(`0 POWER_STATUS 255
10 BATTERY 80 3850
10 SHOW
20 POWER_STATUS 0
30 BATTERY 81
30 SHOW`)
  expect(battery.battery).toMatchObject({ percent: 80, millivolts: 3850, power_status: 255, power_age_ms: 10 })
  expect(charging.battery).toMatchObject({ percent: 81, millivolts: null, power_status: 0, charging: true })
})

test('malformed observations fail at the input line', () => {
  for (const command of [
    'BUTTON 3 1', 'BUTTON 0 0', 'BUTTON 1 32768', 'BUTTON 1', 'BUTTON 2 1 extra',
    'GPS_FIX -900000001 0 0 1', 'GPS_FIX 0 1800000001 0 1', 'GPS_FIX 0 0 86401000 1',
    'GPS_FIX 0 0 0 2', 'GPS_FIX 0 0 0 1 -1', 'GPS_FIX 0 0 0 1 4294967296', 'GPS_LOST 0',
    'ANT_PAGE 256 0000000000000000', 'ANT_PAGE 11 00', 'ANT_PAGE 11 000000000000000g',
    'ANT_PAGE 11 000000000000000000', 'BATTERY 101 4000', 'BATTERY 1 1999', 'BATTERY 1 5001',
    'POWER_STATUS 256', 'POWER_STATUS 0xff', 'POWER_STATUS 0 1',
  ]) {
    const result = fromStdin(`0 TICK\n10 ${command}\n`)
    expect(result.exitCode, command).toBe(2)
    expect(result.stderr.toString()).toContain('line 2')
  }
})

test('trace playback keeps hundredths of a kilometre while the ride grid uses tenths', () => {
  const script = `0 GPS_FIX 0 0 0 1 8100
0 ANT_PAGE 11 1000005B00006400
0 BUTTON 2 1
0 TICK
5 ANT_PAGE 120 0000000000000097
1000 ANT_PAGE 11 1001005B00002C01
1000 TICK
1010 SHOW
2000 TICK
2000 SHOW`
  const result = Bun.spawnSync([process.env.BLOOD_SIM, '--passes'], { stdin: Buffer.from(script) })
  expect(result.exitCode).toBe(0)
  const rows = result.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
  const frames = snapshots(script.replace(/^\d+ TICK\n/gm, ''))
  expect(rows).toHaveLength(2)
  expect(frames).toHaveLength(2)
  expect(frames[0].power_w).toBe(300)
  for (const [i, row] of rows.entries()) {
    const shown = {
      time: i === 0 ? '0:00:01' : '0:00:02', speed: '29.1', power: i === 0 ? '200' : '233',
      hr: '151', cad: '91', dist: i === 0 ? '0.01' : '0.02', grade: '--%',
    }
    const labels = frames[i].labels.map(label => label.text)
    expect(labels).toEqual(expect.arrayContaining(['PWR 3S W', ...Object.values({ ...shown, dist: '0.0' })]))
    expect(row.shown).toEqual(shown)
  }
})
