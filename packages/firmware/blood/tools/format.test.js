import { expect } from 'bun:test'
import { mkdtemp, readFile, rm, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fromStdin, snapshots, test } from './simulator.js'

async function withFlash(run) {
  const dir = await mkdtemp(join(tmpdir(), 'vana-format-'))
  try {
    await run(name => join(dir, name))
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
}

test('a stale Rust wipe intent blocks ordinary writers and closes an interrupted card ride only after both copies retire', () => withFlash(async file => {
  const held = Buffer.alloc(8192, 255)
  held.set(Buffer.from('43363036020018000100000002000000cab3f563544d4f430120', 'hex'))
  held.set(Buffer.from('433630360200180002000000020000000128acb3544d4f430100', 'hex'), 4096)
  await Bun.write(file('intent'), held)
  snapshots('0 ACT\n4000 TICK\n', '--ride', '--card', '@demo', '--save-card', file('open'))
  const source = ['--intent', file('intent'), '--card', file('open')]
  for (const command of ['CARD RECORD', 'CARD RECOVER']) {
    expect(fromStdin(`0 ${command}\n`, ...source).exitCode).not.toBe(0)
  }
  const [locked] = snapshots('0 OPTION BRIGHTNESS 60\n1 SETTINGS SAVE\n2 SHOW\n', ...source, '--save-card', file('kept'), '--save-settings', file('settings'))
  expect(locked).toMatchObject({ intent: { Pending: { 0: 32 } }, save: 'Refused' })
  expect(await readFile(file('kept'))).toEqual(await readFile(file('open')))
  expect((await readFile(file('settings'))).every(b => b === 255)).toBe(true)
  const [boot, cut, resume, complete, again] = snapshots(`0 SHOW
3 ACT
270 TICK
270 SHOW
300 BOOT
310 SHOW
2990 TICK
2990 SHOW
3000 BOOT
3110 SHOW
`, ...source, '--ride', '--internal', '@blank', '--save-card', file('closed'), '--save-intent', file('retired'))
  for (const row of [boot, cut, resume]) {
    expect(row).toMatchObject({
      intent: locked.intent, medium: 'ram', startup: { recovered: null }, phase: 'home',
      format: { state: 'running', scope: 32 }, internal: { issue: 'ReadOnly', used: 0, rides: 0 },
    })
    expect(row.labels.map(label => label.text)).toEqual(['CHECKING STORAGE'])
  }
  expect(complete).toMatchObject({ intent: 'Clear', medium: 'emmc', rides: 3, startup: { recovered: 3 } })
  expect(again).toMatchObject({ intent: 'Clear', medium: 'emmc', rides: 3, startup: { recovered: null } })
  const [fresh] = snapshots('0 SHOW\n', '--ride', '--intent', file('retired'), '--card', file('closed'))
  expect(fresh).toMatchObject({ intent: 'Clear', medium: 'emmc', rides: 3 })
  expect((await stat(file('retired'))).mode & 0o777).toBe(0o600)
  expect(await readFile(file('intent'))).toEqual(held)
}))

test('only a fresh ACT or a tap on its cue accepts the foreign-settings question, leaving the card unchanged', () => withFlash(async file => {
  await Bun.write(file('foreign'), Buffer.alloc(8192))
  snapshots('0 SHOW\n', '--ride', '--card', '@demo', '--save-card', file('original'))
  const flags = ['--ride', '--card', file('original'), '--settings', file('foreign'), '--save-card', file('card'), '--save-settings', file('next')]
  const [early, touch, declined] = snapshots(`0 ACT
249 ACT
249 SHOW
260 DOWN 217 281
290 UP
310 MOVE
320 SHOW
380 BACK
400 SHOW
`, ...flags)
  for (const row of [early, touch]) {
    expect(row).toMatchObject({ phase: 'home', format: { state: 'offered', scope: 64 } })
    expect(row.labels.map(label => label.text)).toContain('SETTINGS GO')
  }
  expect(declined).toMatchObject({ settings_source: 'Foreign', phase: 'home', format: { state: 'declined' } })
  expect(await readFile(file('next'))).toEqual(await readFile(file('foreign')))
  for (const choice of ['280 ACT', '280 FORMAT FOREIGN', '250 DOWN 215 281\n280 UP']) {
    const [accepted, clean] = snapshots(`${choice}\n280 SHOW\n440 SHOW\n`, ...flags)
    expect(accepted.format).toMatchObject({ state: 'running', scope: 64 })
    expect(clean).toMatchObject({ settings_source: 'Empty', rides: 2, intent: 'Clear', format: { state: 'idle' } })
    expect(await readFile(file('card'))).toEqual(await readFile(file('original')))
    expect((await readFile(file('next'))).every(b => b === 255)).toBe(true)
  }
}))

test('foreign intent metadata alone cannot authorize a data wipe', () => withFlash(async file => {
  await Bun.write(file('intent'), Buffer.alloc(8192))
  const [row] = snapshots('0 SHOW\n', '--ride', '--card', '@demo', '--intent', file('intent'), '--save-intent', file('clean'))
  expect(row).toMatchObject({ format: { state: 'idle', scope: 0 }, medium: 'emmc', intent: 'Clear', rides: 2 })
  expect((await readFile(file('clean'))).every(b => b === 255)).toBe(true)
}))

test('a full wipe survives a power cut and converges on a fresh card, settings and internal journal', () => withFlash(async file => {
  const media = ['--card', file('card'), '--settings', file('settings'), '--intent', file('intent'), '--internal', file('nor')]
  const output = media.map(flag => flag.replace(/^--/, '--save-'))
  const [cut] = snapshots('0 OPTION BRIGHTNESS 60\n5 SETTINGS SAVE\n10 FORMAT CONFIRM\n110 SHOW\n',
    '--ride', '--card', '@demo', '--internal', '@blank', ...output)
  expect(cut).toMatchObject({ format: { state: 'running', scope: 127 }, intent: { Pending: { 0: 127 } } })
  const [restart, done] = snapshots('0 SHOW\n3100 SHOW\n', '--ride', ...media)
  expect(restart.format).toMatchObject({ state: 'running', scope: 127 })
  expect(done).toMatchObject({ phase: 'home', medium: 'emmc', rides: 0, settings_source: 'Empty', intent: 'Clear',
    internal: { rides: 0, used: 0 }, format: { state: 'idle', health: { table: 'Current', rides: 'Current' } } })
}))

test('format refuses rides, unsynced RAM and a foreign-only request with no target', () => {
  for (const [prefix, args, response] of [
    ['0 ACT\n', ['--card', '@demo'], 'STATE'],
    ['0 ACT\n2000 ACT\n2300 MOVE\n2500 ACT\n', [], 'UNSYNCED'],
    ['', ['--card', '@demo'], 'NONE'],
  ]) {
    const cmd = response === 'NONE' ? 'FOREIGN' : 'CONFIRM'
    const result = fromStdin(`${prefix}3000 FORMAT ${cmd}\n`, '--ride', ...args)
    expect(result.exitCode).toBe(2)
    expect(result.stderr.toString()).toContain(`FORMAT: ${response}`)
  }
})
