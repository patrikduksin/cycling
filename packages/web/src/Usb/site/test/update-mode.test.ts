import { expect, test } from 'bun:test'
import * as Option from 'effect/Option'
import { Component } from 'effect/ui'
import { HtmlLocator } from 'effect/ui/html/testing'

import type { BrowserMsg } from '../../protocol/messages.ts'
import {
  Lease,
  Md5,
  type Op,
  type OpFailure,
  type OpOutcome,
} from '../../protocol/ops.ts'
import { ClearSession, SaveSession, SayBye, SendEntered } from '../command.ts'
import { DEMO_PARTITIONS } from '../dev/image.ts'
import { Message } from '../message.ts'
import type { Finished, Layout } from '../model.ts'
import { AGENT_GRACE_MS, IDLE_HOLD_MS } from '../policy.ts'
import {
  type Visitor,
  active,
  button,
  changed,
  connect,
  epoch,
  fromAgent,
  open,
  presence,
  receive,
  requestId,
  sent,
  stored,
  text,
} from './fixtures.ts'

const lease = Lease.make('0123456789abcdef')
const otherLease = Lease.make('fedcba9876543210')
const md5 = Md5.make('0123456789abcdef0123456789abcdef')
const enter = { _tag: 'Enter', lease } as const
const read = {
  _tag: 'Read',
  lease,
  region: { address: 0x10000, size: 0x200000 },
} as const
const write = {
  _tag: 'Write',
  lease,
  region: { address: 0x760000, size: 0x1e0000 },
  md5,
} as const
const digest = { _tag: 'Digest', lease, region: write.region } as const
const reboot = { _tag: 'Reboot', lease } as const
const released = { _tag: 'Released' } as const
const layout: Layout = {
  bootloader: 0,
  partitions: DEMO_PARTITIONS,
  bootSlot: Option.some('ota_0'),
}

const op = (page: Visitor, id: number, op: Op) =>
  fromAgent(page, { _tag: 'Op', id: requestId(id), op })
const finish = (page: Visitor, id: number, finished: Finished, attempt = 0) =>
  receive(
    page,
    'opRunner',
    Message.FinishedOp({ attempt, id: requestId(id), finished }),
  )
const answer = (id: number, outcome: OpOutcome): BrowserMsg => ({
  _tag: 'OpResult',
  id: requestId(id),
  outcome,
})
const refusal = (id: number, reason: OpFailure, detail = '') =>
  answer(id, { _tag: 'Failed', reason, detail })
const back = [changed(1, { _tag: 'Lost' }), changed(1, { _tag: 'Reacquiring' })]

const updateMode = (device = layout) => {
  const page = connect()
  presence(page, true)
  op(page, 1, enter)
    .expect(text('Your device is entering update mode.'))
    .toExist()
  receive(page, 'port', Message.EnteredFlasher({ layout: device })).resolve(
    sent(changed(1, { _tag: 'Flashing' })),
    Component.noop,
  )
  return finish(page, 1, { _tag: 'Entered' })
    .resolve(SendEntered.make({ id: requestId(1) }), Component.noop)
    .expect(button('Restart device'))
    .toBeEnabled()
    .expectNone()
}
const allow = (page: Visitor) =>
  page
    .click(button('Allow'))
    .resolve(
      SaveSession.make({ stored: { ...stored, writesAllowed: true } }),
      Component.noop,
    )

test('the visitor can decline a write, allow a later request and cancel a disconnect without stopping it', () => {
  const page = updateMode()
  op(page, 2, write)
    .expect(button('Not now'))
    .toBeEnabled()
    .expect(button('Restart device'))
    .toBeAbsent()
  expect(active(page, 'opRunner')).toBeUndefined()
  expect(active(page, 'opWaiting')).toBeDefined()
  expect(active(page, 'holdExpiry')).toBeUndefined()
  page
    .click(button('Not now'))
    .resolve(sent(refusal(2, 'notAllowed')), Component.noop)
    .expect(text('not allowed'))
    .toExist()
  op(page, 3, write).expect(button('Allow')).toBeEnabled()
  allow(page)
    .expect(text(/writing ota_1.*0%/))
    .toExist()
  const runner = active(page, 'opRunner')
  expect(runner).toBeDefined()
  page
    .click(button('Disconnect'))
    .expect(text(/leaves that slot incomplete/))
    .toExist()
    .expectNone()
    .click(button('Keep going'))
    .expect(button('Stop and disconnect'))
    .toBeAbsent()
  expect(active(page, 'opRunner')).toBe(runner)
  const written = { _tag: 'Written', md5 } as const
  finish(page, 3, written).resolve(sent(answer(3, written)), Component.noop)
  op(page, 4, write)
    .expect(button('Allow'))
    .toBeAbsent()
    .click(button('Disconnect'))
    .click(button('Stop and disconnect'))
    .resolve(SayBye, Message.SaidBye())
    .resolve(ClearSession, Component.noop)
    .expect(text('Session ended'))
    .toExist()
    .expectNone()
  expect(page.subscriptions).toEqual([])
})

