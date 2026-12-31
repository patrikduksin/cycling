import * as Clock from 'effect/Clock'
import * as Deferred from 'effect/Deferred'
import * as Effect from 'effect/Effect'
import * as FileSystem from 'effect/FileSystem'
import * as Match from 'effect/Match'
import * as Redacted from 'effect/Redacted'
import * as Ref from 'effect/Ref'
import * as Schema from 'effect/Schema'
import type * as Scope from 'effect/Scope'
import * as Stream from 'effect/Stream'

import type { Md5 } from '../../web/src/Usb/protocol/ops.ts'
import { type EnteredChip, leaseFlasher, type Flasher } from './Flasher.ts'
import type { RemotePort } from './RemotePort.ts'
import { describeDoorOp, describeFlashError } from './Status.ts'
import type { FlashError, LocalResourceError } from './errors.ts'
import { serve } from './sockets.ts'

const AbsolutePath = Schema.String.check(Schema.isPattern(/^\//))
const Address = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))

/**
 * One request line on the device socket, decoded strictly. A path names a
 * file on this machine that the agent reads or writes on the caller's behalf;
 * the socket lives in the 0700 session directory, so only this user can ask.
 */
export const DoorRequest = Schema.Union([
  Schema.Struct({ op: Schema.Literal('enter') }),
  Schema.Struct({
    op: Schema.Literal('read'),
    address: Address,
    size: Schema.Int,
    path: AbsolutePath,
  }),
  Schema.Struct({
    op: Schema.Literal('write'),
    address: Address,
    path: AbsolutePath,
  }),
  Schema.Struct({
    op: Schema.Literal('verify'),
    address: Address,
    path: AbsolutePath,
  }),
  Schema.Struct({
    op: Schema.Literal('digest'),
    address: Address,
    size: Schema.Int,
  }),
  Schema.Struct({
    op: Schema.Literal('reboot'),
    seconds: Schema.Finite.check(Schema.isBetween({ minimum: 0, maximum: 60 })),
    path: AbsolutePath,
  }),
])
export type DoorRequest = typeof DoorRequest.Type

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.fromJsonString(DoorRequest),
  { onExcessProperty: 'error' },
)

/** The chip as python's `PageFlasher.enter` reads it: snake case, nulls where the page knows nothing. */
interface DoorChip {
  readonly mac: string
  readonly family: string
  readonly model: string
  readonly revision: string
  readonly features: ReadonlyArray<string>
  readonly crystal_mhz: number
  readonly flash: {
    readonly manufacturer: number
    readonly device: number
    readonly size: number
  }
  readonly usb: {
    readonly vendor_id: number
    readonly product_id: number
  } | null
  readonly security: {
    readonly secure_boot: boolean
    readonly flash_encryption: boolean
  } | null
}

const doorChip = (chip: EnteredChip): DoorChip => ({
  mac: Redacted.value(chip.mac),
  family: chip.family,
  model: chip.model,
  revision: chip.revision,
  features: chip.features,
  crystal_mhz: chip.crystalMhz,
  flash: {
    manufacturer: chip.flash.manufacturer,
    device: chip.flash.device,
    size: chip.flash.bytes,
  },
  usb:
    chip.usb === null
      ? null
      : { vendor_id: chip.usb.vendorId, product_id: chip.usb.productId },
  security:
    chip.security._tag === 'Known'
      ? {
          secure_boot: chip.security.secureBoot,
          flash_encryption: chip.security.flashEncryption,
        }
      : null,
})

type Reply =
  | { readonly ok: DoorChip }
  | { readonly ok: { readonly md5: Md5 } }
  | { readonly ok: { readonly matched: boolean } }
  | { readonly ok: { readonly captured: boolean } }
  | {
      readonly error: { readonly reason: string; readonly detail: string }
    }

/**
 * Who has the device: nobody, a connection, or a closed connection whose
 * lease is still being released. A device task that starts right after
 * another exits waits for that release instead of being told busy.
 */
type Hold =
  | { readonly _tag: 'Free' }
  | { readonly _tag: 'Held' }
  | {
      readonly _tag: 'Releasing'
      readonly released: Deferred.Deferred<void>
    }

const FREE: Hold = { _tag: 'Free' }

const errorReply = (reason: string, detail: string): Reply => ({
  error: { reason, detail },
})

/** The wire's error vocabulary for a FlashError: OpFailed keeps the page's reason. */
const reasonOf = (error: FlashError): string =>
  Match.valueTags(error, {
    OpFailed: ({ reason }) => reason,
    TransferBroken: () => 'transferBroken',
    Unreachable: () => 'unreachable',
    OpStalled: () => 'stalled',
    BadRequest: () => 'badRequest',
  })

