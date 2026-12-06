import { Buffer } from "node:buffer";
import { createReadStream } from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import type { NodeContract, OrbPackage as PackageArchive } from "@syntropika/tembra-engine-node";
import type { LoadOptions, OrbArtifact } from "../authoring/types.ts";
import type { OrbPackageManifest } from "./manifest.ts";

export type { OrbPackageManifest } from "./manifest.ts";

/** A prepared Orb and the immutable assets supplied with its distribution package. */
export interface OrbPackage extends OrbArtifact {
  readonly manifest: OrbPackageManifest;
  /** Return an owned copy of one declared asset. */
  readAsset(name: string): Uint8Array | undefined;
}

type Location = string | URL | Uint8Array;

/** Release the HTTP body immediately if reading stops before EOF. */
async function* responseChunks(body: ReadableStream<Uint8Array>): AsyncGenerator<Uint8Array> {
  const reader = body.getReader();
  try {
    for (;;) {
      const result = await reader.read();
      if (result.done) return;
      yield result.value;
    }
  } finally {
    try {
      await reader.cancel();
    } finally {
      reader.releaseLock();
    }
  }
}

/** Resolve local paths and URLs accepted by the Node host. */
export function orbLocation(location: string | URL): URL {
  if (location instanceof URL) return location;
  return /^[a-z][a-z\d+.-]*:/i.test(location) && !/^[a-z]:[\\/]/i.test(location)
    ? new URL(location)
    : pathToFileURL(path.resolve(location));
}

/** Read a compressed package with the native byte limit for disk and network inputs. */
async function readLocation(location: string | URL, limit: number): Promise<Uint8Array> {
  const url = orbLocation(location);
  let source: AsyncIterable<Uint8Array>;
  if (url.protocol === "file:") {
    source = createReadStream(url);
  } else {
    const response = await fetch(url);
    if (!response.ok || response.body === null) {
      await response.body?.cancel();
      throw new Error(`Orb request failed: ${response.status}`);
    }
    source = responseChunks(response.body);
  }
  const chunks: Uint8Array[] = [];
  let size = 0;
  for await (const chunk of source) {
    size += chunk.length;
    if (size > limit) throw new Error("Orb package exceeds the archive size limit");
    chunks.push(chunk);
  }
  return Buffer.concat(chunks, size);
}

/** Apply the shared native ZIP and manifest checks before reading any code. */
async function openPackage(location: Location): Promise<PackageArchive> {
  const { OrbPackage } = await import("@syntropika/tembra-engine-node");
  const bytes =
    location instanceof Uint8Array
      ? location
      : await readLocation(location, OrbPackage.archiveLimit());
  return new OrbPackage(bytes);
}

/** Read a defensive copy of registration metadata and the declared asset names. */
function manifestOf(archive: PackageArchive): OrbPackageManifest {
  const manifest = JSON.parse(archive.manifest()) as OrbPackageManifest;
  Object.freeze(manifest.wit);
  Object.freeze(manifest.assets);
  return Object.freeze(manifest);
}

/** Resolve the contract once for both the bundle and its checked artifact. */
async function prepareSource(
  archive: PackageArchive,
  manifest: OrbPackageManifest,
): Promise<{ source: string; contract: NodeContract }> {
  const { bundleSource } = await import("./source.ts");
  const contract = archive.contract();
  const source = await bundleSource(manifest, archive, contract);
  return { source, contract };
}

/** Prepare the JavaScript to store in a source package's bundle member for Rust hosts. */
export async function bundleOrbPackage(location: Location): Promise<string> {
  const archive = await openPackage(location);
  const manifest = manifestOf(archive);
  if (manifest.kind !== "source") throw new Error("Only source Orb packages can be bundled");
  return (await prepareSource(archive, manifest)).source;
}

/** Prepare a .orb ZIP for the existing host install and reload APIs. */
export async function loadOrbPackage(
  location: Location,
  options: LoadOptions = {},
): Promise<OrbPackage> {
  const archive = await openPackage(location);
  const manifest = manifestOf(archive);
  let artifact: Uint8Array;
  if (manifest.kind === "source" && manifest.bundle === undefined) {
    const { source, contract } = await prepareSource(archive, manifest);
    artifact = contract.sourceArtifact(source, manifest.name, manifest.apiVersion);
  } else {
    artifact = archive.artifact();
  }
  const assets = new Map((manifest.assets ?? []).map((name) => [name, archive.file(name)!]));
  return {
    ...options,
    artifact,
    manifest,
    /** Expose declared resources without exposing package storage. */
    readAsset(name) {
      const asset = assets.get(name);
      return asset === undefined ? undefined : new Uint8Array(asset);
    },
  };
}
