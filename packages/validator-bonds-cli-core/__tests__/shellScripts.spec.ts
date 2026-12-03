import { execFileSync } from 'node:child_process'
import {
  chmodSync,
  existsSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const SCRIPTS_DIR = join(__dirname, '..', '..', '..', 'scripts')

describe('gh_curl.bash', () => {
  let tmpDir: string
  let env: NodeJS.ProcessEnv

  beforeEach(() => {
    tmpDir = mkdtempSync(join(tmpdir(), 'gh-curl-'))
    const stub = join(tmpDir, 'curl')
    writeFileSync(stub, '#!/bin/bash\nprintf "%s\\n" "$@"\n')
    chmodSync(stub, 0o755)
    env = { PATH: `${tmpDir}:${process.env.PATH ?? ''}` }
  })

  afterEach(() => {
    rmSync(tmpDir, { recursive: true, force: true })
  })

  function curlArgs(endpoint: string, extraEnv: NodeJS.ProcessEnv = {}) {
    return execFileSync('bash', [join(SCRIPTS_DIR, 'gh_curl.bash'), endpoint], {
      env: { ...env, ...extraEnv },
      encoding: 'utf-8',
    })
      .trimEnd()
      .split('\n')
  }

  it('passes the endpoint as one literal argument', () => {
    const marker = join(tmpDir, 'marker')
    const endpoint = `https://api.github.com/x/$(touch ${marker});echo`

    const args = curlArgs(endpoint)

    expect(args[args.length - 1]).toEqual(endpoint)
    expect(existsSync(marker)).toBe(false)
  })

  it('sends the bearer token when set', () => {
    expect(
      curlArgs('https://api.github.com/x', { GH_BEARER_TOKEN: 't0ken' }),
    ).toContain('Authorization: Bearer t0ken')
    expect(curlArgs('https://api.github.com/x').join('\n')).not.toContain(
      'Authorization',
    )
  })
})

describe('settlement-json-listing.sh', () => {
  let tmpDir: string
  let marker: string

  beforeEach(() => {
    tmpDir = mkdtempSync(join(tmpdir(), 'settlement-listing-'))
    marker = join(tmpDir, 'marker')
    const stub = join(tmpDir, 'curl')
    writeFileSync(stub, '#!/bin/bash\nexit 7\n')
    chmodSync(stub, 0o755)
  })

  afterEach(() => {
    rmSync(tmpDir, { recursive: true, force: true })
  })

  function run(tree: Record<string, unknown>): {
    status: number
    output: string
  } {
    const file = join(tmpDir, 'merkle-trees.json')
    writeFileSync(
      file,
      JSON.stringify({
        epoch: 900,
        merkle_trees: [
          {
            vote_account: 'vote',
            max_total_claim_sum: 10,
            max_total_claims: 1,
            tree_nodes: [{ claim: 10 }],
            ...tree,
          },
        ],
      }),
    )
    try {
      const output = execFileSync(
        'bash',
        [
          join(SCRIPTS_DIR, 'settlement-json-listing.sh'),
          '--merkle-trees',
          file,
          '--claim-type',
          'unified',
        ],
        {
          env: { PATH: `${tmpDir}:${process.env.PATH ?? ''}` },
          encoding: 'utf-8',
          stdio: 'pipe',
        },
      )
      return { status: 0, output }
    } catch (error) {
      const failed = error as { status: number; stdout: string }
      return { status: failed.status, output: failed.stdout }
    }
  }

  const rejected = 'has a non-integer epoch'

  it('rejects a string in max_total_claim_sum', () => {
    const result = run({ max_total_claim_sum: `a[$(touch ${marker})]` })
    expect(result.status).not.toEqual(0)
    expect(result.output).toContain(rejected)
    expect(existsSync(marker)).toBe(false)
  })

  it('rejects a string in max_total_claims', () => {
    const result = run({ max_total_claims: `a[$(touch ${marker})]` })
    expect(result.status).not.toEqual(0)
    expect(result.output).toContain(rejected)
    expect(existsSync(marker)).toBe(false)
  })

  it('rejects a negative claim', () => {
    expect(run({ tree_nodes: [{ claim: -1 }] }).output).toContain(rejected)
  })

  it('rejects a fractional claim', () => {
    expect(run({ tree_nodes: [{ claim: 1.5 }] }).output).toContain(rejected)
  })

  it('accepts integer values past validation', () => {
    const { output } = run({})
    expect(output).not.toContain(rejected)
    expect(output).toContain('EPOCH: 900')
  })
})
