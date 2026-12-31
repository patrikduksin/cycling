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
  const length = request.headers['content-length']
  const declared = length === undefined ? undefined : Number(length)
  const tooLarge: Body = {
    _tag: 'Refused',
    response: error(413, `body over ${maxBytes} bytes`),
  }
  if (
    length !== undefined &&
    (!/^\d+$/.test(length) || !Number.isSafeInteger(declared))
  )
    return Effect.succeed({
      _tag: 'Refused',
      response: error(400, 'invalid length'),
    })
  const limit = declared ?? maxBytes
  if (limit > maxBytes) return Effect.succeed(tooLarge)
  return Effect.gen(function* () {
    let buffer = new Uint8Array(declared ?? 0)
    let total = 0
    yield* request.stream.pipe(
      Stream.runForEachWhile(chunk =>
        Effect.sync(() => {
          const end = total + chunk.byteLength
          if (end > limit) {
            total = end
            return false
          }
          if (end > buffer.length) {
            const next = new Uint8Array(
              Math.min(limit, Math.max(buffer.length * 2, end)),
            )
            next.set(buffer)
            buffer = next
          }
          buffer.set(chunk, total)
          total = end
          return true
        }),
      ),
    )
    if (total > limit) return tooLarge
    if (declared !== undefined && total !== declared)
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
