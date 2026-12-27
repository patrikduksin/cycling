import * as Schema from 'effect/Schema'
import * as RpcMiddleware from 'effect/rpc/RpcMiddleware'

import type { CurrentUser } from './CurrentUser.context.ts'

export class Unauthorized extends Schema.TaggedError<
  Unauthorized,
  { readonly brand: unique symbol }
>()('Unauthorized', {}) {}

export class Session extends RpcMiddleware.Service<
  Session,
  { provides: CurrentUser }
>()('Cycling/Session', { error: Unauthorized }) {}
