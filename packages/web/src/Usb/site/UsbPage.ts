import { Html } from 'effect/ui/html'

import { Message } from './message.ts'
import { Flags, Model } from './model.ts'
import { subscriptions } from './resources.ts'
import { init, update } from './update.ts'
import { view } from './view.ts'

export const UsbPage = Html.component({
  name: 'UsbPage',
  props: Flags,
  model: Model,
  message: Message,
}).make({
  init: $ => init($.props),
  update: ($, message) => {
    const next = update($.model, message)
    return next.commands ? $.set(next.model).run(...next.commands) : next.model
  },
  subscriptions: $ => subscriptions($.model),
  view,
})
