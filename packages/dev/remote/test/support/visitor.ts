import * as Effect from 'effect/Effect'
import * as Match from 'effect/Match'
import * as Queue from 'effect/Queue'
import * as Ref from 'effect/Ref'
import * as Schedule from 'effect/Schedule'
import { createHash } from 'node:crypto'

import {
  assemble,
  assembled,
  emptyAssembly,
  type Frame,
  opDataFrames,
} from '../../../../web/src/Usb/protocol/frames.ts'
import { Epoch, type RequestId } from '../../../../web/src/Usb/protocol/ids.ts'
import { type AgentMsg } from '../../../../web/src/Usb/protocol/messages.ts'
import {
  Mac,
  Md5,
  type Op,
  type OpFailure,
  type OpOutcome,
} from '../../../../web/src/Usb/protocol/ops.ts'
import type { FakeRelay } from './fakeRelay.ts'

export const FAKE_MAC = Mac.make('020000a1b2c3')
const FLASH_BYTES = 4 * 1024 * 1024

export const md5 = (bytes: Uint8Array) =>
  Md5.make(createHash('md5').update(bytes).digest('hex'))

/**
 * Plays the visitor's page behind the fake relay: a 4 MiB flash in memory,
 * answering every op the agent sends, and answering a resent id again as the
 * page does. On the first op of its kind, `drops` closes the agent's socket
 * before the op runs, `losesAnswerOf` runs the op and closes the socket in
 * place of its answer, and `refuses` answers Failed with that reason.
 */
