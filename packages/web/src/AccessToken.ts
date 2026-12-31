import * as Config from 'effect/Config'
import * as Effect from 'effect/Effect'
import * as Option from 'effect/Option'
import * as Redacted from 'effect/Redacted'
import * as Schema from 'effect/Schema'

const token = Schema.String.check(Schema.isMinLength(32))
type Binding = 'AGENT_TOKEN' | 'SYNC_TOKEN'

export const requiredToken = (name: Binding) =>
  Config.schema(Schema.Redacted(token), name)

export const accessToken = (name: Binding) =>
  Effect.gen(function* () {
    const value = yield* Config.option(Config.Redacted(name))
    const valid = Option.filter(value, secret =>
      Schema.is(token)(Redacted.value(secret)),
    )
    if (Option.isNone(valid))
      yield* Effect.logError(`${name} is missing or too short. Access denied.`)
    return valid
  })

const digest = (text: string) =>
  Effect.promise(() =>
    crypto.subtle.digest('SHA-256', new TextEncoder().encode(text)),
  )

export const matchesToken = (
  offered: string,
  expected: Redacted.Redacted<string>,
) =>
  Effect.all([digest(offered), digest(Redacted.value(expected))]).pipe(
    Effect.map(([left, right]) => crypto.subtle.timingSafeEqual(left, right)),
  )
