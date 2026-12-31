import * as Schema from 'effect/Schema'
import { Command, UiSchema } from 'effect/ui'
import { Html } from 'effect/ui/html'

export const Page = Schema.Union([
  Schema.TaggedStruct('Start', { endpoint: Schema.String }),
  Schema.TaggedStruct('Login', {
    host: Schema.String,
    providers: Schema.Array(Schema.Literals(['google', 'apple'])),
  }),
  Schema.TaggedStruct('Phone', { name: Schema.String }),
  Schema.TaggedStruct('Consent', {
    host: Schema.String,
    name: Schema.String,
    permissions: Schema.Array(Schema.String),
  }),
])

const Choice = Schema.Literals([
  'passkey',
  'google',
  'apple',
  'create',
  'phone',
  'allow',
  'deny',
])
export const Message = UiSchema.TaggedEnum({
  Clicked: { choice: Choice },
  Redirecting: {},
  Failed: {},
})

export class Continue extends Command.Service<Continue>()('cycling/Continue', {
  args: { choice: Choice },
  success: Schema.Void,
  error: Schema.Literal('Failed'),
}) {}

export const OAuth = Html.component({
  name: 'OAuth',
  props: Page,
  model: Schema.Struct({ pending: Schema.Boolean, failed: Schema.Boolean }),
  message: Message,
}).make({
  init: () => ({ pending: false, failed: false }),
  update: {
    Clicked: ($, { choice }) =>
      $.model.pending
        ? $.model
        : $.evolve({ pending: true, failed: false }).run(
            Continue.make({ choice }).pipe(
              Command.match({
                onSuccess: () => Message.Redirecting(),
                onFailure: () => Message.Failed(),
              }),
            ),
          ),
    Redirecting: $ => $.model,
    Failed: $ => $.evolve({ pending: false, failed: true }),
  },
  view: (h, model) => {
    const page = h.props
    const button = (choice: typeof Choice.Type, label: string) =>
      h.button
        .disabled(model.pending)
        .attr('value', choice)
        .on('click', Message.Clicked({ choice }))
        .children(label)
    return h.main(
      h.header(h.span.attr('aria-hidden', 'true').children(), 'Cycling'),
      page._tag === 'Start'
        ? h.section(
            h.h1('Connect to Cycling'),
            h.p(
              'Start from the app you want to connect. When you return here, you can sign in with a passkey and review the access it requests.',
            ),
            h.p('For an MCP client, use this server address.'),
            h.code(page.endpoint),
            h.hr,
            h.a.attr('href', '/connect').children('Share a USB device'),
          )
        : page._tag === 'Login'
          ? h.section(
              h.h1('Sign in to Cycling'),
              h.p('Connect your rider account to ', h.strong(page.host), '.'),
              button('passkey', 'Sign in with a passkey'),
              page.providers.includes('google') &&
                button('google', 'Continue with Google'),
              page.providers.includes('apple') &&
                button('apple', 'Continue with Apple'),
              h.hr,
              button('create', 'Create an account with a passkey'),
            )
          : page._tag === 'Phone'
            ? h.section(
                h.h1('Sign in to VANA?'),
                h.p('Signed in as ', h.strong(page.name)),
                h.p(
                  'VANA will sync FIT files from this iPhone to your account. Only continue if you started sign-in in VANA.',
                ),
                button('phone', 'Continue to VANA'),
              )
            : h.section(
                h.h1('Allow access?'),
                h.p('Signed in as ', h.strong(page.name)),
                h.p(h.strong(page.host), ' wants permission to'),
                h.ul(page.permissions.map(label => h.li(label))),
                button('allow', 'Allow access'),
                button('deny', 'Cancel'),
              ),
      model.failed &&
        h.p
          .attr('role', 'alert')
          .children(
            'Could not continue. Try again or restart the connection from your client.',
          ),
    )
  },
})
