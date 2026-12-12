//! Full Enforce Script Lexer and Recursive-Descent Parser producing [`ProgramUnit`] ASTs.
//!
//! Enforces a strict recursion depth bound (`MAX_PARSE_DEPTH`) so untrusted or malformed
//! scripts return clean [`ScriptCompileError`] diagnostics and never panic or stack overflow.

use super::ast::*;
use crate::script_vm::ScriptCompileError;

pub const MAX_PARSE_DEPTH: usize = 64;

#[derive(Debug, Clone)]
struct Lexeme {
    text: String,
    kind: LexKind,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum LexKind {
    Ident,
    IntLit(i64),
    FloatLit(f64),
    StringLit,
    SingleQuoted,
    Sym,
}

fn lex_script(source: &str) -> Result<Vec<Lexeme>, ScriptCompileError> {
    let bytes = source.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4);
    let mut i = 0usize;

    // Skip UTF-8 BOM if present
    if bytes.starts_with(b"\xef\xbb\xbf") {
        i = 3;
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment fallback (if caller skipped preprocessor)
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment fallback
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(ScriptCompileError::Tokenize {
                    offset: start,
                    message: "unterminated block comment".to_string(),
                });
            }
            continue;
        }
        // Stray directive line fallback
        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Double or single quoted string
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            let mut raw = String::new();
            let mut closed = false;
            while i < bytes.len() {
                let ch = source[i..].chars().next().unwrap_or('\0');
                let step = ch.len_utf8();
                if bytes[i] == b'\\' {
                    i += 1;
                    if i >= bytes.len() {
                        break;
                    }
                    let esc = source[i..].chars().next().unwrap_or('\0');
                    i += esc.len_utf8();
                    match esc {
                        'n' => raw.push('\n'),
                        'r' => raw.push('\r'),
                        't' => raw.push('\t'),
                        '\\' => raw.push('\\'),
                        '"' => raw.push('"'),
                        '\'' => raw.push('\''),
                        '0' => raw.push('\0'),
                        'x' => {
                            if let Some(hex_bytes) = bytes.get(i..i + 2)
                                && hex_bytes[0].is_ascii_hexdigit()
                                && hex_bytes[1].is_ascii_hexdigit()
                                && let Ok(hex_str) = std::str::from_utf8(hex_bytes)
                                && let Ok(byte_val) = u8::from_str_radix(hex_str, 16)
                            {
                                raw.push(byte_val as char);
                                i += 2;
                            } else {
                                raw.push('x');
                            }
                        }
                        other => raw.push(other),
                    }
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    closed = true;
                    break;
                }
                raw.push(ch);
                i += step;
            }
            if !closed {
                return Err(ScriptCompileError::Tokenize {
                    offset: start,
                    message: "unterminated string literal".to_string(),
                });
            }
            out.push(Lexeme {
                text: raw,
                kind: if quote == b'"' {
                    LexKind::StringLit
                } else {
                    LexKind::SingleQuoted
                },
                start,
                end: i,
            });
            continue;
        }
        // Identifier
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Lexeme {
                text: source[start..i].to_string(),
                kind: LexKind::Ident,
                start,
                end: i,
            });
            continue;
        }
        // Number literal
        if b.is_ascii_digit()
            || (b == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            if b == b'0' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'x' | b'X') {
                i += 2;
                let digits_start = i;
                while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let digits = &source[digits_start..i];
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let v = u64::from_str_radix(digits, 16)
                    .map(|u| u as i64)
                    .map_err(|_| ScriptCompileError::Parse {
                        offset: start,
                        message: format!("invalid hex integer literal `{}`", &source[start..i]),
                    })?;
                out.push(Lexeme {
                    text: source[start..i].to_string(),
                    kind: LexKind::IntLit(v),
                    start,
                    end: i,
                });
                continue;
            }
            if b == b'0' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'b' | b'B') {
                i += 2;
                let digits_start = i;
                while i < bytes.len() && matches!(bytes[i], b'0' | b'1') {
                    i += 1;
                }
                let digits = &source[digits_start..i];
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let v = u64::from_str_radix(digits, 2)
                    .map(|u| u as i64)
                    .map_err(|_| ScriptCompileError::Parse {
                        offset: start,
                        message: format!("invalid binary integer literal `{}`", &source[start..i]),
                    })?;
                out.push(Lexeme {
                    text: source[start..i].to_string(),
                    kind: LexKind::IntLit(v),
                    start,
                    end: i,
                });
                continue;
            }

            let mut is_float = b == b'.';
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if !is_float && i < bytes.len() && bytes[i] == b'.' {
                // Only treat `.` as decimal point if followed by digit or non-ident (avoid `1.Method()` ambiguity)
                if i + 1 >= bytes.len() || !bytes[i + 1].is_ascii_alphabetic() {
                    is_float = true;
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
                let mut e_end = i + 1;
                if e_end < bytes.len() && matches!(bytes[e_end], b'+' | b'-') {
                    e_end += 1;
                }
                if e_end < bytes.len() && bytes[e_end].is_ascii_digit() {
                    is_float = true;
                    while e_end < bytes.len() && bytes[e_end].is_ascii_digit() {
                        e_end += 1;
                    }
                    i = e_end;
                }
            }
            let num_end = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                if matches!(bytes[i], b'f' | b'F') {
                    is_float = true;
                }
                i += 1;
            }
            let num_slice = &source[start..num_end];
            if is_float {
                let v = num_slice.parse::<f64>().map_err(|_| ScriptCompileError::Parse {
                    offset: start,
                    message: format!("invalid float literal `{}`", &source[start..i]),
                })?;
                out.push(Lexeme {
                    text: source[start..i].to_string(),
                    kind: LexKind::FloatLit(v),
                    start,
                    end: i,
                });
            } else {
                let v = num_slice
                    .parse::<i64>()
                    .or_else(|_| num_slice.parse::<u64>().map(|u| u as i64))
                    .map_err(|_| ScriptCompileError::Parse {
                        offset: start,
                        message: format!("invalid integer literal `{}`", &source[start..i]),
                    })?;
                out.push(Lexeme {
                    text: source[start..i].to_string(),
                    kind: LexKind::IntLit(v),
                    start,
                    end: i,
                });
            }
            continue;
        }
        // Multi-character operators (NOTE: `>` is kept single-char so nested generics `array<array<int>>` parse cleanly!)
        if b.is_ascii_punctuation() {
            let start = i;
            if bytes.get(i..i + 3) == Some(b"<<=") {
                i += 3;
                out.push(Lexeme {
                    text: "<<=".to_string(),
                    kind: LexKind::Sym,
                    start,
                    end: i,
                });
                continue;
            }
            if let Some(two) = bytes.get(i..i + 2) {
                let matched = match two {
                    b"==" => Some("=="),
                    b"!=" => Some("!="),
                    b"<=" => Some("<="),
                    b">=" => Some(">="),
                    b"&&" => Some("&&"),
                    b"||" => Some("||"),
                    b"++" => Some("++"),
                    b"--" => Some("--"),
                    b"+=" => Some("+="),
                    b"-=" => Some("-="),
                    b"*=" => Some("*="),
                    b"/=" => Some("/="),
                    b"%=" => Some("%="),
                    b"&=" => Some("&="),
                    b"|=" => Some("|="),
                    b"^=" => Some("^="),
                    b"<<" => Some("<<"),
                    b"::" => Some("::"),
                    _ => None,
                };
                if let Some(op_str) = matched {
                    i += 2;
                    out.push(Lexeme {
                        text: op_str.to_string(),
                        kind: LexKind::Sym,
                        start,
                        end: i,
                    });
                    continue;
                }
            }
            i += 1;
            out.push(Lexeme {
                text: source[start..i].to_string(),
                kind: LexKind::Sym,
                start,
                end: i,
            });
            continue;
        }

        return Err(ScriptCompileError::Tokenize {
            offset: i,
            message: format!("unexpected byte 0x{b:02x}"),
        });
    }

    Ok(out)
}

