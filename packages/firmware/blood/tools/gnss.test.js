import { expect } from 'bun:test'
import { test, replay, fromStdin, snapshots } from './simulator.js'

const sentence = '$GNRMC,120000.00,V,,,,,,,010127,,,N*65'
const uart = text => 'GPS UART ' + Buffer.from(text).toString('hex')
const live = uart(sentence + '\r\n')

const streams = 'RX a50c6ff10410f10100000000960049f6a50c6ff10410f102000000009600cb2ea50c6ff10410f1032efb159c9a007f1f'

test('timer sleep stops GNSS for ten seconds and waits for every fresh sensor stream', () => {
  const [closing, asleep, dark, opening, waiting, ready, recording] = snapshots(`100 ${streams}
3040 BATTERY 80
3060 ${live}
3150 POWER SLEEP
3200 SHOW
4710 SHOW
14570 SHOW
15000 SHOW
15010 ${live}
15080 SHOW
15090 ACT
15100 ${streams}
15140 SHOW
15400 ACT
15410 SHOW`, '--ride')
  expect(closing).toMatchObject({ power_reply: 'ACCEPTED', transition: { operation: 'Sleep', state: 'Quiescing' } })
  expect(closing.gnss.state).toBe('PauseSubmitted')
  for (const row of [asleep, dark]) {
    expect(row).toMatchObject({ backlight: 0, standby: 'Black', transition: { state: 'Sleeping', ready: false },
      gnss: { state: 'SilenceObserved' } })
  }
  expect(opening).toMatchObject({ standby: 'Awake', transition: { state: 'Recovering' },
    gnss: { state: 'ResumeSubmitted' }, battery: { percent: null } })
  expect(waiting).toMatchObject({ transition: { ready: false }, gnss: { state: 'Receiving' } })
  expect(ready).toMatchObject({ phase: 'home', slots: 0, transition: { ready: true, state: 'Completed' } })
  expect(recording.phase).toBe('recording')
})

test('timer sleep with an uncertain GNSS close reopens the stream without sleeping or shutting down', () => {
  const [opening, recovered] = snapshots(`100 ${streams}
3080 ${live}
3090 FAIL GNSS
3100 POWER SLEEP
3150 SHOW
3180 ${live}
3220 SHOW`, '--ride')
  expect(opening).toMatchObject({ transition: { operation: 'Sleep', state: 'Recovering', ready: false, failure: 'Gnss' },
    gnss: { state: 'ResumeSubmitted' } })
  expect(recovered).toMatchObject({ transition: { sequence: 1, state: 'Failed', ready: true, failure: 'Gnss' },
    gnss: { state: 'Receiving' } })
})

test('a delayed shutdown closes admission immediately but prepares only at the deadline', () => {
  const [invalid, pending, started, sent, later] = snapshots(`100 ${streams}
3040 POWER SHUTDOWN AFTER 30001
3040 SHOW
3100 POWER SHUTDOWN AFTER 1200
3210 ACT
4290 SHOW
4300 SHOW
5970 SHOW
11000 SHOW`, '--ride')
  expect(invalid).toMatchObject({ power_reply: 'INVALID', transition: { ready: true } })
  expect(pending).toMatchObject({ phase: 'home', slots: 0, transition: { state: 'Requested', prepare_at_ms: 4300 } })
  expect(started.transition.state).toBe('Quiescing')
  expect(sent.transition).toMatchObject({ state: 'Submitted', sequence: 1 })
  expect(later.transition).toMatchObject({ state: 'Uncertain', sequence: 1, ready: false })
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
  for (const prefix of ['', `0 NMEA ${sentence}`, `0 ${live}\n10 ACT`, `0 ${live}\n10 ACT\n20 ACT`,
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
110 DOWN 85 166
135 UP`
  const ride = ['--ride', '--card', '@demo']
  const paired = fromStdin(`0 ${live}\n${menu}\n155 GNSS PAUSE 2000`, ...ride)
  expect(paired.stderr.toString()).toContain('UNAVAILABLE')
  const paused = snapshots(`0 ${live}\n0 GNSS PAUSE 2000\n${menu}\n155 SHOW`, ...ride)
  expect(paused).toHaveLength(1)
  expect(paused[0].phone).toBe('Busy')
})
