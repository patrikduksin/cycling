import { expect, test as run } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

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

test('a saved card reopens with the same recovered ride and FIT bytes', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-card-'))
  try {
    const card = join(dir, 'card.img')
    const fit = join(dir, 'first.fit')
    const copy = join(dir, 'copy.fit')
    const rows = await replay('card', '--card', '@demo', '--save-card', card, '--fit', fit)
    expect(rows.at(-1)).toMatchObject({ rides: 3, slots: 10, fault: null })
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
  try {
    const file = join(dir, 'ride.fit')
    await replay('ride', '--fit', file)
    const bytes = await Bun.file(file).bytes()
    const requests = []
    const api = (path, options) => requests.push([options.method, path])
    const fetch = () => new Response(bytes, { headers: { 'X-Receipt': '7' } })
    const { readFit, keepRide } = new Function(
      'fetch', 'api', 'token', 'download', 'setTimeout',
      crc + reader + save + '\nreturn { readFit, keepRide }',
    )(fetch, api, 'test', () => {}, callback => callback())
    const view = readFit(bytes.buffer)
    expect(view.truncated).toBe(false)
    expect(view.timer).toBe(5.5)
    expect(view.total).toBeCloseTo(0.04302, 5)
    expect([...view.t]).toEqual([0, 1, 2, 4, 5, 6])
    expect([view.heart[1], view.cadence[1], view.power[1]]).toEqual([147, 87, 215])
    expect(view.speed[1]).toBeCloseTo(30.744, 3)
    const ride = { id: 'b1-1', unsaved: true }
    const path = '/api/activities/b1-1.fit'
    const trailer = bytes.at(-2) | (bytes.at(-1) << 8)
    bytes[100] ^= 1
    await keepRide(ride, path, {})
    expect(ride.unsaved).toBe(true)
    expect(requests).toEqual([])
    bytes[100] ^= 1
    await keepRide(ride, path, {})
    expect(ride.unsaved).toBe(false)
    expect(requests).toEqual([['POST', `/api/synced?activity=b1-1&receipt=7&crc=${trailer}`]])
  } finally {
    await rm(dir, { recursive: true })
  }
})