test.each([
  [0x1000, /writing the bootloader/],
  [0x8000, /writing the partition table/],
  [0xd000, /writing otadata/],
  [0x10000, /writing ota_0/],
] as const)(
  'a write at %d warns the visitor that stopping can prevent boot',
  (address, warning) => {
    const page = updateMode()
    op(page, 2, { ...write, region: { address, size: 0x1000 } })
    allow(page)
      .click(button('Disconnect'))
      .expect(HtmlLocator.role('alertdialog', { name: 'Stop writing' }))
      .toHaveText(warning)
      .expect(text(/unable to start/))
      .toExist()
      .click(button('Keep going'))
      .expectNone()
  },
)

test('retries and queued commands do not duplicate writes, including when a result went missing', () => {
  const page = updateMode()
  op(page, 1, enter).resolve(
    SendEntered.make({ id: requestId(1) }),
    Component.noop,
  )
  op(page, 2, write)
  allow(page)
  const runner = active(page, 'opRunner')
  op(page, 2, write).expectNone()
  expect(active(page, 'opWaiting')).toBeUndefined()
  expect(active(page, 'opRunner')).toBe(runner)
  op(page, 2, { ...write, lease: otherLease }).resolve(
    sent(refusal(2, 'notEntered')),
    Component.noop,
  )
  op(page, 3, digest).expectNone()
  expect(active(page, 'opWaiting')).toBeDefined()
  op(page, 4, read).resolve(sent(refusal(4, 'busy')), Component.noop)
  const written = { _tag: 'Written', md5 } as const
  finish(page, 2, written)
    .resolve(sent(answer(2, written)), Component.noop)
    .expect(text(/checking ota_1/))
    .toExist()
  const next = active(page, 'opRunner')
  expect(next).not.toBe(runner)
  op(page, 2, write)
    .resolve(sent(answer(2, written)), Component.noop)
    .expectNone()
  expect(active(page, 'opRunner')).toBe(next)
  expect(active(page, 'opWaiting')).toBeUndefined()
})

test('a second developer takes over without resetting and stale results never advance the new operation', () => {
  const page = updateMode()
  const port = active(page, 'port')
  op(page, 2, { ...enter, lease: otherLease })
  finish(page, 2, { _tag: 'Entered' }).resolve(SendEntered, Component.noop)
  expect(active(page, 'port')).toBe(port)
  op(page, 3, read).resolve(sent(refusal(3, 'notEntered')), Component.noop)
  op(page, 4, { ...read, lease: otherLease })
  const progress = (id: number, done: number) =>
    receive(
      page,
      'opRunner',
      Message.ProgressedOp({ attempt: 0, id: requestId(id), done, total: 100 }),
    )
  progress(4, 51)
  progress(3, 98)
  const result = { _tag: 'Read', md5 } as const
  finish(page, 4, result, 7)
    .expect(text(/reading ota_0.*51%/))
    .toExist()
    .expectNone()
  finish(page, 4, result)
    .resolve(sent(answer(4, result)), Component.noop)
    .click(button('Restart device'))
    .resolve(sent(...back), Component.noop)
    .expect(text('by you'))
    .toExist()
    .expectNone()
})

test.each([read, write, digest, reboot])(
  'a console rejects $_tag before the developer has a hold',
  request => {
    const page = connect()
    op(page, 1, request).resolve(sent(refusal(1, 'notEntered')), Component.noop)
    op(page, 2, { _tag: 'Release', lease })
      .resolve(sent(answer(2, released)), Component.noop)
      .expect(text('open at 115200'))
      .toExist()
      .expectNone()
    expect(active(page, 'opRunner')).toBeUndefined()
  },
)

