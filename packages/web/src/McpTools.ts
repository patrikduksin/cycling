import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Schema from 'effect/Schema'
import { McpServer, Tool, Toolkit } from 'effect/ai'

import { GetMe } from './Account/GetMe.query.ts'
import { toolScopes, type Rider } from './Account/OAuthServer.ts'
import {
  FitNotFound,
  InvalidFit,
  maxFitBytes,
  type RideFiles,
} from './Ride/Files.ts'
import { HexSha256 } from './Sync/store.ts'

const Profile = Schema.Struct({ userId: Schema.String, name: Schema.String })
const Receipt = Schema.Struct({ sha256: HexSha256, size: Schema.Int })
const Fit = Schema.Struct({
  base64: Schema.String.check(
    Schema.isMaxLength(Math.ceil(maxFitBytes / 3) * 4),
  ).pipe(Schema.decodeTo(Schema.Uint8ArrayFromBase64)),
})
const Listing = Schema.Struct({
  files: Schema.Array(
    Schema.Struct({ ...Receipt.fields, uploaded: Schema.String }),
  ),
})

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
) => {
  const scopes = toolScopes(name)
  const write = scopes.includes('rides:write')
  return Tool.make(name, {
    description,
    parameters,
    success,
    failure,
    failureMode: 'return',
  })
    .annotate(Tool.Readonly, !write)
    .annotate(Tool.Destructive, false)
    .annotate(Tool.Idempotent, true)
    .annotate(Tool.Meta, {
      securitySchemes: [{ type: 'oauth2', scopes }],
    })
}

const tools = Toolkit.make(
  tool(
    'RiderApi_GetMe_ask',
    'Get your rider ID and name.',
    GetMe.rpc.payloadSchema,
    Profile,
    Schema.Never,
  ),
  tool(
    'RiderApi_UploadFit',
    'Save a base64-encoded FIT file to your account. Identical files are stored once.',
    Fit,
    Receipt,
    InvalidFit,
  ),
  tool(
    'RiderApi_GetFit',
    'Download one of your FIT files by SHA-256 as base64.',
    Schema.Struct({ sha256: HexSha256 }),
    Fit,
    FitNotFound,
  ),
  tool(
    'RiderApi_ListFits',
    'List your private FIT files with their SHA-256, byte size and upload time.',
    Tool.EmptyParams,
    Listing,
    Schema.Never,
  ),
)

export function registration(rider: Rider, files: RideFiles) {
  const handlers = tools.toLayer({
    RiderApi_GetMe_ask: () =>
      Effect.succeed({ userId: rider.id, name: rider.name }),
    RiderApi_UploadFit: ({ base64 }) =>
      files
        .put(base64)
        .pipe(Effect.map(({ sha256, size }) => ({ sha256, size }))),
    RiderApi_GetFit: ({ sha256 }) =>
      files.get(sha256).pipe(Effect.map(base64 => ({ base64 }))),
    RiderApi_ListFits: () => files.list,
  })
  return McpServer.toolkit(tools).pipe(Layer.provide(handlers))
}
