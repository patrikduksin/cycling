import { expect } from 'bun:test'
import { test, snapshots } from './simulator.js'

const midnight = Date.UTC(2027, 0, 1)

function rmc(at, time, date = '010127') {
  const body = `GNRMC,${time},A,0000.000,N,00000.000,E,012.0,084.4,${date},,,A`
  const checksum = Buffer.from(body).reduce((a, b) => a ^ b, 0)
  const line = `$${body}*${checksum.toString(16).padStart(2, '0')}\r\n`
  return `${at} GPS UART ${Buffer.from(line).toString('hex')}\n${at} SHOW\n`
}

test('the GPS epoch default supplies motion without replacing a valid clock', () => {
  const [, next] = snapshots(rmc(0, '000001') + rmc(3000, '000004', '060180'))
  expect(next).toMatchObject({ time_source: 'Gnss', motion: 'gps', speed_mm_s: 6173 })
  expect(next.utc_ms).toBe(midnight + 4000)
})

test('repeating one RMC twice leaves UTC running', () => {
  const rows = snapshots([0, 1000, 2000].map(at => rmc(at, '000001')).join(''))
  expect(rows.map(row => row.utc_ms - midnight)).toEqual([1000, 2000, 3000])
})

test('only three spaced late readings can step UTC back', () => {
  const rows = snapshots(rmc(0, '000020') + rmc(500, '000010') + rmc(999, '000011')
    + rmc(1000, '000012') + rmc(1499, '000013') + rmc(1500, '000014.125'))
  expect(rows.map(row => row.utc_ms - midnight)).toEqual([20000, 20500, 20999, 21000, 21499, 14125])
})

test('UART loss drops the fix but only a stream boundary resets the receiver clock', () => {
  const [, lost, late, reopened] = snapshots(rmc(0, '000020') + '10 GPS_LOST\n10 SHOW\n'
    + rmc(500, '000010') + '600 GNSS PAUSE 2000\n' + rmc(2700, '000012'))
  expect(lost.motion).toBe('lost')
  expect(late.utc_ms).toBe(midnight + 20500)
  expect(reopened.utc_ms).toBe(midnight + 12000)
})
