import { expect } from 'bun:test'
import { snapshots, test } from './simulator.js'

test('only normal mode moves the closing marker between reports, leaving range and sound alone', async () => {
  const trace = await Bun.file('scenarios/radar.trace').text()
  const start = trace.slice(0, trace.indexOf('11200 SHOW'))
  const times = [11200, 11230, 11240, 11290, 11300, 11390, 11400, 11480, 11490, 11500, 11600]
  for (const mode of ['NORMAL', 'SAVER']) {
    const script = `0 OPTION DISPLAY ${mode}\n` + start + times.map(t => `${t} SHOW\n`).join('')
    const rows = snapshots(script, '--ride').slice(1)
    expect(rows.map(r => r.at_ms)).toEqual(times)
    // At 9.12 m/s the first pixel moves before the 40 ms minimum gap.
    // The following rows change at 100, 200 and 290 ms, then the marker stops.
    const frames = mode === 'NORMAL' ? [0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 4] : times.map(() => 0)
    expect(rows.map(r => r.frames - rows[0].frames)).toEqual(frames)
    expect(new Set(rows.map(r => r.rgb565_crc32)).size).toBe(mode === 'NORMAL' ? 5 : 1)
    for (const row of rows) {
      expect(row.radar.targets[0]).toMatchObject({ range_mm: 100000, closing_speed_cm_s: 912 })
      expect(row.sound).toMatchObject({ pattern: 22, submitted_ms: 11200 })
      expect(row.alert).toBeNull()
    }
  }
})
