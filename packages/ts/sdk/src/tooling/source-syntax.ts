import ts from "typescript";

/** Require built-in module operations to identify their module during bundling. */
export function checkModuleNames(file: string, source: string): void {
  const parsed = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true);
  /** Reject browser and Node facilities absent from the embedded runtime. */
  function check(node: ts.Node): void {
    if (
      ts.isCallExpression(node) &&
      (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
        (ts.isIdentifier(node.expression) && node.expression.text === "require"))
    ) {
      const argument = node.arguments[0];
      if (!argument || !ts.isStringLiteralLike(argument))
        throw new Error(`${file}: dynamic module names must be resolved before publishing an orb`);
    }
    ts.forEachChild(node, check);
  }
  check(parsed);
}
