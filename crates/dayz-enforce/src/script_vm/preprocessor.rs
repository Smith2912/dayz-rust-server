//! Enforce Script Preprocessor (`#define`, `#undef`, `#ifdef`/`#ifndef`/`#if`/`#elif`/`#else`/`#endif`,
//! `#include`, `#pragma once`, line continuations, and string-safe comment stripping).
//!
//! Enforces strict sandbox limits on include depth, include cycles, macro expansion count,
//! and preprocessed output size so untrusted Steam Workshop scripts can never hang or OOM.

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

pub const DEFAULT_MAX_INCLUDE_DEPTH: usize = 32;
pub const DEFAULT_MAX_MACRO_EXPANSIONS: usize = 16_384;
pub const DEFAULT_MAX_PREPROCESSED_BYTES: usize = 4 * 1024 * 1024;
const MAX_IF_EXPR_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreprocessError {
    UnterminatedComment { offset: usize },
    UnterminatedConditional,
    StrayDirective { directive: String, line: usize },
    MalformedDirective { line: usize, message: String },
    IncludeNotFound { path: String, line: usize },
    IncludeCycle { path: String, line: usize },
    IncludeDepthExceeded { depth: usize, max_depth: usize },
    MacroExpansionLimitExceeded { limit: usize },
    OutputSizeLimitExceeded { limit: usize },
    DirectiveError { line: usize, message: String },
}

impl fmt::Display for PreprocessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnterminatedComment { offset } => {
                write!(f, "unterminated block comment at byte {offset}")
            }
            Self::UnterminatedConditional => {
                write!(f, "unterminated #if/#ifdef/#ifndef block (missing #endif)")
            }
            Self::StrayDirective { directive, line } => {
                write!(f, "unexpected #{directive} without matching #if at line {line}")
            }
            Self::MalformedDirective { line, message } => {
                write!(f, "malformed preprocessor directive at line {line}: {message}")
            }
            Self::IncludeNotFound { path, line } => {
                write!(f, "#include file not found `{path}` at line {line}")
            }
            Self::IncludeCycle { path, line } => {
                write!(f, "cyclic #include detected for `{path}` at line {line}")
            }
            Self::IncludeDepthExceeded { depth, max_depth } => {
                write!(f, "#include depth {depth} exceeded limit {max_depth}")
            }
            Self::MacroExpansionLimitExceeded { limit } => {
                write!(f, "macro expansion count exceeded sandbox limit {limit}")
            }
            Self::OutputSizeLimitExceeded { limit } => {
                write!(f, "preprocessed output exceeded sandbox limit of {limit} bytes")
            }
            Self::DirectiveError { line, message } => {
                write!(f, "#error at line {line}: {message}")
            }
        }
    }
}

impl std::error::Error for PreprocessError {}

/// Virtual `#include` resolver abstraction for PBO-extracted or in-memory script headers.
pub trait ScriptIncludeResolver {
    fn resolve(&self, path: &str) -> Option<String>;
}

/// Normalizes DayZ script include paths (`\` -> `/`, trims `$CurrentDir:` / `$Mission:` / leading `./` / `/`,
/// resolves `.` and `..` segments, and lowercases for case-insensitive matching).
pub fn normalize_include_path(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    for prefix in [
        "$CurrentDir:",
        "$currentdir:",
        "$Mission:",
        "$mission:",
        "$Profile:",
        "$profile:",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for seg in s.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other.to_ascii_lowercase()),
        }
    }
    parts.join("/")
}

/// In-memory virtual filesystem for `#include` resolution with case- and slash-insensitive lookup.
#[derive(Debug, Clone, Default)]
pub struct VirtualIncludeMap {
    exact: HashMap<String, String>,
    normalized: HashMap<String, String>,
}

impl VirtualIncludeMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_map(files: &HashMap<String, String>) -> Self {
        let mut map = Self::new();
        for (k, v) in files {
            map.insert(k.clone(), v.clone());
        }
        map
    }

    pub fn insert(&mut self, path: impl Into<String>, content: impl Into<String>) {
        let p = path.into();
        let c = content.into();
        let norm = normalize_include_path(&p);
        self.exact.insert(p, c.clone());
        if !norm.is_empty() {
            self.normalized.insert(norm, c);
        }
    }

    pub fn len(&self) -> usize {
        self.exact.len()
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty()
    }
}

impl ScriptIncludeResolver for VirtualIncludeMap {
    fn resolve(&self, path: &str) -> Option<String> {
        if let Some(v) = self.exact.get(path) {
            return Some(v.clone());
        }
        let norm = normalize_include_path(path);
        if let Some(v) = self.normalized.get(&norm) {
            return Some(v.clone());
        }
        // Suffix fallback for relative includes against PBO-prefixed paths
        if !norm.is_empty() {
            let suffix = format!("/{norm}");
            let mut matches: Vec<(&String, &String)> = self
                .normalized
                .iter()
                .filter(|(k, _)| k.ends_with(&suffix))
                .collect();
            matches.sort_by(|a, b| a.0.cmp(b.0));
            if let Some((_, content)) = matches.first() {
                return Some((*content).clone());
            }
        }
        None
    }
}

