import { sourceStreams } from "./acceptance-native-targets.ts";

/** Split the listed core tests in stable order, leaving source streams to their own job. */
export function nativeIntegrationShard(listing: string, index: number, count: number): string[] {
  const tests = listing
    .split(/\r?\n/)
    .filter((line) => line.endsWith(": test"))
    .map((line) => line.slice(0, -": test".length))
    .filter((name) => !sourceStreams.some((module) => name.startsWith(`test_${module}::`)))
    .sort();
  const selected = tests.filter((_, position) => position % count === index - 1);
  if (!selected.length) throw new Error(`No native integration tests in shard ${index}/${count}`);
  return selected;
}
