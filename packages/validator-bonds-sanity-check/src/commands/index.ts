import { installCheckBondFunding } from './checkBondFunding'
import { installCheckMerkleTree } from './checkMerkleTree'

import type { Command } from 'commander'

export function installCommands(program: Command) {
  installCheckMerkleTree(program)
  installCheckBondFunding(program)
}
