//! TypeScript to JavaScript for the QuickJS sandbox (`T5.1`, `NFR-U3`).
//!
//! The source is parsed by a real TypeScript parser (oxc) and the type syntax is removed by its
//! TypeScript transform, the same way `tsc` and Babel's preset-typescript do: type annotations,
//! `interface`, `type`, `declare`, generics, `as` / `satisfies` / `!` assertions, `implements`,
//! type-only imports and exports. TypeScript constructs with runtime meaning (`enum`,
//! `namespace`, parameter properties) are compiled to JavaScript. Nothing else is lowered: the
//! output keeps the same ECMAScript syntax level as the input.
//!
//! Code that does not parse as TypeScript is rejected with the parser's message and line. The
//! generated JavaScript is parsed again before it is returned, so a transform bug cannot hand
//! QuickJS something other than what was checked.
//!
//! The output is printed from the syntax tree, so its layout and line numbers can differ from
//! the input. JSX (`.tsx`) is not supported.

use std::path::Path;

use oxc::allocator::Allocator;
use oxc::codegen::Codegen;
use oxc::diagnostics::OxcDiagnostic;
use oxc::parser::Parser;
use oxc::semantic::SemanticBuilder;
use oxc::span::SourceType;
use oxc::transformer::{TransformOptions, Transformer};

use crate::error::{PluginError, Result};

/// Turns a TypeScript source into JavaScript that runs directly in QuickJS, without external
/// build tools.
///
/// # Errors
///
/// [`PluginError::TsStrip`] when the source is not valid TypeScript, or when the transform
/// reports an error (for example a TypeScript construct it cannot compile).
pub fn strip_typescript(source: &str) -> Result<String> {
    let allocator = Allocator::default();
    // `ts()` is "unambiguous": a module when it has `import` / `export`, else a script.
    let source_type = SourceType::ts();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if parsed.fatal_error || parsed.diagnostics.has_errors() {
        return Err(first_error(
            "not valid TypeScript",
            source,
            parsed.diagnostics.errors(),
        ));
    }
    let mut program = parsed.program;

    let semantic = SemanticBuilder::new().with_enum_eval(true).build(&program);
    let scoping = semantic.semantic.into_scoping();

    let options = TransformOptions::default();
    let transformed = Transformer::new(&allocator, Path::new("plugin.ts"), &options)
        .build_with_scoping(scoping, &mut program);
    if transformed.diagnostics.has_errors() {
        return Err(first_error(
            "cannot compile",
            source,
            transformed.diagnostics.errors(),
        ));
    }

    let js = Codegen::new().build(&program).code;
    validate_javascript(&js, program.source_type.is_module())?;
    Ok(js)
}

/// Parses the generated JavaScript again (as a module or a script, as the input was) and
/// rejects it when it does not parse.
fn validate_javascript(js: &str, is_module: bool) -> Result<()> {
    let allocator = Allocator::default();
    let source_type = SourceType::mjs().with_module(is_module);
    let parsed = Parser::new(&allocator, js, source_type).parse();
    if parsed.fatal_error || parsed.diagnostics.has_errors() {
        return Err(first_error(
            "produced JavaScript that does not parse",
            js,
            parsed.diagnostics.errors(),
        ));
    }
    Ok(())
}