const answer = (
  flasher: Flasher,
  request: DoorRequest,
): Effect.Effect<Reply, FlashError> =>
  Match.value(request).pipe(
    Match.withReturnType<Effect.Effect<Reply, FlashError>>(),
    Match.discriminatorsExhaustive('op')({
      enter: () =>
        flasher.enter.pipe(Effect.map(chip => ({ ok: doorChip(chip) }))),
      read: ({ address, size, path }) =>
        flasher
          .read(address, size, path)
          .pipe(Effect.map(md5 => ({ ok: { md5 } }))),
      write: ({ address, path }) =>
        flasher.write(address, path).pipe(Effect.map(md5 => ({ ok: { md5 } }))),
      verify: ({ address, path }) =>
        flasher
          .verify(address, path)
          .pipe(Effect.map(matched => ({ ok: { matched } }))),
      digest: ({ address, size }) =>
        flasher
          .digest(address, size)
          .pipe(Effect.map(md5 => ({ ok: { md5 } }))),
      reboot: ({ seconds, path }) =>
        flasher
          .reboot(seconds, path)
          .pipe(Effect.map(captured => ({ ok: { captured } }))),
    }),
  )

const encoder = new TextEncoder()
const line = (reply: Reply) => encoder.encode(`${JSON.stringify(reply)}\n`)

/**
 * `<dir>/<CODE>/device.sock`, the child's `CYCLING_FLASHER`: JSON lines, one
 * request then one reply. One connection is one lease, released when the
 * connection closes. A second connection while one is open is answered
 * `busy` and closed; `usb.lock` already keeps devtools to one device task.
 * Each op prints one notice, never the MAC.
 */
export const serveDeviceDoor = (options: {
  readonly path: string
  readonly port: RemotePort
  readonly notice: (text: string) => Effect.Effect<void>
}): Effect.Effect<
  void,
  LocalResourceError,
  Scope.Scope | FileSystem.FileSystem
> =>
  Effect.gen(function* () {
    const { path, port, notice } = options
    const fs = yield* FileSystem.FileSystem
    const remove = Effect.ignore(fs.remove(path, { force: true }))
    yield* Effect.acquireRelease(remove, () => remove)
    const hold = yield* Ref.make<Hold>(FREE)
    /** The device, or false while another connection holds it; one that is still giving it back is waited for. */
    const take: Effect.Effect<boolean> = Effect.flatten(
      Ref.modify(hold, (current): [Effect.Effect<boolean>, Hold] =>
        Match.valueTags(current, {
          Free: (): [Effect.Effect<boolean>, Hold] => [
            Effect.succeed(true),
            { _tag: 'Held' },
          ],
          Held: (): [Effect.Effect<boolean>, Hold] => [
            Effect.succeed(false),
            current,
          ],
          Releasing: ({ released }): [Effect.Effect<boolean>, Hold] => [
            Deferred.await(released).pipe(Effect.andThen(() => take)),
            current,
          ],
        }),
      ),
    )

    const timed = (request: DoorRequest, flasher: Flasher) =>
      Effect.gen(function* () {
        const started = yield* Clock.currentTimeMillis
        const reply = yield* answer(flasher, request).pipe(
          Effect.catch(error =>
            notice(describeFlashError(request, error)).pipe(
              Effect.as(errorReply(reasonOf(error), errorDetail(error))),
            ),
          ),
        )
        if ('ok' in reply) {
          const ms = (yield* Clock.currentTimeMillis) - started
          yield* notice(describeDoorOp(request, ms))
        }
        return reply
      })

    yield* serve({
      listen: { path },
      resource: 'deviceDoor',
      handle: client =>
        Effect.gen(function* () {
          if (!(yield* take)) {
            yield* client.write(
              line(errorReply('busy', 'another device task holds the device')),
            )
            return
          }
          const released = yield* Deferred.make<void>()
          yield* Effect.addFinalizer(() =>
            Ref.set(hold, FREE).pipe(
              Effect.andThen(Deferred.succeed(released, undefined)),
            ),
          )
          const flasher = yield* leaseFlasher(port)
          yield* Effect.addFinalizer(() =>
            Ref.set(hold, { _tag: 'Releasing', released }),
          )
          yield* client.incoming.pipe(
            Stream.decodeText,
            Stream.splitLines,
            Stream.filter(text => text.trim().length > 0),
            Stream.runForEach(text =>
              decodeRequest(text).pipe(
                Effect.matchEffect({
                  onFailure: () =>
                    Effect.succeed(
                      errorReply('badRequest', 'not a device request'),
                    ),
                  onSuccess: request => timed(request, flasher),
                }),
                Effect.flatMap(reply => client.write(line(reply))),
              ),
            ),
          )
        }).pipe(Effect.provideService(FileSystem.FileSystem, fs)),
    })
  })

const errorDetail = (error: FlashError): string =>
  Match.valueTags(error, {
    OpFailed: ({ detail }) => detail,
    TransferBroken: ({ detail }) => detail,
    Unreachable: ({ detail }) => detail,
    OpStalled: ({ ms }) => `no progress from the page for ${ms / 1000} s`,
    BadRequest: ({ detail }) => detail,
  })