impl ScriptIncludeResolver for HashMap<String, String> {
    fn resolve(&self, path: &str) -> Option<String> {
        if let Some(v) = self.get(path) {
            return Some(v.clone());
        }
        let norm = normalize_include_path(path);
        let suffix = format!("/{norm}");
        let mut exact_norm: Option<&String> = None;
        let mut suffix_matches: Vec<(&String, &String)> = Vec::new();
        for (k, v) in self {
            let kn = normalize_include_path(k);
            if kn == norm {
                exact_norm = Some(v);
                break;
            }
            if !norm.is_empty() && kn.ends_with(&suffix) {
                suffix_matches.push((k, v));
            }
        }
        if let Some(v) = exact_norm {
            return Some(v.clone());
        }
        suffix_matches.sort_by(|a, b| a.0.cmp(b.0));
        suffix_matches.first().map(|(_, v)| (*v).clone())
    }
}

/// Preprocessor configuration including initial defines and sandbox limits.
#[derive(Debug, Clone)]
pub struct PreprocessorConfig {
    pub defines: HashMap<String, String>,
    pub max_include_depth: usize,
    pub max_macro_expansions: usize,
    pub max_output_bytes: usize,
    pub strict_includes: bool,
}

impl Default for PreprocessorConfig {
    fn default() -> Self {
        let mut defines = HashMap::new();
        defines.insert("SERVER".to_string(), "1".to_string());
        defines.insert("DAYZ_1_30".to_string(), "1".to_string());
        Self {
            defines,
            max_include_depth: DEFAULT_MAX_INCLUDE_DEPTH,
            max_macro_expansions: DEFAULT_MAX_MACRO_EXPANSIONS,
            max_output_bytes: DEFAULT_MAX_PREPROCESSED_BYTES,
            strict_includes: true,
        }
    }
}

impl PreprocessorConfig {
    pub fn with_define(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.defines.insert(name.into(), value.into());
        self
    }

    pub fn with_defines(mut self, extra: &HashMap<String, String>) -> Self {
        for (k, v) in extra {
            self.defines.insert(k.clone(), v.clone());
        }
        self
    }
}

#[derive(Debug, Clone)]
struct MacroDef {
    params: Option<Vec<String>>,
    body: String,
}

#[derive(Debug, Clone, Copy)]
struct CondFrame {
    parent_active: bool,
    branch_taken: bool,
    currently_active: bool,
    saw_else: bool,
}

struct PreprocessorState<'a> {
    config: &'a PreprocessorConfig,
    resolver: Option<&'a dyn ScriptIncludeResolver>,
    macros: HashMap<String, MacroDef>,
    active_includes: Vec<String>,
    pragma_once: HashSet<String>,
    macro_expansions: usize,
}

/// Preprocesses an Enforce Script source string according to `config` and optional `resolver`.
pub fn preprocess_source(
    source: &str,
    config: &PreprocessorConfig,
    resolver: Option<&dyn ScriptIncludeResolver>,
) -> Result<String, PreprocessError> {
    let mut macros = HashMap::with_capacity(config.defines.len() + 8);
    for (k, v) in &config.defines {
        macros.insert(
            k.clone(),
            MacroDef {
                params: None,
                body: v.clone(),
            },
        );
    }
    let mut state = PreprocessorState {
        config,
        resolver,
        macros,
        active_includes: Vec::new(),
        pragma_once: HashSet::new(),
        macro_expansions: 0,
    };
    let mut out = String::with_capacity(source.len());
    state.process_unit(source, "<root>", 0, &mut out)?;
    Ok(out)
}

/// Strips `//` and `/* ... */` comments safely while preserving string literals (`"..."`, `'...'`).
pub fn strip_comments_preserving_strings(input: &str) -> Result<String, PreprocessError> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut in_double = false;
    let mut in_single = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            let ch = next_char(input, i);
            out.push(ch);
            let step = ch.len_utf8();
            if b == b'\\' && i + step < bytes.len() {
                let esc = next_char(input, i + step);
                out.push(esc);
                i += step + esc.len_utf8();
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += step;
            continue;
        }
        if in_single {
            let ch = next_char(input, i);
            out.push(ch);
            let step = ch.len_utf8();
            if b == b'\\' && i + step < bytes.len() {
                let esc = next_char(input, i + step);
                out.push(esc);
                i += step + esc.len_utf8();
                continue;
            }
            if b == b'\'' {
                in_single = false;
            }
            i += step;
            continue;
        }

        if b == b'"' {
            in_double = true;
            out.push('"');
            i += 1;
        } else if b == b'\'' {
            in_single = true;
            out.push('\'');
            i += 1;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut closed = false;
            out.push(' ');
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            if !closed {
                return Err(PreprocessError::UnterminatedComment { offset: start });
            }
        } else {
            let ch = next_char(input, i);
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    Ok(out)
}

#[inline]
fn next_char(s: &str, byte_idx: usize) -> char {
    s[byte_idx..].chars().next().unwrap_or('\0')
}

/// Normalizes BOM, line endings (`\r\n`/`\r` -> `\n`), and splices `\` line continuations.
fn normalize_and_splice(input: &str) -> String {
    let trimmed = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut normalized = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            normalized.push('\n');
        } else {
            normalized.push(c);
        }
    }

    let mut spliced = String::with_capacity(normalized.len());
    let bytes = normalized.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 2;
            continue;
        }
        let ch = next_char(&normalized, i);
        spliced.push(ch);
        i += ch.len_utf8();
    }
    spliced
}

