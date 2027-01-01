import { expect } from 'bun:test'
import { mkdtemp, readFile, readdir, rm, stat, symlink } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fromStdin, snapshots, test } from './simulator.js'

test('binary trace output cannot replace a card, a previous recording or another output', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'blood-trace-'))
  try {
    const card = join(dir, 'card.img')
    const trace = join(dir, 'capture.trace')
    snapshots('0 SHOW', '--ride', '--card', '@demo', '--save-card', card)
    const original = await readFile(card)
    await symlink(card, join(dir, 'alias'))
    for (const dest of [card, dir + '/./card.img', join(dir, 'alias')]) {
      const result = fromStdin('0 SHOW', '--ride', '--card', card, '--write-trace', dest)
      expect(result.exitCode).not.toBe(0)
      expect(await readFile(card)).toEqual(original)
    }
    snapshots('0 SHOW', '--write-trace', trace)
    const first = await readFile(trace)
    expect((await stat(trace)).mode & 0o777).toBe(0o600)
    expect(fromStdin('0 SHOW\n25 ACT', '--write-trace', trace).exitCode).not.toBe(0)
    expect(await readFile(trace)).toEqual(first)
    const both = join(dir, 'both')
    expect(fromStdin('0 SHOW', '--png', both, '--write-trace', both).exitCode).not.toBe(0)
    expect((await readdir(dir)).sort()).toEqual(['alias', 'capture.trace', 'card.img'])
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
