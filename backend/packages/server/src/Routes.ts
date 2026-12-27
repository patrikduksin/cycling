import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import { McpProtocol, McpServer } from 'effect/ai'
import * as HttpRouter from 'effect/http/HttpRouter'
import { HttpServerRequest } from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import * as Domain from '@alchemy.run/domain'
import * as DomainAi from '@alchemy.run/domain/Ai'
import { RiderApi } from '@cycling/domain/RiderApi.api'

import { Auth } from './Auth.ts'

const riderMcp = (origin: string) =>
  DomainAi.toMcp(RiderApi, {
    expose: ['GetMe', 'RecordRide', 'RideSummary.get', 'RideHistory.list'],
  }).pipe(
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
  const mcp = yield* HttpRouter.toHttpEffect(riderMcp(auth.origin)).pipe(
    Effect.orDie,
  )
  return {
    fetch: Effect.gen(function* () {
      const request = yield* HttpServerRequest
      const path = new URL(request.url, 'http://localhost').pathname
      if (path.startsWith('/api/auth/')) return yield* auth.fetch
      if (path === '/api' || path === '/api/') {
        const origin = request.headers.origin
        if (origin !== undefined && origin !== auth.origin)
          return HttpServerResponse.empty({ status: 403 })
        return yield* api.fetch
      }
      if (path === '/mcp') return yield* mcp
      return HttpServerResponse.empty({ status: 404 })
    }),
  }
})
