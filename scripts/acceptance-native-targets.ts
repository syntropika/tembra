interface CargoTarget {
  name: string;
  kind: string[];
  test: boolean;
}

export const sourceStreams = ["source_stream_imports", "source_streams"];

/** Partition the executor's test targets while keeping unit tests in the core group. */
export function nativeTargets(
  targets: readonly CargoTarget[],
  suite: "native-core" | "native-streams",
) {
  const tests = targets.filter((target) => target.test && target.kind.includes("test"));
  for (const name of sourceStreams) {
    if (!tests.some((target) => target.name === name))
      throw new Error(`Missing native stream test target: ${name}`);
  }
  const streams = suite === "native-streams";
  const selected = tests.filter((target) => sourceStreams.includes(target.name) === streams);
  return [...(streams ? [] : ["--lib"]), ...selected.flatMap(({ name }) => ["--test", name])];
}
