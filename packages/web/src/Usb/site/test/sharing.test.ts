import { expect, test } from 'bun:test'
import * as Option from 'effect/Option'
import { Component } from 'effect/ui'
import { HtmlLocator } from 'effect/ui/html/testing'
import { Locator } from 'effect/ui/testing'

import { Lease } from '../../protocol/ops.ts'
import { describeUsbDevice } from '../adapters/usb.ts'
import {
  ChooseSerial,
  ChooseSerialAgain,
  ChooseUsb,
  ClearSession,
  CopyCode,
  MintSession,
  SaveSession,
  SayBye,
  WaitRelayRetry,
} from '../command.ts'
import { Message } from '../message.ts'
import { MONITOR } from '../monitor.ts'
import { parseRelayBase } from '../policy.ts'
import {
  active,
  announced,
  button,
  changed,
  connect,
  descriptor,
  epoch,
  fromAgent,
  nextSession,
  open,
  otherIdentity,
  presence,
  receive,
  requestId,
  sent,
  session,
  start,
  stored,
  text,
  welcomeFlags,
} from './fixtures.ts'

test.each([
  [
    { isSecureContext: false, hasWebSerial: false },
    'Sharing a device needs https.',
  ],
  [
    { hasWebSerial: false, relayConfigured: false },
    'This browser cannot share a USB device.',
  ],
  [
    { relayConfigured: false },
    'This build has no relay address (VITE_RELAY_URL).',
  ],
] as const)(
  'a visitor resuming with %p sees the first action they can take',
  (patch, notice) => {
    const page = start({ ...welcomeFlags(patch), stored: Option.some(stored) })
    page
      .expect(text(notice))
      .toExist()
      .expect(button('Connect device'))
      .toBeAbsent()
      .expectNone()
    expect(page.subscriptions).toEqual([])
  },
)

test.each([undefined, '', '   ', 'relay.test', 'ftp://relay.test'])(
  'a missing or unusable relay address %p prevents sharing',
  raw => {
    const flags = welcomeFlags({
      relayConfigured: Option.isSome(parseRelayBase(raw)),
    })
    start(flags)
      .expect(text('Not configured'))
      .toExist()
      .expect(button('Connect device'))
      .toBeAbsent()
  },
)

test('the visitor cancels, retries after a refused port, copies the code, and ends access', () => {
  const page = start(welcomeFlags({ hasWebUsb: false }))
  page
    .expect(button('Not a serial port?'))
    .toBeAbsent()
    .click(button('Connect device'))
    .resolve(ChooseSerial, Message.CancelledChooser())
    .expect(HtmlLocator.role('alert'))
    .toBeAbsent()
    .click(button('Connect device'))
    .resolve(ChooseSerial, Message.FailedChooser({ reason: 'No USB ids' }))
    .expect(HtmlLocator.role('alert'))
    .toHaveText('No USB ids')
  connect(page)
    .expect(HtmlLocator.role('alert'))
    .toBeAbsent()
    .click(button('Copy code'))
    .resolve(CopyCode.make({ text: '7KQM-4XP2' }), Component.noop)
    .click(button('Copy code'))
    .resolve(CopyCode, Message.CopiedCode())
    .expect(button('Copied'))
    .toExist()
  presence(page, true).expect(text('connected')).toHaveCount(2)
  presence(page, false).expect(text('waiting')).toExist()
  page.click(button('Disconnect')).expect(button('Disconnect')).toBeDisabled()
  expect(active(page, 'port')).toBeDefined()
  expect(active(page, 'relay')).toBeDefined()
  page
    .resolve(SayBye, Message.SaidBye())
    .resolve(ClearSession, Component.noop)
    .expect(text('You disconnected. The developer has no access now.'))
    .toExist()
    .click(button('Start over'))
    .expect(button('Connect device'))
    .toBeEnabled()
    .expectNone()
  expect(page.subscriptions).toEqual([])
})

