import * as Telemetry from 'alchemy/Telemetry'
import * as Config from 'effect/Config'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Schema from 'effect/Schema'
import { HttpServerRequest } from 'effect/http/HttpServerRequest'
import * as UrlParams from 'effect/http/UrlParams'

import * as Cloudflare from '@alchemy.run/cloudflare'

import type { Auth } from './Account/Auth.ts'

// The runtime creates its HTTP span around the handler. Redact every query
// parameter there, including OAuth state, signatures and authorization codes.
const privacy = Telemetry.layer(
  Layer.succeed(UrlParams.CurrentRedactedNames, [/.*/]),
)
const collector = Schema.URL.check(
  Schema.makeFilter(
    url =>
      !url.username &&
      !url.password &&
      !url.search &&
      !url.hash &&
      (url.protocol === 'https:' ||
        (url.protocol === 'http:' && url.hostname === 'localhost')),
    { expected: 'an HTTPS OTLP trace URL or HTTP on localhost' },
  ),
)

export const Observability = Layer.merge(
  privacy,
  Layer.unwrap(
    Effect.gen(function* () {
      const endpoint = yield* Config.String('CYCLING_OTLP_TRACES_URL').pipe(
        Config.withDefault(''),
      )
      if (!endpoint) return Cloudflare.Telemetry({ logs: { enabled: false } })
      const url = yield* Config.schema(collector, 'CYCLING_OTLP_TRACES_URL')
      const authorization = yield* Config.Redacted(
        'CYCLING_OTLP_AUTHORIZATION',
      ).pipe(Config.option)
      return Telemetry.layerOtlp({
        serviceName: 'cycling',
        traces: {
          url: url.href,
          headers: Option.isSome(authorization)
            ? { Authorization: authorization.value }
            : {},
        },
      })
    }),
  ),
)

export const browserTraces = (auth: Auth['Service']) =>
  Telemetry.relay({
    signals: ['traces'],
    authorize: Effect.gen(function* () {
      const { headers } = yield* HttpServerRequest
      if (
        headers.origin !== auth.origin ||
        headers.authorization ||
        !headers.cookie
      )
        return false
      return yield* auth
        .getSession(new Headers({ cookie: headers.cookie }))
        .pipe(
          Effect.map(session => session !== null),
          Effect.orElseSucceed(() => false),
        )
    }),
  })
