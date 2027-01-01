import { expect } from 'bun:test'
import { mkdtemp, readdir, rm, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { withPhone } from './phone.js'
import { test, replay, fromStdin, snapshots } from './simulator.js'

function distanceAt(mmPerSecond, ...sampleIntervalsMs) {
  return sampleIntervalsMs.reduce((mm, ms) => mm + Math.floor(mmPerSecond * ms / 1000), 0)
}

test('pressure loss and a pause leave the climb intact until descent, a new ride clears it', async () => {
  const rows = await replay('climb', '--ride', '--card', '@demo')
  const [start, flat, hill, gap, pause, resume, descent, done, next] = rows
  expect(start).toMatchObject({ page: 'climb', climb: null, altitude_dm: null })
  expect(flat.labels.map(l => l.text)).toContain('ASCENT M')
  expect(hill).toMatchObject({ page: 'climb', gradient_tenths: 80, power_3s_w: 284, climb: { gain_dm: 317 } })
  expect(hill.labels.map(l => l.text)).toContain('HEIGHT M')
  expect(gap.gradient_tenths).toBeNull()
  expect(gap.climb.gain_dm).toBe(338)
  expect(pause).toMatchObject({ phase: 'paused', climb: gap.climb })
  expect(resume).toMatchObject({ page: 'climb', climb: gap.climb })
  expect(descent).toMatchObject({ gradient_tenths: -120, climb: null, last_climb: { gain_dm: 338 } })
  expect(done).toMatchObject({ phase: 'done', rides: 3 })
  expect(done.labels.map(l => l.text)).toEqual(expect.arrayContaining([
    'Ride saved', 'TIME IN POWER ZONES', 'NP W', '--',
  ]))
  expect(next).toMatchObject({ phase: 'recording', page: 'main', ascent_dm: 0, climb: null, last_climb: null })
})

test('a blank first save and an output path leave the rider defaults alone', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-defaults-'))
  try {
    const trace = '0 SHOW\n1 SETTINGS SAVE\n2 BOOT\n3 SHOW\n'
    const plain = fromStdin(trace)
    const saved = fromStdin(trace, '--save-settings', join(dir, 'config.bin'))
    expect(plain.exitCode).toBe(0)
    expect(saved.exitCode).toBe(0)
    expect(saved.stdout.toString()).toBe(plain.stdout.toString())
    const [before, after] = plain.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
    expect(before.options.auto_pause).toBe(true)
    expect(after.options).toEqual(before.options)
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('a stale Rust wipe intent blocks recovery, card recording and settings until both copies retire', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-intent-'))
  try {
    const intent = join(dir, 'intent.bin')
    const card = join(dir, 'open.bin')
    const after = join(dir, 'after.bin')
    const settings = join(dir, 'config.bin')
    const held = Buffer.alloc(8192, 255)
    held.set(Buffer.from('43363036020018000100000002000000cab3f563544d4f430120', 'hex'))
    held.set(Buffer.from('433630360200180002000000020000000128acb3544d4f430100', 'hex'), 4096)
    await Bun.write(intent, held)
    expect(fromStdin('0 ACT\n4000 TICK\n', '--ride', '--card', '@demo', '--save-card', card).exitCode).toBe(0)
    const source = ['--intent', intent, '--card', card]
    const result = fromStdin('0 OPTION BRIGHTNESS 60\n1 SETTINGS SAVE\n2 SHOW\n3 ACT\n4003 TICK\n4004 BOOT\n4005 SHOW\n',
      ...source, '--ride', '--internal', '@blank', '--save-card', after, '--save-settings', settings)
    expect(result.exitCode).toBe(0)
    const [boot, next] = result.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
    expect(boot).toMatchObject({ intent: { Pending: { 0: 32 } }, save: 'Refused', medium: 'ram' })
    expect(next).toMatchObject({ intent: boot.intent, medium: 'ram', startup: { recovered: null }, phase: 'home' })
    expect(next.internal).toMatchObject({ issue: 'ReadOnly', used: 0, rides: 0 })
    expect((await Bun.file(settings).bytes()).every(b => b === 255)).toBe(true)
    expect(Buffer.compare(await Bun.file(card).bytes(), await Bun.file(after).bytes())).toBe(0)
    for (const command of ['CARD RECORD', 'CARD RECOVER']) {
      expect(fromStdin(`0 ${command}\n`, ...source).exitCode).not.toBe(0)
    }
    held.set(Buffer.from('433630360200180003000000020000003f436e5c544d4f430100', 'hex'))
    await Bun.write(intent, held)
    const clear = fromStdin('0 SHOW\n', ...source, '--ride')
    expect(clear.exitCode).toBe(0)
    expect(JSON.parse(clear.stdout.toString())).toMatchObject({ intent: 'Clear', medium: 'emmc', startup: { recovered: 3 } })
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('settings preserve the old record on a cut commit and the new record on a lost acknowledgement', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-settings-'))
  try {
    const saved = join(dir, 'config.bin')
    const rows = await replay('settings', '--save-settings', saved)
    expect(rows.map(r => [r.save, r.options.brightness, r.options.edited])).toEqual([
      [null, 77, true], ['Saved', 77, false], [null, 77, false],
      ['Uncertain', 61, true], [null, 77, false], ['Uncertain', 64, true], [null, 64, false],
    ])
    const file = await stat(saved)
    expect(file.size).toBe(8192)
    expect(file.mode & 0o077).toBe(0)
    const fresh = fromStdin('0 SHOW\n', '--settings', saved)
    expect(fresh.exitCode).toBe(0)
    expect(JSON.parse(fresh.stdout.toString()).options).toEqual(rows.at(-1).options)
    const blocked = fromStdin('0 ACT\n1 BRIGHTNESS 42\n2 SETTINGS SAVE\n3 SHOW\n', '--settings', saved)
    expect(JSON.parse(blocked.stdout.toString()).save).toBe('Refused')
    expect(fromStdin('0 FAIL SETTINGS BODY\n1 BOOT\n').exitCode).toBe(2)
    expect(fromStdin('', '--settings', 'scenarios/settings.trace').exitCode).toBe(2)
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('paired radar distinguishes an empty road from lost and faulty reports', async () => {
  const rows = await replay('radar', '--ride')
  expect(rows[0].radar.status).toBe('Unavailable')
  expect(rows.slice(1, 5).map(r => [r.radar.targets[0].range_mm, r.sound.pattern])).toEqual([
    [100000, 22], [50000, 21], [25000, 0], [12500, 10],
  ])
  expect(rows[3].radar.targets[0]).toMatchObject({ threat: 'FastApproach', closing_speed_cm_s: 912 })
  expect(rows.filter(r => r.alert).map(r => [r.at_ms, r.alert])).toEqual([[16000, 'RadarClear']])
  expect(rows.filter(r => r.labels.some(l => l.text === 'ALL CLEAR')).map(r => r.at_ms)).toEqual([16000])
  expect(rows.slice(-3).map(r => r.radar.status)).toEqual(['Error', 'Ready', 'Unavailable'])
})

test('muting chimes keeps proximity warnings and silences the all-clear', async () => {
  const trace = await Bun.file('scenarios/radar.trace').text()
  const rows = snapshots('0 OPTION SOUNDS OFF\n' + trace, '--ride')
  expect(rows.slice(1, 5).map(r => r.sound.pattern)).toEqual([22, 21, 0, 10])
  const i = rows.findIndex(r => r.alert === 'RadarClear')
  expect(i).toBeGreaterThan(0)
  expect(rows[i].sound.submitted_ms).toBe(rows[i - 1].sound.submitted_ms)
})

test('rider alerts use saved bands, fresh samples, hold time and priority', async () => {
  const rows = await replay('alerts')
  expect(rows[0].options.alerts).toMatchObject({ heart_high_bpm: 155, power_high_w: 300, fuel_every_min: 20 })
  expect(rows.map(r => [r.at_ms, r.alert, r.sound.state, r.sound.pattern])).toEqual([
    [10000, null, 'Elapsed', 10],
    [10020, { HeartHigh: { 0: 167 } }, 'Submitted', 10],
    [13020, { PowerHigh: { 0: 315 } }, 'Submitted', 10],
    [15100, null, 'Elapsed', 10],
    [19010, 'Remind', 'Submitted', 0],
    [20100, null, 'Submitted', 10],
  ])
  for (const [i, text] of [[1, 'HR HIGH 167'], [2, 'POWER HIGH 315W'], [4, 'Still paused']]) {
    expect(rows[i].labels.filter(label => label.text === text)).toHaveLength(1)
  }
  for (const input of ['HR_LOW 251', 'CADENCE_LOW 201', 'FUEL 25', 'POWER_HIGH 2001', 'HR_LOW 160\n1 OPTION HR_HIGH 155']) {
    expect(fromStdin(`0 OPTION ${input}\n`).exitCode).toBe(2)
  }
})

test('network time discards an old reply, handles era 1 and cancels on Wi-Fi loss', async () => {
  const rows = await replay('time')
  expect(rows.slice(0, 3).map(row => row.utc_ms)).toEqual([null, null, null])
  expect(rows[2].network_time.phase).toBe('Waiting')
  expect(rows[3]).toMatchObject({
    utc_ms: 2208988800145, time_source: 'Sntp',
    network_time: { phase: 'Idle', result: 'Synced', stratum: 2, rtt_ms: 70 },
  })
  expect(rows[4].network_time.result).toBe('Cancelled')
  expect(rows[5].network_time.result).toEqual({ Failed: { 0: 'RateLimited' } })
  expect(rows.at(-1)).toMatchObject({ utc_ms: 2208988801865, wifi: { link: 'Idle' } })
})

test('a clock request respects server refusals across reconnects and manual changes cancel it', () => {
  const ready = '0 WIFI JOIN WPA3 6775657374 73796e746865746963\n30 AIR JOINED\n60 AIR ADDRESS\n'
  const start = ready + '400 TIME SYNC\n'
  const lost = '500 AIR LOST\n1600 AIR JOINED\n1700 AIR ADDRESS\n'
  for (const refusal of ['DENY', 'RATE']) {
    const result = fromStdin(start + `440 AIR TIME ${refusal}\n` + lost + '2200 TIME SYNC\n')
    expect(result.exitCode).toBe(2)
    expect(result.stderr.toString()).toContain('BUSY')
  }
  const manual = fromStdin(start + '450 TIME SET 1798761600\n550 SHOW\n')
  expect(manual.exitCode).toBe(0)
  expect(JSON.parse(manual.stdout.toString())).toMatchObject({
    network_time: { phase: 'Idle', result: 'Cancelled' }, utc_ms: 1798761600100, time_source: 'Set',
  })
})

test('wireless replay exercises the production clients and never prints credentials', async () => {
  const wifi = await replay('wifi')
  expect(wifi.map(r => r.wifi.link)).toEqual([
    'Idle', 'Associating', 'Dhcp', 'Address', 'Retrying', 'Associating', 'Address', 'Idle', 'Idle',
  ])
  expect(wifi[6].wifi.attempts).toBe(2)
  expect(wifi.at(-1).wifi.requested).toBe(false)
  expect(JSON.stringify(wifi)).not.toMatch(/guest|synthetic|73796e746865746963/)
  const invalid = fromStdin('0 WIFI JOIN WPA2 00 73796e746865746963\n')
  expect(invalid.exitCode).toBe(2)
  expect(invalid.stderr.toString()).not.toContain('73796e746865746963')
  const ble = await replay('sensor')
  expect(ble.map(r => [r.ble_sensor, r.heart_bpm, r.cadence_rpm])).toEqual([
    ['connected', 137, null], ['retry', null, null], ['connected', 141, null],
    ['idle', null, null], ['connected', null, 60], ['retry', null, null],
  ])
})

test('a live ANT+ meter keeps recording through independent Wi-Fi and Bluetooth drops', async () => {
  const rows = await replay('coexistence')
  expect(rows.map(r => [r.wifi.link, r.ble_sensor, r.heart_bpm])).toEqual([
    ['Address', 'connected', 137], ['Retrying', 'connected', 137], ['Address', 'retry', null],
    ['Address', 'connected', 141], ['Idle', 'connected', 141], ['Address', 'connected', 141],
    ['Address', 'connected', 141],
  ])
  expect(rows.every(r => r.power_w === 240)).toBe(true)
  expect(rows.at(-1)).toMatchObject({ phase: 'done', active_ms: 4400, slots: 5 })
  expect(fromStdin('0 WIFI JOIN WPA3 6775657374 73796e746865746963\n20 BLE SENSOR CONNECT HR Pulse\n')
    .stderr.toString()).toContain('radio busy')
  expect(fromStdin('0 BLE SENSOR CONNECT HR Pulse\n100 WIFI SCAN\n').stderr.toString()).toContain('radio busy')
})

test('standby consumes wake input and sound uses the companion clock', async () => {
  const standby = await replay('standby')
  expect(standby.filter(r => r.standby === 'Black').map(r => [r.at_ms, r.backlight])).toEqual([
    [21100, 0], [21120, 0],
  ])
  expect(standby.slice(-5).map(r => [r.standby, r.phase])).toEqual([
    ['Awake', 'home'], ['Awake', 'home'], ['Awake', 'home'], ['Awake', 'home'], ['Awake', 'recording'],
  ])
  const sounds = await replay('sounds')
  expect(sounds.map(r => r.sound.pattern)).toEqual([0, 10, 0, 10, 0, 0, 10, 0, 21, 0, 10])
  expect(sounds[5].options.sounds).toBe(false)
  expect(sounds[5].sound.submitted_ms).toBe(sounds[4].sound.submitted_ms)
})

test('SHOW leaves distance, recorded samples and FIT unchanged', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-show-'))
  try {
    const raw = join(dir, 'ride.bin')
    const fit = join(dir, 'ride.fit')
    const ride = async (events, samples = []) => {
      const trace = `0 UTC 1700000000000\n0 ACT\n0 WHEEL 8540\n${events}2500 ACT\n2600 MOVE\n2700 ACT\n`
      const result = fromStdin(trace, '--save', raw, '--fit', fit)
      expect(result.exitCode).toBe(0)
      const rows = result.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
      const final = rows.pop()
      expect(final.distance_mm).toBe(distanceAt(8540, 10, 990, 1000, 500))
      expect(final.odometer_mm).toBe(distanceAt(8540, 1000, 1000))
      expect(rows.map(row => [row.at_ms, row.heart_bpm])).toEqual(samples)
      return { final, raw: await Bun.file(raw).bytes(), fit: await Bun.file(fit).bytes() }
    }
    expect(await ride('505 SHOW\n', [[500, null]])).toEqual(await ride(''))
    const observed = await ride('1000 SHOW\n1000 HR 147\n1000 SHOW\n', [[990, null], [1000, 147]])
    expect(observed).toEqual(await ride('1000 HR 147\n'))
    const baseline = await ride('')
    baseline.final.options = { ...baseline.final.options, edited: true, zone: 'UTC-12' }
    expect(await ride('200 ZONE UTC+14\n2100 ZONE UTC-12\n')).toEqual(baseline)
  } finally {
    await rm(dir, { recursive: true })
  }
})

test('a freshly formatted card recovers the first ride exactly once', () => {
  const [first, again] = snapshots('0 ACT\n4000 TICK\n4010 BOOT\n4020 SHOW\n4050 BOOT\n4060 SHOW\n',
    '--ride', '--card', '@empty')
  expect(first).toMatchObject({ medium: 'emmc', rides: 1, startup: { recovered: 1, fallback: null } })
  expect(again).toMatchObject({ medium: 'emmc', rides: 1, startup: { recovered: null, fallback: null } })
})

test('SHOW respects downtime, unused faults, trace order and the final grid tick', () => {
  const cut = fromStdin('0 ACT\n4000 SHOW\n4200 BOOT\n4205 SHOW\n4215 SHOW\n')
  expect(cut.exitCode).toBe(0)
  const rows = cut.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
  expect(rows.map(row => row.at_ms)).toEqual([0, 4200, 4210])
  expect(rows.at(-1)).toMatchObject({ active_ms: 0, slots: 1 })
  const armed = '0 ACT\n2995 FAIL BODY\n3000 SHOW\n'
  expect(fromStdin(armed).stderr.toString()).toContain('unused write fault at end')
  expect(fromStdin(armed + '4200 BOOT\n').stderr.toString()).toContain('unused write fault before BOOT')
  expect(fromStdin('505 SHOW\n504 ACT\n').stderr.toString()).toContain('line 2: time must advance')
})

test('RX accepts split packets across SHOW and recovers after loss and bad checksums', async () => {
  const [lost, partial, ride, done] = await replay('companion')
  expect(lost.heart_bpm).toBeNull()
  expect(partial.heart_bpm).toBeNull()
  expect(ride).toMatchObject({ heart_bpm: 147, power_w: 266, cadence_rpm: 92, speed_mm_s: 4272 })
  expect(done).toMatchObject({ phase: 'done', distance_mm: distanceAt(4272, 10, 990), rides: 1 })
  for (const hex of ['a50', 'xz']) {
    const bad = fromStdin(`0 ACT\n1 RX ${hex}\n`)
    expect(bad.exitCode).toBe(2)
    expect(bad.stderr.toString()).toContain('line 2')
  }
})

test('independent processes replay the same frames, labels and ride state', async () => {
  const [a, b, recovery, course, workout, touch, ble] = await Promise.all(
    ['ride', 'ride', 'recovery', 'course', 'workout', 'touch', 'ble'].map(trace => replay(trace)),
  )
  expect(a).toEqual(b)
  expect(a.map(row => row.phase)).toEqual(['home', 'recording', 'paused', 'confirm', 'done'])
  expect(a[1].labels.map(label => label.text)).toContain('30.7')
  expect(recovery.at(-1)).toMatchObject({ phase: 'done', rides: 1, gaps: 1 })
  expect(course.at(-1)).toMatchObject({ page: 'course', course_m: 100 })
  expect(workout.at(-1)).toMatchObject({ page: 'workout', workout_step: 1 })
  expect(touch.map(row => [row.phase, row.backlight])).toEqual([
    ['home', 10], ['home', 10], ['home', 100], ['recording', 100],
  ])
  expect(ble.at(-1)).toMatchObject({ phase: 'done', distance_mm: distanceAt(4272, 10, 990), rides: 1 })
})

test('Home shows local time across midnight and zone changes without resetting the clock', async () => {
  const rows = await replay('clock')
  const readings = rows.map(({ labels }) => labels.map(label => label.text)
    .filter(text => /^\d\d:\d\d$|^[A-Z][a-z]{2} \d{1,2} [A-Z][a-z]{2}$/.test(text)))
  expect(readings).toEqual([
    [], ['23:59', 'Thu 31 Dec'], ['00:00', 'Fri 1 Jan'],
    ['17:00', 'Fri 1 Jan'], ['15:00', 'Thu 31 Dec'], ['00:00', 'Fri 1 Jan'],
  ])
})

test('data pages warn after a sustained departure and clear stale or rejoined guidance', async () => {
  const rows = await replay('guidance')
  const signs = rows.map(({ at_ms, page, labels }) => {
    const text = labels.map(label => label.text)
    expect(text).toContain('RAM ONLY')
    return [at_ms, page, ...text.filter(value => ['TURN RIGHT', 'OFF COURSE', 'NO FIX'].includes(value))]
  })
  expect(signs).toEqual([
    [500, 'main', 'TURN RIGHT'],
    [5990, 'main', 'TURN RIGHT'],
    [6000, 'main', 'OFF COURSE'],
    [6300, 'detail', 'OFF COURSE'],
    [8100, 'detail', 'NO FIX'],
    [8200, 'detail', 'OFF COURSE'],
    [8300, 'detail', 'TURN RIGHT'],
    [8400, 'detail', 'NO FIX'],
  ])
})

test('one frame per JSON row, even when two snapshots have the same clock', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-frames-'))
  try {
    const trace = '0 SHOW\n0 ACT\n0 SHOW\n20 SHOW\n'
    const frames = join(dir, 'frames')
    const final = join(dir, 'last.png')
    const plain = fromStdin(trace)
    const saved = fromStdin(trace, '--frames', frames, '--png', final)
    expect(saved.exitCode).toBe(0)
    expect(saved.stdout).toEqual(plain.stdout)
    expect(await readdir(frames).then(files => files.sort())).toEqual(['1.png', '2.png', '3.png'])
    const first = await Bun.file(join(frames, '1.png')).bytes()
    expect(first).not.toEqual(await Bun.file(join(frames, '2.png')).bytes())
    expect(await Bun.file(join(frames, '3.png')).bytes()).toEqual(await Bun.file(final).bytes())
    expect(fromStdin('0 ACT\n', '--frames', frames).exitCode).not.toBe(0)
    expect(await Bun.file(join(frames, '1.png')).bytes()).toEqual(first)
  } finally {
    await rm(dir, { recursive: true })
  }
})

test('a torn commit consumes space without changing the FIT or its activity id', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-torn-'))
  try {
    const raw = join(dir, 'torn.bin')
    const fit = join(dir, 'torn.fit')
    const compact = join(dir, 'compact.fit')
    await withPhone([process.env.BLOOD_SIM, 'scenarios/recovery.trace', '--save', raw, '--fit', fit], async request => {
      const list = await (await request('/api/activities')).json()
      expect(list.activities[0]).toMatchObject({ id: 'i0-1', unsaved: true })
      const downloaded = await request('/api/activities/i0-1.fit')
      expect(await downloaded.bytes()).toEqual(await Bun.file(fit).bytes())
    })
    const bytes = await Bun.file(raw).bytes()
    expect(bytes.length).toBe(8 * 256)
    await Bun.write(raw, new Blob([bytes.slice(0, 512), bytes.slice(768)]))
    const child = Bun.spawn([process.env.BLOOD_SIM, '-', '--load', raw, '--fit', compact], {
      stdin: 'ignore', stdout: 'ignore', stderr: 'inherit',
    })
    expect(await child.exited).toBe(0)
    expect(await Bun.file(fit).bytes()).toEqual(await Bun.file(compact).bytes())
  } finally {
    await rm(dir, { recursive: true })
  }
})

test('a torn start leaves the previous ride available by FIT and phone', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-torn-start-'))
  try {
    const raw = join(dir, 'rides.bin')
    const expected = join(dir, 'original.fit')
    const latest = join(dir, 'latest.fit')
    const ride = await Bun.file('scenarios/ride.trace').text()
    expect(fromStdin(ride, '--fit', expected).exitCode).toBe(0)
    const bytes = await Bun.file(expected).bytes()
    let trace = ride + '\n8100 MOVE\n'
    for (const [i, fault] of ['BODY', 'COMMIT'].entries()) {
      const start = 8200 + i * 500
      trace += `${start} FAIL ${fault}\n${start + 100} ACT\n${start + 200} BOOT\n`
      const child = fromStdin(trace, '--save', raw, '--fit', latest)
      expect(child.exitCode).toBe(0)
      expect(JSON.parse(child.stdout.toString().trim().split('\n').at(-1))).toMatchObject({
        phase: 'home', rides: 1, gaps: i + 1,
      })
      expect(await Bun.file(latest).bytes()).toEqual(bytes)
      await withPhone([process.env.BLOOD_SIM, '/dev/null', '--load', raw], async request => {
        const list = await (await request('/api/activities')).json()
        expect(list.activities[0].id).toBe('i0-1')
        expect(await (await request('/api/activities/i0-1.fit')).bytes()).toEqual(bytes)
      })
    }
  } finally {
    await rm(dir, { recursive: true })
  }
})

test('sheet saves settle only between rides and exclude USB edits', async () => {
  const rows = await replay('controls', '--ride', '--card', '@demo')
  expect(rows.slice(0, 4).map(r => [r.sheet, r.options.brightness, r.options.light])).toEqual([
    [true, 100, false], [true, 50, false], [true, 50, false], [true, 60, true],
  ])
  expect(rows[4].save).toBeNull()
  expect(rows[5]).toMatchObject({ save: 'Saved', options: { sounds: false, edited: true } })
  expect(rows[6].options).toMatchObject({ sounds: true, edited: false, light: true, brightness: 60 })
  expect(rows[7]).toMatchObject({ sheet: true, phase: 'recording', options: { brightness: 50 } })
  expect(rows[8]).toMatchObject({ sheet: false, phase: 'recording', save: null })
  expect(rows[9]).toMatchObject({ phase: 'done', save: 'Saved', options: { edited: false } })
  expect(rows[10]).toMatchObject({ phase: 'home', rides: 3, options: { brightness: 50 } })
  const bench = await replay('controls')
  expect(bench.every(r => r.save === null)).toBe(true)
})

test('a stream of events cannot starve the settings write or retry an uncertain commit', () => {
  const trace = ['0 DOWN 120 4', '50 DOWN 120 70', '60 UP', '100 DOWN 120 36',
    '150 UP', '160 BACK', '170 FAIL SETTINGS ACK']
  for (let t = 180; t <= 2200; t += 10) trace.push(`${t} TICK`)
  trace.push('2200 SHOW', '10000 TICK', '10000 SHOW', '10010 BOOT', '10020 SHOW')
  const result = fromStdin(trace.join('\n'), '--ride')
  expect(result.exitCode).toBe(0)
  const [cut, later, boot] = result.stdout.toString().trim().split('\n').map(s => JSON.parse(s))
  expect([cut.save, later.save]).toEqual(['Uncertain', 'Uncertain'])
  expect(boot.options).toMatchObject({ brightness: 50, edited: false })
})

test('a learned wheel takes effect after the ride and still allows manual sizing', () => {
  const trace = ['0 DIM 0', '0 BLE CONNECT', '0 ACT']
  for (let i = 0; i <= 320; i++) {
    const now = i * 1000
    const t = 120000 + Math.floor(i / 60) * 100 + i % 60
    const point = `00${(10.100 + i * 0.006).toFixed(3)},N,00000.0,E`
    const bytes = Buffer.alloc(7)
    bytes[0] = 1
    bytes.writeUInt32LE(i * 5, 1)
    bytes.writeUInt16LE(i * 1024 & 0xffff, 5)
    trace.push(`${now} BLE CSC 23 ${bytes.toString('hex')}`)
    for (const body of [`GNRMC,${t},A,${point},21.64,,010127`, `GNGGA,${t},${point},1,08,1.3`]) {
      const checksum = Buffer.from(body).reduce((a, b) => a ^ b, 0)
      trace.push(`${now} NMEA $${body}*${checksum.toString(16).padStart(2, '0')}`)
    }
  }
  trace.push('320010 SHOW', '320060 ACT', '320100 MOVE', '320200 ACT', '320400 SHOW',
    '322400 TICK', '322401 SHOW', '323000 BOOT', '323030 SHOW',
    '323100 OPTION WHEEL 2110', '323200 SETTINGS SAVE', '323300 BOOT', '323400 SHOW')
  const result = fromStdin(trace.join('\n'), '--ride')
  expect(result.exitCode).toBe(0)
  const [riding, done, saved, rebooted, manual] = result.stdout.toString().trim().split('\n').map(s => JSON.parse(s))
  expect(riding.options).toMatchObject({ wheel_mm: 2136, calibration: { windows: 3, pending_mm: 2226 } })
  expect(done.options).toMatchObject({ wheel_mm: 2226, calibration: { pending_mm: null } })
  expect(saved.save).toBe('Saved')
  expect(rebooted.options).toMatchObject({ wheel_mm: 2226, wheel_manual: false, edited: false })
  expect(manual.options).toMatchObject({ wheel_mm: 2110, wheel_manual: true })
})

test('pairing uses the tapped transmission, reconnects at boot and forgets only on confirmation', async () => {
  const rows = await replay('pairing', '--ride')
  expect(rows.map(r => r.sensors?.page ?? null)).toEqual([
    'Searching', 'Searching', 'Searching', 'Ready', 'Saved', 'Saved', 'Saved', 'Saved',
    'Detail', 'Forget', 'Detail', 'Saved', 'Saved', 'Failed', null,
  ])
  expect(rows[2].sensors.rows.map(peer => [peer.kind, peer.number, peer.transmission]))
    .toEqual([['Power', 7, 1], ['Power', 7, 2]])
  expect(rows.filter(r => r.sensors?.rows[0]?.connected).map(r => r.power_w))
    .toEqual([240, 240, 199, 199, 199, 199])
  expect(rows[6].save).toBe('Saved')
  expect(rows[11]).toMatchObject({ power_w: null, options: { edited: true } })
  expect(rows[12].save).toBe('Saved')
  expect(rows[13].sensors.count).toBe(0)
  expect(rows.every(r => r.phase === 'home')).toBe(true)
})

test('a missing workout directory cannot undo a saved ride or trigger a second finish', () => {
  const [done, home] = snapshots(`0 WORKOUT VO2
0 ACT
1010 ACT
1100 MOVE
1200 ACT
1300 SHOW
1400 BOOT
1500 SHOW
`, '--ride', '--card', '@demo')
  expect(done).toMatchObject({
    phase: 'done', fault: null, rides: 3, workout_save: { Failed: { 0: { Files: { 0: 'NoVolume' } } } },
  })
  expect(done.labels.map(l => l.text)).toContain('Workout summary not saved')
  expect(home).toMatchObject({
    phase: 'home', rides: 3, slots: done.slots, startup: { recovered: null }, workout_save: null,
  })
})

test('Add sensor waits out an absent saved meter and owns the next scan', async () => {
  const setup = (await Bun.file('scenarios/pairing.trace').text()).split('14700 RX')[0]
  const rows = snapshots(setup + `14750 DOWN 120 4
14790 DOWN 120 70
14800 UP
14850 DOWN 120 148
14900 UP
14950 MOVE
15300 ACT
15310 SHOW
24610 SHOW
24700 RX a50c6ff10410f3030b070001c30fef8a
24730 SHOW
24800 BACK
24900 SHOW
`, '--ride').slice(-4)
  expect(rows.map(r => [r.sensors.page, r.sensors.count])).toEqual([
    ['Searching', 0], ['Searching', 0], ['Searching', 1], ['Saved', 1],
  ])
  expect(rows.at(-1).sensors.rows[0].connected).toBe(false)
})

test('only the meter can confirm a zero and the rider cannot zero during recording', async () => {
  const rows = await replay('zero')
  expect(rows.map(r => r.sensors?.zero ?? null)).toEqual([
    'Idle', 'Requested', 'Waiting', 'Waiting', { Done: { 0: -2 } }, 'Riding', null,
  ])
  expect(rows[4].labels.some(hit => hit.text === 'Zeroed, offset -2')).toBe(true)
  expect(rows[5].labels.some(hit => hit.text === 'Not during a ride')).toBe(true)
  expect(rows.at(-1)).toMatchObject({ phase: 'recording', power_w: 240 })
})

test('a saved lap interval closes once, then applies the manual debounce', async () => {
  const rows = await replay('laps')
  expect(rows.map(r => [r.distance_mm, r.laps])).toEqual([
    [950000, 0], [1000000, 1], [1050000, 1], [1150000, 2], [1250000, 2],
  ])
  for (const value of ['0', '101', '255', '1KM']) {
    expect(fromStdin(`0 OPTION AUTO_LAP ${value}\n`).exitCode).toBe(2)
  }
})

test('a saved plan opens from Home, extends by time or distance and clears on return', async () => {
  const rows = await replay('today', '--ride', '--card', '@training')
  expect(rows.every(r => r.medium === 'emmc' && r.ant_auto)).toBe(true)
  expect(rows[0].startup.files).toEqual({ course: 'Missing', workout: null })
  expect(rows[0].page).toBe('main')
  expect(rows.map(r => r.laps)).toEqual([0, 0, 0, 0, 1, 1, 0])
  for (const [i, value] of ['TEST SET', '00:10', '00:03', '01:03', '1.00', '1.50', 'Ride'].entries()) {
    expect(rows[i].labels.map(label => label.text)).toContain(value)
  }
  expect(rows.at(-1)).toMatchObject({ phase: 'home', workout_steps: 0, rides: 3 })
})

test('ride mode recovers once, starts again and loses only volatile slots on BOOT', async () => {
  const rows = await replay('ride-boot', '--ride', '--card', '@demo')
  expect(rows.every(r => r.medium === 'emmc' && r.startup.fallback === null)).toBe(true)
  expect(rows.map(r => [r.phase, r.rides, r.slots, r.startup.recovered])).toEqual([
    ['home', 2, 7, null], ['recording', 2, 9, null], ['home', 3, 10, 3],
    ['home', 3, 10, null], ['done', 4, 14, null],
  ])
  const ram = await replay('ride-boot', '--ride')
  expect(ram.every(r => r.medium === 'ram' && r.startup.fallback === 'ReadOnly')).toBe(true)
  expect(ram.map(r => r.slots)).toEqual([0, 2, 0, 0, 4])
  expect(fromStdin('0 CARD RECORD\n', '--ride', '--card', '@demo').exitCode).not.toBe(0)
  expect(fromStdin('0 CARD RECOVER\n', '--ride', '--card', '@demo').exitCode).not.toBe(0)
})

test('a saved card exports the recovered ride even with damage to an older ride', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-card-'))
  try {
    const card = join(dir, 'card.img')
    const fit = join(dir, 'first.fit')
    const copy = join(dir, 'copy.fit')
    const rows = await replay('card', '--card', '@demo', '--save-card', card, '--fit', fit)
    expect(rows.at(-1)).toMatchObject({ rides: 3, slots: 10, fault: null })
    const image = await Bun.file(card).bytes()
    image[18 * 512 + 90] ^= 1
    await Bun.write(card, image)
    const child = Bun.spawn([process.env.BLOOD_SIM, '-', '--card', card, '--fit', copy], {
      stdin: 'ignore', stdout: 'ignore', stderr: 'inherit',
    })
    expect(await child.exited).toBe(0)
    expect(await Bun.file(copy).bytes()).toEqual(await Bun.file(fit).bytes())
  } finally {
    await rm(dir, { recursive: true })
  }
})

test('one historical card ride is visible and a stale id never selects the latest', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-history-'))
  try {
    const raw = join(dir, 'rides.bin')
    const latest = join(dir, 'latest.fit')
    const chosen = join(dir, 'chosen.fit')
    await replay('card', '--card', '@demo', '--save', raw, '--fit', latest)
    const selected = fromStdin('', '--load', raw, '--activity', 'b7-3', '--fit', chosen)
    expect(selected.exitCode).toBe(0)
    expect(await Bun.file(chosen).bytes()).toEqual(await Bun.file(latest).bytes())
    const stale = join(dir, 'stale.fit')
    expect(fromStdin('', '--load', raw, '--activity', 'b7-2', '--fit', stale).exitCode).not.toBe(0)
    expect(await Bun.file(stale).exists()).toBe(false)
    for (const args of [['scenarios/card.trace', '--card', '@demo'], ['/dev/null', '--load', raw]]) {
      await withPhone([process.env.BLOOD_SIM, ...args, '--activity', 'b3-2'], async request => {
        const { activities } = await (await request('/api/activities')).json()
        expect(activities).toHaveLength(1)
        expect(activities[0]).toMatchObject({ id: 'b3-2', medium: 'bulk', samples: 2, unsaved: false })
        expect((await request('/api/activities/b7-3.fit')).status).toBe(404)
        const fit = await request('/api/activities/b3-2.fit?start=1700000000')
        expect(fit.status).toBe(200)
        expect(fit.headers.has('X-Receipt')).toBe(false)
      })
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('phone status distinguishes an empty journal, a busy recorder and a finished card ride', async () => {
  const sim = process.env.BLOOD_SIM
  await withPhone([sim, '/dev/null'], async request => {
    const list = await request('/api/activities')
    expect(await list.json()).toEqual({ indexing: false, activities: [] })
    expect((await request('/api/activities/i0-1.fit')).status).toBe(404)
    expect((await request('/api/time?unix_ms=1', 'PUT')).status).toBe(400)
  })
  await withPhone([sim, 'scenarios/course.trace'], async request => {
    const status = await (await request('/api/status')).json()
    expect(status).toMatchObject({ device: 'VANA C606', ftp: 215, battery: 88, volatile: true })
    expect(status.media[0].state).toBe('recording')
    for (const [method, path] of [['GET', '/api/activities'], ['PUT', '/api/time?unix_ms=1795500720000']]) {
      const reply = await request(path, method)
      expect(reply.status).toBe(503)
      expect(await reply.json()).toEqual({ error: 'ride' })
    }
  })
  await withPhone([sim, 'scenarios/card.trace', '--card', '@demo'], async request => {
    const status = await (await request('/api/status')).json()
    expect(status.volatile).toBe(false)
    expect(status.media[0]).toMatchObject({ medium: 'bulk', used_slots: 10 })
    const { activities: [ride] } = await (await request('/api/activities')).json()
    expect(ride).toMatchObject({ medium: 'bulk', unsaved: false, end: 'recovered' })
    const fit = await request(`/api/activities/${ride.id}.fit`)
    expect(fit.status).toBe(200)
    expect(fit.headers.has('X-Receipt')).toBe(false)
  })
})

async function phonePage(fetch, api) {
  const html = await Bun.file(new URL('../../vana/web/src/index.html', import.meta.url)).text()
  const between = (from, to) => html.slice(html.indexOf(from), html.indexOf(to))
  const reader = between('const SEMI', 'function range(')
  const crc = between('const FIT_CRC', 'function download(')
  const save = between('async function keepRide(', 'function keepButton(')
  return new Function(
    'fetch', 'api', 'token', 'download', 'setTimeout',
    crc + reader + save + '\nreturn { readFit, keepRide }',
  )(fetch, api, 'test', () => {}, callback => callback())
}

test('the phone reads recent card rides newest first from an image or raw slots', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-recent-'))
  try {
    const sim = process.env.BLOOD_SIM
    const raw = join(dir, 'rides.bin')
    const { readFit } = await phonePage()
    const card = ['scenarios/recent.trace', '--card', '@demo', '--save', raw]
    for (const args of [card, ['/dev/null', '--load', raw]]) {
      await withPhone([sim, ...args, '--activity', 'recent'], async request => {
        const { activities } = await (await request('/api/activities')).json()
        expect(activities.map(r => [r.id, r.start])).toEqual([
          ['b11-4', 1700000100], ['b7-3', 1700000000], ['b3-2', null], ['b0-1', null],
        ])
        for (const id of ['b11-3', 'b7-4', 'i7-3']) {
          expect((await request(`/api/activities/${id}.fit`)).status).toBe(404)
        }
        for (const ride of activities) {
          expect(ride).toMatchObject({ medium: 'bulk', unsaved: false })
          const fit = await request(`/api/activities/${ride.id}.fit`)
          expect(fit.headers.has('X-Receipt')).toBe(false)
          expect(fit.status).toBe(ride.start === null ? 422 : 200)
          if (fit.ok) {
            const view = readFit(await fit.arrayBuffer())
            expect(view).toMatchObject({ truncated: false, n: ride.samples, timer: ride.ride === 4 ? 3.5 : 2.5 })
          }
        }
      })
    }
    const fit = join(dir, 'ambiguous.fit')
    for (const output of [['--fit', fit], ['--phone', '--fit', fit]]) {
      expect(Bun.spawnSync([sim, '/dev/null', '--load', raw, '--activity', 'recent', ...output]).exitCode).toBe(2)
    }
    expect(await Bun.file(fit).exists()).toBe(false)
    const active = join(dir, 'active.trace')
    await Bun.write(active, '0 CARD RECORD\n0 ACT\n')
    for (const [trace, ...source] of [[active, '--card', '@demo'], ['scenarios/course.trace', '--load', raw]]) {
      await withPhone([sim, trace, ...source, '--activity', 'recent'], async request => {
        expect((await request('/api/activities')).status).toBe(503)
        expect((await request('/api/activities/b3-2.fit')).status).toBe(503)
      })
      const mixed = join(dir, 'mixed.bin')
      const args = [sim, 'scenarios/ride.trace', ...source, '--activity', 'recent', '--phone', '--save', mixed]
      expect(Bun.spawnSync(args).exitCode).toBe(2)
      expect(await Bun.file(mixed).exists()).toBe(false)
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('the existing phone page reads a Blood FIT and acknowledges only a complete download', async () => {
  await withPhone([process.env.BLOOD_SIM, 'scenarios/ride.trace'], async request => {
    async function activity() {
      const list = await (await request('/api/activities')).json()
      expect(list.activities).toHaveLength(1)
      return list.activities[0]
    }
    const ride = await activity()
    expect(ride).toMatchObject({
      id: 'i0-1', ride: 1, start: 1700000000, samples: 6, duration_s: 5, unsaved: true,
    })
    let bytes
    const receipts = []
    const replies = []
    const api = async (url, options) => {
      const ack = await request(url, options.method)
      replies.push(ack.status)
      if (ack.status !== 204) throw new Error('device rejected receipt')
    }
    const fetch = async url => {
      const get = await request(url)
      receipts.push(get.headers.get('X-Receipt'))
      bytes = await get.bytes()
      if (receipts.length === 1) bytes[100] ^= 1
      return new Response(bytes, { status: get.status, headers: get.headers })
    }
    const { readFit, keepRide } = await phonePage(fetch, api)
    const path = `/api/activities/${ride.id}.fit`
    const note = {}
    await keepRide(ride, path, note)
    expect(note.textContent).toContain('incomplete')
    expect(ride.unsaved).toBe(true)
    expect((await activity()).unsaved).toBe(true)
    expect(replies).toEqual([])
    await keepRide(ride, path, {})
    expect(ride.unsaved).toBe(false)
    expect((await activity()).unsaved).toBe(false)
    expect(receipts).toEqual(['1', '2'])
    expect(replies).toEqual([204])
    const view = readFit(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength))
    expect(view.truncated).toBe(false)
    expect(view.timer).toBe(5.5)
    expect(view.total).toBeCloseTo(0.04302, 5)
    expect([...view.t]).toEqual([0, 1, 2, 4, 5, 6])
    expect([view.heart[1], view.cadence[1], view.power[1]]).toEqual([147, 87, 215])
    expect(view.speed[1]).toBeCloseTo(30.744, 3)
  })
})

test('phone EOF inside a frame or HTTP request is an error', () => {
  for (const stdin of [[1], [1, 0], [1, 0, 71]]) {
    const child = Bun.spawnSync([process.env.BLOOD_SIM, 'scenarios/ride.trace', '--phone'], {
      stdin: Uint8Array.from(stdin),
    })
    expect(child.exitCode).toBe(2)
    expect(child.stdout).toHaveLength(0)
    expect(child.stderr.toString()).toContain('incomplete phone request')
  }
})

test('OPTION DISPLAY SAVER persists across reboot, latches numbers once a second and redraws on alerts', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-display-mode-'))
  try {
    const saved = join(dir, 'display.bin')
    const persisted = fromStdin(
      '0 OPTION DISPLAY SAVER\n1 SETTINGS SAVE\n2 BOOT\n3 SHOW\n',
      '--save-settings', saved,
    )
    expect(persisted.exitCode).toBe(0)
    const booted = JSON.parse(persisted.stdout.toString())
    expect(booted.options.display).toBe('Saver')
    expect(booted.options.edited).toBe(false)

    const rideLines = [
      '0 OPTION HR_HIGH 160',
      '370 ACT',
      '370 WHEEL 7778',
      '370 POWER 220',
      '620 HR 165',
      '2620 HR 165',
      '4620 HR 165',
      '6620 HR 165',
      '8620 HR 165',
      '10370 SHOW',
      '10500 HR 162',
      '10500 POWER 255',
      '10500 SHOW',
      '10620 HR 168',
      '10620 SHOW',
      '11370 SHOW',
      '11620 HR 145',
      '11620 MOVE',
      '11620 SHOW',
      '18370 SHOW',
    ].join('\n') + '\n'

    const normalRows = snapshots(rideLines)
    const saverRows = snapshots(rideLines, '--settings', saved)

    expect(normalRows[0].options.display).toBe('Normal')
    expect(saverRows[0].options.display).toBe('Saver')

    // Mid-second sensor change at 10500 ms: NORMAL updates displayed HR immediately, SAVER keeps 165 latched.
    expect(normalRows[1].labels.some(l => l.text === '162')).toBe(true)
    expect(saverRows[1].heart_bpm).toBe(162)
    expect(saverRows[1].labels.some(l => l.text === '165')).toBe(true)
    expect(saverRows[1].labels.some(l => l.text === '162')).toBe(false)
    expect(saverRows[1].frames).toBe(saverRows[0].frames)

    // Mid-second alert at 10620 ms (after 10s hold) triggers an immediate redraw under SAVER while HR stays latched at 165.
    expect(saverRows[2].alert).toEqual({ HeartHigh: { 0: 168 } })
    expect(saverRows[2].labels.some(l => l.text === 'HR HIGH 168')).toBe(true)
    expect(saverRows[2].labels.some(l => l.text === '165')).toBe(true)
    expect(saverRows[2].frames).toBeGreaterThan(saverRows[1].frames)

    // Next ride-clock second at 11370 ms updates the displayed HR to 168.
    expect(saverRows[3].labels.some(l => l.text === '168')).toBe(true)
    expect(saverRows[3].frames).toBeGreaterThan(saverRows[2].frames)

    // Mid-second page transition at 11620 ms redraws immediately and refreshes HR on Detail.
    expect(saverRows[4].page).toBe('detail')
    expect(saverRows[4].labels.some(l => l.text === '145')).toBe(true)
    expect(saverRows[4].frames).toBeGreaterThan(saverRows[3].frames)

    // Over 8 seconds of riding, SAVER schedules far fewer frames than NORMAL.
    const normalDelta = normalRows.at(-1).frames - normalRows[0].frames
    const saverDelta = saverRows.at(-1).frames - saverRows[0].frames
    expect(saverDelta * 2).toBeLessThan(normalDelta)

    // Switching back to NORMAL persists cleanly.
    const back = fromStdin(
      '0 OPTION DISPLAY NORMAL\n1 SETTINGS SAVE\n2 BOOT\n3 SHOW\n',
      '--settings', saved, '--save-settings', saved,
    )
    expect(back.exitCode).toBe(0)
    expect(JSON.parse(back.stdout.toString()).options.display).toBe('Normal')

    for (const bad of ['normal', 'saver', 'ECO', '']) {
      expect(fromStdin(`0 OPTION DISPLAY ${bad}\n`).exitCode).toBe(2)
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
