import * as Domain from '@alchemy.run/domain'

// A missing ride and a ride belonging to somebody else are indistinguishable.
export class RideNotFound extends Domain.Rejection('RideNotFound') {}
