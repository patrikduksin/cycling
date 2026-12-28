import * as Effect from 'effect/Effect'
import * as HttpServerRequest from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import { RecordRide } from '@cycling/domain/Ride/RecordRide.command'
import { RiderApi } from '@cycling/domain/RiderApi.api'

import type { Rider } from './OAuthServer.ts'
import { riderLayer } from './Session.ts'

const RideInput = RecordRide.rpc.payloadSchema.fields.input
const decodeRide = HttpServerRequest.schemaBodyJson(RideInput, {
  onExcessProperty: 'error',
})

const json = (body: unknown, status: number) =>
  HttpServerResponse.jsonUnsafe(body, {
    status,
    headers: { 'cache-control': 'no-store' },
  })

export const uploadRide = (rider: Rider) =>
  Effect.gen(function* () {
    const input = yield* decodeRide
    const client = yield* RiderApi.clientInProcess
    const receipt = yield* client.RecordRide(input)
    return json(
      {
        stream: receipt.stream,
        version: receipt.version,
        ...(receipt.sig ? { sig: receipt.sig } : {}),
      },
      201,
    )
  }).pipe(
    Effect.scoped,
    Effect.provide(riderLayer(rider)),
    Effect.catchTags({
      HttpServerError: error =>
        error.reason._tag === 'RequestParseError'
          ? Effect.succeed(
              error.reason.reason === 'BodyTooLarge'
                ? json({ error: 'PayloadTooLarge' }, 413)
                : json({ error: 'InvalidRide' }, 400),
            )
          : Effect.die(error),
      SchemaError: () => Effect.succeed(json({ error: 'InvalidRide' }, 400)),
      RideUnavailable: () =>
        Effect.succeed(json({ error: 'RideUnavailable' }, 409)),
      Unauthorized: () => Effect.succeed(json({ error: 'Unauthorized' }, 401)),
      ConsistencyTimeout: () =>
        Effect.succeed(json({ error: 'ConsistencyTimeout' }, 504)),
      CommandIdReused: Effect.die,
      RpcClientError: Effect.die,
    }),
  )
