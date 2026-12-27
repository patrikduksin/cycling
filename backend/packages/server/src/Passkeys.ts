import { freshSessionMiddleware } from 'better-auth/api'

import { passkey } from '@better-auth/passkey'

export const passkeys = (origin: string) =>
  passkey({
    origin,
    rpID: new URL(origin).hostname,
    rpName: 'Cycling',
    authenticatorSelection: {
      residentKey: 'required',
      userVerification: 'required',
    },
    registration: {
      requireSession: false,
      resolveUser() {
        const id = crypto.randomUUID()
        return { id, name: `Rider ${id.slice(0, 8)}` }
      },
      async afterVerification({ ctx, user }) {
        if (ctx.context.session) {
          await freshSessionMiddleware(ctx)
          return
        }

        // Better Auth requires an email even when the rider has none.
        const rider = await ctx.context.internalAdapter.createUser(
          {
            name: user.name,
            email: `${user.id}@passkey.invalid`,
            emailVerified: false,
          },
          { method: 'passkey' },
        )
        return { userId: rider.id }
      },
    },
  })
