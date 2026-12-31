import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import { McpProtocol, McpServer } from 'effect/ai'
import * as HttpRouter from 'effect/http/HttpRouter'
import { HttpServerRequest, toWeb } from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import { Auth } from './Account/Auth.ts'
import { oauthContext } from './Account/OAuthContext.ts'
import { authenticateRider, type Rider } from './Account/OAuthServer.ts'
import { phonePage } from './Account/Phone.ts'
import { bikePath } from './Bike/BikeAuth.ts'
import { registration } from './McpTools.ts'
import { browserTraces } from './Observability.ts'
import {
  handleFiles,
  rideFiles,
  RideStore,
  type RideFiles,
} from './Ride/Files.ts'
import { RiderApi } from './RiderApi.api.ts'

const riderMcp = (origin: string, rider: Rider, files: RideFiles) =>
  registration(rider, files).pipe(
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
  const store = yield* RideStore
  const phone = '/api/phone/rides'
  return {
    fetch: Effect.gen(function* () {
      const request = yield* HttpServerRequest
      const url = new URL(request.url, auth.origin)
      const path = url.pathname
      if (path === '/api/telemetry/v1/traces') return yield* telemetry
      if (
        path === '/oauth/phone' ||
        path === '/oauth/login' ||
        path === '/oauth/consent'
      ) {
        if (request.method !== 'GET')
          return HttpServerResponse.empty({ status: 405 })
        const provider = yield* auth.provider
        const session = yield* auth
          .getSession(new Headers(Object.entries(request.headers)))
          .pipe(Effect.orDie)
        return HttpServerResponse.fromWeb(
          yield* Effect.promise(() =>
            (path === '/oauth/phone' ? phonePage : oauthContext)(
              provider,
              url,
              session?.user.name,
            ),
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
      if (path === phone || path.startsWith(phone + '/')) {
        const { authorization, cookie, origin } = request.headers
        if (
          !authorization?.startsWith('Bearer ') ||
          cookie !== undefined ||
          origin !== undefined
        )
          return HttpServerResponse.empty({ status: 401 })
        const session = yield* auth
          .getSession(new Headers({ authorization }))
          .pipe(Effect.orDie)
        if (!session) return HttpServerResponse.empty({ status: 401 })
        return yield* handleFiles(
          rideFiles(yield* store.current, session.user.id),
          request,
          path.slice(phone.length),
        )
      }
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
        const files = rideFiles(yield* store.current, rider.id)
        if (path === bikePath) return yield* handleFiles(files, request, '')
        const mcp = yield* HttpRouter.toHttpEffect(
          riderMcp(auth.origin, rider, files),
        ).pipe(Effect.orDie)
        return yield* mcp
      }
      return HttpServerResponse.empty({ status: 404 })
    }),
  }
})
