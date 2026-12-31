import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Queue from 'effect/Queue'
import type * as Scope from 'effect/Scope'
import * as Stream from 'effect/Stream'
import { TestClock } from 'effect/testing'
import { Component } from 'effect/ui'
import { HtmlPlay } from 'effect/ui/html/testing'
import { TestHost } from 'effect/ui/testing'

import type { Binary } from '../../protocol/frames.ts'
import type { BrowserMsg, ToBrowser } from '../../protocol/messages.ts'
import { Lease, type Op } from '../../protocol/ops.ts'
import type { RelayEvent } from '../../protocol/socket.ts'
import { UsbPage } from '../UsbPage.ts'
import { commands } from '../command.ts'
import { GrantedPort } from '../dev/fake.ts'
import { demoFlash } from '../dev/image.ts'
import { DEMO_CHIP, memorySession } from '../dev/memorySession.ts'
import { Bridge } from '../handles.ts'
import type { Adapters, SerialLink } from '../links.ts'
import type { Flags } from '../model.ts'
import { descriptor, identity, requestId, welcomeFlags } from './fixtures.ts'

export const run = <E>(
  story: Effect.Effect<void, E, Scope.Scope | TestHost.TestHost>,
) =>
  story.pipe(
    Effect.scoped,
    Effect.provide(
      TestHost.layer().pipe(Layer.provideMerge(TestClock.layer())),
    ),
    Effect.runPromise,
  )

export const lease = Lease.make('0123456789abcdef')

/** Mount the page with real commands and subscriptions. Only the device and the relay are in memory. */
export const mount = (
  options: {
    readonly flags?: Flags
    readonly serial?: Adapters['serial']
    readonly relay?: Adapters['relay']
    readonly link?: SerialLink
    readonly closing?: Effect.Effect<void>
    readonly flash?: Uint8Array
    readonly bootloaderOffset?: number
    readonly bytesPerSecond?: number
    readonly digestMs?: number
    readonly family?: typeof DEMO_CHIP.family
  } = {},
) =>
  Effect.gen(function* () {
    const incoming = yield* Queue.unbounded<RelayEvent<ToBrowser>>()
    const outgoing: Array<BrowserMsg | Binary> = []
    const calls: string[] = []
    const flash = options.flash ?? demoFlash()
    const memory = yield* memorySession({
      flash,
      chip: { ...DEMO_CHIP, family: options.family ?? DEMO_CHIP.family },
      bytesPerSecond: options.bytesPerSecond ?? Infinity,
      digestMs: options.digestMs ?? 0,
      pieceBytes: 64 * 1024,
    })
    const adapters: Adapters = {
      serial: options.serial ?? {
        choose: Effect.succeed(identity),
        acquire: () =>
          Effect.acquireRelease(
            Effect.sync(() => {
              calls.push('open console')
              return (
                options.link ?? {
                  input: Stream.never,
                  write: () => Effect.void,
                }
              )
            }),
            () =>
              Effect.gen(function* () {
                calls.push('closing console')
                if (options.closing) yield* options.closing
                calls.push('closed console')
              }),
          ),
        granted: () =>
          Effect.sync(() => {
            calls.push('grant flasher')
            return new GrantedPort()
          }),
      },
      flasher: {
        open: () =>
          Effect.acquireRelease(
            Effect.succeed({
              ...memory.session,
              bootloaderOffset: options.bootloaderOffset ?? 0,
            }),
            () =>
              Effect.sync(() => {
                calls.push('closed flasher')
              }),
          ),
      },
      usb: { request: Effect.succeed(descriptor) },
      relay:
        options.relay ??
        Option.some({
          dial: () =>
            Effect.succeed({
              events: Stream.fromQueue(incoming),
              send: item =>
                Effect.sync(() => {
                  outgoing.push(item)
                  return true
                }),
            }),
        }),
    }
    const app = UsbPage.pipe(
      Component.provide(
        commands.pipe(Layer.provideMerge(Bridge.live(adapters))),
      ),
    )
    const play = yield* HtmlPlay.make(app, options.flags ?? welcomeFlags())
    const send = (event: RelayEvent<ToBrowser>) =>
      Queue.offer(incoming, event).pipe(Effect.andThen(TestHost.settle))
    const request = (id: number, op: Op) =>
      send({ _tag: 'Control', message: { _tag: 'Op', id: requestId(id), op } })
    return { play, send, request, outgoing, calls, memory, flash }
  })
