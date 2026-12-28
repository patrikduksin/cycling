import {
  APIError,
  createAuthMiddleware,
  freshSessionMiddleware,
  isAPIError,
} from 'better-auth/api'

import { passkey } from '@better-auth/passkey'

export const passkeys = (origin: string) => {
  const signups = new WeakMap<Request, string>()
  const plugin = passkey({
    origin,
    rpID: new URL(origin).hostname,
    rpName: 'Cycling',
    authenticatorSelection: {
      residentKey: 'required',
      userVerification: 'required',
    },
    registration: {
      requireSession: false,
      resolveUser({ context }) {
        if (context !== 'sign-up')
          throw new APIError('UNAUTHORIZED', {
            code: 'SESSION_REQUIRED',
            message: 'Sign in before adding a passkey.',
          })
        const id = crypto.randomUUID()
        return { id, name: `Rider ${id.slice(0, 8)}` }
      },
      // Check the resolved session before the authenticator saves a key.
      async extensions({ ctx }) {
        if (ctx.context.session) {
          if (ctx.query?.context === 'sign-up')
            throw new APIError('CONFLICT', {
              code: 'ALREADY_SIGNED_IN',
              message:
                'Already signed in. Add a passkey to this account instead.',
            })
          await freshSessionMiddleware(ctx)
        }
        return undefined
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
        if (ctx.request) signups.set(ctx.request, rider.id)
        return { userId: rider.id }
      },
    },
  })

  // D1 cannot roll back the user insert if the credential write fails.
  // If only session creation failed, keep the key so the rider can sign in.
  const cleanup = createAuthMiddleware(async ctx => {
    if (!ctx.request || !isAPIError(ctx.context.returned)) return
    const userId = signups.get(ctx.request)
    if (!userId) return
    const key = await ctx.context.adapter.findOne({
      model: 'passkey',
      where: [{ field: 'userId', value: userId }],
    })
    if (!key) await ctx.context.internalAdapter.deleteUser(userId)
  })
  return { plugin, cleanup }
}
