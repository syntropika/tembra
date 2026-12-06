/** Version 1 of the root orb.json manifest. */
export interface OrbPackageManifest {
  readonly formatVersion: 1;
  readonly name: string;
  readonly apiVersion: number;
  readonly kind: "source" | "component";
  readonly entry: string;
  readonly bundle?: string;
  readonly wit?: { readonly entry: string; readonly world?: string };
  readonly assets?: readonly string[];
}
