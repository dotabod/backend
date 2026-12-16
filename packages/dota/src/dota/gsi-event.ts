import type { Json } from '@dotabod/shared-utils'

import type { DotaEvent } from '../types'
import type { AuthenticatedGsiPacket } from './validate-token.js'

export type GsiEventData = AuthenticatedGsiPacket | DotaEvent | Json

export class GsiEvent extends Event {
  readonly data: GsiEventData
  readonly token: string

  constructor(name: string, data: GsiEventData, token: string) {
    super(name)
    this.data = data
    this.token = token
  }
}
