import * as Effect from 'effect/Effect'
import * as Option from 'effect/Option'

import type { Store, Stored } from '../src/store.ts'

export const memoryStore = (): Store => {
  const objects = new Map<string, { stored: Stored; bytes: Uint8Array }>()
  return {
    head: key =>
      Effect.sync(() =>
        Option.fromNullishOr(objects.get(key)).pipe(
          Option.map(object => object.stored),
        ),
      ),
    get: key => Effect.sync(() => Option.fromNullishOr(objects.get(key))),
    put: (key, bytes, meta) =>
      Effect.sync(() => {
        objects.set(key, {
          bytes: bytes.slice(),
          stored: {
            size: bytes.byteLength,
            uploaded: new Date(),
            sha256: meta.sha256,
            contentType: meta.contentType,
          },
        })
      }),
    remove: key =>
      Effect.sync(() => {
        objects.delete(key)
      }),
    list: prefix =>
      Effect.sync(() =>
        [...objects.entries()]
          .filter(([key]) => key.startsWith(prefix))
          .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
          .map(([key, object]) => ({
            key,
            size: object.stored.size,
            uploaded: object.stored.uploaded,
          })),
      ),
  }
}
