//! Pure-Rust lexical TypeScript type-stripper (`T5.1`, `NFR-U3`).
//!
//! Strips TypeScript-only syntax (`interface`, `type` aliases, `import type`, `declare`,
//! generic parameters, `: Type` annotations, and `as` / `satisfies` assertions) while
//! preserving comments, string/template literals, line structure, and valid JavaScript.

use crate::error::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    Whitespace,
    Newline,
    Comment,
    String,
    TemplateHead,   // `...${
    TemplateMiddle, // }...${
    TemplateTail,   // }...`
    TemplateNoSub,  // `...`
    Regex,
    Ident,
    Number,
    Punct,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    text: String,
}

impl Token {
    fn is_trivia(&self) -> bool {
        matches!(
            self.kind,
            TokKind::Whitespace | TokKind::Newline | TokKind::Comment
        )
    }

    fn is_ident(&self, s: &str) -> bool {
        self.kind == TokKind::Ident && self.text == s
    }

    fn is_punct(&self, s: &str) -> bool {
        self.kind == TokKind::Punct && self.text == s
    }
}

/// Strips TypeScript type annotations and type-only declarations so standard `.ts`
/// files run directly in QuickJS without external build tools.
pub fn strip_typescript(source: &str) -> Result<String> {
    let tokens = tokenize(source);
    let keep = process_tokens(&tokens);
    let mut out = String::with_capacity(source.len());
    for (idx, tok) in tokens.iter().enumerate() {
        if keep[idx] {
            out.push_str(&tok.text);
        } else if tok.kind == TokKind::Newline {
            // Preserve newlines so error line numbers remain aligned.
            out.push_str(&tok.text);
        }
    }
    Ok(out)
}