test.each(['portLost', 'chipError', 'stopped'] as const)(
  'after %s a queued request is refused and the console reconnects',
  reason => {
    const page = updateMode()
    op(page, 2, read)
    op(page, 3, digest)
    const replies = [refusal(2, reason), refusal(3, 'notEntered'), ...back]
    if (reason === 'portLost')
      receive(page, 'flasherLost', Message.LostPort({ attempt: 0 }))
    else if (reason === 'chipError')
      finish(page, 2, { _tag: 'Failed', reason, detail: '' })
    else {
      op(page, 4, { _tag: 'Release', lease: otherLease })
      replies.unshift(answer(4, released))
    }
    page
      .resolve(sent(...replies), Component.noop)
      .expect(text('reconnecting'))
      .toExist()
    expect(active(page, 'opRunner')).toBeUndefined()
    receive(page, 'port', Message.OpenedPort())
      .resolve(sent(changed(2, open)), Component.noop)
      .resolve(
        SaveSession.make({ stored: { ...stored, epoch: epoch(2) } }),
        Component.noop,
      )
      .expect(text('open at 115200'))
      .toExist()
      .expectNone()
  },
)

test.each(['portLost', 'entryFailed', 'unsupportedChip'] as const)(
  'entry failure %s releases the device and retries only a lost port',
  reason => {
    const page = connect()
    op(page, 1, enter)
    const failure = Message.FailedEntry({ reason, detail: 'unavailable' })
    if (reason === 'portLost') {
      receive(page, 'port', failure).expectNone()
      expect(active(page, 'port')).toContain('noReset')
    }
    receive(page, 'port', failure)
      .resolve(
        sent(
          refusal(
            1,
            reason === 'unsupportedChip' ? reason : 'entryFailed',
            'unavailable',
          ),
          ...back,
        ),
        Component.noop,
      )
      .expect(text('reconnecting'))
      .toExist()
    op(page, 2, enter).expectNone()
    receive(
      page,
      'port',
      Message.FailedPort({ reason: 'reacquireTimeout' }),
    ).resolve(
      sent(
        changed(1, { _tag: 'Failed', reason: 'reacquireTimeout' }),
        refusal(2, 'entryFailed'),
      ),
      Component.noop,
    )
    op(page, 3, enter)
      .resolve(sent(refusal(3, 'entryFailed')), Component.noop)
      .expect(button('Choose device again'))
      .toBeEnabled()
      .expectNone()
  },
)

test.each(['reset', 'reply'] as const)(
  'when %s arrives first during reboot, the next entry waits until the port returns',
  first => {
    const page = updateMode()
    op(page, 2, reboot)
    op(page, 3, enter)
    const result = { _tag: 'Rebooting' } as const
    if (first === 'reset')
      receive(page, 'flasherLost', Message.LostPort({ attempt: 0 }))
    else finish(page, 2, result)
    page
      .resolve(sent(answer(2, result), ...back), Component.noop)
      .expect(text('reconnecting'))
      .toExist()
    receive(page, 'port', Message.OpenedPort())
      .resolve(sent(changed(2, open)), Component.noop)
      .resolve(
        SaveSession.make({ stored: { ...stored, epoch: epoch(2) } }),
        Component.noop,
      )
      .expect(text('Your device is entering update mode.'))
      .toExist()
      .expectNone()
  },
)

test('a developer can return during the grace period, but idle holds eventually give the console back', () => {
  const page = updateMode()
  op(page, 2, read)
  presence(page, false)
  expect(active(page, 'holdExpiry')).toBeUndefined()
  const result = { _tag: 'Read', md5 } as const
  finish(page, 2, result).resolve(sent(answer(2, result)), Component.noop)
  expect(active(page, 'holdExpiry')).toContain(String(AGENT_GRACE_MS))
  presence(page, true)
  const expire = (after: number, owner = lease) =>
    receive(
      page,
      'holdExpiry',
      Message.ExpiredHold({ attempt: 0, lease: owner, after }),
    )
  expire(AGENT_GRACE_MS).expectNone()
  expire(IDLE_HOLD_MS, otherLease).expectNone()
  expire(IDLE_HOLD_MS)
    .resolve(sent(...back), Component.noop)
    .expect(text('reconnecting'))
    .toExist()
    .expectNone()
})

test('a consent prompt expires when the developer disappears and never starts the write', () => {
  const page = updateMode()
  op(page, 2, write)
  presence(page, false)
  receive(
    page,
    'holdExpiry',
    Message.ExpiredHold({ attempt: 0, lease, after: AGENT_GRACE_MS }),
  )
    .resolve(sent(refusal(2, 'stopped'), ...back), Component.noop)
    .expect(button('Allow'))
    .toBeAbsent()
    .expectNone()
  expect(active(page, 'opRunner')).toBeUndefined()
})