impl<'a> PreprocessorState<'a> {
    fn process_unit(
        &mut self,
        raw_source: &str,
        unit_norm_path: &str,
        depth: usize,
        out: &mut String,
    ) -> Result<(), PreprocessError> {
        if depth > self.config.max_include_depth {
            return Err(PreprocessError::IncludeDepthExceeded {
                depth,
                max_depth: self.config.max_include_depth,
            });
        }
        let spliced = normalize_and_splice(raw_source);
        let clean = strip_comments_preserving_strings(&spliced)?;
        let mut cond_stack: Vec<CondFrame> = Vec::new();

        for (line_idx, raw_line) in clean.split('\n').enumerate() {
            let line_no = line_idx + 1;
            let trimmed_start = raw_line.trim_start();
            let active = cond_stack.last().is_none_or(|f| f.currently_active);

            if let Some(after_hash) = trimmed_start.strip_prefix('#') {
                let directive_line = after_hash.trim_start();
                let (directive, rest) = split_ident_prefix(directive_line);
                let rest = rest.trim();

                match directive {
                    "ifdef" => {
                        let (name, _) = split_ident_prefix(rest);
                        if active && name.is_empty() {
                            return Err(PreprocessError::MalformedDirective {
                                line: line_no,
                                message: "expected macro name after #ifdef".to_string(),
                            });
                        }
                        let cond = active && self.macros.contains_key(name);
                        cond_stack.push(CondFrame {
                            parent_active: active,
                            branch_taken: cond,
                            currently_active: cond,
                            saw_else: false,
                        });
                    }
                    "ifndef" => {
                        let (name, _) = split_ident_prefix(rest);
                        if active && name.is_empty() {
                            return Err(PreprocessError::MalformedDirective {
                                line: line_no,
                                message: "expected macro name after #ifndef".to_string(),
                            });
                        }
                        let cond = active && !self.macros.contains_key(name);
                        cond_stack.push(CondFrame {
                            parent_active: active,
                            branch_taken: cond,
                            currently_active: cond,
                            saw_else: false,
                        });
                    }
                    "if" => {
                        let cond = if active {
                            self.eval_if_expr(rest, line_no)? != 0
                        } else {
                            false
                        };
                        cond_stack.push(CondFrame {
                            parent_active: active,
                            branch_taken: cond,
                            currently_active: cond,
                            saw_else: false,
                        });
                    }
                    "elif" => {
                        let Some(frame) = cond_stack.last_mut() else {
                            return Err(PreprocessError::StrayDirective {
                                directive: "elif".to_string(),
                                line: line_no,
                            });
                        };
                        if frame.saw_else {
                            return Err(PreprocessError::StrayDirective {
                                directive: "elif".to_string(),
                                line: line_no,
                            });
                        }
                        if frame.parent_active && !frame.branch_taken {
                            let cond = self.eval_if_expr(rest, line_no)? != 0;
                            frame.currently_active = cond;
                            if cond {
                                frame.branch_taken = true;
                            }
                        } else {
                            frame.currently_active = false;
                        }
                    }
                    "else" => {
                        let Some(frame) = cond_stack.last_mut() else {
                            return Err(PreprocessError::StrayDirective {
                                directive: "else".to_string(),
                                line: line_no,
                            });
                        };
                        if frame.saw_else {
                            return Err(PreprocessError::StrayDirective {
                                directive: "else".to_string(),
                                line: line_no,
                            });
                        }
                        frame.saw_else = true;
                        frame.currently_active = frame.parent_active && !frame.branch_taken;
                        frame.branch_taken = true;
                    }
                    "endif" => {
                        if cond_stack.pop().is_none() {
                            return Err(PreprocessError::StrayDirective {
                                directive: "endif".to_string(),
                                line: line_no,
                            });
                        }
                    }
                    "define" if active => {
                        self.handle_define(rest, line_no)?;
                    }
                    "undef" if active => {
                        let (name, _) = split_ident_prefix(rest);
                        if name.is_empty() {
                            return Err(PreprocessError::MalformedDirective {
                                line: line_no,
                                message: "expected macro name after #undef".to_string(),
                            });
                        }
                        self.macros.remove(name);
                    }
                    "include" if active => {
                        self.handle_include(rest, line_no, depth, out)?;
                    }
                    "pragma" if active => {
                        if rest.eq_ignore_ascii_case("once") && unit_norm_path != "<root>" {
                            self.pragma_once.insert(unit_norm_path.to_string());
                        }
                    }
                    "error" if active => {
                        return Err(PreprocessError::DirectiveError {
                            line: line_no,
                            message: rest.to_string(),
                        });
                    }
                    _ => {
                        // Ignore inactive directives or harmless directives (#line, #warning, #region, etc.)
                    }
                }
                out.push('\n');
                continue;
            }

            if !active {
                out.push('\n');
                continue;
            }

            let expanded = self.expand_text(raw_line, &HashSet::new())?;
            if out.len().saturating_add(expanded.len() + 1) > self.config.max_output_bytes {
                return Err(PreprocessError::OutputSizeLimitExceeded {
                    limit: self.config.max_output_bytes,
                });
            }
            out.push_str(&expanded);
            out.push('\n');
        }

        if !cond_stack.is_empty() {
            return Err(PreprocessError::UnterminatedConditional);
        }
        Ok(())
    }

