import * as Effect from 'effect/Effect'
import * as Match from 'effect/Match'
import * as Option from 'effect/Option'
import * as Schema from 'effect/Schema'
import * as Stream from 'effect/Stream'
import type { HttpServerRequest } from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import { HexSha256, type Store } from './store.ts'

export const TOKEN_MIN_LENGTH = 32

export const ATHLETE = 'primary'

const MiB = 1024 * 1024

const FILES = {
  rides: { extension: '.fit', maxBytes: 16 * MiB },
  traces: { extension: '.trace', maxBytes: 64 * MiB },
  // The companion's own log, replaced whole after each sync pass.
  logs: { extension: '.jsonl', maxBytes: 1 * MiB },
} as const
type Kind = keyof typeof FILES

const WORKOUT_MAX_BYTES = 64 * 1024

const NAME = /^[A-Za-z0-9._-]{1,96}$/

export type Route =
  | { readonly _tag: 'File'; readonly kind: Kind; readonly name: string }
  | { readonly _tag: 'Files'; readonly kind: Kind }
  | { readonly _tag: 'Workout' }
  | { readonly _tag: 'BadName' }
  | { readonly _tag: 'Unknown' }

const isKind = (segment: string | undefined): segment is Kind =>
  segment === 'rides' || segment === 'traces' || segment === 'logs'

export const parseRoute = (path: string): Route => {
  const segments = path.split('/')
  if (segments[0] !== '' || segments[1] !== 'v1') return { _tag: 'Unknown' }
  const resource = segments[2]
  if (segments.length === 3 && resource === 'workout') {
    return { _tag: 'Workout' }
  }
  if (!isKind(resource)) return { _tag: 'Unknown' }
  if (segments.length === 3) return { _tag: 'Files', kind: resource }
  if (segments.length !== 4) return { _tag: 'Unknown' }
  const file = segments[3] ?? ''
  const { extension } = FILES[resource]
  const name = file.slice(0, -extension.length)
  return file.endsWith(extension) && NAME.test(name)
    ? { _tag: 'File', kind: resource, name }
    : { _tag: 'BadName' }
}

const fileKey = (kind: Kind, name: string): string =>
  `athletes/${ATHLETE}/${kind}/${name}${FILES[kind].extension}`
const filePrefix = (kind: Kind): string => `athletes/${ATHLETE}/${kind}/`
const WORKOUT_KEY = `athletes/${ATHLETE}/workout`

const toHex = (bytes: ArrayBuffer): string =>
  Array.from(new Uint8Array(bytes), byte =>
    byte.toString(16).padStart(2, '0'),
  ).join('')

const sha256 = (bytes: Uint8Array): Effect.Effect<HexSha256> =>
  Effect.promise(() => crypto.subtle.digest('SHA-256', bytes)).pipe(
    Effect.map(digest => Schema.decodeSync(HexSha256)(toHex(digest))),
  )

const tokenMatches = (
  offered: string,
  expected: string,
): Effect.Effect<boolean> => {
  const encode = (text: string) => new TextEncoder().encode(text)
  return Effect.all([
    Effect.promise(() => crypto.subtle.digest('SHA-256', encode(offered))),
    Effect.promise(() => crypto.subtle.digest('SHA-256', encode(expected))),
  ]).pipe(
    Effect.map(([left, right]) => {
      const a = new Uint8Array(left)
      const b = new Uint8Array(right)
      let difference = 0
      for (let index = 0; index < a.length; index++) {
        difference |= (a[index] ?? 0) ^ (b[index] ?? 0)
      }
      return difference === 0
    }),
  )
}

const authorized = (
  header: string | undefined,
  token: Option.Option<string>,
): Effect.Effect<boolean> => {
  const offered = header?.match(/^Bearer (\S+)$/)?.[1]
  return offered === undefined || Option.isNone(token)
    ? Effect.succeed(false)
    : tokenMatches(offered, token.value)
}

export const onRideStored = (ride: {
  readonly athlete: string
  readonly name: string
  readonly size: number
  readonly sha256: HexSha256
}): Effect.Effect<void> =>
  Effect.logInfo('ride stored').pipe(Effect.annotateLogs(ride))

const error = (status: number, message: string) =>
  HttpServerResponse.jsonUnsafe({ error: message }, { status })

const notAllowed = (allow: string) =>
  HttpServerResponse.jsonUnsafe(
    { error: 'method not allowed' },
    { status: 405, headers: { allow } },
  )

const etag = (sha: HexSha256): string => `"${sha}"`

type Body =
  | { readonly _tag: 'Body'; readonly bytes: Uint8Array }
  | {
      readonly _tag: 'Refused'
      readonly response: HttpServerResponse.HttpServerResponse
    }

