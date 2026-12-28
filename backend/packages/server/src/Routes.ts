import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Scope from 'effect/Scope'
import { McpProtocol, McpServer } from 'effect/ai'
import * as HttpRouter from 'effect/http/HttpRouter'
import { HttpServerRequest, toWeb } from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import type * as DomainAi from '@alchemy.run/domain/Ai'
import { RiderApi } from '@cycling/domain/RiderApi.api'
import { Session } from '@cycling/domain/Session.middleware'

import { Auth } from './Auth.ts'
import { bikePath } from './BikeAuth.ts'
import { uploadRide } from './BikeUpload.ts'
import { registration } from './McpTools.ts'
import { oauthContext } from './OAuthContext.ts'
import { authenticateRider, type Rider } from './OAuthServer.ts'
import { browserTraces } from './Observability.ts'
import { riderLayer } from './Session.ts'

const riderMcp = (origin: string, rider: Rider) =>
  registration.pipe(
    Layer.provide(riderLayer(rider)),
    Layer.provide(
      McpServer.layerHttpRequestScoped({
        name: 'cycling',
        version: '1.0.0',
        path: '/mcp',
        allowedOrigins: [origin],
        protocols: [McpProtocol.v2026_07_28],
      }),
    ),
  )

export const routes = Effect.gen(function* () {
  const auth = yield* Auth
  const api = yield* RiderApi
  const telemetry = browserTraces(auth)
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
      if (path === '/api/telemetry/v1/traces') return yield* telemetry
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
      const rpc = path === '/api' || path === '/api/'
      if (rpc || path === '/mcp' || path === bikePath) {
        const origin = request.headers.origin
        if (origin !== undefined && origin !== auth.origin)
          return HttpServerResponse.empty({ status: 403 })
        if (rpc) return yield* api.fetch
        if (path === bikePath && request.method !== 'POST')
          return HttpServerResponse.empty({
            status: 405,
            headers: { allow: 'POST' },
          })
        const provider = yield* auth.provider
        const web = yield* toWeb(request).pipe(Effect.orDie)
        const rider = yield* Effect.promise(() =>
          authenticateRider(provider, auth.origin, path, web),
        )
        if (rider instanceof Response) return HttpServerResponse.fromWeb(rider)
        if (path === bikePath)
          return yield* uploadRide(rider).pipe(Effect.provide(domain))
        const mcp = yield* HttpRouter.toHttpEffect(
          riderMcp(auth.origin, rider),
        ).pipe(Effect.provide(domain), Effect.orDie)
        return yield* mcp
      }
      return HttpServerResponse.empty({ status: 404 })
    }),
  }
})
