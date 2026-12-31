import { describe, expect, test } from 'bun:test'

import { FAMILIES } from '../../flasher/families.ts'
import { ChipFamily } from '../../protocol/ops.ts'

describe('chip families', () => {
  test('the wire carries exactly the families the flasher has tables for', () => {
    expect<ReadonlyArray<string>>([...ChipFamily.literals].sort()).toEqual(
      Object.keys(FAMILIES).sort(),
    )
  })
})
