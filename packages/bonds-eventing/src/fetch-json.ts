export async function fetchJson<T>(url: string): Promise<T> {
  const response = await fetch(url, { signal: AbortSignal.timeout(30_000) })
  if (!response.ok) {
    throw new Error(`GET ${url} failed: HTTP ${response.status}`)
  }
  return (await response.json()) as T
}

// bonds API serializes lamport amounts as f64 (api/src/dto.rs), not as integers
export function toLamports(value: number): bigint {
  return BigInt(Math.trunc(value))
}

export function toLamportsOrNull(
  value: number | null | undefined,
): bigint | null {
  return value == null ? null : toLamports(value)
}
