// The per-icon modules of `lucide` (`lucide/dist/esm/icons/<name>.mjs`), which ship without
// types. Each default-exports the icon's children: `[tag, attributes]` pairs.
declare module "lucide/dist/esm/icons/*.mjs" {
  const node: ReadonlyArray<
    readonly [tag: string, attrs: Readonly<Record<string, string | number | undefined>>]
  >;
  export default node;
}
