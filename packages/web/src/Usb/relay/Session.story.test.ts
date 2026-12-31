import { expect, test } from 'bun:test'

import { CloseCode } from '../protocol/wire.ts'
import type { SessionRecord } from './SessionRecord.ts'
import { type Action, decide, type Event } from './decide.ts'

const minute = 60_000
const visitor = {
  _tag: 'BrowserUpgrade',
  ownerKeyHash: 'a'.repeat(64),
} as const
const technician = { _tag: 'AgentUpgrade' } as const
const disconnect = { _tag: 'Closed', role: 'browser' } as const
const alarm = { _tag: 'Alarm' } as const

function session() {
  let record: SessionRecord | null = null
  let browser = false
  let agent = false
  return (minutes: number, event: Event) => {
    if (event._tag === 'Closed') browser = false
    const next = decide(
      { record, presence: { browser, agent } },
      event,
      minutes * minute,
    )
    record = next.record
    if (event._tag === 'BrowserUpgrade') browser = true
    if (event._tag === 'AgentUpgrade') agent = true
    return next.actions
  }
}

const ends = (code: CloseCode): readonly Action[] => [
  { _tag: 'Close', who: { _tag: 'Everyone' }, code },
  { _tag: 'ClearAlarm' },
]

test('a brief browser outage preserves the pairing, leaving for five minutes ends it', () => {
  const at = session()
  at(0, visitor)
  at(1, technician)
  at(2, disconnect)
  expect(at(6, visitor)).toContainEqual(
    expect.objectContaining({
      message: expect.objectContaining({
        snapshot: expect.objectContaining({ agentPresent: true }),
      }),
    }),
  )
  expect(at(7, alarm)).toEqual([{ _tag: 'SetAlarm', at: 121 * minute }])
  at(8, disconnect)
  expect(at(13, alarm)).toEqual(ends(CloseCode.visitorGone))
  expect(at(14, alarm)).toEqual([])
})

test('reloading cannot keep an unclaimed code alive and even active support ends after six hours', () => {
  const waiting = session()
  waiting(0, visitor)
  waiting(14, visitor)
  expect(waiting(15, alarm)).toEqual(ends(CloseCode.expired))
  const paired = session()
  paired(0, visitor)
  for (const time of [1, 100, 200, 300]) paired(time, technician)
  expect(paired(359, alarm)).toEqual([{ _tag: 'SetAlarm', at: 360 * minute }])
  expect(paired(360, alarm)).toEqual(ends(CloseCode.expired))
})
