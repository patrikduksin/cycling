import { expect } from 'bun:test'
import { test, replay, fromStdin, snapshots } from './simulator.js'

const sentence = '$GNRMC,120000.00,V,,,,,,,010127,,,N*65'
const uart = text => 'GPS UART ' + Buffer.from(text).toString('hex')
const live = uart(sentence + '\r\n')

test('only a dark ride image suspends live GNSS, and wake reopens even after an uncertain close', () => {
  for (const fail of [false, true]) {
    const trace = `0 POWER SLEEP
19500 ${live}
19990 SHOW
${fail ? '19990 FAIL GNSS' : ''}
20020 SHOW
60000 SHOW
60010 POWER WAKE
60020 SHOW
60030 ${live}
60040 SHOW`
    const [lit, dark, quiet, awake, ready] = snapshots(trace, '--ride')
    expect(lit).toMatchObject({ standby: 'Sheet', gnss: { state: 'Receiving' } })
    expect(dark).toMatchObject({ standby: 'Black', gnss: { state: fail ? 'CloseUncertain' : 'PauseSubmitted' } })
    expect(quiet.gnss).toEqual({ state: fail ? 'CloseUncertain' : 'SilenceObserved', at_ms: 20010, resume_at_ms: null })
    expect(awake).toMatchObject({ standby: 'Awake', gnss: { state: 'ResumeSubmitted' } })
    expect(ready.gnss).toMatchObject({ state: 'Receiving', at_ms: 60030 })
    if (!fail) expect(snapshots(trace).every(row => row.gnss.state === 'Receiving')).toBe(true)
  }
})

test('the pause deadline survives silence and Wi-Fi work, and the open breaks UART framing', async () => {
  const frames = await replay('gnss')
  expect(frames.map(f => f.gnss.state)).toEqual([
    'Waiting', 'Receiving', 'PauseQueued', 'PauseSubmitted', 'SilenceObserved',
    'PauseSubmitted', 'ResumeSubmitted', 'ResumeSubmitted', 'Receiving',
  ])
  expect(frames[4]).toMatchObject({
    standby: 'Awake', wifi: { link: 'Address' }, gnss: { at_ms: 210, resume_at_ms: 3200 },
  })
  expect(frames[7].gnss).toEqual({ state: 'ResumeSubmitted', at_ms: 3200, resume_at_ms: null })
  expect(frames[8].gnss.at_ms).toBe(3400)
})

test('injection, replay-masked UART and a bad checksum cannot confirm an explicit resume', () => {
  const frames = snapshots(`0 ${live}
10 GNSS PAUSE 10000
30 GNSS RESUME
50 NMEA ${sentence}
60 ${live}
60 SHOW
2100 ${uart(sentence.slice(0, -2) + '00\n')}
2100 SHOW
2200 ${uart(sentence.slice(0, 10))}
2210 ${uart(sentence.slice(10) + '\n')}
2210 SHOW`)
  expect(frames.map(f => f.gnss.state)).toEqual(['ResumeSubmitted', 'ResumeSubmitted', 'Receiving'])
})

test('starting a ride immediately restores the stream during a diagnostic pause', () => {
  const [started, reopened, ready] = snapshots(`0 ${live}
10 GNSS PAUSE 10000
2000 ACT
2000 SHOW
2010 SHOW
2020 ${live}
2020 SHOW`)
  expect(started).toMatchObject({ phase: 'recording', gnss: { state: 'ResumeQueued' } })
  expect(reopened.gnss).toMatchObject({ state: 'ResumeSubmitted', resume_at_ms: null })
  expect(ready.gnss.state).toBe('Receiving')
})

test('an uncertain close still restores on time and an uncertain open needs a new attempt', () => {
  const frames = snapshots(`0 ${live}
10 FAIL GNSS
20 GNSS PAUSE 2000
30 SHOW
100 FAIL GNSS
2020 SHOW
2030 ${live}
2030 SHOW
2040 GNSS RESUME
7050 SHOW
7060 SHOW
7070 GNSS RESUME
7090 ${live}
7090 SHOW`)
  expect(frames.map(f => f.gnss.state)).toEqual([
    'CloseUncertain', 'OpenUncertain', 'OpenUncertain', 'ResumeSubmitted', 'TimedOut', 'Receiving',
  ])
  expect(frames[0].gnss.resume_at_ms).toBe(2020)
  expect(frames[1].gnss.at_ms).toBe(2020)
})

test('pause requires Home, a recent live sentence, an idle stream and a bounded duration', () => {
  for (const prefix of ['', `0 NMEA ${sentence}`, `0 ${live}\n10 ACT`, `0 ${live}\n10 POWER SLEEP`,
    `0 ${live}\n10 GNSS PAUSE 2000`, `0 ${live}\n10 NMEA ${sentence}`]) {
    const result = fromStdin(`${prefix}\n100 GNSS PAUSE 2000`)
    expect(result.exitCode).not.toBe(0)
    expect(result.stderr.toString()).toContain('UNAVAILABLE')
  }
  for (const ms of ['1999', '10001', '2000 extra']) {
    expect(fromStdin(`0 ${live}\n10 GNSS PAUSE ${ms}`).stderr.toString()).toContain('INVALID')
  }
})

test('even an uncertain close clears a fresh fix and discards a partial sentence', () => {
  const fix = '$GNRMC,120000.00,A,3322.033980,S,07029.967780,W,012.0,084.4,010127,,,A*48\n'
  const [before, after] = snapshots(`0 ${uart(fix + fix.slice(0, 20))}
0 SHOW
10 FAIL GNSS
20 GNSS PAUSE 2000
40 ${uart(fix.slice(20))}
40 SHOW`)
  expect(before.speed_mm_s).toBeGreaterThan(0)
  expect(after.speed_mm_s).toBeNull()
  expect(after.gnss.state).toBe('CloseUncertain')
})

test('settings writes are blocked during a GNSS pause and reopen', () => {
  const pause = `0 ${live}\n10 GNSS PAUSE 2000\n20 BRIGHTNESS 60\n`
  for (const at of [30, 2020]) {
    const blocked = fromStdin(pause + `${at} SETTINGS SAVE`, '--ride')
    expect(blocked.exitCode).toBe(2)
    expect(blocked.stderr.toString()).toContain('line 4: radio active')
  }
  const [saved] = snapshots(pause + `2020 ${live}\n2030 SETTINGS SAVE\n2040 SHOW`, '--ride')
  expect(saved).toMatchObject({ save: 'Saved', gnss: { state: 'Receiving' } })
})

test('phone pairing and a GNSS pause exclude each other in either order', () => {
  const menu = `10 DOWN 120 4
40 DOWN 120 60
55 UP
110 DOWN 85 206
135 UP`
  const ride = ['--ride', '--card', '@demo']
  const paired = fromStdin(`0 ${live}\n${menu}\n155 GNSS PAUSE 2000`, ...ride)
  expect(paired.stderr.toString()).toContain('UNAVAILABLE')
  const paused = snapshots(`0 ${live}\n0 GNSS PAUSE 2000\n${menu}\n155 SHOW`, ...ride)
  expect(paused).toHaveLength(1)
  expect(paused[0].phone).toBe('Busy')
})
