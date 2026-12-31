import * as Option from 'effect/Option'

import { closeName } from '../protocol/wire.ts'

export const closeReason = (code: number): string =>
  Option.getOrElse(closeName(code), () => '')
