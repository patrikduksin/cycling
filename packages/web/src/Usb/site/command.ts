import * as Duration from 'effect/Duration'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Ref from 'effect/Ref'
import * as Schema from 'effect/Schema'
import { Command, Component } from 'effect/ui'

import { RequestId, mintCode, mintOwnerKey } from '../protocol/ids.ts'
import { BrowserMsg } from '../protocol/messages.ts'
import type { OpOutcome } from '../protocol/ops.ts'
import { Bridge } from './handles.ts'
import type { ChooserCancelled, ChooserFailed, PortLink } from './links.ts'
import { Message } from './message.ts'
import { StoredSession } from './model.ts'
import { clearStoredSession, writeStoredSession } from './storage.ts'

const mintSession = Effect.sync(() => ({
  code: mintCode(crypto.getRandomValues(new Uint8Array(5))),
  ownerKey: mintOwnerKey(crypto.getRandomValues(new Uint8Array(16))),
}))

const chooserOutcome = <A extends Message>(
  chosen: Effect.Effect<A, ChooserCancelled | ChooserFailed>,
) =>
  chosen.pipe(
    Effect.catchTags({
      ChooserCancelled: () => Effect.succeed(Message.CancelledChooser()),
      ChooserFailed: ({ reason }) =>
        Effect.succeed(Message.FailedChooser({ reason })),
    }),
  )

const chooserErrors = [
  Message.cases.CancelledChooser,
  Message.cases.FailedChooser,
] as const
export class ChooseSerial extends Command.Service<ChooseSerial>()(
  'ChooseSerial',
  {
    success: Schema.Union([Message.cases.ChoseSerial, ...chooserErrors]),
  },
) {}
export class ChooseSerialAgain extends Command.Service<ChooseSerialAgain>()(
  'ChooseSerialAgain',
  {
    success: Schema.Union([Message.cases.ChoseSerialAgain, ...chooserErrors]),
  },
) {}
export class ChooseUsb extends Command.Service<ChooseUsb>()('ChooseUsb', {
  success: Schema.Union([Message.cases.ChoseUsb, ...chooserErrors]),
}) {}

export class SendControl extends Command.Service<SendControl>()('SendControl', {
  args: { messages: Schema.Array(BrowserMsg) },
  mode: 'queue',
}) {}
export class SendEntered extends Command.Service<SendEntered>()('SendEntered', {
  args: { id: RequestId },
}) {}
export class SayBye extends Command.Service<SayBye>()('SayBye', {
  success: Message.cases.SaidBye,
}) {}

export class SaveSession extends Command.Service<SaveSession>()('SaveSession', {
  args: { stored: StoredSession },
}) {}
export class ClearSession extends Command.Service<ClearSession>()(
  'ClearSession',
  {},
) {}
export class CopyCode extends Command.Service<CopyCode>()('CopyCode', {
  args: { text: Schema.String },
  success: Schema.Union([Message.cases.CopiedCode, Component.Noop]),
}) {}

export type BridgeCommands = Layer.Success<typeof commands>

// The chip's MAC goes directly from the live session to the relay.
const enteredOutcome = (port: Option.Option<PortLink>): OpOutcome =>
  Option.isSome(port) && port.value._tag === 'Flasher'
    ? { _tag: 'Entered', chip: port.value.session.chip }
    : { _tag: 'Failed', reason: 'portLost', detail: '' }

export const commands = Layer.unwrap(
  Effect.map(Bridge, ({ adapters, port, relay }) => {
    const socket = Ref.get(relay).pipe(Effect.flatMap(Effect.fromOption))
    return Layer.mergeAll(
      SaveSession.toLayer(({ stored }) => writeStoredSession(stored)),
      ClearSession.toLayer(() => clearStoredSession),
      CopyCode.toLayer(({ text }) =>
        Effect.tryPromise(() => navigator.clipboard.writeText(text)).pipe(
          Effect.as(Message.CopiedCode()),
          Effect.orElseSucceed(() => Component.noop),
        ),
      ),
      // Open the chooser before any await to keep Chrome's click activation.
      ChooseSerial.toLayer(() =>
        chooserOutcome(
          Effect.gen(function* () {
            const identity = yield* adapters.serial.choose
            return Message.ChoseSerial({
              identity,
              session: yield* mintSession,
            })
          }),
        ),
      ),
      ChooseSerialAgain.toLayer(() =>
        chooserOutcome(
          adapters.serial.choose.pipe(
            Effect.map(identity => Message.ChoseSerialAgain({ identity })),
          ),
        ),
      ),
      ChooseUsb.toLayer(() =>
        chooserOutcome(
          Effect.gen(function* () {
            const descriptor = yield* adapters.usb.request
            return Message.ChoseUsb({
              descriptor,
              session: yield* mintSession,
            })
          }),
        ),
      ),
      SendControl.toLayer(({ messages }) =>
        socket.pipe(
          Effect.flatMap(link =>
            Effect.forEach(messages, message => link.send(message), {
              discard: true,
            }),
          ),
          Effect.ignore,
        ),
      ),
      SendEntered.toLayer(({ id }) =>
        Effect.gen(function* () {
          const outcome = enteredOutcome(yield* Ref.get(port))
          const link = yield* socket
          yield* link.send({ _tag: 'OpResult', id, outcome })
        }).pipe(Effect.ignore),
      ),
      SayBye.toLayer(() =>
        socket.pipe(
          Effect.flatMap(link => link.send({ _tag: 'Bye' })),
          Effect.ignore,
          Effect.as(Message.SaidBye()),
        ),
      ),
    )
  }),
)

export const MintSession = Command.make('MintSession', {}, () =>
  mintSession.pipe(Effect.map(session => Message.MintedSession({ session }))),
)
export const WaitRelayRetry = Command.make(
  'WaitRelayRetry',
  {
    args: { attempt: Schema.Int, delayMs: Schema.Int },
  },
  ({ attempt, delayMs }) =>
    Effect.sleep(Duration.millis(delayMs)).pipe(
      Effect.as(Message.RetryRelayDue({ attempt })),
    ),
)
