// The server's own sources, for tests that hold its words against ours:
// what it can send without the interface knowing shows here, not to a user.

const files = import.meta.glob<string>(
  [
    '../../../../backend/crates/*/src/**/*.rs',
    // Its tests, and the pretended hardware, send what they like.
    '!**/{tests,feature_tests}/**',
    '!**/{tests,*_tests}.rs',
    '!**/zendiloos-sim/**',
  ],
  { query: '?raw', import: 'default', eager: true },
)

/** The crates' Rust files, without their tests. */
export const backendSources = Object.values(files).map(
  (source) => source.split('#[cfg(test)]\nmod tests')[0]!,
)

/** What `pattern`'s first group finds in them, each once, sorted. */
export function inBackend(pattern: RegExp): string[] {
  const found = new Set<string>()
  for (const source of backendSources) {
    for (const match of source.matchAll(pattern)) found.add(match[1]!)
  }
  return [...found].sort()
}