const readBody = (
  request: HttpServerRequest,
  maxBytes: number,
): Effect.Effect<Body> => {
  const declared = Number(request.headers['content-length'] ?? Number.NaN)
  const tooLarge: Body = {
    _tag: 'Refused',
    response: error(413, `body over ${maxBytes} bytes`),
  }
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

const putIdempotent = (
  store: Store,
  key: string,
  bytes: Uint8Array,
  contentType: string,
): Effect.Effect<{ readonly changed: boolean; readonly sha256: HexSha256 }> =>
  Effect.gen(function* () {
    const sha = yield* sha256(bytes)
    const existing = yield* store.head(key)
    if (Option.isSome(existing) && existing.value.sha256 === sha) {
      return { changed: false, sha256: sha }
    }
    yield* store.put(key, bytes, { sha256: sha, contentType })
    return { changed: true, sha256: sha }
  })

const file = (
  store: Store,
  request: HttpServerRequest,
  kind: Kind,
  name: string,
) =>
  Effect.gen(function* () {
    const key = fileKey(kind, name)
    switch (request.method) {
      case 'HEAD': {
        const existing = yield* store.head(key)
        return Option.match(existing, {
          onNone: () => HttpServerResponse.empty({ status: 404 }),
          onSome: stored =>
            HttpServerResponse.empty({
              status: 200,
              headers: stored.sha256 ? { etag: etag(stored.sha256) } : {},
            }),
        })
      }
      case 'PUT': {
        const body = yield* readBody(request, FILES[kind].maxBytes)
        if (body._tag === 'Refused') return body.response
        const put = yield* putIdempotent(
          store,
          key,
          body.bytes,
          'application/octet-stream',
        )
        if (put.changed && kind === 'rides') {
          yield* onRideStored({
            athlete: ATHLETE,
            name,
            size: body.bytes.byteLength,
            sha256: put.sha256,
          })
        }
        return HttpServerResponse.jsonUnsafe(
          { name, size: body.bytes.byteLength, sha256: put.sha256 },
          {
            status: put.changed ? 201 : 200,
            headers: { etag: etag(put.sha256) },
          },
        )
      }
      case 'GET': {
        if (kind !== 'logs') return notAllowed('HEAD, PUT, DELETE')
        const current = yield* store.get(key)
        if (Option.isNone(current)) return error(404, 'not found')
        return HttpServerResponse.uint8Array(current.value.bytes, {
          status: 200,
          contentType: 'application/x-ndjson',
          headers: { 'cache-control': 'no-store' },
        })
      }
      case 'DELETE': {
        yield* store.remove(key)
        return HttpServerResponse.empty({ status: 204 })
      }
      default:
        return notAllowed(
          kind === 'logs' ? 'GET, HEAD, PUT, DELETE' : 'HEAD, PUT, DELETE',
        )
    }
  })

const files = (store: Store, request: HttpServerRequest, kind: Kind) =>
  Effect.gen(function* () {
    if (request.method !== 'GET') return notAllowed('GET')
    const prefix = filePrefix(kind)
    const { extension } = FILES[kind]
    const listed = yield* store.list(prefix)
    return HttpServerResponse.jsonUnsafe({
      [kind]: listed.map(object => ({
        name: object.key.slice(prefix.length, -extension.length),
        size: object.size,
        uploaded: object.uploaded.toISOString(),
      })),
    })
  })

const workout = (store: Store, request: HttpServerRequest) =>
  Effect.gen(function* () {
    switch (request.method) {
      case 'GET': {
        const current = yield* store.get(WORKOUT_KEY)
        if (Option.isNone(current)) {
          return HttpServerResponse.empty({ status: 204 })
        }
        const { stored, bytes } = current.value
        return HttpServerResponse.uint8Array(bytes, {
          status: 200,
          contentType: stored.contentType ?? 'application/octet-stream',
          headers: {
            'cache-control': 'no-store',
            ...(stored.sha256 ? { etag: etag(stored.sha256) } : {}),
          },
        })
      }
      case 'PUT': {
        const body = yield* readBody(request, WORKOUT_MAX_BYTES)
        if (body._tag === 'Refused') return body.response
        const put = yield* putIdempotent(
          store,
          WORKOUT_KEY,
          body.bytes,
          request.headers['content-type'] ?? 'application/octet-stream',
        )
        return HttpServerResponse.jsonUnsafe(
          { etag: etag(put.sha256) },
          {
            status: put.changed ? 201 : 200,
            headers: { etag: etag(put.sha256) },
          },
        )
      }
      case 'DELETE': {
        yield* store.remove(WORKOUT_KEY)
        return HttpServerResponse.empty({ status: 204 })
      }
      default:
        return notAllowed('GET, PUT, DELETE')
    }
  })

export const handle = (
  store: Store,
  token: Option.Option<string>,
  request: HttpServerRequest,
): Effect.Effect<HttpServerResponse.HttpServerResponse> =>
  Effect.gen(function* () {
    if (!(yield* authorized(request.headers['authorization'], token))) {
      return HttpServerResponse.jsonUnsafe(
        { error: 'unauthorized' },
        { status: 401, headers: { 'www-authenticate': 'Bearer' } },
      )
    }
    const route = parseRoute(new URL(request.url, 'http://sync').pathname)
    return yield* Match.valueTags(route, {
      File: ({ kind, name }) => file(store, request, kind, name),
      Files: ({ kind }) => files(store, request, kind),
      Workout: () => workout(store, request),
      BadName: () =>
        Effect.succeed(error(400, 'a name is 1 to 96 of A-Z a-z 0-9 . _ -')),
      Unknown: () => Effect.succeed(error(404, 'not found')),
    })
  })