/// A [`PluginError::TsStrip`] with the first error's message and `line:column` in `text`.
fn first_error<'d>(
    what: &str,
    text: &str,
    mut errors: impl Iterator<Item = &'d OxcDiagnostic>,
) -> PluginError {
    let Some(error) = errors.next() else {
        return PluginError::TsStrip(what.to_owned());
    };
    let position = error
        .labels
        .first()
        .map(|label| {
            let offset = usize::try_from(label.offset())
                .unwrap_or(usize::MAX)
                .min(text.len());
            let before = text.get(..offset).unwrap_or_default();
            let line = before.matches('\n').count() + 1;
            let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
            format!(" at {line}:{column}")
        })
        .unwrap_or_default();
    PluginError::TsStrip(format!("{what}{position}: {}", error.message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use rquickjs::{CatchResultExt, Context, Runtime};

    /// Strips `ts` and runs it as a QuickJS script; returns the completion value as JSON text.
    fn run(ts: &str) -> Result<String> {
        let js = strip_typescript(ts)?;
        let rt = Runtime::new()?;
        let ctx = Context::full(&rt)?;
        let wrapped = format!("{js}\n;JSON.stringify(__result);");
        let out = ctx.with(|ctx| {
            ctx.eval::<String, _>(wrapped)
                .catch(&ctx)
                .map_err(|err| anyhow::anyhow!("QuickJS failed: {err}\n--- js ---\n{js}"))
        })?;
        Ok(out)
    }

    #[test]
    fn strips_interfaces_type_aliases_annotations_and_assertions() -> Result<()> {
        let ts = r#"
// interface FakeComment { x: number; }
interface PluginConfig {
    apiKey: string;
    retries?: number;
}

type Status = "ok" | "err";

declare function externalHelper(x: string): void;

export async function run<T>(input: { name: string }, count: number = 1): Promise<Record<string, unknown>> {
    const label: string = (input.name as unknown) as string;
    const ok = count > 0 ? "a:b" : "c:d";
    const obj = { kind: "type", url: "https://example.com" } as Record<string, string>;
    const msg = `hello ${label as string}: ${ok}`;
    const fnArrow = (x: number, y?: string): boolean => x > 0;
    return { label, ok, obj, msg, valid: fnArrow(count) };
}
"#;
        let js = strip_typescript(ts)?;
        assert!(!js.contains("interface PluginConfig"));
        assert!(!js.contains("type Status"));
        assert!(!js.contains("declare function"));
        assert!(!js.contains(" as "));
        assert!(js.contains("export async function run(input, count = 1)"));
        assert!(js.contains(r#"url: "https://example.com""#));
        assert!(js.contains("`hello ${label}: ${ok}`"));
        Ok(())
    }

    #[test]
    fn preserves_regex_and_ternary_colons() -> Result<()> {
        let ts = r#"
const re = /https?:\/\/[^/]+/;
const val: number = re.test("https://a") ? 1 : 2;
const __result = { val, src: re.source };
"#;
        assert_eq!(run(ts)?, r#"{"val":1,"src":"https?:\\/\\/[^/]+"}"#);
        Ok(())
    }

    /// Every case from review-3 P1, plus the TypeScript forms plugins commonly use. Each one is
    /// stripped and run, and the result is compared with what `tsc` output computes.
    #[test]
    fn corpus_runs_with_typescript_semantics() -> Result<()> {
        let cases: &[(&str, &str, &str)] = &[
            (
                // `tsc` parses `a < b > (c)` as a call with a type argument, `a<b>(c)`.
                "generic call that looks like comparisons",
                "const a = (v: number) => v * 2; const b = 1; const c = 5;\n\
                 const x = a < b > (c);\nconst __result = x;",
                "10",
            ),
            (
                "comparisons stay comparisons",
                "const a = 1, b = 2, c = 3;\nconst __result = [a < b, b > c, a < b && b > a];",
                "[true,false,true]",
            ),
            (
                "contextual keyword `declare` as a property name",
                "const o = { declare: 1, keep: 2 };\nconst __result = o;",
                r#"{"declare":1,"keep":2}"#,
            ),
            (
                "contextual keyword `interface` as a property name",
                "const o = { interface: { a: 1 }, keep: 2 };\nconst __result = o;",
                r#"{"interface":{"a":1},"keep":2}"#,
            ),
            (
                "`type`, `namespace`, `abstract` and `enum` as names",
                "const type = 'x'; const namespace = 1; const abstract = 2;\n\
                 const o = { type, namespace, abstract, enum: 3 };\nconst __result = o;",
                r#"{"type":"x","namespace":1,"abstract":2,"enum":3}"#,
            ),
            (
                "class fields with types, modifiers and `declare`",
                "class A {\n  x: number = 1;\n  private y = 2;\n  readonly z: string = 'z';\n  \
                 static s: number = 3;\n  declare d: number;\n  get sum(): number { return this.x + this.y; }\n}\n\
                 const a = new A();\nconst __result = [a.x, a.sum, a.z, A.s, 'd' in a];",
                r#"[1,3,"z",3,false]"#,
            ),
            (
                "generic arrow functions",
                "const id = <T,>(x: T): T => x;\nconst pair = <A, B>(a: A, b: B): [A, B] => [a, b];\n\
                 const __result = [id(5), pair('p', 2)];",
                r#"[5,["p",2]]"#,
            ),
            (
                "non-null assertions",
                "const foo: { bar: number } | undefined = { bar: 7 };\n\
                 const arr: number[] | null = [1, 2];\nconst __result = [foo!.bar, arr![1], foo!['bar']];",
                "[7,2,7]",
            ),
            (
                "object return type annotation",
                "function f(): { a: number } { return { a: 1 }; }\nconst __result = f();",
                r#"{"a":1}"#,
            ),
            (
                "enums, string enums and const enums",
                "enum Color { Red, Green = 5, Blue }\nenum Mode { On = 'on', Off = 'off' }\n\
                 const enum K { A = 1, B = A * 2 }\n\
                 const __result = [Color.Red, Color.Green, Color.Blue, Color[5], Mode.Off, K.B];",
                r#"[0,5,6,"Green","off",2]"#,
            ),
            (
                "implements, abstract classes and parameter properties",
                "interface Shape { area(): number }\nabstract class Base { abstract area(): number; }\n\
                 class Sq extends Base implements Shape {\n  constructor(private side: number, public name = 'sq') { super(); }\n  \
                 area(): number { return this.side * this.side; }\n}\n\
                 const s = new Sq(3);\nconst __result = [s.area(), s.name];",
                r#"[9,"sq"]"#,
            ),
            (
                "as, satisfies, angle-bracket assertions and as const",
                "const v = <number>(<unknown>4);\nconst w = ({ a: 1 } satisfies { a: number });\n\
                 const t = ['x', 'y'] as const;\nconst __result = [v, w.a, t.length, (v as any) + 1];",
                "[4,1,2,5]",
            ),
            (
                "explicit type arguments in calls and new",
                "function wrap<T>(x: T): T[] { return [x]; }\nconst m = new Map<string, number>([['k', 1]]);\n\
                 const __result = [wrap<number>(3), m.get('k')];",
                "[[3],1]",
            ),
            (
                "optional parameters, overloads and declare",
                "function g(x: number): number;\nfunction g(x: string): string;\n\
                 function g(x: any, y?: number): any { return y === undefined ? x : y; }\n\
                 declare const ext: number;\ndeclare module 'm' { export const q: number; }\n\
                 const __result = [g(1), g('s')];",
                r#"[1,"s"]"#,
            ),
            (
                "namespaces with values",
                "namespace NS { export const k = 4; export function f() { return k + 1; } }\n\
                 const __result = [NS.k, NS.f()];",
                "[4,5]",
            ),
            (
                "type-only forms leave nothing behind",
                "type U = { a: string } | null;\ninterface I<T> extends Array<T> { x: T }\n\
                 let u: U = null;\nlet fnType: (a: number) => string = (a) => String(a);\n\
                 const __result = [u, fnType(3)];",
                r#"[null,"3"]"#,
            ),
            (
                "strings, templates, regex and comments that look like types",
                "const s1 = 'interface X {}';\nconst s2 = \"a: number\";\n\
                 const t = `type T = ${1 + 1} as string`;\nconst re = /<T>(x)/;\n\
                 // const y: number = 1;\n/* enum E { A } */\nconst __result = [s1, s2, t, re.test('<T>x')];",
                r#"["interface X {}","a: number","type T = 2 as string",true]"#,
            ),
            (
                "generic class and type predicate",
                "class Box<T> { constructor(public v: T) {} map<U>(f: (v: T) => U): Box<U> { return new Box(f(this.v)); } }\n\
                 function isNum(x: unknown): x is number { return typeof x === 'number'; }\n\
                 const __result = [new Box(2).map((n) => n * 3).v, isNum(1), isNum('a')];",
                "[6,true,false]",
            ),
            (
                "this parameter, definite assignment and index signatures",
                "function h(this: { n: number }, k: number) { return this.n + k; }\nlet late!: number;\nlate = 2;\n\
                 const dict: { [key: string]: number } = { a: 1 };\nconst __result = [h.call({ n: 1 }, late), dict.a];",
                "[3,1]",
            ),
        ];
        for (name, ts, expected) in cases {
            let got = run(ts).map_err(|err| anyhow::anyhow!("case `{name}`: {err}"))?;
            assert_eq!(&got, expected, "case `{name}`");
        }
        Ok(())
    }

    #[test]
    fn invalid_typescript_is_rejected_with_its_line() {
        let err = strip_typescript("const a = 1;\nconst b: = 2;\n")
            .expect_err("a missing type must be a syntax error");
        let msg = err.to_string();
        assert!(msg.contains("not valid TypeScript at 2:"), "{msg}");
    }

    #[test]
    fn jsx_is_rejected() {
        assert!(strip_typescript("const el = <div>hi</div>;").is_err());
    }

    #[test]
    fn every_bundled_typescript_file_strips() -> Result<()> {
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/bundled");
        let mut checked = 0;
        for pkg in std::fs::read_dir(&bundled)? {
            let pkg = pkg?.path();
            // `packages/bundled` also holds files (`tsconfig.json`).
            if !pkg.is_dir() {
                continue;
            }
            for file in std::fs::read_dir(pkg)? {
                let path = file?.path();
                if path.extension().is_some_and(|ext| ext == "ts") {
                    let source = std::fs::read_to_string(&path)?;
                    strip_typescript(&source)
                        .map_err(|err| anyhow::anyhow!("{}: {err}", path.display()))?;
                    checked += 1;
                }
            }
        }
        assert!(
            checked > 0,
            "no bundled .ts files found in {}",
            bundled.display()
        );
        Ok(())
    }

    #[test]
    fn module_syntax_is_kept_and_type_imports_are_removed() -> Result<()> {
        let js = strip_typescript(
            "import type { T } from './t';\nimport { type U, v } from './v';\n\
             export const x: T = v as U;\nexport type Y = number;\nexport interface Z {}\n",
        )?;
        assert!(!js.contains("'./t'") && !js.contains("\"./t\""), "{js}");
        assert!(js.contains("import { v } from"), "{js}");
        assert!(js.contains("export const x = v;"), "{js}");
        assert!(!js.contains("Y") && !js.contains("Z"), "{js}");
        Ok(())
    }
}
