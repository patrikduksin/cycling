import { Stage } from 'alchemy/Stage'
import * as Config from 'effect/Config'
import * as Effect from 'effect/Effect'
import * as Option from 'effect/Option'
import * as Redacted from 'effect/Redacted'
import { HttpServerRequest } from 'effect/http/HttpServerRequest'

import * as Cloudflare from '@alchemy.run/cloudflare'

import { handle, TOKEN_MIN_LENGTH } from './handle.ts'
import { r2Store } from './store.ts'

const SYNC_HOST = 'sync.cycling.computer'

export default class Sync extends Cloudflare.Worker<Sync>()(
  'Sync',
  Stage.pipe(
    Effect.map(stage => ({
      main: import.meta.url,
      observability: {
        enabled: true,
        logs: { enabled: true, invocationLogs: false },
        traces: { enabled: false },
      },
      ...(stage === 'prod' ? { domain: SYNC_HOST } : {}),
    })),
  ),
  Effect.gen(function* () {
    const blobs = yield* Cloudflare.R2.Bucket('SyncBlobs')
    const bucket = yield* Cloudflare.R2.ReadWriteBucket(blobs)
    const token = (yield* Config.option(Config.Redacted('SYNC_TOKEN'))).pipe(
      Option.map(Redacted.value),
      Option.filter(value => value.length >= TOKEN_MIN_LENGTH),
    )
    if (Option.isNone(token)) {
      yield* Effect.logError(
        'SYNC_TOKEN is missing or too short; every request is refused',
      ).pipe(Effect.annotateLogs({ minLength: TOKEN_MIN_LENGTH }))
    }
    return {
      fetch: Effect.gen(function* () {
        const request = yield* HttpServerRequest
        const store = r2Store(yield* bucket.raw)
        return yield* handle(store, token, request)
      }),
    }
  }).pipe(Effect.provide(Cloudflare.R2.ReadWriteBucketBinding)),
) {}
