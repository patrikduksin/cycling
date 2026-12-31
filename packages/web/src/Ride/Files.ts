import type { RuntimeContext } from 'alchemy'
import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Option from 'effect/Option'
import * as Schema from 'effect/Schema'
import type { HttpServerRequest } from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import { readBody, sha256 } from '../Sync/body.ts'
import { HexSha256, type Store } from '../Sync/store.ts'

export class RideStore extends Context.Service<
  RideStore,
  { current: Effect.Effect<Store, never, RuntimeContext> }
>()('Cycling/RideStore') {}
export const maxFitBytes = 16 * 1024 * 1024
export class InvalidFit extends Schema.TaggedError<
  InvalidFit,
  { readonly brand: unique symbol }
>()('InvalidFit', {}) {}
export class FitNotFound extends Schema.TaggedError<
  FitNotFound,
  { readonly brand: unique symbol }
>()('FitNotFound', {}) {}

const crcTable = Uint16Array.from({ length: 256 }, (_, n) => {
  for (let bit = 0; bit < 8; bit++) n = (n >>> 1) ^ (n & 1 ? 0xa001 : 0)
  return n
})
function validFitContainer(bytes: Uint8Array) {
  const header = bytes[0]
  if (
    (header !== 12 && header !== 14) ||
    bytes.length <= header + 2 ||
    bytes.length > maxFitBytes
  )
    return false
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length)
  if (
    view.getUint32(8) !== 0x2e464954 ||
    view.getUint32(4, true) !== bytes.length - header - 2
  )
    return false
  let crc = 0
  for (let i = 0; i < bytes.length; i++) {
    crc = (crc >>> 8) ^ (crcTable[(crc ^ (bytes[i] ?? 0)) & 255] ?? 0)
    if (
      header === 14 &&
      i === 13 &&
      view.getUint16(12, true) !== 0 &&
      crc !== 0
    )
      return false
  }
  return crc === 0
}

export function rideFiles(store: Store, userId: string) {
  const prefix = 'riders/' + encodeURIComponent(userId) + '/rides/'
  const key = (digest: HexSha256) => prefix + digest + '.fit'
  return {
    put: Effect.fn(function* (bytes: Uint8Array) {
      if (!validFitContainer(bytes)) return yield* new InvalidFit()
      const digest = yield* sha256(bytes)
      const path = key(digest)
      const existing = yield* store.head(path)
      if (Option.isNone(existing))
        yield* store.put(path, bytes, {
          sha256: digest,
          contentType: 'application/octet-stream',
        })
      return {
        sha256: digest,
        size: bytes.length,
        changed: Option.isNone(existing),
      }
    }),
    get: Effect.fn(function* (digest: HexSha256) {
      const file = yield* store.get(key(digest))
      if (Option.isNone(file)) return yield* new FitNotFound()
      return file.value.bytes
    }),
    list: store.list(prefix).pipe(
      Effect.map(entries => ({
        files: entries.map(entry => ({
          sha256: Schema.decodeSync(HexSha256)(
            entry.key.slice(prefix.length, -4),
          ),
          size: entry.size,
          uploaded: entry.uploaded.toISOString(),
        })),
      })),
    ),
  }
}
export type RideFiles = ReturnType<typeof rideFiles>

const headers = { 'cache-control': 'private, no-store' }
export const handleFiles = (
  files: RideFiles,
  request: HttpServerRequest,
  suffix: string,
) =>
  Effect.gen(function* () {
    if (suffix === '' && request.method === 'POST') {
      const body = yield* readBody(request, maxFitBytes)
      if (body._tag === 'Refused') return body.response
      const { changed, ...receipt } = yield* files.put(body.bytes)
      return HttpServerResponse.jsonUnsafe(receipt, {
        status: changed ? 201 : 200,
        headers,
      })
    }
    if (request.method !== 'GET')
      return HttpServerResponse.empty({ status: 405 })
    if (suffix === '')
      return HttpServerResponse.jsonUnsafe(yield* files.list, { headers })
    const digest = suffix.slice(1, -4)
    if (!suffix.endsWith('.fit') || !Schema.is(HexSha256)(digest))
      return yield* new FitNotFound()
    return HttpServerResponse.uint8Array(yield* files.get(digest), {
      headers,
      contentType: 'application/octet-stream',
    })
  }).pipe(
    Effect.catchTags({
      FitNotFound: () =>
        Effect.succeed(HttpServerResponse.empty({ status: 404, headers })),
      InvalidFit: () =>
        Effect.succeed(
          HttpServerResponse.jsonUnsafe(
            { error: 'InvalidFit' },
            { status: 400, headers },
          ),
        ),
    }),
  )
