import { expect } from 'bun:test'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { crc32 } from 'node:zlib'
import { fromStdin, replay, snapshots, test } from './simulator.js'

const flags = ['--ride', '--card', '@demo']
const training = ['--ride', '--card', '@training']
const states = rows => rows.map(row => row.phone)
const compare = n => ({ Compare: { 0: n } })
const text = row => row.labels.map(label => label.text)
const route = '<trk><name>Test hill</name><trkpt lat="0" lon="0"/><trkpt lat="0.001" lon="0"/></trk>'
const longerRoute = '<trk><name>Long hill</name><trkpt lat="0" lon="0"/><trkpt lat="0.002" lon="0"/></trk>'

const frameHex = value => {
  const body = Buffer.from(value)
  return Buffer.concat([Buffer.from([body.length, 0]), body]).toString('hex')
}

const open = `0 DOWN 120 4
30 DOWN 120 70
45 UP
100 DOWN 85 206
125 UP
`

const serving = open + `200 AIR PHONE 000042
1250 ACT
1300 AIR PHONE OPEN
`

test('only an explicit match for the displayed number opens the phone session', async () => {
  const rows = await replay('phone', ...flags)
  expect(states(rows)).toEqual([
    null, 'Waiting', compare(42), compare(42), compare(12345), compare(12345),
    'Approved', 'Serving', 'Closed', null, 'Known', null,
  ])
  expect(text(rows[0])).toContain('Sync with phone')
  expect(text(rows[2])).toContain('000042')
  expect(text(rows[4])).toContain('012345')
  expect(text(rows[6])).not.toContain('012345')
  expect(rows.slice(0, -1).every(row => row.phase === 'home' && row.rides === 2)).toBe(true)
  expect(rows.at(-1)).toMatchObject({ phase: 'recording', medium: 'emmc', fault: null })

  const trace = await readFile('scenarios/phone.trace', 'utf8')
  const once = trace.split('2450 AIR')[0].replace(/^\d+ SHOW\n/gm, '') + '2420 SHOW\n'
  expect(snapshots(once, ...flags)).toEqual([rows[6]])
})

