import {
  APIError,
  createAuthEndpoint,
  createAuthMiddleware,
  sensitiveSessionMiddleware,
} from 'better-auth/api'
import * as Schema from 'effect/Schema'

import {
  DEVICE_CODE_GRANT_TYPE,
  oauthDeviceAuthorization,
} from '@better-auth/oauth-provider'

export const bikePath = '/api/bike/rides'
export const bikeScopes = ['rides:write', 'offline_access']
const bikeId = Schema.String.check(Schema.isPattern(/^bike_[a-f0-9-]{36}$/))
const decisionPath = '/bike/decision'
const pairingWindow = 10 * 60 * 1000

const pendingBike = (clientId: string, now: Date, retry?: string) => [
  { field: 'clientId', value: clientId },
  { field: 'disabled', value: false },
  {
    field: 'bikeState',
    operator: 'in' as const,
    value: retry ? ['pending', retry] : ['pending'],
  },
  {
    field: 'createdAt',
    operator: 'gt' as const,
    value: new Date(now.getTime() - pairingWindow),
  },
]

const phone = createAuthMiddleware(async ctx => {
  if (
    !ctx.request?.headers.get('authorization')?.startsWith('Bearer ') ||
    ctx.request.headers.has('cookie')
  )
    throw new APIError('UNAUTHORIZED', {
      message: 'A signed phone session is required',
    })
})