fn tokenize(src: &str) -> Vec<Token> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens: Vec<Token> = Vec::new();
    let mut template_brace_stack: Vec<usize> = Vec::new();
    let mut brace_depth = 0usize;

    while i < len {
        let b = bytes[i];

        // Newlines
        if b == b'\n' || (b == b'\r' && i + 1 < len && bytes[i + 1] == b'\n') {
            let start = i;
            if b == b'\r' {
                i += 2;
            } else {
                i += 1;
            }
            tokens.push(Token {
                kind: TokKind::Newline,
                text: src[start..i].to_owned(),
            });
            continue;
        }

        // Horizontal whitespace
        if b == b' ' || b == b'\t' || b == b'\r' {
            let start = i;
            while i < len && matches!(bytes[i], b' ' | b'\t' | b'\r') {
                i += 1;
            }
            tokens.push(Token {
                kind: TokKind::Whitespace,
                text: src[start..i].to_owned(),
            });
            continue;
        }

        // Line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            tokens.push(Token {
                kind: TokKind::Comment,
                text: src[start..i].to_owned(),
            });
            continue;
        }

        // Block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            tokens.push(Token {
                kind: TokKind::Comment,
                text: src[start..i].to_owned(),
            });
            continue;
        }

        // Single/double quoted strings
        if b == b'\'' || b == b'"' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                let c = bytes[i];
                if c == b'\\' {
                    i = (i + 2).min(len);
                } else if c == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            tokens.push(Token {
                kind: TokKind::String,
                text: src[start..i].to_owned(),
            });
            continue;
        }

        // Template literal start
        if b == b'`' {
            let (tok, next_i, opened_interp) = scan_template_chunk(src, i, true);
            i = next_i;
            if opened_interp {
                template_brace_stack.push(brace_depth);
            }
            tokens.push(tok);
            continue;
        }

        // Closing brace that may resume a template literal
        if b == b'}' {
            if let Some(&saved_depth) = template_brace_stack.last() {
                if brace_depth == saved_depth {
                    template_brace_stack.pop();
                    let (tok, next_i, opened_interp) = scan_template_chunk(src, i, false);
                    i = next_i;
                    if opened_interp {
                        template_brace_stack.push(brace_depth);
                    }
                    tokens.push(tok);
                    continue;
                }
            }
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            tokens.push(Token {
                kind: TokKind::Punct,
                text: "}".to_owned(),
            });
            continue;
        }

        if b == b'{' {
            brace_depth += 1;
            i += 1;
            tokens.push(Token {
                kind: TokKind::Punct,
                text: "{".to_owned(),
            });
            continue;
        }

        // Regex literal vs division `/`
        if b == b'/' && can_start_regex(&tokens) {
            let start = i;
            i += 1;
            let mut in_class = false;
            while i < len {
                let c = bytes[i];
                if c == b'\\' {
                    i = (i + 2).min(len);
                } else if c == b'[' {
                    in_class = true;
                    i += 1;
                } else if c == b']' {
                    in_class = false;
                    i += 1;
                } else if c == b'/' && !in_class {
                    i += 1;
                    while i < len && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    break;
                } else if c == b'\n' {
                    break;
                } else {
                    i += 1;
                }
            }
            tokens.push(Token {
                kind: TokKind::Regex,
                text: src[start..i].to_owned(),
            });
            continue;
        }

        // Numbers
        if b.is_ascii_digit() || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || bytes[i] == b'.'
                    || ((bytes[i] == b'+' || bytes[i] == b'-')
                        && i > start
                        && (bytes[i - 1] == b'e' || bytes[i - 1] == b'E')))
            {
                i += 1;
            }
            tokens.push(Token {
                kind: TokKind::Number,
                text: src[start..i].to_owned(),
            });
            continue;
        }

        // Identifiers (UTF-8 aware for non-ASCII identifiers)
        if is_ident_start_byte(b) || !b.is_ascii() {
            let start = i;
            if b.is_ascii() {
                i += 1;
            } else if let Some(ch) = src[i..].chars().next() {
                i += ch.len_utf8();
            } else {
                i += 1;
            }
            while i < len {
                let nb = bytes[i];
                if is_ident_continue_byte(nb) {
                    i += 1;
                } else if !nb.is_ascii() {
                    if let Some(ch) = src[i..].chars().next() {
                        i += ch.len_utf8();
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            tokens.push(Token {
                kind: TokKind::Ident,
                text: src[start..i].to_owned(),
            });
            continue;
        }

        // Multi-char punctuation
        let rest = &src[i..];
        let mut matched_punct: Option<&str> = None;
        for cand in [
            "===", "!==", ">>>", "...", "=>", "??", "?.", "==", "!=", "<=", ">=", "&&", "||", "++",
            "--", "**", "+=", "-=", "*=", "/=", "%=", "<<", ">>",
        ] {
            if rest.starts_with(cand) {
                matched_punct = Some(cand);
                break;
            }
        }
        if let Some(p) = matched_punct {
            i += p.len();
            tokens.push(Token {
                kind: TokKind::Punct,
                text: p.to_owned(),
            });
            continue;
        }

        // Single-char punctuation
        i += 1;
        tokens.push(Token {
            kind: TokKind::Punct,
            text: src[i - 1..i].to_owned(),
        });
    }

    tokens
}

fn scan_template_chunk(src: &str, start: usize, from_backtick: bool) -> (Token, usize, bool) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    while i < len {
        let c = bytes[i];
        if c == b'\\' {
            i = (i + 2).min(len);
        } else if c == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
            i += 2;
            let kind = if from_backtick {
                TokKind::TemplateHead
            } else {
                TokKind::TemplateMiddle
            };
            return (
                Token {
                    kind,
                    text: src[start..i].to_owned(),
                },
                i,
                true,
            );
        } else if c == b'`' {
            i += 1;
            let kind = if from_backtick {
                TokKind::TemplateNoSub
            } else {
                TokKind::TemplateTail
            };
            return (
                Token {
                    kind,
                    text: src[start..i].to_owned(),
                },
                i,
                false,
            );
        } else {
            i += 1;
        }
    }
    let kind = if from_backtick {
        TokKind::TemplateNoSub
    } else {
        TokKind::TemplateTail
    };
    (
        Token {
            kind,
            text: src[start..len].to_owned(),
        },
        len,
        false,
    )
}

fn can_start_regex(tokens: &[Token]) -> bool {
    let Some(prev) = tokens.iter().rev().find(|t| !t.is_trivia()) else {
        return true;
    };
    match prev.kind {
        TokKind::Punct => !matches!(prev.text.as_str(), ")" | "]" | "++" | "--"),
        TokKind::Ident => matches!(
            prev.text.as_str(),
            "return"
                | "throw"
                | "case"
                | "typeof"
                | "void"
                | "delete"
                | "in"
                | "instanceof"
                | "new"
                | "await"
                | "yield"
                | "else"
                | "do"
        ),
        TokKind::TemplateHead | TokKind::TemplateMiddle => true,
        _ => false,
    }
}

