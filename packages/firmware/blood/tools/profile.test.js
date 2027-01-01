import { expect } from 'bun:test'
import { fromStdin, test } from './simulator.js'

function snapshots(trace) {
  const run = fromStdin(trace, '--ride')
  expect(run.exitCode, run.stderr.toString()).toBe(0)
  return run.stdout.toString().trim().split('\n').map(line => JSON.parse(line))
}

test('only PROFILE requests the rider report, including across saves and boots', () => {
  const [empty, pending, hidden, saved, duplicate, cleared] = snapshots(`0 PROFILE
1 PROFILE 280 170
2 PROFILE LTHR 175
3 PROFILE WEIGHT 72
4 PROFILE AGE 41
5 PROFILE SEX F
6 PROFILE
7 SHOW
8 SETTINGS SAVE
9 BOOT
10 PROFILE
11 PROFILE FTP 280
12 PROFILE WEIGHT 72
13 SETTINGS SAVE
14 SHOW
15 PROFILE AGE 0
16 PROFILE SEX -
17 PROFILE WEIGHT 0
18 SETTINGS SAVE
19 BOOT
20 PROFILE
`)
  expect(empty.profile).toBe('ftp=215 lthr=185 weight=0 age=0 sex=- stored=missing persistence=saved')
  expect(pending.profile).toBe('ftp=280 lthr=175 weight=72 age=41 sex=f stored=missing persistence=pending')
  expect(saved.profile).toBe('ftp=280 lthr=175 weight=72 age=41 sex=f stored=current persistence=saved')
  expect(duplicate).toMatchObject({ save: 'Unchanged', options: { edited: false } })
  expect(cleared.profile).toBe('ftp=280 lthr=175 weight=0 age=0 sex=- stored=current persistence=saved')
  for (const row of [hidden, duplicate]) {
    expect(row).not.toHaveProperty('profile')
    expect(JSON.stringify(row)).not.toMatch(/"(rider|weight|weight_kg|age|age_years|sex)":/)
  }
})

test('an unsaved weight changes W/kg immediately and disappears at boot', () => {
  const [missing, weighted, changed, rebooted] = snapshots(`0 AUTO OFF
0 ACT
990 POWER 215
1000 SHOW
1010 PROFILE WEIGHT 70
1020 SHOW
1030 PROFILE WEIGHT 100
1040 SHOW
1100 BOOT
1110 POWER 215
1120 SHOW
`)
  expect(missing.watts_per_kg_tenths).toBeNull()
  expect(weighted).toMatchObject({ watts_per_kg_tenths: 31, avg_watts_per_kg_tenths: 31, kcal: 0 })
  expect(changed).toMatchObject({ watts_per_kg_tenths: 22, avg_watts_per_kg_tenths: 22, kcal: 0 })
  expect(rebooted).toMatchObject({ power_3s_w: 215, watts_per_kg_tenths: null, kcal: null })
})

test('invalid profile edits fail the trace', () => {
  for (const edit of ['WEIGHT 29', 'AGE 100', 'SEX 0', 'WEIGHT 70 70', 'FTP 601', 'LTHR 79']) {
    const run = fromStdin(`0 PROFILE ${edit}\n`)
    expect(run.exitCode).not.toBe(0)
    expect(run.stderr.toString()).toContain('invalid event')
  }
})
