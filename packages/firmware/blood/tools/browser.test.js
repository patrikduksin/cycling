import { expect } from 'bun:test'
import { snapshots, test } from './simulator.js'

test('the access point requires the active session and a listing before a clear', () => {
  const events = snapshots(`0 PHONE START
400 SHOW
500 AIR HTTP GUEST GET /api/status
800 SHOW
810 AIR HTTP GET /api/status
1110 SHOW
1200 AIR HTTP DELETE /api/activities
1520 SHOW
1610 AIR HTTP GUEST POST /api/close
1800 SHOW
1900 AIR HTTP POST /api/close
2200 SHOW`)
  expect(events[0].browser).toMatchObject({ listening: true, mode: 'AccessPoint', requests: 0 })
  expect(events.slice(1).map(s => s.http_status)).toEqual([401, 200, 409, 401, 204])
  expect(events[4].browser).toMatchObject({ requests: 4, listening: true })
  expect(events[5].browser).toMatchObject({ closed: 'Rider', listening: false })
  expect(JSON.stringify(events)).not.toMatch(/X-Session|password|\?t=|192\.168\./)
})

test('home sync requires a current station address and closes when it disappears', () => {
  expect(snapshots('0 PHONE START HOME\n200 SHOW')[0].browser.closed).toBe('Offline')
  const [dhcp, ready, answer, lost] = snapshots(`0 WIFI JOIN WPA3 6775657374 73796e746865746963
30 AIR JOINED
60 AIR ADDRESS
200 SHOW
360 PHONE START HOME
400 SHOW
410 AIR HTTP GET /api/activities
730 SHOW
810 AIR LOST
1010 SHOW`)
  expect(dhcp.wifi.link).toBe('Dhcp')
  expect(ready.browser).toMatchObject({ listening: true, mode: 'Home' })
  expect(answer.http_status).toBe(200)
  expect(lost.browser).toMatchObject({ closed: 'Offline', listening: false })
})

test('starting a ride revokes the listener and recent traffic extends the ten minute idle limit', () => {
  const [riding] = snapshots('0 PHONE START\n400 ACT\n600 SHOW')
  expect(riding.phase).toBe('recording')
  expect(riding.browser).toMatchObject({ closed: 'Ride', listening: false })
  const [open, last, closed] = snapshots(`0 PHONE START
180000 AIR HTTP GET /api/status
180300 SHOW
780000 SHOW
780100 SHOW`)
  expect(open.http_status).toBe(200)
  expect(last.browser.listening).toBe(true)
  expect(closed.browser.closed).toBe('Idle')
})

const clear = `0 ACT
1900 ACT
2200 BACK
2500 ACT
2900 ACT
3100 PHONE START
3700 SHOW
3900 AIR HTTP GET /api/activities
4400 SHOW
4600 AIR HTTP DELETE /api/activities
4850 SHOW`

test('clearing an unsaved RAM ride requires rider confirmation, including after a decline', () => {
  const [ready, list, question, kept, again, cleared, end] = snapshots(`${clear}
5400 BACK
6000 AIR HTTP GET /api/status
6400 SHOW
6600 AIR HTTP DELETE /api/activities
7010 SHOW
7360 ACT
7750 AIR HTTP GET /api/status
8150 SHOW
8300 AIR HTTP POST /api/close
8500 SHOW`)
  expect(ready.unsaved).toBe(1)
  expect(list.http_status).toBe(200)
  expect(question).toMatchObject({ http_status: 202, lose_rides: 1, rides: 1 })
  expect(kept).toMatchObject({ http_status: 200, rides: 1, unsaved: 1 })
  expect(kept.lose_rides).toBeUndefined()
  expect(again.lose_rides).toBe(1)
  expect(cleared).toMatchObject({ http_status: 200, rides: 0, unsaved: 0, phase: 'home' })
  expect(end.browser.closed).toBe('Rider')
})

test('stopping a session withdraws a pending clear and releases input', () => {
  const [, , question, stopped, next] = snapshots(`${clear}
5000 PHONE STOP
5300 SHOW
5600 ACT
5800 SHOW`)
  expect(question.lose_rides).toBe(1)
  expect(stopped.lose_rides).toBeUndefined()
  expect(next).toMatchObject({ phase: 'recording', rides: 1, unsaved: 2 })
})

for (const [media, image] of [['card', '@demo'], ['internal', '@blank']]) {
  test(`browser sync leaves durable ${media} rides untouched`, () => {
    const [ready, list, denied] = snapshots(clear, '--ride', `--${media}`, image)
    expect(ready.rides).toBeGreaterThan(0)
    expect(list.http_status).toBe(200)
    expect(denied).toMatchObject({ http_status: 409, rides: ready.rides, unsaved: 0 })
    expect(denied.lose_rides).toBeUndefined()
  })
}
