import * as Layer from 'effect/Layer'
import * as Schema from 'effect/Schema'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import * as OtlpSerialization from 'effect/observability/OtlpSerialization'
import * as OtlpTracer from 'effect/observability/OtlpTracer'
import { Component } from 'effect/ui'
import { BrowserHost } from 'effect/ui/html'

import { ContinueLive } from './ContinueLive.ts'
import { OAuth, Page } from './OAuth.ts'
import stylesheet from './style.css?url&no-inline'

export const rider = (root: HTMLElement) => {
  const link = document.createElement('link')
  link.rel = 'stylesheet'
  link.href = stylesheet
  document.head.appendChild(link)
  const request = root.dataset.request
  const page: typeof Page.Type = !request
    ? { _tag: 'Start', endpoint: location.origin + '/mcp' }
    : Schema.decodeSync(Schema.fromJsonString(Page))(
        decodeURIComponent(request),
      )
  if (page._tag !== 'Start')
    document.title =
      page._tag === 'Login' ? 'Sign in to Cycling' : 'Allow access? · Cycling'
  const app = OAuth.pipe(Component.provide(ContinueLive))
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
  return BrowserHost.mount(app, page, root).pipe(Layer.provide(tracer))
}
