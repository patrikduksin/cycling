import * as Effect from 'effect/Effect'
import * as Schema from 'effect/Schema'
import * as Stream from 'effect/Stream'
import type { HttpServerRequest } from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import { HexSha256 } from './store.ts'

const toHex = (bytes: ArrayBuffer): string =>
  Array.from(new Uint8Array(bytes), byte =>
    byte.toString(16).padStart(2, '0'),
  ).join('')

export const sha256 = (bytes: Uint8Array): Effect.Effect<HexSha256> =>
  Effect.promise(() =>
    crypto.subtle.digest(
      'SHA-256',
      bytes.buffer instanceof ArrayBuffer
        ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
        : bytes.slice(),
    ),
  ).pipe(Effect.map(digest => Schema.decodeSync(HexSha256)(toHex(digest))))

export const error = (status: number, message: string) =>
  HttpServerResponse.jsonUnsafe({ error: message }, { status })

type Body =
  | { readonly _tag: 'Body'; readonly bytes: Uint8Array }
  | {
      readonly _tag: 'Refused'
      readonly response: HttpServerResponse.HttpServerResponse
    }

export const readBody = (
  request: HttpServerRequest,
  maxBytes: number,
): Effect.Effect<Body> => {
  const declared = Number(request.headers['content-length'] ?? Number.NaN)
  const tooLarge: Body = {
    _tag: 'Refused',
    response: error(413, `body over ${maxBytes} bytes`),
  }
  if (
    !Number.isNaN(declared) &&
    (!Number.isSafeInteger(declared) || declared < 0)
  )
    return Effect.succeed({
      _tag: 'Refused',
      response: error(400, 'invalid length'),
    })
  if (declared > maxBytes) return Effect.succeed(tooLarge)
  return Effect.gen(function* () {
    const buffer = new Uint8Array(
      Number.isFinite(declared) ? declared : maxBytes,
    )
    let total = 0
    yield* request.stream.pipe(
      Stream.runForEachWhile(chunk =>
        Effect.sync(() => {
          if (total + chunk.byteLength > buffer.length) {
            total = maxBytes + 1
            return false
          }
          buffer.set(chunk, total)
          total += chunk.byteLength
          return true
        }),
      ),
    )
    if (total > maxBytes || (Number.isFinite(declared) && total > declared)) {
      return tooLarge
    }
    if (Number.isFinite(declared) && total !== declared)
      return {
        _tag: 'Refused' as const,
        response: error(400, 'incomplete body'),
      }
    if (total === 0) {
      const empty: Body = {
        _tag: 'Refused',
        response: error(400, 'empty body'),
      }
      return empty
    }
    const bytes = buffer.subarray(0, total)
    const body: Body = { _tag: 'Body', bytes }
    return body
  }).pipe(
    Effect.orElseSucceed((): Body => ({
      _tag: 'Refused',
      response: error(400, 'could not read the body'),
    })),
  )
}
