import * as Option from 'effect/Option'
import * as Schema from 'effect/Schema'
import { Component } from 'effect/ui'
import { HtmlLocator, HtmlScene } from 'effect/ui/html/testing'
import { Locator } from 'effect/ui/testing'

import { SerialIdentity, UsbDescriptor } from '../../protocol/device.ts'
import { Baud, Code, Epoch, OwnerKey, RequestId } from '../../protocol/ids.ts'
import type {
  BrowserMsg,
  PortState,
  ToBrowser,
} from '../../protocol/messages.ts'
import { UsbPage } from '../UsbPage.ts'
import { ChooseSerial, SaveSession, SendControl } from '../command.ts'
import { Message } from '../message.ts'
import type { Flags, Session } from '../model.ts'

export const identity = Schema.decodeSync(SerialIdentity)({
  vendorId: 0x303a,
  productId: 0x1001,
})

export const otherIdentity = Schema.decodeSync(SerialIdentity)({
  vendorId: 0x10c4,
  productId: 0xea60,
})

export const session: Session = {
  code: Schema.decodeSync(Code)('7KQM4XP2'),
  ownerKey: Schema.decodeSync(OwnerKey)('AAAAAAAAAAAAAAAAAAAAAA'),
}

export const nextSession: Session = {
  code: Schema.decodeSync(Code)('0123456Z'),
  ownerKey: Schema.decodeSync(OwnerKey)('BBBBBBBBBBBBBBBBBBBBBB'),
}

export const descriptor = Schema.decodeSync(UsbDescriptor)({
  vendorId: 0x22d9,
  productId: 0x2765,
  usbVersion: '2.0.0',
  deviceClass: 6,
  deviceSubclass: 1,
  deviceProtocol: 1,
  deviceVersion: '4.1.0',
})

export const epoch = Schema.decodeSync(Epoch)
export const requestId = Schema.decodeSync(RequestId)
export const baud = Schema.decodeSync(Baud)

export const welcomeFlags = (
  patch: Partial<Flags['environment']> = {},
): Flags => ({
  environment: {
    hasWebSerial: true,
    hasWebUsb: true,
    isSecureContext: true,
    relayConfigured: true,
    ...patch,
  },
  stored: Option.none(),
})

export type Visitor = HtmlScene.Steps<typeof UsbPage>
export const button = (name: string) => HtmlLocator.role('button', { name })
export const { text } = Locator
export const start = (flags = welcomeFlags()) => HtmlScene.start(UsbPage, flags)

export const active = (page: Visitor, name: string) =>
  page.subscriptions.find(key => key.startsWith(`${name}:`))

export const receive = (page: Visitor, name: string, message: Message) => {
  const key = active(page, name)
  if (key === undefined) throw new Error(`Inactive subscription: ${name}`)
  return page.subscription(key, message)
}

export const fromAgent = (page: Visitor, message: ToBrowser) =>
  receive(page, 'relayToDevice', Message.ReceivedFromRelay({ message }))

export const sent = (...messages: ReadonlyArray<BrowserMsg>) =>
  SendControl.make({ messages })

export const changed = (n: number, state: PortState): BrowserMsg => ({
  _tag: 'PortChanged',
  status: { epoch: epoch(n), state },
})

export const stored = {
  session,
  identity,
  baud: baud(115_200),
  epoch: epoch(1),
  writesAllowed: false,
}
export const announced: BrowserMsg = {
  _tag: 'DeviceAnnounced',
  device: { _tag: 'serial', identity },
}
export const open = { _tag: 'Open', baud: 115_200 } as const

export const connect = (page = start()) => {
  page
    .click(button('Connect device'))
    .expect(button('Connect device'))
    .toBeDisabled()
    .resolve(ChooseSerial, Message.ChoseSerial({ identity, session }))
    .resolve(
      SaveSession.make({ stored: { ...stored, epoch: epoch(0) } }),
      Component.noop,
    )
    .expect(text('7KQM-4XP2'))
    .toExist()
  receive(page, 'relay', Message.JoinedRelay()).resolve(
    sent(announced, changed(0, { _tag: 'Opening' })),
    Component.noop,
  )
  return receive(page, 'port', Message.OpenedPort())
    .resolve(sent(changed(1, open)), Component.noop)
    .resolve(SaveSession.make({ stored }), Component.noop)
    .expectNone()
    .expect(text('open at 115200'))
    .toExist()
}

export const presence = (page: Visitor, present: boolean) =>
  fromAgent(page, { _tag: 'PeerPresence', role: 'agent', present })