    fn handle_define(&mut self, rest: &str, line_no: usize) -> Result<(), PreprocessError> {
        let (name, after_name) = split_ident_prefix(rest);
        if name.is_empty() {
            return Err(PreprocessError::MalformedDirective {
                line: line_no,
                message: "expected macro identifier after #define".to_string(),
            });
        }
        // Function-like macro ONLY if `(` immediately follows name with zero whitespace
        if let Some(after_paren) = after_name.strip_prefix('(') {
            let Some(close_idx) = after_paren.find(')') else {
                return Err(PreprocessError::MalformedDirective {
                    line: line_no,
                    message: format!("unterminated parameter list in #define {name}(...)"),
                });
            };
            let params_str = &after_paren[..close_idx];
            let body = after_paren[close_idx + 1..].trim().to_string();
            let mut params = Vec::new();
            if !params_str.trim().is_empty() {
                for raw_p in params_str.split(',') {
                    let p = raw_p.trim();
                    if p.is_empty() || !is_valid_ident(p) {
                        return Err(PreprocessError::MalformedDirective {
                            line: line_no,
                            message: format!("invalid macro parameter `{p}` in #define {name}"),
                        });
                    }
                    params.push(p.to_string());
                }
            }
            self.macros.insert(
                name.to_string(),
                MacroDef {
                    params: Some(params),
                    body,
                },
            );
        } else {
            let body = after_name.trim().to_string();
            self.macros.insert(
                name.to_string(),
                MacroDef { params: None, body },
            );
        }
        Ok(())
    }

    fn handle_include(
        &mut self,
        rest: &str,
        line_no: usize,
        depth: usize,
        out: &mut String,
    ) -> Result<(), PreprocessError> {
        let expanded_rest = if !rest.starts_with('"') && !rest.starts_with('<') {
            self.expand_text(rest, &HashSet::new())?
        } else {
            rest.to_string()
        };
        let trimmed = expanded_rest.trim();
        let path = if let Some(inner) = trimmed.strip_prefix('"') {
            let Some(end) = inner.find('"') else {
                return Err(PreprocessError::MalformedDirective {
                    line: line_no,
                    message: "unterminated #include \"...\" path".to_string(),
                });
            };
            &inner[..end]
        } else if let Some(inner) = trimmed.strip_prefix('<') {
            let Some(end) = inner.find('>') else {
                return Err(PreprocessError::MalformedDirective {
                    line: line_no,
                    message: "unterminated #include <...> path".to_string(),
                });
            };
            &inner[..end]
        } else {
            return Err(PreprocessError::MalformedDirective {
                line: line_no,
                message: format!("expected quoted path in #include, got `{trimmed}`"),
            });
        };

        let norm = normalize_include_path(path);
        if self.pragma_once.contains(&norm) {
            return Ok(());
        }
        if self.active_includes.contains(&norm) {
            return Err(PreprocessError::IncludeCycle {
                path: path.to_string(),
                line: line_no,
            });
        }
        if depth + 1 > self.config.max_include_depth {
            return Err(PreprocessError::IncludeDepthExceeded {
                depth: depth + 1,
                max_depth: self.config.max_include_depth,
            });
        }

        let resolved = self.resolver.and_then(|r| r.resolve(path));
        let Some(included_src) = resolved else {
            if self.config.strict_includes {
                return Err(PreprocessError::IncludeNotFound {
                    path: path.to_string(),
                    line: line_no,
                });
            }
            return Ok(());
        };

        self.active_includes.push(norm.clone());
        let res = self.process_unit(&included_src, &norm, depth + 1, out);
        self.active_includes.pop();
        res
    }