test.each([
  [6, 'Still Image'],
  [0xff, 'Vendor Specific'],
  [0x77, 'Class 119'],
] as const)(
  'sharing USB class %d sends only the public descriptor and refuses serial access',
  (deviceClass, label) => {
    const phone = {
      vendorId: 0x22d9,
      productId: 0x2765,
      usbVersionMajor: 2,
      usbVersionMinor: 0,
      usbVersionSubminor: 0,
      deviceClass,
      deviceSubclass: 1,
      deviceProtocol: 1,
      deviceVersionMajor: 4,
      deviceVersionMinor: 1,
      deviceVersionSubminor: 0,
      serialNumber: 'not-public',
      manufacturerName: null,
      productName: 'x'.repeat(200),
    }
    const device = describeUsbDevice(phone)
    const expected = { ...descriptor, deviceClass, productName: 'x'.repeat(64) }
    expect(device).toEqual(expected)
    const page = start()
      .click(button('Not a serial port?'))
      .resolve(ChooseUsb, Message.ChoseUsb({ descriptor: device, session }))
      .expectNone()
    receive(page, 'relay', Message.JoinedRelay())
      .resolve(
        sent({
          _tag: 'DeviceAnnounced',
          device: { _tag: 'usb', descriptor: expected },
        }),
        Component.noop,
      )
      .expect(text(`22d9:2765, ${label}`))
      .toExist()
      .expect(text(/description. No data flows/))
      .toExist()
    expect(active(page, 'port')).toBeUndefined()
    const lease = Lease.make('0123456789abcdef')
    fromAgent(page, {
      _tag: 'Op',
      id: requestId(1),
      op: { _tag: 'Enter', lease },
    }).resolve(
      sent({
        _tag: 'OpResult',
        id: requestId(1),
        outcome: { _tag: 'Failed', reason: 'notEntered', detail: '' },
      }),
      Component.noop,
    )
    fromAgent(page, {
      _tag: 'Op',
      id: requestId(2),
      op: { _tag: 'Release', lease },
    })
      .resolve(
        sent({
          _tag: 'OpResult',
          id: requestId(2),
          outcome: { _tag: 'Released' },
        }),
        Component.noop,
      )
      .expectNone()
  },
)

test('an unplugged device comes back once, then the visitor switches to a new board', () => {
  const page = connect()
  const unplug = (attempt: number, n: number) =>
    receive(page, 'deviceToRelay', Message.LostPort({ attempt }))
      .resolve(
        sent(changed(n, { _tag: 'Lost' }), changed(n, { _tag: 'Reacquiring' })),
        Component.noop,
      )
      .expect(text('reconnecting'))
      .toExist()
  unplug(0, 1)
  expect(active(page, 'deviceToRelay')).toBeUndefined()
  receive(page, 'port', Message.OpenedPort())
    .resolve(sent(changed(2, open)), Component.noop)
    .resolve(
      SaveSession.make({ stored: { ...stored, epoch: epoch(2) } }),
      Component.noop,
    )
  receive(page, 'deviceToRelay', Message.LostPort({ attempt: 0 }))
    .expectNone()
    .expect(button('Choose device again'))
    .toBeAbsent()
  unplug(1, 2)
  receive(page, 'port', Message.FailedPort({ reason: 'reacquireTimeout' }))
    .resolve(
      sent(changed(2, { _tag: 'Failed', reason: 'reacquireTimeout' })),
      Component.noop,
    )
    .expect(text('did not come back'))
    .toExist()
  expect(active(page, 'port')).toBeUndefined()
  const replacement = { ...stored, identity: otherIdentity }
  page
    .click(button('Choose device again'))
    .resolve(
      ChooseSerialAgain,
      Message.ChoseSerialAgain({ identity: otherIdentity }),
    )
    .resolve(
      sent(
        {
          _tag: 'DeviceAnnounced',
          device: { _tag: 'serial', identity: otherIdentity },
        },
        changed(2, { _tag: 'Opening' }),
      ),
      Component.noop,
    )
    .resolve(
      SaveSession.make({ stored: { ...replacement, epoch: epoch(2) } }),
      Component.noop,
    )
  receive(page, 'port', Message.OpenedPort())
    .resolve(sent(changed(3, open)), Component.noop)
    .resolve(
      SaveSession.make({ stored: { ...replacement, epoch: epoch(3) } }),
      Component.noop,
    )
    .expect(text('USB 10c4:ea60'))
    .toExist()
    .expect(text('open at 115200'))
    .toExist()
    .expectNone()
})

