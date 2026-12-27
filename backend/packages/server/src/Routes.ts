import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Scope from 'effect/Scope'
import { McpProtocol, McpServer, Tool, Toolkit } from 'effect/ai'
import * as HttpRouter from 'effect/http/HttpRouter'
import { HttpServerRequest, toWeb } from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import * as Domain from '@alchemy.run/domain'
import * as DomainAi from '@alchemy.run/domain/Ai'
import { CurrentUser } from '@cycling/domain/CurrentUser.context'
import { RiderApi } from '@cycling/domain/RiderApi.api'
import { Session } from '@cycling/domain/Session.middleware'
import { UserId } from '@cycling/domain/User.id'

import { Auth } from './Auth.ts'
import { authenticateMcp, toolScopes, type Rider } from './McpAuth.ts'
import { oauthContext } from './OAuthContext.ts'

const { toolkit, layer } = DomainAi.toToolkit(RiderApi, {
  expose: ['GetMe', 'RecordRide', 'RideSummary.get', 'RideHistory.list'],
})
const tools = Toolkit.make(
  ...Object.values(toolkit.tools).map(tool =>
    tool.annotate(Tool.Meta, {
      securitySchemes: [{ type: 'oauth2', scopes: toolScopes(tool.name) }],
    }),
  ),
)

const registration: Layer.Layer<
  never,
  never,
  McpServer.McpServer | DomainAi.Services<typeof RiderApi>
> = McpServer.toolkit(tools).pipe(Layer.provide(layer))

const riderMcp = (origin: string, rider: Rider) =>
  registration.pipe(
    Layer.provide(
      Layer.succeed(Session, effect =>
        Effect.gen(function* () {
          yield* Domain.setExpiry(rider.expiresAt)
          return yield* effect.pipe(
            Effect.provideService(CurrentUser, {
              userId: UserId.make(rider.id),
              name: rider.name,
            }),
          )
        }),
      ),
    ),
    Layer.provide(
      McpServer.layerHttpRequestScoped({
        name: 'cycling',
        version: '1.0.0',
        path: '/mcp',
        allowedOrigins: [origin],
        protocols: [McpProtocol.v2026_07_28],
      }),
    ),
    Layer.provide(Layer.succeed(Domain.DefaultConsistency, 'strong')),
  )

export const routes = Effect.gen(function* () {
  const auth = yield* Auth
  const api = yield* RiderApi
  const domain = Context.omit(Scope.Scope)(
    yield* Effect.context<
      Exclude<DomainAi.Services<typeof RiderApi>, Session>
    >(),
  )
  return {
    fetch: Effect.gen(function* () {
      const request = yield* HttpServerRequest
      const url = new URL(request.url, auth.origin)
      const path = url.pathname
      if (path === '/oauth/login' || path === '/oauth/consent') {
        if (request.method !== 'GET')
          return HttpServerResponse.empty({ status: 405 })
        const provider = yield* auth.provider
        const session = yield* auth
          .getSession(new Headers(Object.entries(request.headers)))
          .pipe(Effect.orDie)
        return HttpServerResponse.fromWeb(
          yield* Effect.promise(() =>
            oauthContext(provider, url, session?.user.name),
          ),
        )
      }
      if (
        path.startsWith('/api/auth/') ||
        path === '/.well-known/oauth-authorization-server' ||
        path === '/.well-known/oauth-protected-resource' ||
        path === '/.well-known/oauth-protected-resource/mcp'
      )
        return yield* auth.fetch
      if (path === '/api' || path === '/api/' || path === '/mcp') {
        const origin = request.headers.origin
        if (origin !== undefined && origin !== auth.origin)
          return HttpServerResponse.empty({ status: 403 })
        if (path !== '/mcp') return yield* api.fetch
        const provider = yield* auth.provider
        const web = yield* toWeb(request).pipe(Effect.orDie)
        const rider = yield* Effect.promise(() =>
          authenticateMcp(provider, auth.origin, web),
        )
        if (rider instanceof Response) return HttpServerResponse.fromWeb(rider)
        const mcp = yield* HttpRouter.toHttpEffect(
          riderMcp(auth.origin, rider),
        ).pipe(Effect.provide(domain), Effect.orDie)
        return yield* mcp
      }
      return HttpServerResponse.empty({ status: 404 })
    }),
  }
})
