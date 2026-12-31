import * as Schema from 'effect/Schema'

export const RideId = Schema.String.check(Schema.isUUID())
  .annotate({
    examples: [
      '27ae95fb-354f-4d34-a1aa-e8923a343d05',
      '4f49aa8f-3248-4865-b086-6402366bb624',
    ],
  })
  .pipe(Schema.brand('RideId'))
export type RideId = typeof RideId.Type