test('an expired or interrupted offer never turns ACT into a ride start', () => {
  const rows = snapshots(open + `200 AIR PHONE 123456
1100 ACT
1200 SHOW
60125 ACT
60140 SHOW
60300 BACK
60400 SHOW
`, ...flags)
  expect(states(rows)).toEqual([compare(123456), 'Expired', null])
  expect(rows.every(row => row.phase === 'home' && row.rides === 2)).toBe(true)
  const lost = snapshots(open + `200 AIR PHONE 000042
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
  const rows = snapshots(open + `200 AIR PHONE 000000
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
  expect(snapshots(open + '180 SHOW\n', '--ride', '--card', '@empty')[0].phone).toBe('Empty')
  expect(snapshots('0 WIFI JOIN WPA3 6775657374 73796e746865746963\n' + open + '180 SHOW\n', ...flags)[0].phone).toBe('Busy')
  const bench = snapshots(open + '180 SHOW\n')[0]
  expect(bench.phone).toBeNull()
  expect(bench.sheet).toBe(false)
})

test('paired phone session deletes workout and uploads split course with immediate refresh and reboot persistence', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-paired-'))
  try {
    const saved = join(dir, 'saved.img')
    const delWorkout = frameHex('DELETE /api/workouts HTTP/1.1\r\nHost: vana\r\nContent-Length: 0\r\n\r\n')
    const split = 40
    const coursePart1 = frameHex(
      `PUT /api/course HTTP/1.1\r\nHost: vana\r\nContent-Length: ${route.length}\r\n\r\n${route.slice(0, split)}`,
    )
    const coursePart2 = frameHex(route.slice(split))
    const rows = snapshots(serving + `1350 SHOW
1400 AIR PHONE RX ${delWorkout}
1450 SHOW
1500 AIR PHONE RX ${coursePart1}
1550 SHOW
1600 AIR PHONE RX ${coursePart2}
1650 SHOW
1700 AIR PHONE DROP
1750 SHOW
`, ...training, '--save-card', saved)

    expect(states(rows)).toEqual(['Serving', 'Serving', 'Serving', 'Serving', 'Closed'])
    expect(rows[0]).toMatchObject({ workout_name: 'TEST SET', workout_steps: 3, course_total_m: 0 })
    expect(rows[1]).toMatchObject({ workout_name: '', workout_steps: 0, course_total_m: 0 })
    expect(rows[2]).toMatchObject({ workout_name: '', workout_steps: 0, course_total_m: 0 })
    expect(rows[3].course_total_m).toBeGreaterThan(0)
    expect(rows[3]).toMatchObject({ workout_name: '', workout_steps: 0 })
    expect(rows[4]).toMatchObject({ workout_name: '', workout_steps: 0, course_total_m: rows[3].course_total_m })

    const [boot] = snapshots('0 SHOW\n', '--ride', '--card', saved)
    expect(boot.startup.files).toEqual({ course: null, workout: 'Missing' })
    expect(boot).toMatchObject({
      workout_name: '',
      workout_steps: 0,
      course_total_m: rows[3].course_total_m,
      rides: 2,
    })
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('interrupted paired upload preserves the previous course and workout before and after reboot', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-paired-cut-'))
  try {
    const saved = join(dir, 'saved.img')
    const firstCourse = frameHex(
      `PUT /api/course HTTP/1.1\r\nHost: vana\r\nContent-Length: ${route.length}\r\n\r\n${route}`,
    )
    const partialSecond = frameHex(
      `PUT /api/course HTTP/1.1\r\nHost: vana\r\nContent-Length: ${longerRoute.length}\r\n\r\n${longerRoute.slice(0, 40)}`,
    )
    const rows = snapshots(serving + `1400 AIR PHONE RX ${firstCourse}
1450 SHOW
1500 AIR PHONE RX ${partialSecond}
1550 AIR PHONE DROP
1600 SHOW
`, ...training, '--save-card', saved)

    expect(states(rows)).toEqual(['Serving', 'Closed'])
    expect(rows[0].course_total_m).toBeGreaterThan(0)
    expect(rows[0]).toMatchObject({ workout_name: 'TEST SET', workout_steps: 3 })
    expect(rows[1]).toMatchObject({
      workout_name: 'TEST SET',
      workout_steps: 3,
      course_total_m: rows[0].course_total_m,
    })

    const [boot] = snapshots('0 SHOW\n', '--ride', '--card', saved)
    expect(boot.startup.files).toEqual({ course: null, workout: null })
    expect(boot).toMatchObject({
      workout_name: 'TEST SET',
      workout_steps: 3,
      course_total_m: rows[0].course_total_m,
      rides: 2,
    })
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('paired RX rejects early unauthenticated states, malformed hex and USB bypasses', () => {
  const delWorkout = frameHex('DELETE /api/workouts HTTP/1.1\r\nHost: vana\r\nContent-Length: 0\r\n\r\n')
  const earlyCases = [
    `0 AIR PHONE RX ${delWorkout}\n`,
    open + `180 AIR PHONE RX ${delWorkout}\n`,
    open + `200 AIR PHONE 000042\n250 AIR PHONE RX ${delWorkout}\n`,
    open + `200 AIR PHONE 000042\n1250 ACT\n1280 AIR PHONE RX ${delWorkout}\n`,
    serving + '1400 AIR PHONE RX 0\n',
    serving + '1400 AIR PHONE RX zz\n',
    serving + `1400 AIR PHONE RX ${'aa'.repeat(257)}\n`,
  ]
  for (const trace of earlyCases) {
    const result = fromStdin(trace, ...training)
    expect(result.exitCode).not.toBe(0)
    expect(result.stderr.toString()).toContain('invalid phone event')
  }

  const usbConfirm = fromStdin(open + '200 AIR PHONE 000042\n250 PHONE CONFIRM 000042\n', ...training)
  expect(usbConfirm.exitCode).not.toBe(0)
  expect(usbConfirm.stderr.toString()).toContain('invalid event')

  const pipeBypass = Bun.spawnSync([process.env.BLOOD_SIM, ...training, '--phone'])
  expect(pipeBypass.exitCode).not.toBe(0)
  expect(pipeBypass.stderr.toString()).toContain('use the phone profile for --phone')
})

const joinNetwork = JSON.stringify({ ssid: 'Workshop', password: 'correct horse' })
const joinRequest = frameHex(
  `PUT /api/wifi HTTP/1.1\r\nHost: vana\r\nContent-Length: ${joinNetwork.length}\r\n\r\n${joinNetwork}`,
)

test('network setup keeps the phone connected and credentials out of simulator output', () => {
  const remove = frameHex('DELETE /api/wifi HTTP/1.1\r\nHost: vana\r\nContent-Length: 0\r\n\r\n')
  const rows = snapshots(serving + `1350 SHOW
1400 AIR PHONE RX ${joinRequest}
1470 SHOW
1500 AIR JOINED
1570 SHOW
1600 AIR ADDRESS
1950 SHOW
2050 AIR PHONE RX ${remove}
2500 SHOW
2600 AIR PHONE DROP
2700 SHOW
`, ...training)
  expect(states(rows)).toEqual(['Serving', 'Serving', 'Serving', 'Serving', 'Serving', 'Closed'])
  expect(rows.map(row => row.wifi.link)).toEqual(['Idle', 'Associating', 'Dhcp', 'Address', 'Idle', 'Idle'])
  expect(rows[1]).toMatchObject({ save: 'Saved', settings_source: 'Current' })
  expect(JSON.stringify(rows)).not.toMatch(/Workshop|correct horse/)
})

test('only a durable network edit starts a connection after an interrupted save and reboot', () => {
  for (const cut of ['ERASE', 'BODY', 'COMMIT', 'ACK']) {
    const [before, after] = snapshots(serving + `1370 FAIL SETTINGS ${cut}
1400 AIR PHONE RX ${joinRequest}
1470 SHOW
1900 AIR PHONE DROP
2000 BOOT
2100 SHOW
`, ...training)
    expect(before).toMatchObject({ save: 'Uncertain', phone: 'Serving', wifi: { link: 'Idle' } })
    expect(after).toMatchObject({ settings_source: 'Current', wifi: { link: cut === 'ACK' ? 'Address' : 'Idle' } })
  }
})

const reopen = `1700 AIR PHONE DROP
1800 BOOT
1900 DOWN 120 4
1930 DOWN 120 70
1945 UP
2000 DOWN 85 206
2025 UP
`

const forgetRequest = frameHex('DELETE /api/phone HTTP/1.1\r\nHost: vana\r\nContent-Length: 0\r\n\r\n')

test('only the confirmed phone can reconnect after a boot and forget itself', () => {
  const rows = snapshots(serving + '1600 SHOW\n' + reopen + `2070 SHOW
2150 AIR PHONE RESUME
2190 SHOW
2300 AIR PHONE RX ${forgetRequest + joinRequest}
2380 SHOW
3300 SHOW
3350 BOOT
3400 DOWN 120 4
3430 DOWN 120 70
3445 UP
3500 DOWN 85 206
3525 UP
3570 SHOW
`, ...training)
  expect(states(rows)).toEqual(['Serving', 'Known', 'Connected', 'Forgotten', 'Forgotten', 'Waiting'])
  expect(rows[0]).toMatchObject({ save: 'Saved', settings_source: 'Current' })
  expect(rows[3]).toMatchObject({ save: 'Saved', wifi: { link: 'Idle' } })
  expect(rows.every(row => row.phase === 'home' && row.rides === 2)).toBe(true)
  expect(JSON.stringify(rows)).not.toMatch(/Workshop|correct horse|ltk|irk/i)
})

test('forgetting a phone needs a fresh second choice and keeps the ride library', () => {
  const rows = snapshots(serving + reopen + `2050 SHOW
2100 ACT
2105 SHOW
2110 ACT
2200 SHOW
2250 BACK
2300 SHOW
2350 ACT
2390 SHOW
3500 ACT
3550 SHOW
3600 BACK
3650 SHOW
`, ...training)
  expect(states(rows)).toEqual(['Known', 'Forget', 'Forget', 'Known', 'Forget', 'Forgotten', null])
  expect(rows.every(row => row.rides === 2 && row.phase === 'home')).toBe(true)
  expect(rows[5].save).toBe('Saved')
})

test('a saved phone can be forgotten locally without a usable bond or ride library', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-forget-'))
  try {
    const saved = join(dir, 'paired.bin')
    const legacy = join(dir, 'legacy.bin')
    const cleared = join(dir, 'cleared.bin')
    const intent = join(dir, 'intent.bin')
    const broken = join(dir, 'broken.img')
    snapshots(serving, ...flags, '--save-settings', saved)
    const page = await readFile(saved)
    // Keep the settings envelope valid with an older bond security level.
    page[24 + 200] = 1
    page.writeUInt32LE(crc32(page.subarray(24, 322), crc32(page.subarray(8, 16))), 16)
    await Bun.write(legacy, page)
    const pending = Buffer.alloc(8192, 255)
    pending.set(Buffer.from('43363036020018000100000002000000cab3f563544d4f430120', 'hex'))
    await Bun.write(intent, pending)
    await Bun.write(broken, Buffer.alloc(1024))

    for (const args of [
      [...flags, '--settings', legacy],
      ['--ride', '--card', '@empty', '--settings', saved],
      ['--ride', '--card', broken, '--settings', saved],
    ]) {
      const rows = snapshots(open + `180 SHOW
200 DOWN 170 270
225 UP
240 SHOW
250 ACT
275 SHOW
300 BACK
350 SHOW
400 ACT
1500 ACT
1550 SHOW
`, ...args, '--save-settings', cleared)
      expect(states(rows)).toEqual(['Offline', 'Forget', 'Forget', 'Offline', 'Forgotten'])
      expect(text(rows[0])).toContain('Forget')
      expect(text(rows[0])).not.toContain('REBOOT NEEDED')
      expect(rows.slice(0, 4).every(row => row.save === null)).toBe(true)
      expect(rows[4].save).toBe('Saved')
      expect(snapshots(open, ...flags, '--settings', cleared)[0].phone).toBe('Waiting')
      const radio = fromStdin(open + '200 AIR PHONE DROP\n', ...args)
      expect(radio.exitCode).not.toBe(0)
      expect(radio.stderr.toString()).toContain('invalid phone event')
      const [locked] = snapshots(open + '200 ACT\n250 SHOW\n', ...args, '--intent', intent)
      expect(locked).toMatchObject({ phone: null, save: null, format: { state: 'running', scope: 32 } })
      expect(locked.phone_link).toBeUndefined()
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('a last-moment match still needs proof and a durable write after the pairing deadline', () => {
  const matched = open + '59000 AIR PHONE 000042\n60124 ACT\n60125 TICK\n60125 SHOW\n'
  const [pending, connected, rebooted] = snapshots(matched + `60150 AIR PHONE OPEN
60175 SHOW
60200 BOOT
60300 DOWN 120 4
60330 DOWN 120 70
60345 UP
60400 DOWN 85 206
60425 UP
60500 SHOW
`, ...flags)
  expect(pending).toMatchObject({ phone: 'Approved', save: null })
  expect(connected).toMatchObject({ phone: 'Serving', save: 'Saved' })
  expect(rebooted.phone).toBe('Known')
  const [, lost] = snapshots(matched + '60150 AIR PHONE DROP\n60175 SHOW\n', ...flags)
  expect(lost).toMatchObject({ phone: 'Failed', save: null, settings_source: 'Empty' })
  const [, cut] = snapshots(matched + '60140 FAIL SETTINGS COMMIT\n60150 AIR PHONE OPEN\n60175 SHOW\n', ...flags)
  expect(cut).toMatchObject({ phone: 'Failed', save: 'Uncertain' })
})

test('an uncertain first bond never grants application access in that session', () => {
  for (const [cut, source] of [
    ['ERASE', 'Empty'], ['BODY', 'Interrupted'], ['COMMIT', 'Interrupted'], ['ACK', 'Current'],
  ]) {
    const rows = snapshots(serving.replace('1300 AIR', `1290 FAIL SETTINGS ${cut}\n1300 AIR`) + `1370 SHOW
1450 BOOT
1500 SHOW
`, ...training)
    expect(rows[0]).toMatchObject({ phone: 'Failed', save: 'Uncertain' })
    expect(rows[1]).toMatchObject({ settings_source: source, phone: null })
  }
})

test('only a remembered phone returns automatically and it yields to the rider', async () => {
  const rows = await replay('reconnect', ...flags)
  expect(states(rows)).toEqual(['Serving', ...Array(10).fill(null)])
  const links = rows.map(row => row.phone_link)
  expect(links[0]).toMatchObject({ automatic: false, state: 'Serving' })
  expect(links.slice(1).map(link => link?.state ?? null)).toEqual([
    'Proving', 'Serving', null, 'Proving', 'Serving', null, 'Proving', 'Serving', 'Serving', null,
  ])
  expect(links[1].automatic).toBe(true)
  expect(rows[3]).toMatchObject({ phase: 'recording', medium: 'emmc' })
  expect(rows[4]).toMatchObject({ phase: 'done', rides: 3 })
  expect(links[4].revision).not.toBe(links[1].revision)
  expect(links[7].revision).toBe(links[4].revision)
  expect(text(rows[10])).toContain('TURNING OFF')
})

test('an automatic connection commits complete requests and forgets only its own pairing', () => {
  const rows = snapshots(serving + `1500 BOOT
1700 AIR PHONE RESUME
1780 AIR PHONE RX ${forgetRequest + joinRequest}
1900 SHOW
5000 TICK
5000 SHOW
5200 BOOT
5400 SHOW
`, ...flags)
  expect(states(rows)).toEqual([null, null, null])
  expect(rows[0].save).toBe('Saved')
  for (const row of rows.slice(1)) {
    expect(row.phone_link).toBeUndefined()
    expect(row.wifi.link).toBe('Idle')
  }
  expect(fromStdin('0 TICK\n200 AIR PHONE RESUME\n', ...flags).exitCode).toBe(2)
})

test('a connected phone cannot hide Forget by reconnecting before its page opens', () => {
  const rows = snapshots(serving + reopen.replace('1800 BOOT', '1800 BOOT\n1850 AIR PHONE RESUME') + `2090 SHOW
2150 DOWN 170 270
2200 UP
2250 SHOW
2350 ACT
2400 SHOW
3500 ACT
3570 SHOW
3700 BOOT
3800 SHOW
`, ...flags)
  expect(states(rows)).toEqual(['Connected', 'Forget', 'Forget', 'Forgotten', null])
  expect(text(rows[0])).toContain('Forget')
  expect(rows[0].phone_link).toMatchObject({ automatic: false, state: 'Serving' })
  for (const row of rows.slice(1)) expect(row.phone_link).toBeUndefined()
})

test('idle advertisements yield to radio discovery and the bounded GNSS pause', () => {
  const rows = snapshots(serving + `1500 BOOT
1600 SHOW
1700 BLE SCAN
1800 SHOW
1900 BLE CANCEL
2000 SHOW
2050 GPS UART 24474e524d432c3132303030302e30302c562c2c2c2c2c2c2c3031303132372c2c2c4e2a36350d0a
2100 GNSS PAUSE 3000
2200 SHOW
`, ...flags)
  expect(rows.map(row => row.phone_link?.state ?? null)).toEqual(['Proving', null, 'Proving', null])
  expect(rows.map(row => row.ble_sensor)).toEqual(['idle', 'scanning', 'idle', 'idle'])
})

test('Wi-Fi association suspends idle advertisements until the network has an address', () => {
  const join = serving + `1500 BOOT
1580 SHOW
1600 WIFI JOIN WPA3 6775657374 73796e746865746963
`
  const rows = snapshots(join + `1650 SHOW
1700 AIR JOINED
1750 SHOW
1800 AIR ADDRESS
2100 SHOW
2150 AIR PHONE RESUME
2200 SHOW
`, ...flags)
  expect(rows.map(row => row.wifi.link)).toEqual(['Idle', 'Associating', 'Dhcp', 'Address', 'Address'])
  expect(rows.map(row => row.phone_link?.state ?? null)).toEqual(['Proving', null, null, 'Proving', 'Serving'])
  expect(fromStdin(join + '1650 AIR PHONE RESUME\n', ...flags).exitCode).toBe(2)
})

test('a resumed phone stays connected while configuring Wi-Fi', () => {
  const rows = snapshots(serving + `1500 BOOT
1600 AIR PHONE RESUME
1700 AIR PHONE RX ${joinRequest}
1800 SHOW
1850 AIR JOINED
1900 SHOW
`, ...flags)
  expect(rows.map(row => row.wifi.link)).toEqual(['Associating', 'Dhcp'])
  for (const row of rows) expect(row.phone_link).toMatchObject({ automatic: true, state: 'Serving' })
})