    fn expand_text(
        &mut self,
        input: &str,
        disabled: &HashSet<String>,
    ) -> Result<String, PreprocessError> {
        if self.macros.is_empty() || input.is_empty() {
            return Ok(input.to_string());
        }
        let bytes = input.as_bytes();
        let mut out = String::with_capacity(input.len());
        let mut i = 0usize;

        while i < bytes.len() {
            let b = bytes[i];
            // Preserve double-quoted and single-quoted literals verbatim
            if b == b'"' || b == b'\'' {
                let quote = b;
                out.push(quote as char);
                i += 1;
                while i < bytes.len() {
                    let ch = next_char(input, i);
                    out.push(ch);
                    let step = ch.len_utf8();
                    if bytes[i] == b'\\' && i + step < bytes.len() {
                        let esc = next_char(input, i + step);
                        out.push(esc);
                        i += step + esc.len_utf8();
                        continue;
                    }
                    let done = bytes[i] == quote;
                    i += step;
                    if done {
                        break;
                    }
                }
                continue;
            }

            if is_ident_start(b) {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                let ident = &input[start..i];
                if !disabled.contains(ident)
                    && let Some(def) = self.macros.get(ident).cloned()
                {
                    if let Some(ref params) = def.params {
                        // Look ahead past spaces/tabs for `(`
                        let mut j = i;
                        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                            j += 1;
                        }
                        if j < bytes.len()
                            && bytes[j] == b'('
                            && let Some((raw_args, after_close)) = parse_macro_call_args(input, j)
                        {
                            let effective_args: Vec<String> = if params.is_empty()
                                && raw_args.len() == 1
                                && raw_args[0].trim().is_empty()
                            {
                                Vec::new()
                            } else {
                                raw_args
                            };
                            if effective_args.len() == params.len() {
                                self.bump_expansion()?;
                                let substituted = self.substitute_function_macro(
                                    &def.body,
                                    params,
                                    &effective_args,
                                    disabled,
                                )?;
                                let mut next_disabled = disabled.clone();
                                next_disabled.insert(ident.to_string());
                                let res = self.expand_text(&substituted, &next_disabled)?;
                                if out.len().saturating_add(res.len())
                                    > self.config.max_output_bytes
                                {
                                    return Err(PreprocessError::OutputSizeLimitExceeded {
                                        limit: self.config.max_output_bytes,
                                    });
                                }
                                out.push_str(&res);
                                i = after_close;
                                continue;
                            }
                        }
                        // Not a matching function-like invocation -> leave ident intact
                        out.push_str(ident);
                        continue;
                    } else {
                        self.bump_expansion()?;
                        let mut next_disabled = disabled.clone();
                        next_disabled.insert(ident.to_string());
                        let res = self.expand_text(&def.body, &next_disabled)?;
                        if out.len().saturating_add(res.len()) > self.config.max_output_bytes {
                            return Err(PreprocessError::OutputSizeLimitExceeded {
                                limit: self.config.max_output_bytes,
                            });
                        }
                        out.push_str(&res);
                        continue;
                    }
                }
                out.push_str(ident);
                continue;
            }

            let ch = next_char(input, i);
            out.push(ch);
            i += ch.len_utf8();
        }
        Ok(out)
    }

    fn bump_expansion(&mut self) -> Result<(), PreprocessError> {
        self.macro_expansions = self.macro_expansions.saturating_add(1);
        if self.macro_expansions > self.config.max_macro_expansions {
            return Err(PreprocessError::MacroExpansionLimitExceeded {
                limit: self.config.max_macro_expansions,
            });
        }
        Ok(())
    }

    fn substitute_function_macro(
        &mut self,
        body: &str,
        params: &[String],
        raw_args: &[String],
        disabled: &HashSet<String>,
    ) -> Result<String, PreprocessError> {
        let limit = self.config.max_output_bytes;
        // Pre-expand each argument for normal substitution; keep raw args for `#` and `##`
        let mut expanded_args = Vec::with_capacity(raw_args.len());
        for arg in raw_args {
            let exp = self.expand_text(arg.trim(), disabled)?;
            if exp.len() > limit {
                return Err(PreprocessError::OutputSizeLimitExceeded { limit });
            }
            expanded_args.push(exp);
        }

        let bytes = body.as_bytes();
        let mut out = String::with_capacity(body.len().min(limit));
        let mut i = 0usize;

        while i < bytes.len() {
            let b = bytes[i];
            // Preserve quotes inside macro body
            if b == b'"' || b == b'\'' {
                let quote = b;
                push_bounded_char(&mut out, quote as char, limit)?;
                i += 1;
                while i < bytes.len() {
                    let ch = next_char(body, i);
                    push_bounded_char(&mut out, ch, limit)?;
                    let step = ch.len_utf8();
                    if bytes[i] == b'\\' && i + step < bytes.len() {
                        let esc = next_char(body, i + step);
                        push_bounded_char(&mut out, esc, limit)?;
                        i += step + esc.len_utf8();
                        continue;
                    }
                    let done = bytes[i] == quote;
                    i += step;
                    if done {
                        break;
                    }
                }
                continue;
            }

            // Token pasting `##`
            if b == b'#' && i + 1 < bytes.len() && bytes[i + 1] == b'#' {
                while out.ends_with(' ') || out.ends_with('\t') {
                    out.pop();
                }
                i += 2;
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                if i < bytes.len() && is_ident_start(bytes[i]) {
                    let start = i;
                    i += 1;
                    while i < bytes.len() && is_ident_continue(bytes[i]) {
                        i += 1;
                    }
                    let ident = &body[start..i];
                    if let Some(pidx) = params.iter().position(|p| p == ident) {
                        push_bounded_str(&mut out, raw_args[pidx].trim(), limit)?;
                    } else {
                        push_bounded_str(&mut out, ident, limit)?;
                    }
                }
                continue;
            }

            // Stringification `#param`
            if b == b'#' {
                let mut j = i + 1;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                if j < bytes.len() && is_ident_start(bytes[j]) {
                    let start = j;
                    j += 1;
                    while j < bytes.len() && is_ident_continue(bytes[j]) {
                        j += 1;
                    }
                    let ident = &body[start..j];
                    if let Some(pidx) = params.iter().position(|p| p == ident) {
                        push_bounded_char(&mut out, '"', limit)?;
                        for ch in raw_args[pidx].trim().chars() {
                            if ch == '\\' || ch == '"' {
                                push_bounded_char(&mut out, '\\', limit)?;
                            }
                            push_bounded_char(&mut out, ch, limit)?;
                        }
                        push_bounded_char(&mut out, '"', limit)?;
                        i = j;
                        continue;
                    }
                }
                push_bounded_char(&mut out, '#', limit)?;
                i += 1;
                continue;
            }

            if is_ident_start(b) {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                let ident = &body[start..i];
                // Check if immediately followed by `##` (ignoring spaces) -> use raw arg
                let mut look = i;
                while look < bytes.len() && matches!(bytes[look], b' ' | b'\t') {
                    look += 1;
                }
                let followed_by_paste =
                    look + 1 < bytes.len() && bytes[look] == b'#' && bytes[look + 1] == b'#';
                if let Some(pidx) = params.iter().position(|p| p == ident) {
                    if followed_by_paste {
                        push_bounded_str(&mut out, raw_args[pidx].trim(), limit)?;
                    } else {
                        push_bounded_str(&mut out, &expanded_args[pidx], limit)?;
                    }
                } else {
                    push_bounded_str(&mut out, ident, limit)?;
                }
                continue;
            }

            let ch = next_char(body, i);
            push_bounded_char(&mut out, ch, limit)?;
            i += ch.len_utf8();
        }
        Ok(out)
    }

    fn eval_if_expr(&mut self, expr: &str, line_no: usize) -> Result<i64, PreprocessError> {
        let with_defined = self.resolve_defined_operators(expr, line_no)?;
        let expanded = self.expand_text(&with_defined, &HashSet::new())?;
        let tokens = tokenize_if_expr(&expanded, line_no)?;
        if tokens.is_empty() {
            return Err(PreprocessError::MalformedDirective {
                line: line_no,
                message: "empty #if/#elif expression".to_string(),
            });
        }
        let mut p = IfExprParser {
            tokens: &tokens,
            pos: 0,
            line_no,
            depth: 0,
        };
        let val = p.parse_ternary()?;
        Ok(val)
    }

    fn resolve_defined_operators(
        &self,
        expr: &str,
        line_no: usize,
    ) -> Result<String, PreprocessError> {
        let bytes = expr.as_bytes();
        let mut out = String::with_capacity(expr.len());
        let mut i = 0usize;
        while i < bytes.len() {
            if is_ident_start(bytes[i]) {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                let ident = &expr[start..i];
                if ident == "defined" {
                    let mut j = i;
                    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                        j += 1;
                    }
                    let has_paren = j < bytes.len() && bytes[j] == b'(';
                    if has_paren {
                        j += 1;
                        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                            j += 1;
                        }
                    }
                    let name_start = j;
                    if j < bytes.len() && is_ident_start(bytes[j]) {
                        j += 1;
                        while j < bytes.len() && is_ident_continue(bytes[j]) {
                            j += 1;
                        }
                    }
                    let name = &expr[name_start..j];
                    if name.is_empty() {
                        return Err(PreprocessError::MalformedDirective {
                            line: line_no,
                            message: "expected macro name in defined(...)".to_string(),
                        });
                    }
                    if has_paren {
                        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                            j += 1;
                        }
                        if j >= bytes.len() || bytes[j] != b')' {
                            return Err(PreprocessError::MalformedDirective {
                                line: line_no,
                                message: "missing `)` in defined(...)".to_string(),
                            });
                        }
                        j += 1;
                    }
                    out.push(if self.macros.contains_key(name) { '1' } else { '0' });
                    i = j;
                    continue;
                }
                out.push_str(ident);
            } else {
                let ch = next_char(expr, i);
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        Ok(out)
    }
}

