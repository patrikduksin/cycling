import * as Effect from 'effect/Effect'
import * as Schema from 'effect/Schema'
import * as HttpClient from 'effect/http/HttpClient'
import * as HttpClientRequest from 'effect/http/HttpClientRequest'
import * as HttpClientResponse from 'effect/http/HttpClientResponse'

import { Continue } from './OAuth.ts'

const redirect = HttpClientResponse.schemaBodyJson(
  Schema.Struct({ url: Schema.NonEmptyString }),
)

// Narrow the required fields without dropping the provider's optional WebAuthn
// settings. The browser parses the complete document, including extensions.
const isRequest = Schema.is(Schema.Struct({ challenge: Schema.String }))
const isCreation = Schema.is(
  Schema.Struct({
    challenge: Schema.String,
    rp: Schema.Struct({ name: Schema.String }),
    user: Schema.Struct({
      id: Schema.String,
      name: Schema.String,
      displayName: Schema.String,
    }),
    pubKeyCredParams: Schema.mutable(
      Schema.Array(
        Schema.Struct({
          alg: Schema.Int,
          type: Schema.Literal('public-key'),
        }),
      ),
    ),
  }),
)

const passkey = (register: boolean, options: unknown) =>
  Effect.tryPromise(async () => {
    const key = register
      ? isCreation(options) &&
        (await navigator.credentials.create({
          publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(options),
        }))
      : isRequest(options) &&
        (await navigator.credentials.get({
          publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(options),
        }))
    return key instanceof PublicKeyCredential ? key.toJSON() : null
  })

export const ContinueLive = Continue.toLayer(
  Effect.gen(function* () {
    const client = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
    const post = (path: string, body: object) =>
      client
        .execute(
          HttpClientRequest.post('/api/auth/' + path).pipe(
            HttpClientRequest.acceptJson,
            HttpClientRequest.bodyJsonUnsafe({
              ...body,
              oauth_query: location.search.slice(1),
            }),
          ),
        )
        .pipe(Effect.flatMap(redirect))
    return ({ choice }) =>
      Effect.gen(function* () {
        switch (choice) {
          case 'allow':
          case 'deny':
            return yield* post('oauth2/consent', { accept: choice === 'allow' })
          case 'google':
          case 'apple':
            return yield* post('sign-in/social', {
              provider: choice,
              callbackURL: location.href,
            })
          case 'create':
          case 'passkey': {
            const register = choice === 'create'
            const options = yield* client.get(
              '/api/auth/passkey/' +
                (register
                  ? 'generate-register-options?context=sign-up'
                  : 'generate-authenticate-options'),
            )
            const response = yield* passkey(register, yield* options.json)
            if (!response) return yield* Effect.fail('Cancelled')
            return yield* post(
              register
                ? 'passkey/verify-registration'
                : 'passkey/verify-authentication',
              { response, createSession: register },
            )
          }
        }
      }).pipe(
        Effect.flatMap(({ url }) => Effect.try(() => location.assign(url))),
        Effect.mapError(() => 'Failed' as const),
      )
  }),
)
