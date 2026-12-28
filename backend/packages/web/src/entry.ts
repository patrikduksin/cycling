import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Schema from 'effect/Schema'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import * as OtlpSerialization from 'effect/observability/OtlpSerialization'
import * as OtlpTracer from 'effect/observability/OtlpTracer'
import { Component } from 'effect/ui'
import { BrowserHost } from 'effect/ui/html'

import { ContinueLive } from './ContinueLive.ts'
import { OAuth, Page } from './OAuth.ts'

const root = document.getElementById('app')
const request = root?.dataset.request
if (root && request) {
  const page = Schema.decodeSync(Schema.fromJsonString(Page))(
    decodeURIComponent(request),
  )
  document.title =
    page._tag === 'Login' ? 'Sign in to Cycling' : 'Allow access? · Cycling'
  const app = OAuth.pipe(Component.provide(ContinueLive))
  // A successful action navigates away immediately. Export each completed
  // span using keepalive and never put collector credentials in this bundle.
  const tracer = OtlpTracer.layer({
    url: location.origin + '/api/telemetry/v1/traces',
    resource: { serviceName: 'cycling-web' },
    maxBatchSize: 1,
  }).pipe(
    Layer.provide(OtlpSerialization.layerJson),
    Layer.provide(
      FetchHttpClient.layer.pipe(
        Layer.provideMerge(
          Layer.succeed(FetchHttpClient.RequestInit, { keepalive: true }),
        ),
      ),
    ),
  )
  const main = BrowserHost.mount(app, page, root).pipe(Layer.provide(tracer))
  Layer.launch(main).pipe(Effect.runFork)
} else if (root) {
  root.textContent = 'Start the connection from your client.'
}
