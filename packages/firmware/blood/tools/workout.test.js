import { expect } from 'bun:test'
import { snapshots, test } from './simulator.js'

const labels = row => row.labels.map(hit => hit.text)

test('a USB workout reload returns Home with Today selected and Just Ride available', () => {
  const [offer, ride] = snapshots('0 WORKOUT LOAD\n0 SHOW\n1 MOVE\n2 ACT\n2 SHOW\n', '--ride', '--card', '@training')
  expect(offer).toMatchObject({ phase: 'home', page: 'main', workout_steps: 3 })
  expect(labels(offer)).toContain('TEST SET')
  expect(ride).toMatchObject({ phase: 'recording', page: 'main', workout_steps: 0 })
})

test('workout step transitions and completion show temporary cues and auto-return from Workout only', () => {
  const rows = snapshots(`0 WORKOUT VO2
0 ACT
3500 BACK
3600 SHOW
5550 SHOW
`, '--ride')
  expect(rows[0]).toMatchObject({ phase: 'recording', page: 'workout', workout_step: 1, laps: 1 })
  expect(labels(rows[0])).toContain('WORK 1/5 3:00')
  expect(rows[0].sound.pattern).toBe(10)
  expect(labels(rows[1])).not.toContain('WORK 1/5 3:00')

  const ramp = snapshots(`0 WORKOUT RAMP
0 ACT
3500 BACK
3600 SHOW
7000 BACK
7100 SHOW
9050 SHOW
10500 BACK
10600 SHOW
`)
  expect(ramp[0]).toMatchObject({ page: 'workout', workout_step: 1, laps: 1 })
  expect(labels(ramp[0])).toContain('TEST')
  expect(ramp[1]).toMatchObject({ page: 'main', laps: 2 })
  expect(labels(ramp[1])).toContain('WORKOUT DONE')
  expect(labels(ramp[2])).not.toContain('WORKOUT DONE')
  expect(ramp[3]).toMatchObject({ page: 'main', laps: 3 })
  expect(labels(ramp[3])).toContain('LAP 3 00:03 --W')
  expect(ramp[3].sound.pattern).toBe(0)

  const onClimb = snapshots(`0 WORKOUT RAMP
0 ACT
100 MOVE
200 MOVE
3500 BACK
7000 BACK
7100 SHOW
`)
  expect(onClimb[0]).toMatchObject({ page: 'climb', laps: 2 })
  expect(labels(onClimb[0])).toContain('WORKOUT DONE')
})

test('course guidance stays visible with WORKOUT DONE after returning to Main and SAVER redraws immediately', () => {
  const rows = snapshots(`0 OPTION AUTO_PAUSE OFF
0 OPTION DISPLAY SAVER
0 COURSE DEMO
0 WORKOUT RAMP
0 ACT
1000 NMEA $GNRMC,120001.00,A,0000.006,N,00000.000,W,012.0,000.0,010127,,,A*50
2000 NMEA $GNRMC,120002.00,A,0000.018,N,00000.000,W,012.0,000.0,010127,,,A*5C
3000 NMEA $GNRMC,120003.00,A,0000.030,N,00000.000,W,012.0,000.0,010127,,,A*57
3500 BACK
4000 NMEA $GNRMC,120004.00,A,0000.042,N,00000.000,W,012.0,000.0,010127,,,A*55
5000 NMEA $GNRMC,120005.00,A,0000.054,N,00000.000,W,012.0,000.0,010127,,,A*53
6000 NMEA $GNRMC,120006.00,A,0000.066,N,00000.000,W,012.0,000.0,010127,,,A*51
7000 NMEA $GNRMC,120007.00,A,0000.078,N,00000.000,W,012.0,000.0,010127,,,A*5F
7000 BACK
7100 SHOW
9000 NMEA $GNRMC,120007.00,A,0000.078,N,00000.000,W,012.0,000.0,010127,,,A*5F
9100 SHOW
`, '--ride')
  expect(rows[0]).toMatchObject({ page: 'main', options: { display: 'Saver' } })
  expect(labels(rows[0])).toEqual(expect.arrayContaining(['WORKOUT DONE', '50', 'M']))
  expect(rows[1].navigation.glyph).toBe('Right')
  expect(labels(rows[1])).toContain('50')
  expect(labels(rows[1])).not.toContain('WORKOUT DONE')
  expect(rows[1].frames).toBeGreaterThan(rows[0].frames)
})

test('interrupted workout ride recovers cleanly on BOOT without stale cues and preserves Today', () => {
  const [mid, recovered, started] = snapshots(`0 ACT
4000 BACK
4100 SHOW
4500 TICK
5000 BOOT
5100 SHOW
5200 ACT
5300 SHOW
`, '--ride', '--card', '@training')
  expect(mid).toMatchObject({ phase: 'recording', page: 'workout', laps: 1 })
  expect(labels(mid)).toContain('WORK 1.0KM')
  expect(recovered).toMatchObject({ phase: 'home', page: 'main', startup: { recovered: 3 } })
  expect(labels(recovered)).toContain('TEST SET')
  expect(labels(recovered)).not.toContain('WORK 1.0KM')
  expect(labels(recovered)).not.toContain('WORKOUT DONE')
  expect(started).toMatchObject({ phase: 'recording', page: 'workout', workout_step: 0, laps: 0 })
})