export const fakePage = (
  relay: FakeRelay,
  options: {
    readonly drops?: Op['_tag']
    readonly losesAnswerOf?: Op['_tag']
    readonly refuses?: { readonly op: Op['_tag']; readonly reason: OpFailure }
  } = {},
) =>
  Effect.gen(function* () {
    const flash = new Uint8Array(FLASH_BYTES).map((_, i) => (i * 31) & 0xff)
    const ops = yield* Ref.make<ReadonlyArray<Op>>([])
    const uploads = new Map<RequestId, ReturnType<typeof emptyAssembly>>()
    const pending = new Map<RequestId, Extract<Op, { _tag: 'Write' }>>()
    const kinds = new Map<RequestId, Op['_tag']>()
    const answered = new Map<RequestId, OpOutcome>()
    const firsts = new Set<string>()
    let writes = 0

    const first = (option: string) =>
      !firsts.has(option) && !!firsts.add(option)

    const answer = (id: RequestId, outcome: OpOutcome) =>
      Effect.suspend(() => {
        answered.set(id, outcome)
        return kinds.get(id) === options.losesAnswerOf && first('losesAnswerOf')
          ? relay.closeAgent(1011)
          : relay.browser({ _tag: 'OpResult', id, outcome })
      })

    const finishWrite = (id: RequestId) =>
      Effect.gen(function* () {
        const op = pending.get(id)
        const upload = uploads.get(id)
        if (op === undefined || upload === undefined) return
        if (upload.received < op.region.size) return
        const bytes = assembled(upload)
        flash.set(bytes, op.region.address)
        writes += 1
        pending.delete(id)
        yield* answer(id, { _tag: 'Written', md5: md5(bytes) })
      })

    const onOp = (id: RequestId, op: Op) =>
      Effect.gen(function* () {
        yield* Ref.update(ops, all => [...all, op])
        kinds.set(id, op._tag)
        const already = answered.get(id)
        if (already !== undefined) {
          return yield* relay.browser({
            _tag: 'OpResult',
            id,
            outcome: already,
          })
        }
        if (op._tag === options.drops && first('drops')) {
          return yield* relay.closeAgent(1011)
        }
        if (op._tag === options.refuses?.op && first('refuses')) {
          return yield* relay.browser({
            _tag: 'OpResult',
            id,
            outcome: {
              _tag: 'Failed',
              reason: options.refuses.reason,
              detail: '',
            },
          })
        }
        return yield* Match.value(op).pipe(
          Match.tagsExhaustive({
            Enter: () =>
              answer(id, {
                _tag: 'Entered',
                chip: {
                  mac: FAKE_MAC,
                  family: 'ESP32',
                  model: 'ESP32-D0WD-V3',
                  revision: '3',
                  features: ['Wi-Fi', 'BT', 'Dual Core'],
                  crystalMhz: 40,
                  flash: {
                    manufacturer: 0xc8,
                    device: 0x4016,
                    bytes: 0x400000,
                  },
                  usb: { vendorId: 0x1a86, productId: 0x7523 },
                  security: { _tag: 'Unknown' },
                },
              }),
            Read: ({ region: { address, size } }) =>
              Effect.gen(function* () {
                const bytes = flash.subarray(address, address + size)
                yield* relay.browser({
                  _tag: 'OpProgress',
                  id,
                  done: 0,
                  total: size,
                })
                for (const frame of opDataFrames(id, bytes)) {
                  yield* relay.sendBinary(frame)
                }
                yield* answer(id, { _tag: 'Read', md5: md5(bytes) })
              }),
            Write: write =>
              Effect.suspend(() => {
                pending.set(id, write)
                if (!uploads.has(id)) {
                  uploads.set(id, emptyAssembly(write.region.size))
                }
                return finishWrite(id)
              }),
            Digest: ({ region: { address, size } }) =>
              answer(id, {
                _tag: 'Digest',
                md5: md5(flash.subarray(address, address + size)),
              }),
            Reboot: () =>
              Effect.gen(function* () {
                yield* answer(id, { _tag: 'Rebooting' })
                yield* relay.browser({
                  _tag: 'PortChanged',
                  status: { epoch: Epoch.make(1), state: { _tag: 'Lost' } },
                })
                yield* Effect.sleep('50 millis')
                yield* relay.browser({
                  _tag: 'PortChanged',
                  status: {
                    epoch: Epoch.make(2),
                    state: { _tag: 'Open', baud: 115200 },
                  },
                })
                yield* relay.sendBytes(
                  new TextEncoder().encode(
                    'ESP-ROM:esp32s3-20210327\r\nboot ok\r\n',
                  ),
                )
              }),
            Release: () => answer(id, { _tag: 'Released' }),
          }),
        )
      })

    const onFrame = (frame: Frame<AgentMsg>) =>
      Effect.gen(function* () {
        if (frame._tag === 'Control')
          return yield* onOp(frame.message.id, frame.message.op)
        if (frame._tag !== 'OpData') return
        const upload =
          uploads.get(frame.id) ?? emptyAssembly(Number.MAX_SAFE_INTEGER)
        const next = assemble(upload, frame)
        if (next._tag === 'Some') uploads.set(frame.id, next.value)
        yield* finishWrite(frame.id)
      })

    yield* Effect.forkScoped(
      Effect.forever(Queue.take(relay.received).pipe(Effect.flatMap(onFrame))),
    )
    return {
      flash,
      ops: Ref.get(ops),
      writes: () => writes,
      /** Waits for the agent to give the lease back, as it does when its client goes. */
      released: Ref.get(ops).pipe(
        Effect.repeat({
          until: all => all.some(op => op._tag === 'Release'),
          schedule: Schedule.spaced('10 millis'),
        }),
        Effect.timeout('5 seconds'),
        Effect.orDie,
      ),
    }
  })

/** A devtools-shaped client: one JSON line out, one JSON line back. */
export const doorClient = (path: string) =>
  Effect.acquireRelease(
    Effect.promise(async () => {
      const lines: Array<string> = []
      const waiters: Array<(line: string) => void> = []
      let buffer = ''
      const socket = await Bun.connect({
        unix: path,
        socket: {
          data: (_socket, data) => {
            buffer += data.toString()
            let newline = buffer.indexOf('\n')
            while (newline >= 0) {
              const line = buffer.slice(0, newline)
              buffer = buffer.slice(newline + 1)
              const waiter = waiters.shift()
              if (waiter === undefined) lines.push(line)
              else waiter(line)
              newline = buffer.indexOf('\n')
            }
          },
        },
      })
      const next = () =>
        new Promise<string>(resolve => {
          const line = lines.shift()
          if (line === undefined) waiters.push(resolve)
          else resolve(line)
        })
      return {
        socket,
        ask: (request: object): Effect.Effect<unknown> =>
          Effect.promise(() => {
            socket.write(`${JSON.stringify(request)}\n`)
            return next().then(line => JSON.parse(line))
          }).pipe(Effect.timeout('15 seconds'), Effect.orDie),
      }
    }),
    ({ socket }) => Effect.sync(() => socket.end()),
  )
