import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Socket from 'effect/socket/Socket'
import { Component } from 'effect/ui'
import { BrowserHost } from 'effect/ui/html'

import { open } from '../flasher/Flasher.ts'
import { UsbPage } from './UsbPage.ts'
import { browserRelay } from './adapters/relay.ts'
import { makeWebSerial } from './adapters/serial.ts'
import { webUsb } from './adapters/usb.ts'
import { commands } from './command.ts'
import { Bridge } from './handles.ts'
import type { Adapters } from './links.ts'
import type { Environment } from './model.ts'
import { parseRelayBase } from './policy.ts'
import { readStoredSession } from './storage.ts'

const relayBase = parseRelayBase(import.meta.env.VITE_RELAY_URL)

/** Dev-only switches: `?fake` swaps in a fake device and relay, `?unsupported` shows the Safari screen. */
const devQuery = import.meta.env.DEV
  ? new URLSearchParams(location.search)
  : undefined

const realAdapters: Adapters = {
  serial: makeWebSerial(),
  flasher: { open },
  usb: webUsb,
  relay: Option.map(relayBase, base =>
    browserRelay({
      base,
      webSocket: Socket.layerWebSocketConstructorGlobal,
    }),
  ),
}

const loadAdapters = async (): Promise<Adapters> => {
  if (devQuery?.has('fake')) {
    const { fakeAdapters } = await import('./dev/fake.ts')
    return fakeAdapters(devQuery.get('fake'))
  }
  return realAdapters
}

const readEnvironment = (adapters: Adapters): Environment => {
  const fake = devQuery?.has('fake') === true
  return {
    hasWebSerial:
      devQuery?.has('unsupported') === true
        ? false
        : fake || 'serial' in navigator,
    hasWebUsb: fake || 'usb' in navigator,
    isSecureContext: window.isSecureContext,
    relayConfigured: Option.isSome(adapters.relay),
  }
}

const adapters = await loadAdapters()

const flags = readStoredSession.pipe(
  Effect.map(stored => ({ environment: readEnvironment(adapters), stored })),
)

const root = document.getElementById('root')
if (root) {
  const app = UsbPage.pipe(
    Component.provide(commands.pipe(Layer.provideMerge(Bridge.live(adapters)))),
  )
  flags.pipe(
    Effect.flatMap(props => Layer.launch(BrowserHost.mount(app, props, root))),
    Effect.runFork,
  )
}