test('relay outages back off, keep the same device, and ignore late close notices', () => {
  const page = connect()
  const port = active(page, 'port')
  receive(
    page,
    'relayToDevice',
    Message.ClosedRelay({ attempt: 0, code: 1006 }),
  )
    .expect(text('reconnecting'))
    .toExist()
  expect(active(page, 'relay')).toBeUndefined()
  page.resolve(
    WaitRelayRetry.make({ attempt: 0, delayMs: 500 }),
    Message.RetryRelayDue({ attempt: 0 }),
  )
  receive(page, 'relay', Message.FailedDialRelay()).resolve(
    WaitRelayRetry.make({ attempt: 1, delayMs: 1000 }),
    Message.RetryRelayDue({ attempt: 1 }),
  )
  receive(page, 'relay', Message.JoinedRelay()).resolve(
    sent(announced, changed(1, open)),
    Component.noop,
  )
  receive(
    page,
    'relayToDevice',
    Message.ClosedRelay({ attempt: 1, code: 4408 }),
  )
    .expectNone()
    .expect(text('connected'))
    .toExist()
  expect(active(page, 'port')).toBe(port)
})

test('a code collision replaces the copied code and resets write consent', () => {
  const page = start({
    ...welcomeFlags(),
    stored: Option.some({ ...stored, writesAllowed: true }),
  })
  receive(page, 'relay', Message.JoinedRelay())
    .resolve(
      sent(announced, changed(1, { _tag: 'Reacquiring' })),
      Component.noop,
    )
    .click(button('Copy code'))
    .resolve(CopyCode, Message.CopiedCode())
  receive(
    page,
    'relayToDevice',
    Message.ClosedRelay({ attempt: 1, code: 4409 }),
  )
    .resolve(MintSession, Message.MintedSession({ session: nextSession }))
    .resolve(
      SaveSession.make({ stored: { ...stored, session: nextSession } }),
      Component.noop,
    )
    .expect(text('0123-456Z'))
    .toExist()
    .expect(button('Copy code'))
    .toBeEnabled()
    .click(button('Disconnect'))
    .resolve(ClearSession, Component.noop)
    .expectNone()
  expect(page.subscriptions).toEqual([])
})

test.each([
  [4000, /You disconnected/],
  [4001, /offline too long/],
  [4408, /timed out/],
  [4410, /Another tab/],
  [4401, /refused/],
  [4404, /refused/],
  [4426, /out of date/],
  [4429, /Too many sessions/],
  [1008, /disagreed/],
] as const)(
  'relay close %d explains why access ended and forgets the session',
  (code, reason) => {
    const page = connect()
    receive(page, 'relayToDevice', Message.ClosedRelay({ attempt: 0, code }))
      .resolve(ClearSession, Component.noop)
      .expect(text(reason))
      .toExist()
      .expect(button('Start over'))
      .toBeEnabled()
      .expectNone()
    expect(page.subscriptions).toEqual([])
  },
)

test('the monitor shows both directions, clips large samples and keeps totals when older rows disappear', () => {
  const page = connect()
  const input = (bytes: Uint8Array) =>
    receive(
      page,
      'deviceToRelay',
      Message.Traffic({ direction: 'fromDevice', bytes, dropped: 0 }),
    )
  input(Uint8Array.of(0x48, 0x69, 10, 0, 255, 13))
    .expect(text('48 69 0a 00 ff 0d'))
    .toExist()
    .expect(text('Hi····'))
    .toExist()
  receive(
    page,
    'relayToDevice',
    Message.Traffic({
      direction: 'toDevice',
      bytes: new Uint8Array(MONITOR.rowBytes + 10).fill(65),
      dropped: 1,
    }),
  )
    .expect(text('+10 more bytes'))
    .toExist()
    .expect(text('OUT'))
    .toExist()
  receive(
    page,
    'relayToDevice',
    Message.Traffic({
      direction: 'toDevice',
      bytes: new Uint8Array(0),
      dropped: 7,
    }),
  )
    .expect(text('8 B'))
    .toExist()
    .expect(Locator.className('row'))
    .toHaveCount(2)
  for (let i = 0; i < MONITOR.maxRows; i++) input(Uint8Array.of(i))
  page
    .expect(Locator.className('row'))
    .toHaveCount(MONITOR.maxRows)
    .expect(text('Hi····'))
    .toBeAbsent()
    .expect(text('106 B'))
    .toExist()
    .expectNone()
})
