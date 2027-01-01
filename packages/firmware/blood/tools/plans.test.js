import { expect } from 'bun:test'
import { mkdtemp, rm, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { withPhone } from './phone.js'
import { snapshots, test } from './simulator.js'

const sim = process.env.BLOOD_SIM
const route = '<trk><name>Test hill</name><trkpt lat="0" lon="0"/><trkpt lat="0.001" lon="0"/></trk>'
const course = '/api/course'
const workouts = '/api/workouts'

test('the phone can change both plans and the next boot reads the saved card', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-phone-'))
  try {
    const saved = join(dir, 'saved.img')
    await withPhone([sim, '--card', '@training', '--save-card', saved], async request => {
      const current = await (await request(workouts)).json()
      expect(current.workout.name).toBe('TEST SET')
      expect((await request(workouts, 'POST', Buffer.alloc(512, 3))).status).toBe(413)
      expect(await (await request(workouts)).json()).toEqual(current)
      expect((await request(course, 'PUT', route)).status).toBe(200)
      expect((await request(course, 'POST', '<gpx/>')).status).toBe(422)
      expect(await (await request(course)).json()).toMatchObject({ name: 'TEST HILL', points: 2 })
      expect((await request(workouts, 'DELETE')).status).toBe(204)
    })
    expect((await stat(saved)).mode & 0o077).toBe(0)
    const [boot] = snapshots('0 SHOW\n', '--ride', '--card', saved)
    expect(boot.startup.files).toEqual({ course: null, workout: 'Missing' })
    expect(boot.rides).toBe(2)
    const intent = join(dir, 'intent.bin')
    await Bun.write(intent, Buffer.alloc(8192, 0x55))
    await withPhone([sim, '--intent', intent, '--card', saved], async request => {
      expect((await request(course, 'DELETE')).status).toBe(503)
      expect((await request(course, 'PUT', route)).status).toBe(503)
      expect(await (await request(course)).json()).toMatchObject({ name: 'TEST HILL', points: 2 })
    })
    await withPhone([sim, '--card', saved], async request => {
      expect((await request(course, 'DELETE')).status).toBe(204)
      expect(await (await request(course)).json()).toMatchObject({ loaded: false })
    })
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('a disconnect keeps the previous commit and drops a complete GPX missing its last declared byte', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-cut-'))
  try {
    const saved = join(dir, 'after.img')
    const frame = value => Buffer.concat([Buffer.from([value.length, 0]), Buffer.from(value)])
    const first = frame('DELETE /api/workouts HTTP/1.1\r\nHost: vana\r\nContent-Length: 0\r\n\r\n')
    const second = frame(`PUT /api/course HTTP/1.1\r\nHost: vana\r\nContent-Length: ${route.length + 1}\r\n\r\n${route}`)
    const result = Bun.spawnSync([sim, '--card', '@training', '--save-card', saved, '--phone'], {
      stdin: Buffer.concat([first, second]),
    })
    expect(result.exitCode).not.toBe(0)
    expect(result.stderr.toString()).toContain('incomplete phone request')
    const [boot] = snapshots('0 SHOW\n', '--ride', '--card', saved)
    expect(boot.startup.files).toEqual({ course: 'Missing', workout: 'Missing' })
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('a later partial request cannot roll back a network edit on a bike without a card', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'vana-phone-settings-'))
  try {
    const saved = join(dir, 'saved.bin')
    const body = JSON.stringify({ ssid: 'Workshop', password: 'correct horse' })
    const edit = Buffer.from(`PUT /api/wifi HTTP/1.1\r\nHost: vana\r\nContent-Length: ${body.length}\r\n\r\n${body}`)
    const result = Bun.spawnSync([sim, '--phone', '--save-settings', saved], {
      stdin: Buffer.concat([Buffer.from([edit.length, 0]), edit, Buffer.from([8, 0, 68])]),
    })
    expect(result.exitCode).not.toBe(0)
    expect(result.stderr.toString()).toContain('incomplete phone request')
    expect(result.stdout.toString()).toContain('202 Accepted')
    expect(result.stdout.toString()).not.toContain('correct horse')
    expect((await stat(saved)).mode & 0o077).toBe(0)
    await withPhone([sim, '--settings', saved], async request => {
      expect(await (await request('/api/wifi')).json()).toMatchObject({ configured: 'Workshop' })
    })
    const [joined, still, disconnected, restarted] = snapshots(`100 SHOW
110 WIFI CONNECT
150 SHOW
200 WIFI DISCONNECT
300 TICK
300 SHOW
350 BOOT
500 SHOW
`, '--ride', '--settings', saved)
    for (const row of [joined, still, restarted]) {
      expect(row.wifi).toMatchObject({ requested: true, link: 'Address', attempts: 1 })
      expect(JSON.stringify(row)).not.toMatch(/Workshop|correct horse/)
    }
    expect(disconnected.wifi).toMatchObject({ requested: false, link: 'Idle' })
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
