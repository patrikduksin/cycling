import { expect } from 'bun:test'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { journal } from './library.js'
import { replay, test } from './simulator.js'

test('an internal USB prefix reconstructs the simulator NOR image exactly', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'phone-library-'))
  try {
    const raw = join(dir, 'ride-slots.bin')
    const disk = join(dir, 'nor.bin')
    await replay('ride-boot', '--ride', '--internal', '@blank', '--save', raw, '--save-internal', disk)
    const slots = await Bun.file(raw).bytes()
    const manifest = {
      slot_size: 256, upper_bound: slots.length / 256, raw_sha256: Bun.SHA256.hash(slots, 'hex'),
    }
    await writeFile(join(dir, 'manifest.json'), JSON.stringify(manifest))
    const { image } = journal(dir, 'internal')
    expect(image.equals(await Bun.file(disk).bytes())).toBe(true)
    expect(() => journal(dir, 'card')).toThrow('medium')
    slots[0] ^= 1
    await writeFile(raw, slots)
    expect(() => journal(dir, 'internal')).toThrow('digest')
    for (const invalid of [slots.slice(1), Buffer.alloc(1048576 + 256)]) {
      await writeFile(raw, invalid)
      expect(() => journal(dir, 'internal')).toThrow('bounds')
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