fn is_ident_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn next_non_trivia(tokens: &[Token], mut idx: usize) -> Option<usize> {
    while idx < tokens.len() {
        if !tokens[idx].is_trivia() {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

fn prev_non_trivia(tokens: &[Token], mut idx: usize) -> Option<usize> {
    while idx > 0 {
        idx -= 1;
        if !tokens[idx].is_trivia() {
            return Some(idx);
        }
    }
    None
}

fn is_statement_boundary(tokens: &[Token], idx: usize) -> bool {
    let Some(p) = prev_non_trivia(tokens, idx) else {
        return true;
    };
    if tokens[p].is_punct(";") || tokens[p].is_punct("{") || tokens[p].is_punct("}") {
        return true;
    }
    // Check if there is a newline between `p` and `idx` and `p` is not an infix operator.
    let has_newline = tokens[p + 1..idx]
        .iter()
        .any(|t| t.kind == TokKind::Newline);
    if !has_newline {
        return false;
    }
    !matches!(
        tokens[p].text.as_str(),
        "=" | "("
            | "["
            | ","
            | ":"
            | "?"
            | "+"
            | "-"
            | "*"
            | "/"
            | "%"
            | "&&"
            | "||"
            | "??"
            | "=>"
            | "."
    )
}

fn find_matching(tokens: &[Token], open_idx: usize, open: &str, close: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < tokens.len() {
        if tokens[i].is_punct(open) {
            depth += 1;
        } else if tokens[i].is_punct(close) {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_matching_angle(tokens: &[Token], open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut i = open_idx;
    while i < tokens.len() {
        let t = &tokens[i];
        if t.is_punct("(") {
            paren += 1;
        } else if t.is_punct(")") {
            if paren == 0 {
                return None;
            }
            paren -= 1;
        } else if t.is_punct("[") {
            bracket += 1;
        } else if t.is_punct("]") {
            if bracket == 0 {
                return None;
            }
            bracket -= 1;
        } else if t.is_punct("{") {
            brace += 1;
        } else if t.is_punct("}") {
            if brace == 0 {
                return None;
            }
            brace -= 1;
        } else if paren == 0 && bracket == 0 && brace == 0 {
            if t.is_punct("<") {
                depth += 1;
            } else if t.is_punct(">") {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            } else if t.is_punct(">>") {
                if depth <= 2 {
                    return Some(i);
                }
                depth -= 2;
            } else if t.is_punct(";") {
                return None;
            }
        }
        i += 1;
    }
    None
}

fn strip_range(keep: &mut [bool], tokens: &[Token], start: usize, end_inclusive: usize) {
    let end = end_inclusive.min(tokens.len().saturating_sub(1));
    for idx in start..=end {
        if tokens[idx].kind != TokKind::Newline {
            keep[idx] = false;
        }
    }
}

/// Scans a TypeScript type expression starting at `start` and returns the inclusive end index.
fn scan_type_end(
    tokens: &[Token],
    start: usize,
    stop_on_equals: bool,
    stop_on_comma: bool,
    stop_on_brace_open: bool,
    stop_on_arrow: bool,
) -> usize {
    let mut i = start;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut angle = 0usize;
    let mut last_kept = start.saturating_sub(1);

    while i < tokens.len() {
        let t = &tokens[i];
        if t.kind == TokKind::Whitespace || t.kind == TokKind::Comment {
            i += 1;
            continue;
        }
        if t.kind == TokKind::Newline {
            if paren == 0 && bracket == 0 && brace == 0 && angle == 0 {
                // Only continue across newline if the next token is `|` or `&` or `.` or `=>`
                if let Some(nn) = next_non_trivia(tokens, i + 1) {
                    if !matches!(tokens[nn].text.as_str(), "|" | "&") {
                        // Also allow leading `=` or `{`? No, those terminate the type!
                        if !stop_on_equals && !stop_on_brace_open {
                            break;
                        }
                        break;
                    }
                } else {
                    break;
                }
            }
            i += 1;
            continue;
        }

        if paren == 0 && bracket == 0 && brace == 0 && angle == 0 {
            if t.is_punct(";") || t.is_punct(")") || t.is_punct("]") || t.is_punct("}") {
                break;
            }
            if stop_on_comma && t.is_punct(",") {
                break;
            }
            if stop_on_equals && t.is_punct("=") {
                break;
            }
            if stop_on_brace_open && t.is_punct("{") {
                // Check if `{` is a type literal `{ a: string }` (when stop_on_brace_open is false)
                // When stop_on_brace_open is true (return types), `{` opens the function body!
                break;
            }
            if stop_on_arrow && t.is_punct("=>") {
                // In `(): (x: number) => void => ...`, `=>` at top level can be function type arrow
                // OR the arrow function body `=>`. Distinguish by checking if `stop_on_arrow` is
                // for expression-level `as Type =>` vs return-type `: A => B => body`.
                // For return types, if there's a preceding `(` inside the return type, wait: `paren`
                // handles `(x: number) => void` ONLY inside `(...)`. Unparenthesized `x => void` is rare.
                break;
            }
            if !stop_on_equals
                && matches!(
                    t.text.as_str(),
                    "==="
                        | "!=="
                        | "=="
                        | "!="
                        | "<="
                        | ">="
                        | "&&"
                        | "||"
                        | "??"
                        | "+"
                        | "-"
                        | "*"
                        | "/"
                        | "%"
                        | "**"
                        | "?"
                        | ":"
                        | "="
                        | "+="
                        | "-="
                )
            {
                break;
            }
            if !stop_on_equals && (t.is_ident("as") || t.is_ident("satisfies")) {
                // Allow callers to handle chained `as`, or stop here.
                break;
            }
            if !stop_on_equals
                && matches!(
                    t.text.as_str(),
                    "in" | "of" | "instanceof" | "extends" | "implements"
                )
            {
                // `extends` in `T extends U` could happen, but in `x as Foo in obj` `in` ends type.
                break;
            }
        }

        if t.is_punct("(") {
            paren += 1;
        } else if t.is_punct(")") {
            paren = paren.saturating_sub(1);
        } else if t.is_punct("[") {
            bracket += 1;
        } else if t.is_punct("]") {
            bracket = bracket.saturating_sub(1);
        } else if t.is_punct("{") {
            brace += 1;
        } else if t.is_punct("}") {
            brace = brace.saturating_sub(1);
        } else if t.is_punct("<") {
            angle += 1;
        } else if t.is_punct(">") {
            angle = angle.saturating_sub(1);
        } else if t.is_punct(">>") {
            angle = angle.saturating_sub(2);
        }

        last_kept = i;
        i += 1;
    }

    last_kept
}

fn is_param_list_open(tokens: &[Token], open_paren: usize) -> bool {
    let Some(close_paren) = find_matching(tokens, open_paren, "(", ")") else {
        return false;
    };
    // Case 1: arrow function `( ... ) =>` or `( ... ): Type =>`
    if let Some(after) = next_non_trivia(tokens, close_paren + 1) {
        if tokens[after].is_punct("=>") {
            return true;
        }
        if tokens[after].is_punct(":") {
            // Check if scanning return type reaches `=>` or `{`
            let ret_end = scan_type_end(tokens, after + 1, true, true, true, true);
            if let Some(after_ret) = next_non_trivia(tokens, ret_end + 1) {
                if tokens[after_ret].is_punct("=>") || tokens[after_ret].is_punct("{") {
                    return true;
                }
            }
        }
    }
    // Case 2: `function [name][<T>](` or method `name[<T>](...) {`
    if let Some(mut prev) = prev_non_trivia(tokens, open_paren) {
        if tokens[prev].is_punct(">") {
            // Walk back past `<...>`
            let mut depth = 1usize;
            while prev > 0 && depth > 0 {
                prev -= 1;
                if tokens[prev].is_punct(">") {
                    depth += 1;
                } else if tokens[prev].is_punct("<") {
                    depth -= 1;
                }
            }
            if let Some(p2) = prev_non_trivia(tokens, prev) {
                prev = p2;
            }
        }
        if tokens[prev].is_ident("function") || tokens[prev].is_punct("*") {
            return true;
        }
        if tokens[prev].kind == TokKind::Ident {
            if let Some(p2) = prev_non_trivia(tokens, prev) {
                if tokens[p2].is_ident("function") || tokens[p2].is_ident("async") {
                    return true;
                }
            }
            // Object or class method: `foo(a: number) {`
            if let Some(after) = next_non_trivia(tokens, close_paren + 1) {
                if tokens[after].is_punct("{") {
                    // Exclude `if (...) {`, `while (...) {`, `for (...) {`, `switch (...) {`, `catch (...) {`
                    if !matches!(
                        tokens[prev].text.as_str(),
                        "if" | "while" | "for" | "switch" | "catch" | "with"
                    ) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn process_tokens(tokens: &[Token]) -> Vec<bool> {
    let mut keep = vec![true; tokens.len()];
    let mut i = 0usize;
    let mut param_paren_closes: Vec<usize> = Vec::new();
    let mut var_decl_active = false;
    let mut ternary_depth = 0usize;
    let mut brace_kinds: Vec<char> = Vec::new(); // 'B' = block/class, 'O' = object literal

    while i < tokens.len() {
        if !keep[i] {
            i += 1;
            continue;
        }
        let tok = &tokens[i];
        if tok.is_trivia() {
            i += 1;
            continue;
        }

        // Track closing of active parameter list
        if let Some(&close_idx) = param_paren_closes.last() {
            if i == close_idx {
                param_paren_closes.pop();
                // Check for return type annotation `): ReturnType {` or `): ReturnType =>`
                if let Some(after) = next_non_trivia(tokens, i + 1) {
                    if tokens[after].is_punct(":") {
                        let ret_end = scan_type_end(tokens, after + 1, true, true, true, true);
                        if ret_end >= after {
                            strip_range(&mut keep, tokens, after, ret_end);
                        }
                    }
                }
                i += 1;
                continue;
            }
        }

        // Track ternary `?` vs `:` at current expression level
        if tok.is_punct("?") {
            // If inside param list, optional param `?` is handled below; otherwise ternary
            if param_paren_closes.is_empty() {
                ternary_depth += 1;
            }
            i += 1;
            continue;
        }
        if tok.is_punct(":") && param_paren_closes.is_empty() && ternary_depth > 0 {
            ternary_depth -= 1;
            i += 1;
            continue;
        }

        // Statement-start TypeScript declarations
        if is_statement_boundary(tokens, i) {
            var_decl_active = false;

            // `export interface ...` / `export type ...` / `export declare ...`
            if tok.is_ident("export") {
                if let Some(n1) = next_non_trivia(tokens, i + 1) {
                    if tokens[n1].is_ident("interface") {
                        if let Some(end) = strip_interface_decl(tokens, &mut keep, i) {
                            i = end + 1;
                            continue;
                        }
                    } else if tokens[n1].is_ident("type") {
                        if let Some(n2) = next_non_trivia(tokens, n1 + 1) {
                            if tokens[n2].is_punct("{") {
                                if let Some(end) =
                                    strip_until_semicolon_or_eol(tokens, &mut keep, i)
                                {
                                    i = end + 1;
                                    continue;
                                }
                            } else if is_type_alias_start(tokens, n1) {
                                if let Some(end) = strip_type_alias_decl(tokens, &mut keep, i) {
                                    i = end + 1;
                                    continue;
                                }
                            }
                        }
                    } else if tokens[n1].is_ident("declare") {
                        if let Some(end) = strip_declare_decl(tokens, &mut keep, i) {
                            i = end + 1;
                            continue;
                        }
                    }
                }
            }

            if tok.is_ident("interface") {
                if let Some(end) = strip_interface_decl(tokens, &mut keep, i) {
                    i = end + 1;
                    continue;
                }
            }

            if tok.is_ident("type") && is_type_alias_start(tokens, i) {
                if let Some(end) = strip_type_alias_decl(tokens, &mut keep, i) {
                    i = end + 1;
                    continue;
                }
            }

            if tok.is_ident("declare") {
                if let Some(end) = strip_declare_decl(tokens, &mut keep, i) {
                    i = end + 1;
                    continue;
                }
            }

            if tok.is_ident("import") {
                if let Some(n1) = next_non_trivia(tokens, i + 1) {
                    if tokens[n1].is_ident("type") {
                        if let Some(end) = strip_until_semicolon_or_eol(tokens, &mut keep, i) {
                            i = end + 1;
                            continue;
                        }
                    } else if tokens[n1].is_punct("{") {
                        strip_import_inline_types(tokens, &mut keep, n1);
                    }
                }
            }
        }

        // Variable declarations
        if tok.is_ident("let") || tok.is_ident("const") || tok.is_ident("var") {
            var_decl_active = true;
            i += 1;
            continue;
        }
        if tok.is_punct(";") {
            var_decl_active = false;
            i += 1;
            continue;
        }

        // Variable type annotation: `const x: Type = ...` or `let x!: Type;`
        if var_decl_active && param_paren_closes.is_empty() {
            if tok.is_punct("!") {
                if let Some(n1) = next_non_trivia(tokens, i + 1) {
                    if tokens[n1].is_punct(":") {
                        keep[i] = false;
                        let end = scan_type_end(tokens, n1 + 1, true, true, false, false);
                        if end >= n1 {
                            strip_range(&mut keep, tokens, n1, end);
                            var_decl_active = false;
                            i = end + 1;
                            continue;
                        }
                    }
                }
            }
            if tok.is_punct(":") && ternary_depth == 0 {
                let end = scan_type_end(tokens, i + 1, true, true, false, false);
                if end >= i {
                    strip_range(&mut keep, tokens, i, end);
                    var_decl_active = false;
                    i = end + 1;
                    continue;
                }
            }
            if tok.is_punct("=") {
                var_decl_active = false;
            }
        }

        // Track `{` as Block vs Object literal (heuristic for class/interface/object)
        if tok.is_punct("{") {
            let is_block = prev_non_trivia(tokens, i).is_none_or(|p| {
                tokens[p].is_punct(")")
                    || tokens[p].is_punct("=>")
                    || tokens[p].is_punct(";")
                    || tokens[p].is_punct("}")
                    || tokens[p].is_ident("else")
                    || tokens[p].is_ident("try")
                    || tokens[p].is_ident("finally")
                    || tokens[p].is_ident("do")
                    || (tokens[p].kind == TokKind::Ident
                        && prev_non_trivia(tokens, p)
                            .is_some_and(|p2| tokens[p2].is_ident("class")))
            });
            brace_kinds.push(if is_block { 'B' } else { 'O' });
            i += 1;
            continue;
        }
        if tok.is_punct("}") {
            brace_kinds.pop();
            i += 1;
            continue;
        }

        // Generic parameters on `function name<T>(...)` or `class Name<T>`
        if (tok.is_ident("function") || tok.is_ident("class"))
            && next_non_trivia(tokens, i + 1).is_some()
        {
            if let Some(name_idx) = next_non_trivia(tokens, i + 1) {
                if tokens[name_idx].kind == TokKind::Ident {
                    if let Some(lt_idx) = next_non_trivia(tokens, name_idx + 1) {
                        if tokens[lt_idx].is_punct("<") {
                            if let Some(gt_idx) = find_matching_angle(tokens, lt_idx) {
                                strip_range(&mut keep, tokens, lt_idx, gt_idx);
                            }
                        }
                    }
                }
            }
        }

        // Generic arguments on call expressions `fn<string>(...)`
        if tok.kind == TokKind::Ident {
            if let Some(lt_idx) = next_non_trivia(tokens, i + 1) {
                if tokens[lt_idx].is_punct("<") {
                    if let Some(gt_idx) = find_matching_angle(tokens, lt_idx) {
                        if let Some(after_gt) = next_non_trivia(tokens, gt_idx + 1) {
                            if tokens[after_gt].is_punct("(") {
                                strip_range(&mut keep, tokens, lt_idx, gt_idx);
                            }
                        }
                    }
                }
            }
        }

        // Parameter lists `(...)`
        if tok.is_punct("(") && is_param_list_open(tokens, i) {
            if let Some(close_idx) = find_matching(tokens, i, "(", ")") {
                strip_param_list_types(tokens, &mut keep, i, close_idx);
                param_paren_closes.push(close_idx);
                i += 1;
                continue;
            }
        }

        // Type assertions `expr as Type` / `expr satisfies Type`
        if (tok.is_ident("as") || tok.is_ident("satisfies")) && is_type_assertion_pos(tokens, i) {
            let mut end = scan_type_end(tokens, i + 1, false, true, false, false);
            while let Some(next_idx) = next_non_trivia(tokens, end + 1) {
                if tokens[next_idx].is_ident("as") || tokens[next_idx].is_ident("satisfies") {
                    end = scan_type_end(tokens, next_idx + 1, false, true, false, false);
                } else {
                    break;
                }
            }
            if end >= i {
                strip_range(&mut keep, tokens, i, end);
                i = end + 1;
                continue;
            }
        }

        i += 1;
    }

    keep
}

fn is_type_assertion_pos(tokens: &[Token], idx: usize) -> bool {
    let Some(prev) = prev_non_trivia(tokens, idx) else {
        return false;
    };
    if tokens[prev].is_punct(".") || tokens[prev].is_punct("*") || tokens[prev].is_punct("{") {
        return false;
    }
    // In `const obj = { as: 1 }`, `as` is followed by `:`!
    if let Some(next) = next_non_trivia(tokens, idx + 1) {
        if tokens[next].is_punct(":") || tokens[next].is_punct("from") {
            return false;
        }
    }
    let same_line_after_brace = tokens[prev].is_punct("}")
        && !tokens[prev + 1..idx]
            .iter()
            .any(|t| t.kind == TokKind::Newline);
    matches!(
        tokens[prev].kind,
        TokKind::Ident
            | TokKind::Number
            | TokKind::String
            | TokKind::TemplateNoSub
            | TokKind::TemplateTail
            | TokKind::Regex
    ) || tokens[prev].is_punct(")")
        || tokens[prev].is_punct("]")
        || same_line_after_brace
}

fn strip_param_list_types(tokens: &[Token], keep: &mut [bool], open: usize, close: usize) {
    let mut i = open + 1;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut in_default = false;

    while i < close {
        if tokens[i].is_trivia() {
            i += 1;
            continue;
        }
        let t = &tokens[i];
        if paren == 0 && bracket == 0 && brace == 0 {
            if t.is_punct(",") {
                in_default = false;
                i += 1;
                continue;
            }
            if t.is_punct("=") {
                in_default = true;
                i += 1;
                continue;
            }
            if !in_default {
                // Strip optional `?` before `:` / `,` / `)` / `=`
                if t.is_punct("?") {
                    if let Some(next) = next_non_trivia(tokens, i + 1) {
                        if tokens[next].is_punct(":")
                            || tokens[next].is_punct(",")
                            || tokens[next].is_punct(")")
                            || tokens[next].is_punct("=")
                        {
                            keep[i] = false;
                            i += 1;
                            continue;
                        }
                    }
                }
                // Strip `: Type` up to `,`, `=`, or `close`
                if t.is_punct(":") {
                    let end = scan_type_end_in_params(tokens, i + 1, close);
                    if end >= i {
                        strip_range(keep, tokens, i, end);
                        i = end + 1;
                        continue;
                    }
                }
                // Strip access modifiers in constructor params (`public x`, `readonly x`)
                if matches!(
                    t.text.as_str(),
                    "public" | "private" | "protected" | "readonly"
                ) && next_non_trivia(tokens, i + 1)
                    .is_some_and(|n| tokens[n].kind == TokKind::Ident)
                {
                    keep[i] = false;
                    i += 1;
                    continue;
                }
            }
        }

        if t.is_punct("(") {
            paren += 1;
        } else if t.is_punct(")") {
            paren = paren.saturating_sub(1);
        } else if t.is_punct("[") {
            bracket += 1;
        } else if t.is_punct("]") {
            bracket = bracket.saturating_sub(1);
        } else if t.is_punct("{") {
            brace += 1;
        } else if t.is_punct("}") {
            brace = brace.saturating_sub(1);
        }
        i += 1;
    }
}

fn scan_type_end_in_params(tokens: &[Token], start: usize, close: usize) -> usize {
    let mut i = start;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut angle = 0usize;
    let mut last = start.saturating_sub(1);

    while i < close {
        let t = &tokens[i];
        if t.is_trivia() {
            i += 1;
            continue;
        }
        if paren == 0
            && bracket == 0
            && brace == 0
            && angle == 0
            && (t.is_punct(",") || t.is_punct("="))
        {
            break;
        }
        if t.is_punct("(") {
            paren += 1;
        } else if t.is_punct(")") {
            paren = paren.saturating_sub(1);
        } else if t.is_punct("[") {
            bracket += 1;
        } else if t.is_punct("]") {
            bracket = bracket.saturating_sub(1);
        } else if t.is_punct("{") {
            brace += 1;
        } else if t.is_punct("}") {
            brace = brace.saturating_sub(1);
        } else if t.is_punct("<") {
            angle += 1;
        } else if t.is_punct(">") {
            angle = angle.saturating_sub(1);
        } else if t.is_punct(">>") {
            angle = angle.saturating_sub(2);
        }
        last = i;
        i += 1;
    }
    last
}

fn is_type_alias_start(tokens: &[Token], type_idx: usize) -> bool {
    let Some(name_idx) = next_non_trivia(tokens, type_idx + 1) else {
        return false;
    };
    if tokens[name_idx].kind != TokKind::Ident {
        return false;
    }
    let Some(after_name) = next_non_trivia(tokens, name_idx + 1) else {
        return false;
    };
    if tokens[after_name].is_punct("=") {
        return true;
    }
    if tokens[after_name].is_punct("<") {
        if let Some(gt) = find_matching_angle(tokens, after_name) {
            if let Some(after_gt) = next_non_trivia(tokens, gt + 1) {
                return tokens[after_gt].is_punct("=");
            }
        }
    }
    false
}

fn strip_interface_decl(tokens: &[Token], keep: &mut [bool], start: usize) -> Option<usize> {
    let mut i = start;
    while i < tokens.len() {
        if tokens[i].is_punct("{") {
            let close = find_matching(tokens, i, "{", "}")?;
            let mut end = close;
            if let Some(after) = next_non_trivia(tokens, close + 1) {
                if tokens[after].is_punct(";") {
                    end = after;
                }
            }
            strip_range(keep, tokens, start, end);
            return Some(end);
        }
        if tokens[i].is_punct(";") {
            return None;
        }
        i += 1;
    }
    None
}

fn strip_type_alias_decl(tokens: &[Token], keep: &mut [bool], start: usize) -> Option<usize> {
    let mut i = start;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut angle = 0usize;
    let mut seen_eq = false;

    while i < tokens.len() {
        let t = &tokens[i];
        if t.kind == TokKind::Whitespace || t.kind == TokKind::Comment {
            i += 1;
            continue;
        }
        if t.kind == TokKind::Newline {
            if seen_eq && paren == 0 && bracket == 0 && brace == 0 && angle == 0 {
                // Continue if line ends with `=`/`|`/`&`, or next line starts with `|`/`&`
                let prev = prev_non_trivia(tokens, i);
                let next = next_non_trivia(tokens, i + 1);
                let prev_continues = prev.is_some_and(|p| {
                    matches!(tokens[p].text.as_str(), "=" | "|" | "&" | "extends")
                });
                let next_continues =
                    next.is_some_and(|n| matches!(tokens[n].text.as_str(), "|" | "&"));
                if !prev_continues && !next_continues {
                    strip_range(keep, tokens, start, i);
                    return Some(i);
                }
            }
            i += 1;
            continue;
        }

        if paren == 0 && bracket == 0 && brace == 0 && angle == 0 {
            if t.is_punct("=") && !seen_eq {
                seen_eq = true;
                i += 1;
                continue;
            }
            if t.is_punct(";") {
                strip_range(keep, tokens, start, i);
                return Some(i);
            }
        }

        if t.is_punct("(") {
            paren += 1;
        } else if t.is_punct(")") {
            paren = paren.saturating_sub(1);
        } else if t.is_punct("[") {
            bracket += 1;
        } else if t.is_punct("]") {
            bracket = bracket.saturating_sub(1);
        } else if t.is_punct("{") {
            brace += 1;
        } else if t.is_punct("}") {
            brace = brace.saturating_sub(1);
        } else if t.is_punct("<") {
            angle += 1;
        } else if t.is_punct(">") {
            angle = angle.saturating_sub(1);
        }
        i += 1;
    }

    strip_range(keep, tokens, start, tokens.len().saturating_sub(1));
    Some(tokens.len().saturating_sub(1))
}

fn strip_declare_decl(tokens: &[Token], keep: &mut [bool], start: usize) -> Option<usize> {
    let mut i = start;
    let mut brace = 0usize;
    while i < tokens.len() {
        let t = &tokens[i];
        if t.is_punct("{") {
            let close = find_matching(tokens, i, "{", "}")?;
            strip_range(keep, tokens, start, close);
            return Some(close);
        }
        if brace == 0 && t.is_punct(";") {
            strip_range(keep, tokens, start, i);
            return Some(i);
        }
        if brace == 0 && t.kind == TokKind::Newline {
            strip_range(keep, tokens, start, i);
            return Some(i);
        }
        if t.is_punct("{") {
            brace += 1;
        } else if t.is_punct("}") {
            brace = brace.saturating_sub(1);
        }
        i += 1;
    }
    None
}

fn strip_until_semicolon_or_eol(
    tokens: &[Token],
    keep: &mut [bool],
    start: usize,
) -> Option<usize> {
    let mut i = start;
    let mut brace = 0usize;
    while i < tokens.len() {
        if tokens[i].is_punct("{") {
            brace += 1;
        } else if tokens[i].is_punct("}") {
            brace = brace.saturating_sub(1);
        } else if brace == 0 && (tokens[i].is_punct(";") || tokens[i].kind == TokKind::Newline) {
            strip_range(keep, tokens, start, i);
            return Some(i);
        }
        i += 1;
    }
    strip_range(keep, tokens, start, tokens.len().saturating_sub(1));
    Some(tokens.len().saturating_sub(1))
}

fn strip_import_inline_types(tokens: &[Token], keep: &mut [bool], open_brace: usize) {
    let Some(close_brace) = find_matching(tokens, open_brace, "{", "}") else {
        return;
    };
    let mut i = open_brace + 1;
    while i < close_brace {
        if tokens[i].is_ident("type") {
            if let Some(name_idx) = next_non_trivia(tokens, i + 1) {
                if tokens[name_idx].kind == TokKind::Ident && name_idx < close_brace {
                    let mut end = name_idx;
                    if let Some(after) = next_non_trivia(tokens, name_idx + 1) {
                        if tokens[after].is_punct(",") && after < close_brace {
                            end = after;
                        }
                    }
                    strip_range(keep, tokens, i, end);
                    i = end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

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
        assert!(js.contains("// interface FakeComment"));
        assert!(!js.contains("interface PluginConfig"));
        assert!(!js.contains("type Status"));
        assert!(!js.contains("declare function"));
        assert!(js.contains("export async function run(input, count = 1)"));
        assert!(
            js.contains("const label = (input.name );")
                || js.contains("const label = (input.name) ;")
                || js.contains("const label = (input.name ) ;")
                || !js.contains("as unknown")
        );
        assert!(js.contains(r#"const ok = count > 0 ? "a:b" : "c:d";"#));
        assert!(js.contains(r#"url: "https://example.com""#));
        assert!(js.contains("`hello ${label }: ${ok}`") || !js.contains("as string"));
        assert!(js.contains("(x, y)=> x > 0") || js.contains("(x, y) => x > 0"));
        Ok(())
    }

    #[test]
    fn preserves_regex_and_ternary_colons() -> Result<()> {
        let ts = r#"
const re = /https?:\/\/[^/]+/;
const val: number = re.test("https://a") ? 1 : 2;
"#;
        let js = strip_typescript(ts)?;
        assert!(js.contains("/https?:\\/\\/[^/]+/"));
        assert!(js.contains("? 1 : 2"));
        assert!(!js.contains(": number"));
        Ok(())
    }
}
