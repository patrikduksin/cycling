import type { View } from 'effect/ui'
import type { Html as Tags } from 'effect/ui/html'

import type { Message } from './message.ts'

export type H = Tags.Tags<Message>
export type Html = View.Content<Message>

/** What a status or activity line's colour says: VANA's state colours, or none. */
export type Tone = 'good' | 'attention' | 'bad' | 'plain'

export const button = (
  h: H,
  options: {
    readonly label: string
    readonly onClick: Message
    readonly tone?: 'primary' | 'danger' | 'quiet'
    readonly disabled?: boolean
  },
): Html =>
  h.button
    .class(`button ${options.tone ?? 'primary'}`)
    .attr('type', 'button')
    .disabled(options.disabled ?? false)
    .on('click', options.onClick)
    .children(options.label)
