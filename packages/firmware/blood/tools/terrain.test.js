import { expect } from 'bun:test'
import { mkdtemp, readFile, rm, stat, truncate, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test, replay, fromStdin } from './simulator.js'

const pack = '../terrain/tests/data/farellones.terrain'
const labels = row => row.labels.map(hit => hit.text)

test('G-21 pins the climb near its foot, follows the odometer through signal loss and lets go on finish', async () => {
  const [start, far, near, , riding, later, lost, done] = await replay('terrain', '--ride', '--terrain', pack)
  expect(start.terrain).toMatchObject({ status: 'Idle', samples: 0, end: 'Uncertain' })
  expect(far.terrain).toMatchObject({ pinned: null, upcoming: { summary: { start_mm: 640000 } } })
  expect(near.terrain).toMatchObject({ pinned: { open: false }, confidence: 100, progress: 0 })
  expect(near.terrain.pinned.foot_mm - near.distance_mm).toBe(480000)
  expect(labels(near)).toEqual(expect.arrayContaining(['TO TOP KM', '1.5', 'TO TOP M', '41']))
  expect(labels(riding)).toContain('TO TOP M')
  expect(riding.terrain.pinned.foot_mm).toBe(later.terrain.pinned.foot_mm)
  expect(later.terrain.progress).toBeGreaterThan(riding.terrain.progress)
  expect(lost.terrain).toMatchObject({ samples: 0, current: null, upcoming: null, pinned: later.terrain.pinned })
  expect(lost.terrain.progress).toBeGreaterThan(later.terrain.progress)
  expect(done).toMatchObject({ phase: 'done', fault: null, terrain: { pinned: null } })
})

test('the card fixture survives a read-only replay and a bad map never blocks recording', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-terrain-'))
  try {
    const card = join(dir, 'card')
    const after = join(dir, 'after')
    const damaged = join(dir, 'damaged')
    const args = ['--ride', '--terrain', pack]
    expect(fromStdin('0 SHOW\n', '--terrain', pack).exitCode).not.toBe(0)
    expect(fromStdin('0 SHOW\n', ...args, '--card', '@demo').exitCode).not.toBe(0)
    expect(fromStdin('100 SHOW\n', ...args, '--save-card', card).exitCode).toBe(0)
    expect((await stat(card)).mode & 0o777).toBe(0o600)
    const trace = (await readFile('scenarios/terrain.trace', 'utf8'))
      .split('\n').filter(line => / (NMEA|SHOW)\b/.test(line)).join('\n')
    const result = fromStdin(trace, '--ride', '--card', card, '--save-card', after)
    expect(result.exitCode, result.stderr.toString()).toBe(0)
    expect(JSON.parse(result.stdout.toString().split('\n')[2]).terrain.upcoming.open).toBe(false)
    expect((await readFile(card)).equals(await readFile(after))).toBe(true)
    const invalid = await readFile(pack)
    invalid[0] ^= 1
    await writeFile(damaged, invalid)
    const rows = await replay('terrain', '--ride', '--terrain', damaged)
    expect(rows.every(r => r.terrain.status === 'NoPack' && r.fault === null)).toBe(true)
    expect(rows[3].terrain.issue).toEqual({ Header: { '0': 'Corrupt' } })
    expect(labels(rows[3])).toContain('ALTITUDE M')
    expect(rows.at(-1)).toMatchObject({ phase: 'done', rides: 3, medium: 'emmc' })
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('large terrain survives card export and reopen within the image budget', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-terrain-'))
  try {
    const input = join(dir, 'pack')
    const card = join(dir, 'card')
    const after = join(dir, 'after')
    const offset = (100 + 8) * 512
    const bytes = Buffer.alloc(16 * 1024 * 1024 + 1, await readFile(pack))
    await writeFile(input, bytes)
    const saved = fromStdin('0 SHOW\n', '--ride', '--terrain', input, '--save-card', card)
    expect(saved.exitCode, saved.stderr.toString()).toBe(0)
    const image = await readFile(card)
    expect(image.subarray(offset, offset + bytes.length).equals(bytes)).toBe(true)
    expect(image.subarray(offset + bytes.length).equals(Buffer.alloc(511))).toBe(true)
    expect(image.subarray(102 * 512, offset).equals(Buffer.alloc(6 * 512))).toBe(true)
    const reopened = fromStdin('0 SHOW\n', '--ride', '--card', card, '--save-card', after)
    expect(reopened.exitCode, reopened.stderr.toString()).toBe(0)
    expect((await readFile(after)).equals(image)).toBe(true)

    for (const [flag, limit] of [['--terrain', 128 * 1024 * 1024 - offset], ['--card', 128 * 1024 * 1024]]) {
      await truncate(input, limit + 1)
      const rejected = fromStdin('0 SHOW\n', '--ride', flag, input)
      expect(rejected.exitCode).not.toBe(0)
      expect(rejected.stderr.toString()).toContain(`up to ${limit} bytes`)
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
