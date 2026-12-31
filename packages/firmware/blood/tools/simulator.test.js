import { expect, test as run } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { Readable } from 'node:stream'

const test = run.skipIf(!process.env.BLOOD_SIM)

async function replay(trace, ...args) {
  const child = Bun.spawn([process.env.BLOOD_SIM, `scenarios/${trace}.trace`, ...args], {
    stdin: 'ignore', stdout: 'pipe', stderr: 'inherit',
  })
  const output = await new Response(child.stdout).text()
  expect(await child.exited).toBe(0)
  return output.trim().split('\n').map(line => JSON.parse(line))
}

test('independent processes replay the same frames, labels and ride state', async () => {
  const [a, b, recovery, course, workout, touch, ble] = await Promise.all(
    ['ride', 'ride', 'recovery', 'course', 'workout', 'touch', 'ble'].map(trace => replay(trace)),
  )
  expect(a).toEqual(b)
  expect(a.map(row => row.phase)).toEqual(['home', 'recording', 'paused', 'confirm', 'done'])
  expect(a[1].labels.map(label => label.text)).toContain('30.7')
  expect(recovery.at(-1)).toMatchObject({ phase: 'done', rides: 1, gaps: 1 })
  expect(course.at(-1)).toMatchObject({ page: 'course', course_m: 100 })
  expect(workout.at(-1)).toMatchObject({ page: 'workout', workout_step: 1 })
  expect(touch.map(row => row.phase)).toEqual(['home', 'home', 'recording'])
  expect(ble.at(-1)).toMatchObject({ phase: 'done', distance_mm: 4272, rides: 1 })
})

test('a torn commit consumes space without changing the FIT or its activity id', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-torn-'))
  try {
    const raw = join(dir, 'torn.bin')
    const fit = join(dir, 'torn.fit')
    const compact = join(dir, 'compact.fit')
    const rows = await replay('recovery', '--save', raw, '--fit', fit, '--phone', join(dir, 'phone.fit'))
    expect(rows.at(-1)).toMatchObject({ activity: 'i0-1', unsaved: true })
    const bytes = await Bun.file(raw).bytes()
    expect(bytes.length).toBe(7 * 256)
    await Bun.write(raw, new Blob([bytes.slice(0, 512), bytes.slice(768)]))
    const child = Bun.spawn([process.env.BLOOD_SIM, '-', '--load', raw, '--fit', compact], {
      stdin: 'ignore', stdout: 'ignore', stderr: 'inherit',
    })
    expect(await child.exited).toBe(0)
    expect(await Bun.file(fit).bytes()).toEqual(await Bun.file(compact).bytes())
  } finally {
    await rm(dir, { recursive: true })
  }
})

test('a saved card exports the recovered ride even with damage to an older ride', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-card-'))
  try {
    const card = join(dir, 'card.img')
    const fit = join(dir, 'first.fit')
    const copy = join(dir, 'copy.fit')
    const rows = await replay('card', '--card', '@demo', '--save-card', card, '--fit', fit)
    expect(rows.at(-1)).toMatchObject({ rides: 3, slots: 10, fault: null })
    const image = await Bun.file(card).bytes()
    image[18 * 512 + 90] ^= 1
    await Bun.write(card, image)
    const child = Bun.spawn([process.env.BLOOD_SIM, '-', '--card', card, '--fit', copy], {
      stdin: 'ignore', stdout: 'ignore', stderr: 'inherit',
    })
    expect(await child.exited).toBe(0)
    expect(await Bun.file(copy).bytes()).toEqual(await Bun.file(fit).bytes())
  } finally {
    await rm(dir, { recursive: true })
  }
})

test('the existing phone page reads a Blood FIT and acknowledges only a complete download', async () => {
  const html = await Bun.file(new URL('../../vana/web/src/index.html', import.meta.url)).text()
  const between = (from, to) => html.slice(html.indexOf(from), html.indexOf(to))
  const reader = between('const SEMI', 'function range(')
  const crc = between('const FIT_CRC', 'function download(')
  const save = between('async function keepRide(', 'function keepButton(')
  const dir = await mkdtemp(join(tmpdir(), 'vana-phone-'))
  const file = join(dir, 'ride.fit')
  const child = Bun.spawn([process.env.BLOOD_SIM, 'scenarios/ride.trace', '--phone', file], {
    stdin: 'pipe', stdout: 'pipe', stderr: 'inherit',
  })
  const lines = createInterface({ input: Readable.fromWeb(child.stdout) })[Symbol.asyncIterator]()
  try {
    const next = async () => JSON.parse((await lines.next()).value)
    let offer
    do { offer = await next() } while (!offer.activity)
    expect(offer).toMatchObject({ activity: 'i0-1', unsaved: true })
    let id = 0
    const request = async (method, url) => {
      child.stdin.write(`CMD ${++id} ${method} ${url}\n`)
      await child.stdin.flush()
      return next()
    }
    let corrupt = true
    const replies = []
    const api = async (url, options) => {
      const ack = await request(options.method, url)
      replies.push(ack)
      if (ack.status !== 204) throw new Error('device rejected receipt')
    }
    const fetch = async url => {
      const get = await request('GET', url)
      replies.push(get)
      const bytes = await Bun.file(file).bytes()
      if (corrupt) bytes[100] ^= 1
      return new Response(bytes, { status: get.status, headers: { 'X-Receipt': get.receipt } })
    }
    const { readFit, keepRide } = new Function(
      'fetch', 'api', 'token', 'download', 'setTimeout',
      crc + reader + save + '\nreturn { readFit, keepRide }',
    )(fetch, api, 'test', () => {}, callback => callback())
    const ride = { id: offer.activity, unsaved: offer.unsaved }
    const path = `/api/activities/${ride.id}.fit`
    await keepRide(ride, path, {})
    expect(ride.unsaved).toBe(true)
    expect(replies).toEqual([{ ...offer, status: 200, id: 1, receipt: 1 }])
    corrupt = false
    await keepRide(ride, path, {})
    expect(ride.unsaved).toBe(false)
    expect(replies[1]).toMatchObject({ status: 200, receipt: 2, unsaved: true })
    expect(replies[2]).toMatchObject({ status: 204, unsaved: false })
    const bytes = await Bun.file(file).arrayBuffer()
    const view = readFit(bytes)
    expect(view.truncated).toBe(false)
    expect(view.timer).toBe(5.5)
    expect(view.total).toBeCloseTo(0.04302, 5)
    expect([...view.t]).toEqual([0, 1, 2, 4, 5, 6])
    expect([view.heart[1], view.cadence[1], view.power[1]]).toEqual([147, 87, 215])
    expect(view.speed[1]).toBeCloseTo(30.744, 3)
  } finally {
    child.stdin.end()
    await child.exited
    await rm(dir, { recursive: true })
  }
  expect(child.exitCode).toBe(0)
})