/// Parses a preprocessed Enforce Script source unit into an AST [`ProgramUnit`].
pub fn parse_program_unit(
    origin: impl Into<String>,
    source: &str,
) -> Result<ProgramUnit, ScriptCompileError> {
    let lexemes = lex_script(source)?;
    let mut parser = Parser {
        lexemes: &lexemes,
        pos: 0,
        depth: 0,
    };
    let items = parser.parse_top_level()?;
    Ok(ProgramUnit {
        origin: origin.into(),
        items,
    })
}

struct Parser<'a> {
    lexemes: &'a [Lexeme],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    #[inline]
    fn peek(&self) -> Option<&'a Lexeme> {
        self.lexemes.get(self.pos)
    }

    #[inline]
    fn peek_at(&self, offset: usize) -> Option<&'a Lexeme> {
        self.lexemes.get(self.pos + offset)
    }

    #[inline]
    fn at_text(&self, text: &str) -> bool {
        self.peek().is_some_and(|l| l.text == text)
    }

    #[inline]
    fn at_ident(&self) -> bool {
        self.peek().is_some_and(|l| l.kind == LexKind::Ident)
    }

    fn eat(&mut self, text: &str) -> bool {
        if self.at_text(text) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_shr_assign(&mut self) -> bool {
        if let (Some(a), Some(b)) = (self.peek(), self.peek_at(1))
            && a.kind == LexKind::Sym
            && b.kind == LexKind::Sym
            && a.text == ">"
            && b.text == ">="
            && a.end == b.start
        {
            self.pos += 2;
            true
        } else {
            false
        }
    }

    fn err(&self, message: impl Into<String>) -> ScriptCompileError {
        let offset = self
            .peek()
            .map(|l| l.start)
            .or_else(|| self.lexemes.last().map(|l| l.end))
            .unwrap_or(0);
        ScriptCompileError::Parse {
            offset,
            message: message.into(),
        }
    }

    fn expect(&mut self, text: &str) -> Result<(), ScriptCompileError> {
        if self.eat(text) {
            Ok(())
        } else {
            let got = self
                .peek()
                .map(|l| l.text.as_str())
                .unwrap_or("<EOF>");
            Err(self.err(format!("expected `{text}`, found `{got}`")))
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<String, ScriptCompileError> {
        let Some(tok) = self.peek() else {
            return Err(self.err(format!("expected {what}, found <EOF>")));
        };
        if tok.kind != LexKind::Ident {
            return Err(self.err(format!("expected {what}, found `{}`", tok.text)));
        }
        let s = tok.text.clone();
        self.pos += 1;
        Ok(s)
    }

    fn enter_depth(&mut self) -> Result<(), ScriptCompileError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(self.err("maximum syntax nesting depth exceeded"));
        }
        Ok(())
    }

    fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn skip_attributes(&mut self) -> Result<(), ScriptCompileError> {
        while self.at_text("[") {
            let save = self.pos;
            self.pos += 1;
            let mut bracket_depth = 1usize;
            while bracket_depth > 0 {
                let Some(t) = self.peek() else {
                    self.pos = save;
                    return Err(self.err("unterminated `[...]` attribute"));
                };
                if t.text == "[" {
                    bracket_depth += 1;
                } else if t.text == "]" {
                    bracket_depth -= 1;
                }
                self.pos += 1;
            }
        }
        Ok(())
    }

    fn parse_modifiers(&mut self) -> Modifiers {
        let mut m = Modifiers::default();
        while let Some(tok) = self.peek() {
            if tok.kind != LexKind::Ident {
                break;
            }
            match tok.text.as_str() {
                "modded" => m.is_modded = true,
                "override" => m.is_override = true,
                "static" => m.is_static = true,
                "const" => m.is_const = true,
                "private" => m.is_private = true,
                "protected" => m.is_protected = true,
                "public" => {}
                "ref" => m.is_ref = true,
                "autoptr" => m.is_autoptr = true,
                "proto" => m.is_proto = true,
                "native" => m.is_native = true,
                "external" => m.is_external = true,
                "out" => m.is_out = true,
                "inout" => m.is_inout = true,
                "owned" => m.is_owned = true,
                "sealed" => m.is_sealed = true,
                "volatile" | "event" | "reference" | "notnull" => {}
                _ => break,
            }
            self.pos += 1;
        }
        m
    }

    fn parse_top_level(&mut self) -> Result<Vec<TopLevelItem>, ScriptCompileError> {
        let mut items = Vec::new();
        while self.peek().is_some() {
            if self.eat(";") {
                continue;
            }
            self.skip_attributes()?;
            if self.peek().is_none() {
                break;
            }
            let mods = self.parse_modifiers();
            if self.eat("enum") {
                items.push(TopLevelItem::Enum(self.parse_enum_body(mods.is_modded)?));
                let _ = self.eat(";");
            } else if self.eat("typedef") {
                items.push(TopLevelItem::Typedef(self.parse_typedef_body()?));
            } else if self.eat("class") {
                items.push(TopLevelItem::Class(self.parse_class_body(mods)?));
                let _ = self.eat(";");
            } else if self.at_ident() {
                let ty = self.parse_type_ref()?;
                let name = self.expect_ident("function or variable name")?;
                if self.at_text("(") {
                    let func =
                        self.parse_function_after_name(mods, MethodKind::Normal, ty, name)?;
                    items.push(TopLevelItem::Function(func));
                } else {
                    let var_decl = self.parse_var_decl_after_first_name(mods, ty, name)?;
                    items.push(TopLevelItem::GlobalVar(var_decl));
                }
            } else {
                let tok = self.peek().unwrap();
                return Err(self.err(format!("unexpected top-level token `{}`", tok.text)));
            }
        }
        Ok(items)
    }

    fn parse_enum_body(&mut self, is_modded: bool) -> Result<EnumDecl, ScriptCompileError> {
        let name = if self.at_text("{") {
            String::new()
        } else {
            self.expect_ident("enum name")?
        };
        let base = if self.eat(":") || self.eat("extends") {
            Some(self.expect_ident("base enum name")?)
        } else {
            None
        };
        self.expect("{")?;
        let mut variants = Vec::new();
        while !self.at_text("}") {
            if self.peek().is_none() {
                return Err(self.err("unterminated enum declaration"));
            }
            let vname = self.expect_ident("enum variant name")?;
            let value = if self.eat("=") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            variants.push(EnumVariant { name: vname, value });
            if !self.eat(",") {
                break;
            }
        }
        self.expect("}")?;
        Ok(EnumDecl {
            is_modded,
            name,
            base,
            variants,
        })
    }

    fn parse_typedef_body(&mut self) -> Result<TypedefDecl, ScriptCompileError> {
        let _mods = self.parse_modifiers();
        let target = self.parse_type_ref()?;
        let alias = self.expect_ident("typedef alias name")?;
        self.expect(";")?;
        Ok(TypedefDecl { alias, target })
    }

    fn parse_class_body(&mut self, modifiers: Modifiers) -> Result<ClassDecl, ScriptCompileError> {
        let name = self.expect_ident("class name")?;
        let mut type_params = Vec::new();
        if self.eat("<") {
            while !self.at_text(">") {
                if self.peek().is_none() {
                    return Err(self.err("unterminated class generic parameter list"));
                }
                // `class Box<Class T>` or `class Box<T>`
                let first = self.expect_ident("generic type parameter")?;
                if self.at_ident() {
                    let param = self.expect_ident("generic type parameter name")?;
                    type_params.push(param);
                } else {
                    type_params.push(first);
                }
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(">")?;
        }

        let base = if self.eat(":") || self.eat("extends") {
            Some(self.parse_type_ref()?)
        } else {
            None
        };

        // Forward declaration `class Foo;`
        if self.eat(";") {
            return Ok(ClassDecl {
                modifiers,
                name,
                type_params,
                base,
                members: Vec::new(),
                is_forward: true,
            });
        }

        self.expect("{")?;
        let mut members = Vec::new();
        while !self.at_text("}") {
            if self.peek().is_none() {
                return Err(self.err(format!("unterminated class `{name}` body")));
            }
            if self.eat(";") {
                continue;
            }
            self.skip_attributes()?;
            if self.at_text("}") {
                break;
            }
            let mem_mods = self.parse_modifiers();
            if self.eat("enum") {
                members.push(ClassMember::Enum(self.parse_enum_body(mem_mods.is_modded)?));
                let _ = self.eat(";");
                continue;
            }
            if self.eat("typedef") {
                members.push(ClassMember::Typedef(self.parse_typedef_body()?));
                continue;
            }
            // Destructor `~ClassName()`
            if self.eat("~") {
                let dtor_name = self.expect_ident("destructor name")?;
                let func = self.parse_function_after_name(
                    mem_mods,
                    MethodKind::Destructor,
                    TypeRef::void(),
                    format!("~{dtor_name}"),
                )?;
                members.push(ClassMember::Method(func));
                continue;
            }
            // Constructor without return type: `ClassName(...)`
            if self.peek().is_some_and(|t| t.kind == LexKind::Ident && t.text == name)
                && self.peek_at(1).is_some_and(|t| t.text == "(")
            {
                self.pos += 1;
                let func = self.parse_function_after_name(
                    mem_mods,
                    MethodKind::Constructor,
                    TypeRef::void(),
                    name.clone(),
                )?;
                members.push(ClassMember::Method(func));
                continue;
            }

            let ty = self.parse_type_ref()?;
            // Destructor with `void`: `void ~ClassName()`
            if ty.name == "void" && self.eat("~") {
                let dtor_name = self.expect_ident("destructor name")?;
                let func = self.parse_function_after_name(
                    mem_mods,
                    MethodKind::Destructor,
                    ty,
                    format!("~{dtor_name}"),
                )?;
                members.push(ClassMember::Method(func));
                continue;
            }

            let member_name = self.expect_ident("class member name")?;
            if self.at_text("(") {
                let kind = if ty.name == "void" && member_name == name {
                    MethodKind::Constructor
                } else {
                    MethodKind::Normal
                };
                let func = self.parse_function_after_name(mem_mods, kind, ty, member_name)?;
                members.push(ClassMember::Method(func));
            } else {
                let field = self.parse_var_decl_after_first_name(mem_mods, ty, member_name)?;
                members.push(ClassMember::Field(field));
            }
        }
        self.expect("}")?;

        Ok(ClassDecl {
            modifiers,
            name,
            type_params,
            base,
            members,
            is_forward: false,
        })
    }

    fn parse_type_ref(&mut self) -> Result<TypeRef, ScriptCompileError> {
        self.enter_depth()?;
        let name = self.expect_ident("type name")?;
        let mut type_args = Vec::new();
        if self.eat("<") {
            while !self.at_text(">") {
                if self.peek().is_none() {
                    self.exit_depth();
                    return Err(self.err("unterminated generic type arguments"));
                }
                // Allow modifiers inside generic args, e.g. `map<string, ref array<int>>`
                let _ = self.parse_modifiers();
                type_args.push(self.parse_type_ref()?);
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(">")?;
        }
        let mut is_array = false;
        if self.at_text("[") && self.peek_at(1).is_some_and(|t| t.text == "]") {
            self.pos += 2;
            is_array = true;
        }
        self.exit_depth();
        Ok(TypeRef {
            name,
            type_args,
            is_array,
        })
    }

    fn parse_function_after_name(
        &mut self,
        modifiers: Modifiers,
        kind: MethodKind,
        return_type: TypeRef,
        name: String,
    ) -> Result<FunctionDecl, ScriptCompileError> {
        self.expect("(")?;
        let mut params = Vec::new();
        let mut synth_idx = 0usize;
        while !self.at_text(")") {
            if self.peek().is_none() {
                return Err(self.err("unterminated parameter list"));
            }
            // Handle `void Foo(void)`
            if params.is_empty()
                && self.at_text("void")
                && self.peek_at(1).is_some_and(|t| t.text == ")")
            {
                self.pos += 1;
                break;
            }
            let pmods = self.parse_modifiers();
            let mut pty = self.parse_type_ref()?;
            let pname = if self.at_ident() {
                self.expect_ident("parameter name")?
            } else {
                let s = format!("_p{synth_idx}");
                synth_idx += 1;
                s
            };
            if self.eat("[") {
                pty.is_array = true;
                while !self.at_text("]") && self.peek().is_some() {
                    self.pos += 1;
                }
                self.expect("]")?;
            }
            let default_value = if self.eat("=") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            params.push(ParamDecl {
                modifiers: pmods,
                ty: pty,
                name: pname,
                default_value,
            });
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;

        let body = if self.eat(";") {
            None
        } else {
            Some(self.parse_block_stmts()?)
        };

        Ok(FunctionDecl {
            modifiers,
            kind,
            return_type,
            name,
            params,
            body,
        })
    }

    fn parse_var_decl_after_first_name(
        &mut self,
        modifiers: Modifiers,
        ty: TypeRef,
        first_name: String,
    ) -> Result<VarDeclStmt, ScriptCompileError> {
        let mut declarators = Vec::new();
        let mut next_name = Some(first_name);
        loop {
            let name = match next_name.take() {
                Some(n) => n,
                None => self.expect_ident("variable name")?,
            };
            let mut is_array = ty.is_array;
            let mut array_size = None;
            if self.eat("[") {
                is_array = true;
                if !self.at_text("]") {
                    array_size = Some(self.parse_expr()?);
                }
                self.expect("]")?;
            }
            let init = if self.eat("=") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            declarators.push(VarDeclarator {
                name,
                is_array,
                array_size,
                init,
            });
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")?;
        Ok(VarDeclStmt {
            modifiers,
            ty,
            declarators,
        })
    }

    fn parse_block_stmts(&mut self) -> Result<Vec<Stmt>, ScriptCompileError> {
        self.enter_depth()?;
        self.expect("{")?;
        let mut stmts = Vec::new();
        while !self.at_text("}") {
            if self.peek().is_none() {
                self.exit_depth();
                return Err(self.err("unterminated `{` block"));
            }
            stmts.push(self.parse_statement()?);
        }
        self.expect("}")?;
        self.exit_depth();
        Ok(stmts)
    }

    fn parse_statement(&mut self) -> Result<Stmt, ScriptCompileError> {
        self.enter_depth()?;
        let res = self.parse_statement_inner();
        self.exit_depth();
        res
    }

    fn parse_statement_inner(&mut self) -> Result<Stmt, ScriptCompileError> {
        if self.at_text("{") {
            return Ok(Stmt::Block(self.parse_block_stmts()?));
        }
        if self.eat(";") {
            return Ok(Stmt::Empty);
        }
        if self.eat("if") {
            self.expect("(")?;
            let cond = self.parse_expr()?;
            self.expect(")")?;
            let then_branch = Box::new(self.parse_statement()?);
            let else_branch = if self.eat("else") {
                Some(Box::new(self.parse_statement()?))
            } else {
                None
            };
            return Ok(Stmt::If {
                cond,
                then_branch,
                else_branch,
            });
        }
        if self.eat("while") {
            self.expect("(")?;
            let cond = self.parse_expr()?;
            self.expect(")")?;
            let body = Box::new(self.parse_statement()?);
            return Ok(Stmt::While { cond, body });
        }
        if self.eat("do") {
            let body = Box::new(self.parse_statement()?);
            self.expect("while")?;
            self.expect("(")?;
            let cond = self.parse_expr()?;
            self.expect(")")?;
            let _ = self.eat(";");
            return Ok(Stmt::DoWhile { body, cond });
        }
        if self.eat("for") {
            self.expect("(")?;
            let init = if self.eat(";") {
                None
            } else if self.looks_like_var_decl() {
                let mods = self.parse_modifiers();
                let ty = self.parse_type_ref()?;
                let first = self.expect_ident("loop variable name")?;
                Some(Box::new(Stmt::VarDecl(
                    self.parse_var_decl_after_first_name(mods, ty, first)?,
                )))
            } else {
                let mut init_stmts = vec![Stmt::ExprStmt(self.parse_expr()?)];
                while self.eat(",") {
                    init_stmts.push(Stmt::ExprStmt(self.parse_expr()?));
                }
                self.expect(";")?;
                if init_stmts.len() == 1 {
                    Some(Box::new(init_stmts.pop().unwrap()))
                } else {
                    Some(Box::new(Stmt::Block(init_stmts)))
                }
            };
            let cond = if self.at_text(";") {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(";")?;
            let mut step = Vec::new();
            if !self.at_text(")") {
                step.push(self.parse_expr()?);
                while self.eat(",") {
                    step.push(self.parse_expr()?);
                }
            }
            self.expect(")")?;
            let body = Box::new(self.parse_statement()?);
            return Ok(Stmt::For {
                init,
                cond,
                step,
                body,
            });
        }
        if self.eat("foreach") {
            self.expect("(")?;
            let first_var = self.parse_foreach_var()?;
            let (key_var, val_var) = if self.eat(",") {
                let second_var = self.parse_foreach_var()?;
                (Some(first_var), second_var)
            } else {
                (None, first_var)
            };
            self.expect(":")?;
            let iterable = self.parse_expr()?;
            self.expect(")")?;
            let body = Box::new(self.parse_statement()?);
            return Ok(Stmt::ForEach {
                key_var,
                val_var,
                iterable,
                body,
            });
        }
        if self.eat("switch") {
            self.expect("(")?;
            let expr = self.parse_expr()?;
            self.expect(")")?;
            self.expect("{")?;
            let mut cases = Vec::new();
            while !self.at_text("}") {
                if self.peek().is_none() {
                    return Err(self.err("unterminated switch block"));
                }
                let mut labels = Vec::new();
                loop {
                    if self.eat("case") {
                        let case_expr = self.parse_expr()?;
                        self.expect(":")?;
                        labels.push(SwitchLabel::Case(case_expr));
                    } else if self.eat("default") {
                        self.expect(":")?;
                        labels.push(SwitchLabel::Default);
                    } else {
                        break;
                    }
                }
                if labels.is_empty() {
                    return Err(self.err("expected `case` or `default` inside switch"));
                }
                let mut stmts = Vec::new();
                while !self.at_text("}") && !self.at_text("case") && !self.at_text("default") {
                    if self.peek().is_none() {
                        return Err(self.err("unterminated switch case"));
                    }
                    stmts.push(self.parse_statement()?);
                }
                cases.push(SwitchCase { labels, stmts });
            }
            self.expect("}")?;
            return Ok(Stmt::Switch { expr, cases });
        }
        if self.eat("break") {
            self.expect(";")?;
            return Ok(Stmt::Break);
        }
        if self.eat("continue") {
            self.expect(";")?;
            return Ok(Stmt::Continue);
        }
        if self.eat("return") {
            if self.eat(";") {
                return Ok(Stmt::Return(None));
            }
            let expr = self.parse_expr()?;
            self.expect(";")?;
            return Ok(Stmt::Return(Some(expr)));
        }
        if self.eat("delete") {
            let expr = self.parse_expr()?;
            self.expect(";")?;
            return Ok(Stmt::Delete(expr));
        }

        if self.looks_like_var_decl() {
            let mods = self.parse_modifiers();
            let ty = self.parse_type_ref()?;
            let first = self.expect_ident("variable name")?;
            let decl = self.parse_var_decl_after_first_name(mods, ty, first)?;
            return Ok(Stmt::VarDecl(decl));
        }

        let expr = self.parse_expr()?;
        self.expect(";")?;
        Ok(Stmt::ExprStmt(expr))
    }

    fn parse_foreach_var(&mut self) -> Result<ForEachVar, ScriptCompileError> {
        let _mods = self.parse_modifiers();
        // Check if untyped `foreach (x : col)` vs typed `foreach (string x : col)` or `foreach (array<int> x : col)`
        if self.at_ident()
            && self
                .peek_at(1)
                .is_some_and(|t| t.text == ":" || t.text == ",")
        {
            let name = self.expect_ident("foreach variable name")?;
            return Ok(ForEachVar { ty: None, name });
        }
        let ty = self.parse_type_ref()?;
        let name = self.expect_ident("foreach variable name")?;
        Ok(ForEachVar { ty: Some(ty), name })
    }

    fn looks_like_var_decl(&self) -> bool {
        let Some(first) = self.peek() else {
            return false;
        };
        if first.kind != LexKind::Ident {
            return false;
        }
        if is_statement_or_expr_keyword(&first.text) {
            return false;
        }
        let mut idx = self.pos;
        let mut had_mod = false;
        while let Some(tok) = self.lexemes.get(idx) {
            if tok.kind == LexKind::Ident
                && matches!(
                    tok.text.as_str(),
                    "ref" | "autoptr" | "const" | "static" | "owned" | "notnull"
                )
            {
                had_mod = true;
                idx += 1;
            } else {
                break;
            }
        }
        if had_mod {
            return true;
        }
        // Speculatively scan `<TypeRef> <Ident> (;|=|,|[)`
        let Some(after_type) = self.try_scan_type_ref(idx) else {
            return false;
        };
        let Some(var_tok) = self.lexemes.get(after_type) else {
            return false;
        };
        if var_tok.kind != LexKind::Ident || is_statement_or_expr_keyword(&var_tok.text) {
            return false;
        }
        self.lexemes
            .get(after_type + 1)
            .is_some_and(|t| matches!(t.text.as_str(), ";" | "=" | "," | "["))
    }

    fn try_scan_type_ref(&self, mut idx: usize) -> Option<usize> {
        let tok = self.lexemes.get(idx)?;
        if tok.kind != LexKind::Ident || is_statement_or_expr_keyword(&tok.text) {
            return None;
        }
        idx += 1;
        if self.lexemes.get(idx).is_some_and(|t| t.text == "<") {
            idx += 1;
            let mut angle_depth = 1usize;
            while angle_depth > 0 {
                let t = self.lexemes.get(idx)?;
                match t.text.as_str() {
                    "<" => angle_depth += 1,
                    ">" => angle_depth -= 1,
                    "," => {}
                    _ if t.kind == LexKind::Ident => {}
                    _ => return None,
                }
                idx += 1;
            }
        }
        if self.lexemes.get(idx).is_some_and(|t| t.text == "[")
            && self.lexemes.get(idx + 1).is_some_and(|t| t.text == "]")
        {
            idx += 2;
        }
        Some(idx)
    }

    fn parse_expr(&mut self) -> Result<Expr, ScriptCompileError> {
        self.enter_depth()?;
        let res = self.parse_assign();
        self.exit_depth();
        res
    }

    fn parse_assign(&mut self) -> Result<Expr, ScriptCompileError> {
        self.enter_depth()?;
        let res = (|| {
            let lhs = self.parse_ternary()?;
            let op = if self.eat("=") {
                Some(AssignOp::Assign)
            } else if self.eat("+=") {
                Some(AssignOp::AddAssign)
            } else if self.eat("-=") {
                Some(AssignOp::SubAssign)
            } else if self.eat("*=") {
                Some(AssignOp::MulAssign)
            } else if self.eat("/=") {
                Some(AssignOp::DivAssign)
            } else if self.eat("%=") {
                Some(AssignOp::ModAssign)
            } else if self.eat("&=") {
                Some(AssignOp::BitAndAssign)
            } else if self.eat("|=") {
                Some(AssignOp::BitOrAssign)
            } else if self.eat("^=") {
                Some(AssignOp::BitXorAssign)
            } else if self.eat("<<=") {
                Some(AssignOp::ShlAssign)
            } else if self.eat_shr_assign() {
                Some(AssignOp::ShrAssign)
            } else {
                None
            };
            if let Some(op) = op {
                let rhs = self.parse_assign()?;
                return Ok(Expr::Assign {
                    op,
                    target: Box::new(lhs),
                    value: Box::new(rhs),
                });
            }
            Ok(lhs)
        })();
        self.exit_depth();
        res
    }

    fn parse_ternary(&mut self) -> Result<Expr, ScriptCompileError> {
        self.enter_depth()?;
        let res = (|| {
            let cond = self.parse_binary_prec(1)?;
            if self.eat("?") {
                let then_expr = self.parse_expr()?;
                self.expect(":")?;
                let else_expr = self.parse_ternary()?;
                return Ok(Expr::Ternary {
                    cond: Box::new(cond),
                    then_expr: Box::new(then_expr),
                    else_expr: Box::new(else_expr),
                });
            }
            Ok(cond)
        })();
        self.exit_depth();
        res
    }

    fn peek_binary_op(&self) -> Option<(BinOp, u8, usize)> {
        let tok = self.peek()?;
        if tok.kind != LexKind::Sym {
            return None;
        }
        match tok.text.as_str() {
            "||" => Some((BinOp::LogicalOr, 1, 1)),
            "&&" => Some((BinOp::LogicalAnd, 2, 1)),
            "|" => Some((BinOp::BitOr, 3, 1)),
            "^" => Some((BinOp::BitXor, 4, 1)),
            "&" => Some((BinOp::BitAnd, 5, 1)),
            "==" => Some((BinOp::Eq, 6, 1)),
            "!=" => Some((BinOp::Ne, 6, 1)),
            "<=" => Some((BinOp::Le, 7, 1)),
            ">=" => Some((BinOp::Ge, 7, 1)),
            "<" => Some((BinOp::Lt, 7, 1)),
            ">" => {
                if let Some(next) = self.peek_at(1)
                    && next.kind == LexKind::Sym
                    && tok.end == next.start
                {
                    if next.text == ">" {
                        return Some((BinOp::Shr, 8, 2));
                    }
                    if next.text == ">=" {
                        // `>>=` is shift-right-assign, not a binary operator
                        return None;
                    }
                }
                Some((BinOp::Gt, 7, 1))
            }
            "<<" => Some((BinOp::Shl, 8, 1)),
            "+" => Some((BinOp::Add, 9, 1)),
            "-" => Some((BinOp::Sub, 9, 1)),
            "*" => Some((BinOp::Mul, 10, 1)),
            "/" => Some((BinOp::Div, 10, 1)),
            "%" => Some((BinOp::Mod, 10, 1)),
            _ => None,
        }
    }

    fn parse_binary_prec(&mut self, min_prec: u8) -> Result<Expr, ScriptCompileError> {
        let mut lhs = self.parse_unary()?;
        while let Some((op, prec, advance)) = self.peek_binary_op() {
            if prec < min_prec {
                break;
            }
            self.pos += advance;
            let rhs = self.parse_binary_prec(prec + 1)?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, ScriptCompileError> {
        self.enter_depth()?;
        let res = self.parse_unary_inner();
        self.exit_depth();
        res
    }

    fn parse_unary_inner(&mut self) -> Result<Expr, ScriptCompileError> {
        if self.eat("!") {
            return Ok(Expr::Unary {
                op: UnOp::Not,
                expr: Box::new(self.parse_unary()?),
            });
        }
        if self.eat("~") {
            return Ok(Expr::Unary {
                op: UnOp::BitNot,
                expr: Box::new(self.parse_unary()?),
            });
        }
        if self.eat("-") {
            return Ok(Expr::Unary {
                op: UnOp::Neg,
                expr: Box::new(self.parse_unary()?),
            });
        }
        if self.eat("+") {
            return Ok(Expr::Unary {
                op: UnOp::Pos,
                expr: Box::new(self.parse_unary()?),
            });
        }
        if self.eat("++") {
            return Ok(Expr::PrefixUpdate {
                op: UpdateOp::Inc,
                target: Box::new(self.parse_unary()?),
            });
        }
        if self.eat("--") {
            return Ok(Expr::PrefixUpdate {
                op: UpdateOp::Dec,
                target: Box::new(self.parse_unary()?),
            });
        }
        if self.eat("delete") {
            return Ok(Expr::Delete(Box::new(self.parse_unary()?)));
        }

        // Speculative C-style cast `(TypeName)expr`
        if self.at_text("(")
            && let Some((ty, after_close)) = self.try_parse_c_cast()
        {
            self.pos = after_close;
            let expr = self.parse_unary()?;
            return Ok(Expr::Cast {
                ty,
                expr: Box::new(expr),
            });
        }

        self.parse_postfix()
    }

    fn try_parse_c_cast(&self) -> Option<(TypeRef, usize)> {
        if !self.at_text("(") {
            return None;
        }
        let inner_start = self.pos + 1;
        let after_type = self.try_scan_type_ref(inner_start)?;
        if !self.lexemes.get(after_type).is_some_and(|t| t.text == ")") {
            return None;
        }
        let after_close = after_type + 1;
        let next = self.lexemes.get(after_close)?;
        let type_name = &self.lexemes[inner_start].text;
        let is_primitive = matches!(
            type_name.as_str(),
            "int" | "float" | "bool" | "string" | "vector" | "typename"
        );
        let has_generics = self
            .lexemes
            .get(inner_start + 1)
            .is_some_and(|t| t.text == "<");
        let next_starts_expr = match next.kind {
            LexKind::Ident
            | LexKind::IntLit(_)
            | LexKind::FloatLit(_)
            | LexKind::StringLit
            | LexKind::SingleQuoted => true,
            LexKind::Sym => {
                if is_primitive || has_generics {
                    matches!(next.text.as_str(), "(" | "!" | "~" | "-" | "+" | "++" | "--")
                } else {
                    matches!(next.text.as_str(), "(" | "!" | "~")
                }
            }
        };
        if !next_starts_expr {
            return None;
        }
        // Actually parse the TypeRef cleanly using a sub-parser
        let mut sub = Parser {
            lexemes: self.lexemes,
            pos: inner_start,
            depth: self.depth,
        };
        let ty = sub.parse_type_ref().ok()?;
        if sub.pos == after_type {
            Some((ty, after_close))
        } else {
            None
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, ScriptCompileError> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(".") {
                let member = self.expect_ident("member name after `.`")?;
                expr = Expr::Member {
                    object: Box::new(expr),
                    member,
                };
            } else if self.eat("::") {
                let member = self.expect_ident("member name after `::`")?;
                expr = Expr::Scoped {
                    base: Box::new(expr),
                    member,
                };
            } else if self.at_text("(") {
                let args = self.parse_arg_list()?;
                expr = Expr::Call {
                    callee: Box::new(expr),
                    args,
                };
            } else if self.eat("[") {
                let index = self.parse_expr()?;
                self.expect("]")?;
                expr = Expr::Index {
                    object: Box::new(expr),
                    index: Box::new(index),
                };
            } else if self.eat("++") {
                expr = Expr::PostfixUpdate {
                    op: UpdateOp::Inc,
                    target: Box::new(expr),
                };
            } else if self.eat("--") {
                expr = Expr::PostfixUpdate {
                    op: UpdateOp::Dec,
                    target: Box::new(expr),
                };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, ScriptCompileError> {
        let Some(tok) = self.peek() else {
            return Err(self.err("unexpected EOF in expression"));
        };
        let kind = tok.kind;
        let text = tok.text.clone();
        self.pos += 1;

        match kind {
            LexKind::IntLit(v) => Ok(Expr::Int(v)),
            LexKind::FloatLit(v) => Ok(Expr::Float(v)),
            LexKind::StringLit => {
                let mut combined = text;
                while let Some(next) = self.peek() {
                    if next.kind == LexKind::StringLit {
                        combined.push_str(&next.text);
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok(Expr::Str(combined))
            }
            LexKind::SingleQuoted => {
                if let Some(v) = parse_vector_literal(&text) {
                    Ok(Expr::VecLit(v))
                } else {
                    Ok(Expr::Str(text))
                }
            }
            LexKind::Sym if text == "(" => {
                let inner = self.parse_expr()?;
                self.expect(")")?;
                Ok(inner)
            }
            LexKind::Sym if text == "{" => {
                let mut elems = Vec::new();
                while !self.at_text("}") {
                    if self.peek().is_none() {
                        return Err(self.err("unterminated `{ ... }` array literal"));
                    }
                    elems.push(self.parse_expr()?);
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect("}")?;
                Ok(Expr::ArrayLit(elems))
            }
            LexKind::Ident => match text.as_str() {
                "true" => Ok(Expr::Bool(true)),
                "false" => Ok(Expr::Bool(false)),
                "null" | "NULL" => Ok(Expr::Null),
                "this" => Ok(Expr::This),
                "super" => Ok(Expr::Super),
                "new" => {
                    let ty = self.parse_type_ref()?;
                    let args = if self.at_text("(") {
                        self.parse_arg_list()?
                    } else {
                        Vec::new()
                    };
                    Ok(Expr::New { ty, args })
                }
                _ => Ok(Expr::Ident(text)),
            },
            _ => Err(self.err(format!("unexpected token `{text}` in expression"))),
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<Expr>, ScriptCompileError> {
        self.expect("(")?;
        let mut args = Vec::new();
        while !self.at_text(")") {
            if self.peek().is_none() {
                return Err(self.err("unterminated argument list"));
            }
            args.push(self.parse_expr()?);
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;
        Ok(args)
    }
}

fn is_statement_or_expr_keyword(s: &str) -> bool {
    matches!(
        s,
        "if" | "else"
            | "while"
            | "do"
            | "for"
            | "foreach"
            | "switch"
            | "case"
            | "default"
            | "break"
            | "continue"
            | "return"
            | "delete"
            | "new"
            | "super"
            | "this"
            | "true"
            | "false"
            | "null"
            | "NULL"
            | "class"
            | "enum"
            | "typedef"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_enums_typedefs_generics_oop_foreach_switch_and_expressions() {
        let src = r#"
enum LootTier {
    LOW,
    MID = 0x10,
    HIGH,
    INVALID = -1
};
typedef array<string> TStringArray;
typedef map<string, ref array<int>> TIntListMap;
proto native int CustomNative(int x, string y = "ok");

class BaseItem {
    protected int m_Count = 1;
    static int s_Total = 0;
    void BaseItem(int start = 0) { m_Count = start; s_Total++; }
    void ~BaseItem() { s_Total--; }
    int GetCount() { return m_Count; }
}

modded class BaseItem {
    override int GetCount() {
        int baseVal = super.GetCount();
        switch (baseVal) {
            case 0:
            case 1:
                baseVal += 10;
                break;
            default:
                baseVal = (baseVal > 5) ? baseVal * 2 : baseVal - 1;
                break;
        }
        return baseVal;
    }
}

void RunDemo() {
    ref TStringArray names = new TStringArray;
    ref TIntListMap scores = new TIntListMap();
    int i = 0;
    do { i++; } while (i < 3);
    foreach (string s : names) { Print(s); }
    foreach (string k, ref array<int> v : scores) { Print(k); }
    int bits = (1 << 4) | (0xFF & ~0x0F);
    vector p = '1.0 2.5 3.0';
    delete names;
}
"#;
        let unit = parse_program_unit("demo.c", src).expect("parse complex unit");
        assert_eq!(unit.items.len(), 7);
    }

    #[test]
    fn deeply_nested_malformed_input_returns_err_without_panic() {
        let deep = "void f() { int x = ".to_string() + &"(".repeat(300) + "1" + &")".repeat(300) + "; }";
        let err = parse_program_unit("deep.c", &deep).unwrap_err();
        assert!(matches!(err, ScriptCompileError::Parse { .. }));
    }
}
