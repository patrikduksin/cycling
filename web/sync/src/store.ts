import * as Effect from 'effect/Effect'
import * as Option from 'effect/Option'
import * as Schema from 'effect/Schema'

import type * as runtime from '@cloudflare/workers-types'

export const HexSha256 = Schema.String.check(
  Schema.isPattern(/^[0-9a-f]{64}$/),
).pipe(Schema.brand('HexSha256'))
export type HexSha256 = typeof HexSha256.Type

export interface Stored {
  readonly size: number
  readonly uploaded: Date
  readonly sha256: HexSha256 | undefined
  readonly contentType: string | undefined
}

export interface Listed {
  readonly key: string
  readonly size: number
  readonly uploaded: Date
}

export interface Meta {
  readonly sha256: HexSha256
  readonly contentType: string
}

export interface Store {
  readonly head: (key: string) => Effect.Effect<Option.Option<Stored>>
  readonly get: (
    key: string,
  ) => Effect.Effect<
    Option.Option<{ readonly stored: Stored; readonly bytes: Uint8Array }>
  >
  readonly put: (
    key: string,
    bytes: Uint8Array,
    meta: Meta,
  ) => Effect.Effect<void>
  readonly remove: (key: string) => Effect.Effect<void>
  readonly list: (prefix: string) => Effect.Effect<ReadonlyArray<Listed>>
}

const stored = (object: runtime.R2Object): Stored => ({
  size: object.size,
  uploaded: object.uploaded,
  sha256: Schema.decodeUnknownOption(HexSha256)(
    object.customMetadata?.['sha256'],
  ).pipe(Option.getOrUndefined),
  contentType: object.httpMetadata?.contentType,
})

export const r2Store = (bucket: runtime.R2Bucket): Store => ({
  head: key =>
    Effect.promise(() => bucket.head(key)).pipe(
      Effect.map(object =>
        Option.fromNullishOr(object).pipe(Option.map(stored)),
      ),
    ),
  get: key =>
    Effect.promise(async () => {
      const object = await bucket.get(key)
      return object === null
        ? Option.none()
        : Option.some({
            stored: stored(object),
            bytes: new Uint8Array(await object.arrayBuffer()),
          })
    }),
  put: (key, bytes, meta) =>
    Effect.promise(() =>
      bucket.put(key, bytes, {
        sha256: meta.sha256,
        customMetadata: { sha256: meta.sha256 },
        httpMetadata: { contentType: meta.contentType },
      }),
    ).pipe(Effect.asVoid),
  remove: key => Effect.promise(() => bucket.delete(key)),
  list: prefix =>
    Effect.promise(async () => {
      const listed: Array<Listed> = []
      let cursor: string | undefined
      do {
        const page = await bucket.list({
          prefix,
          ...(cursor === undefined ? {} : { cursor }),
        })
        for (const object of page.objects) {
          listed.push({
            key: object.key,
            size: object.size,
            uploaded: object.uploaded,
          })
        }
        cursor = page.truncated ? page.cursor : undefined
      } while (cursor !== undefined)
      return listed
    }),
})
