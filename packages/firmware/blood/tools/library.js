import { mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const norSize = 1 << 20

export function journal(source, name) {
  const manifest = JSON.parse(readFileSync(join(source, 'manifest.json'), 'utf8'))
  const raw = join(source, 'ride-slots.bin')
  const size = statSync(raw).size
  const card = name === 'card'
  if ((manifest.medium === 'bulk') !== card || manifest.slot_size !== 256 ||
      size > (card ? 32768 * 256 : norSize) || size % 256 || manifest.upper_bound !== size / 256)
    throw Error('wrong medium or invalid journal bounds')
  const slots = readFileSync(raw)
  if (slots.length !== size || Bun.SHA256.hash(slots, 'hex') !== manifest.raw_sha256)
    throw Error('journal digest mismatch')
  if (card) return { manifest, slots }
  const image = Buffer.alloc(norSize, 0xff)
  slots.copy(image)
  return { manifest, slots, image }
}

function prepare(work, card, internal, encoder, rider) {
  process.umask(0o077)
  mkdirSync(work)
  const profile = []
  let trace = ''
  if (rider) {
    const copy = join(work, 'rider')
    const bytes = readFileSync(rider)
    if (bytes.length !== 3) throw Error('expected three rider bytes')
    writeFileSync(copy, bytes)
    const [weight, age, sex] = bytes
    trace = `0 PROFILE WEIGHT ${weight}\n0 PROFILE AGE ${age}\n0 PROFILE SEX ${['-', 'M', 'F'][sex]}\n`
    profile.push('--rider-file', copy)
  }
  for (const [name, source] of [['card', card], ['internal', internal]]) {
    const { manifest, slots, image } = journal(source, name)
    const dir = join(work, name)
    mkdirSync(dir)
    const raw = join(dir, 'ride-slots.bin')
    writeFileSync(raw, slots)
    writeFileSync(join(dir, 'manifest.json'), JSON.stringify(manifest))
    if (image) writeFileSync(join(dir, 'internal.bin'), image)
    const result = Bun.spawnSync([encoder, raw, dir, '--product', 'VANA C606', '--fit-product', '606', ...profile])
    if (result.exitCode !== 0) throw Error('ride-fit failed')
    const rides = result.stdout.toString().split('\n').filter(Boolean).map(line => JSON.parse(line))
    writeFileSync(join(dir, 'fit.json'), JSON.stringify({ rides }))
  }
  writeFileSync(join(work, 'card', 'rider.trace'), trace)
}

if (import.meta.main) {
  try {
    prepare(...process.argv.slice(2))
  } catch {
    console.error('Cannot prepare phone library. Check both USB manifests, journal slots and rider file.')
    process.exit(1)
  }
}