fn parse_macro_call_args(input: &str, open_paren_idx: usize) -> Option<(Vec<String>, usize)> {
    let bytes = input.as_bytes();
    if bytes.get(open_paren_idx) != Some(&b'(') {
        return None;
    }
    let mut i = open_paren_idx + 1;
    let mut depth = 1usize;
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_double = false;
    let mut in_single = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            let ch = next_char(input, i);
            cur.push(ch);
            let step = ch.len_utf8();
            if b == b'\\' && i + step < bytes.len() {
                let esc = next_char(input, i + step);
                cur.push(esc);
                i += step + esc.len_utf8();
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += step;
            continue;
        }
        if in_single {
            let ch = next_char(input, i);
            cur.push(ch);
            let step = ch.len_utf8();
            if b == b'\\' && i + step < bytes.len() {
                let esc = next_char(input, i + step);
                cur.push(esc);
                i += step + esc.len_utf8();
                continue;
            }
            if b == b'\'' {
                in_single = false;
            }
            i += step;
            continue;
        }

        match b {
            b'"' => {
                in_double = true;
                cur.push('"');
                i += 1;
            }
            b'\'' => {
                in_single = true;
                cur.push('\'');
                i += 1;
            }
            b'(' => {
                depth += 1;
                cur.push('(');
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    args.push(cur);
                    return Some((args, i + 1));
                }
                cur.push(')');
                i += 1;
            }
            b',' if depth == 1 => {
                args.push(std::mem::take(&mut cur));
                i += 1;
            }
            _ => {
                let ch = next_char(input, i);
                cur.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_ident_continue(b: u8) -> bool {
    is_ident_start(b) || b.is_ascii_digit()
}

fn is_valid_ident(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    is_ident_start(first) && bytes.all(is_ident_continue)
}

fn split_ident_prefix(s: &str) -> (&str, &str) {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !is_ident_start(bytes[0]) {
        return ("", s);
    }
    let mut i = 1;
    while i < bytes.len() && is_ident_continue(bytes[i]) {
        i += 1;
    }
    (&s[..i], &s[i..])
}

// ---------------------------------------------------------------------------
// `#if` / `#elif` constant integer expression evaluator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum IfTok {
    Int(i64),
    Sym(&'static str),
}

fn tokenize_if_expr(s: &str, line_no: usize) -> Result<Vec<IfTok>, PreprocessError> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            if b == b'0' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'x' | b'X') {
                i += 2;
                while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let val = i64::from_str_radix(&s[start + 2..i], 16).unwrap_or(0);
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                out.push(IfTok::Int(val));
            } else if b == b'0' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'b' | b'B') {
                i += 2;
                while i < bytes.len() && matches!(bytes[i], b'0' | b'1') {
                    i += 1;
                }
                let val = i64::from_str_radix(&s[start + 2..i], 2).unwrap_or(0);
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                out.push(IfTok::Int(val));
            } else {
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let val = s[start..i].parse::<i64>().unwrap_or(0);
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                out.push(IfTok::Int(val));
            }
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &s[start..i];
            let val = match ident {
                "true" => 1,
                "false" => 0,
                _ => 0, // Standard C/Enforce rule: undefined identifier in #if evaluates to 0
            };
            out.push(IfTok::Int(val));
            continue;
        }
        if let Some(two) = bytes.get(i..i + 2) {
            let sym = match two {
                b"&&" => Some("&&"),
                b"||" => Some("||"),
                b"==" => Some("=="),
                b"!=" => Some("!="),
                b"<=" => Some("<="),
                b">=" => Some(">="),
                b"<<" => Some("<<"),
                b">>" => Some(">>"),
                _ => None,
            };
            if let Some(sym) = sym {
                out.push(IfTok::Sym(sym));
                i += 2;
                continue;
            }
        }
        let sym = match b {
            b'(' => "(",
            b')' => ")",
            b'!' => "!",
            b'~' => "~",
            b'+' => "+",
            b'-' => "-",
            b'*' => "*",
            b'/' => "/",
            b'%' => "%",
            b'<' => "<",
            b'>' => ">",
            b'&' => "&",
            b'|' => "|",
            b'^' => "^",
            b'?' => "?",
            b':' => ":",
            _ => {
                let ch = next_char(s, i);
                return Err(PreprocessError::MalformedDirective {
                    line: line_no,
                    message: format!("unexpected token `{ch}` in #if expression"),
                });
            }
        };
        out.push(IfTok::Sym(sym));
        i += 1;
    }
    Ok(out)
}

