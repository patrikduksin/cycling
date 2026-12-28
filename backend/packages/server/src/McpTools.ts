import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Schema from 'effect/Schema'
import { McpServer, Tool, Toolkit } from 'effect/ai'

import type { Filter } from '@alchemy.run/domain'
import { FilterJson } from '@alchemy.run/domain/Filter'
import { GetMe } from '@cycling/domain/GetMe.query'
import {
  RecordRide,
  type RideRecorded,
} from '@cycling/domain/Ride/RecordRide.command'
import { RideId } from '@cycling/domain/Ride/Ride.id'
import { RiderApi } from '@cycling/domain/RiderApi.api'
import { UserId } from '@cycling/domain/User.id'

import { toolScopes } from './McpAuth.ts'

// The external contract is independent of the model's success and event schemas.
const Profile = Schema.Struct({ userId: Schema.String, name: Schema.String })
const Receipt = Schema.Struct({
  stream: Schema.String,
  version: Schema.Int,
  sig: Schema.optionalKey(Schema.String),
})
const Ride = Schema.Struct({
  rideId: Schema.String,
  ownerId: Schema.String,
  startedAt: Schema.String,
  durationSeconds: Schema.Int,
  distanceMeters: Schema.Int,
})
// Alchemy checks the filter syntax. Limit predicates to the fields we return,
// including inside boolean groups, so a filter cannot probe a private field.
function publicFilter(value: unknown): value is Filter<RideRecorded> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false
  return Object.entries(value).every(([key, operand]) => {
    if (key === 'AND' || key === 'OR')
      return Array.isArray(operand) && operand.every(publicFilter)
    if (key === 'NOT') return publicFilter(operand)
    return Object.hasOwn(Ride.fields, key)
  })
}
const where = Schema.optionalKey(FilterJson.pipe(Schema.refine(publicFilter)))
const Summary = Schema.Struct({ value: Schema.NullOr(Ride) })
const History = Schema.Struct({
  entries: Schema.Array(Schema.Struct({ event: Ride })),
  cursor: Schema.NullOr(Schema.Int),
})
const atLeast = Schema.optionalKey(
  Schema.Union([Receipt, Schema.Array(Receipt)]),
)
const Timeout = Schema.TaggedStruct('ConsistencyTimeout', {
  view: Schema.String,
  key: Schema.String,
  stream: Schema.String,
  version: Schema.Int,
})
const ReadFailure = Schema.Union([
  Schema.TaggedStruct('RideNotFound', {}),
  Schema.TaggedStruct('Unauthorized', {}),
  Timeout,
])
const WriteFailure = Schema.Union([
  Schema.TaggedStruct('RideUnavailable', {}),
  Schema.TaggedStruct('Unauthorized', {}),
  Schema.TaggedStruct('CommandIdReused', { commandId: Schema.String }),
  Timeout,
])

const tool = <
  Name extends string,
  P extends Schema.Top,
  S extends Schema.Top,
  F extends Schema.Top,
>(
  name: Name,
  description: string,
  parameters: P,
  success: S,
  failure: F,
  write = false,
) =>
  Tool.make(name, {
    description,
    parameters,
    success,
    failure,
    failureMode: 'return',
  })
    .annotate(Tool.Readonly, !write)
    .annotate(Tool.Destructive, write)
    .annotate(Tool.Idempotent, !write)
    .annotate(Tool.Meta, {
      securitySchemes: [{ type: 'oauth2', scopes: toolScopes(name) }],
    })

const tools = Toolkit.make(
  tool(
    'RiderApi_GetMe_ask',
    'Get your rider ID and name. Use this ID for ride history.',
    GetMe.rpc.payloadSchema,
    Profile,
    Schema.TaggedStruct('Unauthorized', {}),
  ),
  tool(
    'RiderApi_RecordRide_send',
    'Record a private ride with a new UUID and UTC start time.',
    RecordRide.rpc.payloadSchema,
    Receipt,
    WriteFailure,
    true,
  ),
  tool(
    'RiderApi_RideSummary_get',
    'Read one of your private rides.',
    Schema.Struct({ key: RideId, atLeast, where }),
    Summary,
    ReadFailure,
  ),
  tool(
    'RiderApi_RideHistory_list',
    'Page through your private rides using your rider ID.',
    Schema.Struct({
      key: UserId,
      atLeast,
      where,
      after: Schema.optionalKey(Schema.Int),
      take: Schema.optionalKey(Schema.Int),
      order: Schema.optionalKey(Schema.Literals(['asc', 'desc'])),
    }),
    History,
    ReadFailure,
  ),
)

const ride = ({
  rideId,
  ownerId,
  startedAt,
  durationSeconds,
  distanceMeters,
}: RideRecorded) => ({
  rideId,
  ownerId,
  startedAt,
  durationSeconds,
  distanceMeters,
})

// Unexpected transport failures must never become tool content.
const handlers = tools.toLayer(
  Effect.gen(function* () {
    const client = yield* RiderApi.clientInProcess
    return tools.of({
      RiderApi_GetMe_ask: ({ input }) =>
        client.GetMe(input).pipe(
          Effect.map(({ userId, name }) => ({ userId, name })),
          Effect.catchTag('RpcClientError', Effect.die),
        ),
      RiderApi_RecordRide_send: ({ input, commandId, consistency }) =>
        client
          .RecordRide(input, {
            ...(commandId === undefined ? {} : { commandId }),
            ...(consistency ? { consistency } : {}),
          })
          .pipe(
            Effect.map(({ stream, version, sig }) => ({
              stream,
              version,
              ...(sig ? { sig } : {}),
            })),
            Effect.catchTag('RpcClientError', Effect.die),
          ),
      RiderApi_RideSummary_get: ({ key, ...options }) =>
        client.RideSummary.get(key, options).pipe(
          Effect.map(value => ({ value: value && ride(value) })),
          Effect.catchTag('RpcClientError', Effect.die),
        ),
      RiderApi_RideHistory_list: ({ key, ...options }) =>
        client.RideHistory.list(key, options).pipe(
          Effect.map(({ entries, cursor }) => ({
            entries: entries.map(({ event }) => ({ event: ride(event) })),
            cursor,
          })),
          Effect.catchTag('RpcClientError', Effect.die),
        ),
    })
  }),
)
export const registration = McpServer.toolkit(tools).pipe(
  Layer.provide(handlers),
)
