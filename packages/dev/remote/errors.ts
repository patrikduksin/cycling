import * as Schema from 'effect/Schema'

import { type EndReason } from '../../web/src/Usb/protocol/messages.ts'
import { OpFailure } from '../../web/src/Usb/protocol/ops.ts'

export class Unauthorized extends Schema.TaggedError<
  Unauthorized,
  { readonly brand: unique symbol }
>()('Unauthorized', {}) {}

export class SessionNotFound extends Schema.TaggedError<
  SessionNotFound,
  { readonly brand: unique symbol }
>()('SessionNotFound', {}) {}

export class UnsupportedVersion extends Schema.TaggedError<
  UnsupportedVersion,
  { readonly brand: unique symbol }
>()('UnsupportedVersion', {
  /** `protocolViolation`: the relay refused a frame this agent sent. */
  why: Schema.Literals(['unsupportedVersion', 'protocolViolation']),
}) {}

export class RelayUnreachable extends Schema.TaggedError<
  RelayUnreachable,
  { readonly brand: unique symbol }
>()('RelayUnreachable', {
  why: Schema.Union([
    Schema.TaggedStruct('Dial', {
      reason: Schema.Literals(['unreachable', 'subprotocol']),
      detail: Schema.String,
    }),
    Schema.TaggedStruct('Closed', { code: Schema.Int }),
  ]),
}) {}

/** Why the relay would not let this agent in, or later threw it out for good. */
export type AdmissionError =
  | Unauthorized
  | SessionNotFound
  | UnsupportedVersion
  | RelayUnreachable

/** How a session stops for good; the relay never redials past one of these. */
export type Ending =
  | { readonly _tag: 'Ended'; readonly reason: EndReason }
  | { readonly _tag: 'Replaced' }
  | { readonly _tag: 'Rejected'; readonly error: AdmissionError }

export class RelayDown extends Schema.TaggedError<
  RelayDown,
  { readonly brand: unique symbol }
>()('RelayDown', {}) {}

export class OpStalled extends Schema.TaggedError<
  OpStalled,
  { readonly brand: unique symbol }
>()('OpStalled', { ms: Schema.Int }) {}

/** Why an op's answer did not arrive. */
export type OpTransportError = RelayDown | OpStalled

export class OpFailed extends Schema.TaggedError<
  OpFailed,
  { readonly brand: unique symbol }
>()('OpFailed', { reason: OpFailure, detail: Schema.String }) {}

/** Read data with a hole, or bytes whose MD5 is not the chip's, after the retries. */
export class TransferBroken extends Schema.TaggedError<
  TransferBroken,
  { readonly brand: unique symbol }
>()('TransferBroken', { detail: Schema.String }) {}

/** The relay or the visitor stayed away longer than an op can wait, the session is over, or the relay dropped mid-reboot. */
export class Unreachable extends Schema.TaggedError<
  Unreachable,
  { readonly brand: unique symbol }
>()('Unreachable', { detail: Schema.String }) {}

/** A file the caller named could not be read or written, or names flash past the chip. */
export class BadRequest extends Schema.TaggedError<
  BadRequest,
  { readonly brand: unique symbol }
>()('BadRequest', { detail: Schema.String }) {}

/** Why a device op did not complete; each is one error reply on the device socket. */
export type FlashError =
  | OpFailed
  | TransferBroken
  | Unreachable
  | OpStalled
  | BadRequest

export class LocalResourceError extends Schema.TaggedError<
  LocalResourceError,
  { readonly brand: unique symbol }
>()('LocalResourceError', {
  resource: Schema.Literals(['pty', 'deviceDoor', 'sessionDir']),
  detail: Schema.String,
}) {}

export class BadCode extends Schema.TaggedError<
  BadCode,
  { readonly brand: unique symbol }
>()('BadCode', { input: Schema.String }) {}

export class PortNeverOpened extends Schema.TaggedError<
  PortNeverOpened,
  { readonly brand: unique symbol }
>()('PortNeverOpened', { seconds: Schema.Int, state: Schema.String }) {}

/** Everything that stops `cycling remote <code>` before or instead of a session ending. */
export type SessionError =
  | AdmissionError
  | BadCode
  | LocalResourceError
  | PortNeverOpened