#[inline]
fn push_bounded_str(out: &mut String, piece: &str, limit: usize) -> Result<(), PreprocessError> {
    if out.len().saturating_add(piece.len()) > limit {
        return Err(PreprocessError::OutputSizeLimitExceeded { limit });
    }
    out.push_str(piece);
    Ok(())
}

#[inline]
fn push_bounded_char(out: &mut String, ch: char, limit: usize) -> Result<(), PreprocessError> {
    if out.len().saturating_add(ch.len_utf8()) > limit {
        return Err(PreprocessError::OutputSizeLimitExceeded { limit });
    }
    out.push(ch);
    Ok(())
}

struct IfExprParser<'a> {
    tokens: &'a [IfTok],
    pos: usize,
    line_no: usize,
    depth: usize,
}

impl<'a> IfExprParser<'a> {
    fn eat(&mut self, sym: &str) -> bool {
        if matches!(self.tokens.get(self.pos), Some(IfTok::Sym(s)) if *s == sym) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn err(&self, msg: impl Into<String>) -> PreprocessError {
        PreprocessError::MalformedDirective {
            line: self.line_no,
            message: msg.into(),
        }
    }

    fn enter_depth(&mut self) -> Result<(), PreprocessError> {
        self.depth += 1;
        if self.depth > MAX_IF_EXPR_DEPTH {
            return Err(self.err("#if expression nesting limit exceeded"));
        }
        Ok(())
    }

    fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_ternary(&mut self) -> Result<i64, PreprocessError> {
        self.enter_depth()?;
        let res = (|| {
            let cond = self.parse_or()?;
            if self.eat("?") {
                let then_v = self.parse_ternary()?;
                if !self.eat(":") {
                    return Err(self.err("expected `:` in ternary #if expression"));
                }
                let else_v = self.parse_ternary()?;
                Ok(if cond != 0 { then_v } else { else_v })
            } else {
                Ok(cond)
            }
        })();
        self.exit_depth();
        res
    }

    fn parse_or(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_and()?;
        while self.eat("||") {
            let rhs = self.parse_and()?;
            lhs = i64::from(lhs != 0 || rhs != 0);
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_bitor()?;
        while self.eat("&&") {
            let rhs = self.parse_bitor()?;
            lhs = i64::from(lhs != 0 && rhs != 0);
        }
        Ok(lhs)
    }

    fn parse_bitor(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_bitxor()?;
        while self.eat("|") {
            let rhs = self.parse_bitxor()?;
            lhs |= rhs;
        }
        Ok(lhs)
    }

    fn parse_bitxor(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_bitand()?;
        while self.eat("^") {
            let rhs = self.parse_bitand()?;
            lhs ^= rhs;
        }
        Ok(lhs)
    }

    fn parse_bitand(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_eq()?;
        while self.eat("&") {
            let rhs = self.parse_eq()?;
            lhs &= rhs;
        }
        Ok(lhs)
    }

    fn parse_eq(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_rel()?;
        loop {
            if self.eat("==") {
                let rhs = self.parse_rel()?;
                lhs = i64::from(lhs == rhs);
            } else if self.eat("!=") {
                let rhs = self.parse_rel()?;
                lhs = i64::from(lhs != rhs);
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_rel(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_shift()?;
        loop {
            if self.eat("<") {
                let rhs = self.parse_shift()?;
                lhs = i64::from(lhs < rhs);
            } else if self.eat("<=") {
                let rhs = self.parse_shift()?;
                lhs = i64::from(lhs <= rhs);
            } else if self.eat(">") {
                let rhs = self.parse_shift()?;
                lhs = i64::from(lhs > rhs);
            } else if self.eat(">=") {
                let rhs = self.parse_shift()?;
                lhs = i64::from(lhs >= rhs);
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_add()?;
        loop {
            if self.eat("<<") {
                let rhs = self.parse_add()?;
                lhs = lhs.wrapping_shl((rhs & 63) as u32);
            } else if self.eat(">>") {
                let rhs = self.parse_add()?;
                lhs = lhs.wrapping_shr((rhs & 63) as u32);
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_mul()?;
        loop {
            if self.eat("+") {
                let rhs = self.parse_mul()?;
                lhs = lhs.wrapping_add(rhs);
            } else if self.eat("-") {
                let rhs = self.parse_mul()?;
                lhs = lhs.wrapping_sub(rhs);
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<i64, PreprocessError> {
        let mut lhs = self.parse_unary()?;
        loop {
            if self.eat("*") {
                let rhs = self.parse_unary()?;
                lhs = lhs.wrapping_mul(rhs);
            } else if self.eat("/") {
                let rhs = self.parse_unary()?;
                lhs = lhs.checked_div(rhs).unwrap_or(0);
            } else if self.eat("%") {
                let rhs = self.parse_unary()?;
                lhs = lhs.checked_rem(rhs).unwrap_or(0);
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<i64, PreprocessError> {
        self.enter_depth()?;
        let res = if self.eat("!") {
            Ok(i64::from(self.parse_unary()? == 0))
        } else if self.eat("~") {
            Ok(!self.parse_unary()?)
        } else if self.eat("-") {
            Ok(self.parse_unary()?.wrapping_neg())
        } else if self.eat("+") {
            self.parse_unary()
        } else {
            self.parse_primary()
        };
        self.exit_depth();
        res
    }

    fn parse_primary(&mut self) -> Result<i64, PreprocessError> {
        if self.eat("(") {
            let v = self.parse_ternary()?;
            if !self.eat(")") {
                return Err(self.err("expected `)` in #if expression"));
            }
            return Ok(v);
        }
        match self.tokens.get(self.pos) {
            Some(IfTok::Int(v)) => {
                self.pos += 1;
                Ok(*v)
            }
            _ => Err(self.err("expected integer or parenthesized #if expression")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocessor_handles_default_defines_nested_conditionals_and_macros() {
        let src = r#"
#define SCALE(x, y) \
    (((x) + (y)) * 2)
#define VER 130
#ifdef SERVER
  #if defined(DAYZ_1_30) && VER >= 120 && !defined(CLIENT)
    int ok = SCALE(3, 4);
  #elif VER == 100
    int bad1 = 1;
  #else
    int bad2 = 2;
  #endif
#endif
#undef VER
#ifndef VER
int undef_ok = 1;
#endif
"#;
        let out = preprocess_source(src, &PreprocessorConfig::default(), None).unwrap();
        assert!(out.contains("int ok = (((3) + (4)) * 2);"));
        assert!(out.contains("int undef_ok = 1;"));
        assert!(!out.contains("bad1"));
        assert!(!out.contains("bad2"));
    }

    #[test]
    fn preprocessor_preserves_strings_when_stripping_comments_and_expanding_macros() {
        let src = r#"
#define FOO BAR
string a = "http://example.com /* FOO */"; // FOO comment
/* multi-line
   FOO comment */
int FOO = 1;
"#;
        let out = preprocess_source(src, &PreprocessorConfig::default(), None).unwrap();
        assert!(out.contains("\"http://example.com /* FOO */\""));
        assert!(out.contains("int BAR = 1;"));
    }

    #[test]
    fn preprocessor_resolves_includes_and_blocks_cycles_and_macro_bombs() {
        let mut inc = VirtualIncludeMap::new();
        inc.insert("MyMod/scripts/header.c", "#define MAGIC 42\nint hdr = MAGIC;\n");
        let src = "#include \"MyMod\\scripts\\header.c\"\nint x = MAGIC;\n";
        let out = preprocess_source(src, &PreprocessorConfig::default(), Some(&inc)).unwrap();
        assert!(out.contains("int hdr = 42;"));
        assert!(out.contains("int x = 42;"));

        // Include cycle rejected cleanly
        let mut cyc = VirtualIncludeMap::new();
        cyc.insert("a.c", "#include \"b.c\"\n");
        cyc.insert("b.c", "#include \"a.c\"\n");
        let err = preprocess_source("#include \"a.c\"\n", &PreprocessorConfig::default(), Some(&cyc))
            .unwrap_err();
        assert!(matches!(err, PreprocessError::IncludeCycle { .. }));

        // Macro bomb bounded cleanly
        let bomb = r#"
#define A B B
#define B C C
#define C D D
#define D E E
#define E F F
#define F G G
#define G H H
#define H I I
#define I J J
#define J K K
#define K L L
#define L M M
#define M N N
#define N O O
#define O 1
int x = A;
"#;
        let cfg = PreprocessorConfig {
            max_macro_expansions: 256,
            ..PreprocessorConfig::default()
        };
        let bomb_err = preprocess_source(bomb, &cfg, None).unwrap_err();
        assert!(matches!(
            bomb_err,
            PreprocessError::MacroExpansionLimitExceeded { .. }
                | PreprocessError::OutputSizeLimitExceeded { .. }
        ));
    }
}