export function bikeAuthorization(origin: string) {
  const resource = origin + bikePath
  const device = oauthDeviceAuthorization({
    verificationUri: origin + '/api/auth' + decisionPath,
    expiresIn: '5m',
    userCodeLength: 28,
    onDeviceAuthRequest(clientId, scope) {
      if (!Schema.is(bikeId)(clientId))
        throw new APIError('BAD_REQUEST', { error: 'invalid_client' })
      const requested = new Set(scope?.split(' '))
      if (
        requested.size !== bikeScopes.length ||
        !bikeScopes.every(s => requested.has(s))
      )
        throw new APIError('BAD_REQUEST', { error: 'invalid_scope' })
    },
  })
  const authenticated = [phone, sensitiveSessionMiddleware]
  const metadata = { noStore: true }
  return {
    ...device,
    schema: {
      ...device.schema,
      oauthClient: {
        fields: {
          bikeState: {
            type: 'string' as const,
            required: false,
            input: false,
            returned: false,
          },
        },
      },
    },
    hooks: {
      before: [
        {
          matcher: (ctx: { path?: string }) => ctx.path === '/device/code',
          handler: createAuthMiddleware(async ctx => {
            if (
              ctx.body?.user_id !== undefined ||
              !Schema.is(bikeId)(ctx.body?.client_id)
            )
              throw new APIError('BAD_REQUEST', { error: 'invalid_request' })
            if (ctx.body.resource !== resource)
              throw new APIError('BAD_REQUEST', { error: 'invalid_target' })
            const pending = await ctx.context.adapter.findOne({
              model: 'oauthClient',
              where: pendingBike(ctx.body.client_id, new Date()),
            })
            if (!pending)
              throw new APIError('BAD_REQUEST', { error: 'invalid_client' })
          }),
        },
      ],
    },
    endpoints: {
      deviceCode: device.endpoints.deviceCode,
      pairBike: createAuthEndpoint(
        '/bike/pair',
        {
          method: 'POST',
          use: authenticated,
          metadata,
          body: Schema.toStandardSchemaV1(
            Schema.Struct({
              name: Schema.String.check(
                Schema.isTrimmed(),
                Schema.isMinLength(1),
                Schema.isMaxLength(64),
              ),
            }),
          ),
        },
        async ctx => {
          const { adapter, session } = ctx.context
          const clientId = 'bike_' + crypto.randomUUID()
          const createdAt = new Date()
          // MCP registration automatically links every registered client to /mcp.
          await adapter.create({
            model: 'oauthClient',
            data: {
              clientId,
              name: ctx.body.name,
              userId: session.user.id,
              createdAt,
              bikeState: 'pending',
              disabled: false,
              redirectUris: [],
              applicationType: 'native',
              tokenEndpointAuthMethod: 'none',
              scopes: bikeScopes,
              grantTypes: [DEVICE_CODE_GRANT_TYPE, 'refresh_token'],
            },
          })
          await adapter.create({
            model: 'oauthClientResource',
            data: { clientId, resourceId: resource, createdAt },
          })
          return ctx.json({
            client_id: clientId,
            resource,
            scope: bikeScopes.join(' '),
          })
        },
      ),
      decideBike: createAuthEndpoint(
        decisionPath,
        {
          method: 'POST',
          use: authenticated,
          metadata,
          body: Schema.toStandardSchemaV1(
            Schema.Struct({
              client_id: bikeId,
              user_code: Schema.String.check(
                Schema.isPattern(/^[A-Z0-9]{28}$/),
              ),
              accept: Schema.Boolean,
            }),
          ),
        },
        async ctx => {
          const { adapter, session } = ctx.context
          const { client_id: clientId, user_code: userCode, accept } = ctx.body
          const userId = session.user.id
          const now = new Date()
          const pendingCode = [
            { field: 'oauthClientId', value: clientId },
            { field: 'userCode', value: userCode },
            { field: 'status', value: 'pending' },
            { field: 'userId', value: null },
            { field: 'expiresAt', operator: 'gt' as const, value: now },
          ]
          const code = await adapter.findOne<{ id: string }>({
            model: 'deviceCode',
            where: pendingCode,
          })
          if (!code)
            throw new APIError('BAD_REQUEST', { error: 'invalid_grant' })
          const status = accept ? 'approved' : 'denied'
          // Only the same decision can resume if the device code write fails.
          const reservation = status + ':' + code.id
          const claimed = await adapter.incrementOne({
            model: 'oauthClient',
            where: [
              ...pendingBike(clientId, now, reservation),
              { field: 'userId', value: userId },
            ],
            increment: {},
            set: { bikeState: reservation },
          })
          if (!claimed)
            throw new APIError('FORBIDDEN', { error: 'access_denied' })
          const decided = await adapter.incrementOne({
            model: 'deviceCode',
            where: pendingCode,
            increment: {},
            set: { status, userId },
          })
          if (!decided)
            throw new APIError('BAD_REQUEST', { error: 'invalid_grant' })
          return ctx.json({ success: true })
        },
      ),
      listBikes: createAuthEndpoint(
        '/bike/list',
        {
          method: 'GET',
          use: authenticated,
          metadata,
        },
        async ctx => {
          const grants = await ctx.context.adapter.findMany<{
            clientId: string
          }>({
            model: 'oauthRefreshToken',
            select: ['clientId'],
            where: [
              { field: 'userId', value: ctx.context.session.user.id },
              { field: 'revoked', value: null },
              { field: 'expiresAt', operator: 'gt', value: new Date() },
            ],
          })
          const active = grants
            .map(grant => grant.clientId)
            .filter(Schema.is(bikeId))
          if (!active.length) return ctx.json([])
          const rows = await ctx.context.adapter.findMany<{
            clientId: string
            name: string
            createdAt: Date
          }>({
            model: 'oauthClient',
            where: [
              { field: 'userId', value: ctx.context.session.user.id },
              { field: 'clientId', operator: 'in', value: active },
              { field: 'disabled', value: false },
            ],
          })
          return ctx.json(
            rows.map(row => ({
              client_id: row.clientId,
              name: row.name,
              created_at: row.createdAt,
            })),
          )
        },
      ),
      revokeBike: createAuthEndpoint(
        '/bike/revoke',
        {
          method: 'POST',
          use: authenticated,
          metadata,
          body: Schema.toStandardSchemaV1(Schema.Struct({ client_id: bikeId })),
        },
        async ctx => {
          const revoked = await ctx.context.adapter.incrementOne({
            model: 'oauthClient',
            where: [
              { field: 'clientId', value: ctx.body.client_id },
              { field: 'userId', value: ctx.context.session.user.id },
              { field: 'disabled', value: false },
            ],
            increment: {},
            set: { disabled: true },
          })
          if (!revoked)
            throw new APIError('NOT_FOUND', { error: 'invalid_client' })
          return ctx.json({ success: true })
        },
      ),
    },
  }
}
