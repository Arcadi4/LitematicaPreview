//! Reads pack GLSL: a macro expander, a tokenizer and a parser for global
//! declarations. Function bodies stay token lists.
//!
//! Every error is a message that starts with the source line it is about.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use rustc_hash::FxHashMap;

use crate::types::Scalar;

/// Bounds nested macros, macro arguments and constant expressions.
const MAX_DEPTH: usize = 64;
/// Bounds the tokens one source may expand to.
const MAX_TOKENS: usize = 1 << 22;
/// Bounds the operands one constant expression may read, references included.
const MAX_OPERANDS: u32 = 1 << 14;
/// Bounds nested brackets, which every later step reads recursively.
const MAX_NESTING: usize = 256;

/// A range of token indices in [`Unit::tokens`].
pub type Span = Range<usize>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Name,
    Number,
    Symbol,
}

#[derive(Clone, Debug)]
pub struct Token<'a> {
    pub kind: Kind,
    pub text: Cow<'a, str>,
    pub line: u32,
    /// First on its line, so a `#` starts a directive.
    first: bool,
    /// Follows the previous token without white space.
    joined: bool,
    /// Named a macro inside that macro's own replacement, so it stays.
    frozen: bool,
}

impl Token<'_> {
    pub fn is(&self, text: &str) -> bool {
        self.text == text
    }
}

/// Longer symbols precede their prefixes.
const SYMBOLS: [&str; 22] = [
    "<<=", ">>=", "##", "++", "--", "<=", ">=", "==", "!=", "&&", "||", "^^", "<<", ">>", "+=",
    "-=", "*=", "/=", "%=", "&=", "|=", "^=",
];

fn lex(source: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::with_capacity(source.len() / 4);
    let mut rest = source;
    let mut line = 1;
    let mut first = true;
    let mut joined = false;
    while let Some(next) = rest.chars().next() {
        let blank = if next == '\n' {
            line += 1;
            first = true;
            1
        } else if rest.starts_with("\\\n") {
            line += 1;
            2
        } else if next.is_whitespace() {
            next.len_utf8()
        } else if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if let Some(comment) = rest.strip_prefix("/*") {
            let end = comment.find("*/").map_or(rest.len(), |at| at + 4);
            line += rest[..end].bytes().filter(|&byte| byte == b'\n').count() as u32;
            end
        } else {
            0
        };
        if blank > 0 {
            joined = false;
            rest = &rest[blank..];
            continue;
        }

        let (kind, length) = if next.is_ascii_alphabetic() || next == '_' {
            let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            (Kind::Name, end.unwrap_or(rest.len()))
        } else if let Some(length) = number_length(rest) {
            (Kind::Number, length)
        } else {
            let symbol = SYMBOLS.iter().find(|symbol| rest.starts_with(**symbol));
            let length = symbol.map_or(next.len_utf8(), |symbol| symbol.len());
            (Kind::Symbol, length)
        };
        let (text, remaining) = rest.split_at(length);
        tokens.push(Token {
            kind,
            text: match kind {
                Kind::Number => number_text(text),
                _ => text.into(),
            },
            line,
            first,
            joined,
            frozen: false,
        });
        first = false;
        joined = true;
        rest = remaining;
    }
    tokens
}

/// The length of the number `text` starts with, suffix included.
fn number_length(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    if !digit(0) && !(bytes[0] == b'.' && digit(1)) {
        return None;
    }
    let run = |from: usize, accept: fn(&u8) -> bool| {
        from + bytes[from..]
            .iter()
            .take_while(|&byte| accept(byte))
            .count()
    };
    let mut end;
    if matches!(bytes, [b'0', b'x' | b'X', ..]) {
        end = run(2, u8::is_ascii_hexdigit);
    } else {
        end = run(0, u8::is_ascii_digit);
        if bytes.get(end) == Some(&b'.') {
            end = run(end + 1, u8::is_ascii_digit);
        }
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            let signed = matches!(bytes.get(end + 1), Some(b'+' | b'-'));
            let exponent = end + 1 + usize::from(signed);
            if digit(exponent) {
                end = run(exponent, u8::is_ascii_digit);
            }
        }
    }
    Some(run(end, |byte| {
        matches!(byte, b'f' | b'F' | b'l' | b'L' | b'u' | b'U')
    }))
}

/// `1f`, which some drivers accept, needs a point in GLSL.
fn number_text(text: &str) -> Cow<'_, str> {
    match text.strip_suffix(['f', 'F']) {
        Some(digits) if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            format!("{digits}.0").into()
        }
        _ => text.into(),
    }
}

/// The number after `#version`, or `110` without one.
pub fn version(source: &str) -> &str {
    source
        .lines()
        .find_map(|line| {
            let directive = line.trim_start().strip_prefix('#')?.trim_start();
            directive.strip_prefix("version")?.split_whitespace().next()
        })
        .unwrap_or("110")
}

struct Macro<'a> {
    /// `None` for an object-like macro.
    parameters: Option<Vec<Cow<'a, str>>>,
    body: Vec<Token<'a>>,
}

/// Tokens still to be expanded, last first.
enum Pending<'a> {
    Token(Token<'a>),
    /// The innermost open macro's replacement ends here.
    End,
}

struct Preprocessor<'a> {
    macros: FxHashMap<Cow<'a, str>, Rc<Macro<'a>>>,
    /// Macros being replaced. Their names are not expanded again.
    open: Vec<Cow<'a, str>>,
    budget: usize,
}

/// Expands every macro of a source whose conditionals [`filter`] resolved.
/// Directives and precision qualifiers are gone from the result.
///
/// [`filter`]: crate::conditional::filter
pub fn preprocess<'a>(
    source: &'a str,
    macros: &'a BTreeMap<String, String>,
) -> Result<Vec<Token<'a>>, String> {
    let mut preprocessor = Preprocessor {
        macros: FxHashMap::default(),
        open: Vec::new(),
        budget: MAX_TOKENS,
    };
    for (name, value) in macros {
        let mut definition = lex(name);
        definition.extend(lex(value));
        preprocessor.define(definition, 0)?;
    }

    let mut output = Vec::new();
    let mut code = Vec::new();
    let mut tokens = lex(source).into_iter().peekable();
    while let Some(token) = tokens.next() {
        if !(token.first && token.is("#")) {
            code.push(token);
            continue;
        }
        output.append(&mut preprocessor.expand(std::mem::take(&mut code), 0)?);
        let mut directive = Vec::new();
        while let Some(next) = tokens.next_if(|next| !next.first) {
            directive.push(next);
        }
        preprocessor.directive(directive, token.line)?;
    }
    output.append(&mut preprocessor.expand(code, 0)?);
    Ok(without_precision(output))
}

/// Drops precision qualifiers and spells `unsigned int` as `uint`.
fn without_precision(tokens: Vec<Token<'_>>) -> Vec<Token<'_>> {
    let mut output = Vec::with_capacity(tokens.len());
    let mut tokens = tokens.into_iter().peekable();
    while let Some(mut token) = tokens.next() {
        match token.text.as_ref() {
            "highp" | "mediump" | "lowp" => continue,
            "precision" => {
                tokens.by_ref().find(|next| next.is(";"));
                continue;
            }
            "unsigned" if tokens.next_if(|next| next.is("int")).is_some() => {
                token.text = "uint".into();
            }
            _ => {}
        }
        output.push(token);
    }
    output
}

impl<'a> Preprocessor<'a> {
    fn directive(&mut self, tokens: Vec<Token<'a>>, line: u32) -> Result<(), String> {
        let mut tokens = tokens.into_iter();
        let Some(name) = tokens.next() else {
            return Ok(());
        };
        match name.text.as_ref() {
            "define" => self.define(tokens.collect(), line),
            "undef" => {
                if let Some(name) = tokens.next() {
                    self.macros.remove(&name.text);
                }
                Ok(())
            }
            "version" | "extension" | "pragma" | "line" => Ok(()),
            "error" => {
                let words: Vec<Cow<'_, str>> = tokens.map(|token| token.text).collect();
                Err(format!("line {line}: #error {}", words.join(" ")))
            }
            other => Err(format!("line {line}: unexpected #{other}")),
        }
    }

    fn define(&mut self, definition: Vec<Token<'a>>, line: u32) -> Result<(), String> {
        let mut tokens = definition.into_iter().peekable();
        let name = tokens
            .next()
            .filter(|name| name.kind == Kind::Name)
            .ok_or_else(|| format!("line {line}: #define needs a macro name"))?;
        let mut parameters = None;
        if tokens.next_if(|next| next.joined && next.is("(")).is_some() {
            let mut names = Vec::new();
            loop {
                let token = tokens.next().ok_or_else(|| {
                    format!(
                        "line {line}: the parameters of `{}` are not closed",
                        name.text
                    )
                })?;
                if token.is(")") {
                    break;
                }
                if token.kind == Kind::Name {
                    names.push(token.text);
                }
            }
            parameters = Some(names);
        }
        let definition = Macro {
            parameters,
            body: tokens.collect(),
        };
        self.macros.insert(name.text, Rc::new(definition));
        Ok(())
    }

    fn expand(&mut self, tokens: Vec<Token<'a>>, depth: usize) -> Result<Vec<Token<'a>>, String> {
        let mut output = Vec::with_capacity(tokens.len());
        let mut pending: Vec<Pending<'a>> = tokens.into_iter().rev().map(Pending::Token).collect();
        while let Some(mut token) = self.next(&mut pending) {
            let found = (token.kind == Kind::Name && !token.frozen)
                .then(|| self.macros.get(&token.text).cloned())
                .flatten();
            let Some(found) = found else {
                output.push(token);
                continue;
            };
            if self.open.contains(&token.text) {
                token.frozen = true;
                output.push(token);
                continue;
            }
            let line = token.line;
            let arguments = match &found.parameters {
                None => Vec::new(),
                Some(parameters) => {
                    if !self.peek(&mut pending).is_some_and(|next| next.is("(")) {
                        output.push(token);
                        continue;
                    }
                    self.arguments(&mut pending, &token, parameters.len())?
                }
            };
            if depth.max(self.open.len()) >= MAX_DEPTH {
                return Err(format!(
                    "line {line}: macros nest deeper than {MAX_DEPTH} levels"
                ));
            }
            let replacement = self.substitute(&found, &arguments, line, depth)?;
            self.open.push(token.text);
            pending.push(Pending::End);
            pending.extend(replacement.into_iter().rev().map(Pending::Token));
        }
        Ok(output)
    }

    fn peek<'p>(&mut self, pending: &'p mut Vec<Pending<'a>>) -> Option<&'p Token<'a>> {
        while matches!(pending.last(), Some(Pending::End)) {
            pending.pop();
            self.open.pop();
        }
        match pending.last() {
            Some(Pending::Token(token)) => Some(token),
            _ => None,
        }
    }

    fn next(&mut self, pending: &mut Vec<Pending<'a>>) -> Option<Token<'a>> {
        self.peek(pending)?;
        match pending.pop() {
            Some(Pending::Token(token)) => Some(token),
            _ => None,
        }
    }

    /// Reads a parenthesised argument list.
    fn arguments(
        &mut self,
        pending: &mut Vec<Pending<'a>>,
        name: &Token<'a>,
        expected: usize,
    ) -> Result<Vec<Vec<Token<'a>>>, String> {
        let line = name.line;
        self.next(pending);
        let mut arguments = vec![Vec::new()];
        let mut nesting = 0_usize;
        loop {
            let token = self.next(pending).ok_or_else(|| {
                format!(
                    "line {line}: the arguments of `{}` are not closed",
                    name.text
                )
            })?;
            match token.text.as_ref() {
                ")" if nesting == 0 => break,
                "," if nesting == 0 => {
                    arguments.push(Vec::new());
                    continue;
                }
                "(" => nesting += 1,
                ")" => nesting -= 1,
                _ => {}
            }
            if let Some(argument) = arguments.last_mut() {
                argument.push(token);
            }
        }
        if expected == 0 && matches!(arguments.as_slice(), [only] if only.is_empty()) {
            arguments.clear();
        }
        if arguments.len() != expected {
            return Err(format!(
                "line {line}: `{}` takes {expected} arguments, not {}",
                name.text,
                arguments.len()
            ));
        }
        Ok(arguments)
    }

    fn substitute(
        &mut self,
        found: &Macro<'a>,
        arguments: &[Vec<Token<'a>>],
        line: u32,
        depth: usize,
    ) -> Result<Vec<Token<'a>>, String> {
        let parameters = found.parameters.as_deref().unwrap_or_default();
        let mut expanded: Vec<Option<Vec<Token<'a>>>> = vec![None; arguments.len()];
        let mut output: Vec<Token<'a>> = Vec::with_capacity(found.body.len());
        let mut paste = false;
        // Whether the operand left of a `##` had any token.
        let mut left = false;
        for (index, token) in found.body.iter().enumerate() {
            if token.is("##") {
                paste = true;
                continue;
            }
            let pasted_next = found.body.get(index + 1).is_some_and(|next| next.is("##"));
            let parameter = parameters
                .iter()
                .position(|parameter| token.kind == Kind::Name && *parameter == token.text);
            let mut piece = match parameter {
                Some(parameter) if paste || pasted_next => arguments[parameter].clone(),
                Some(parameter) => match &expanded[parameter] {
                    Some(argument) => argument.clone(),
                    None => {
                        let argument = self.expand(arguments[parameter].clone(), depth + 1)?;
                        expanded[parameter] = Some(argument.clone());
                        argument
                    }
                },
                None => vec![token.clone()],
            };
            self.budget = self.budget.checked_sub(piece.len()).ok_or_else(|| {
                format!("line {line}: macros expand to more than {MAX_TOKENS} tokens")
            })?;
            for token in &mut piece {
                token.line = line;
                token.first = false;
            }
            let pasting = std::mem::take(&mut paste) && left;
            left = pasting || !piece.is_empty();
            let mut piece = piece.into_iter();
            if pasting
                && let Some(right) = piece.next()
                && let Some(target) = output.last_mut()
            {
                let text = format!("{}{}", target.text, right.text);
                target.kind = lex(&text).first().map_or(right.kind, |token| token.kind);
                target.text = text.into();
                target.frozen = false;
            }
            output.extend(piece);
        }
        Ok(output)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Storage {
    #[default]
    Global,
    Const,
    Uniform,
    Input,
    Output,
    /// An output of vertex shaders and an input of fragment shaders.
    Varying,
    Shared,
    Buffer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interpolation {
    Smooth,
    Centroid,
    Linear,
    Flat,
}

/// `name` or `name = value` entries of `layout(...)`.
pub type LayoutEntries<'a> = Vec<(Cow<'a, str>, Option<Span>)>;

#[derive(Clone, Debug, Default)]
pub struct Qualifiers<'a> {
    pub storage: Storage,
    pub interpolation: Option<Interpolation>,
    pub read_only: bool,
    pub write_only: bool,
    pub layout: LayoutEntries<'a>,
}

impl Qualifiers<'_> {
    pub fn layout_value(&self, name: &str) -> Option<Span> {
        self.layout
            .iter()
            .find(|(entry, _)| entry == name)
            .and_then(|(_, value)| value.clone())
    }
}

/// A member of a structure or block.
#[derive(Clone, Debug)]
pub struct Field<'a> {
    pub name: Cow<'a, str>,
    pub ty: Cow<'a, str>,
    pub dims: Vec<Span>,
    pub interpolation: Option<Interpolation>,
}

/// One declarator of a global declaration.
#[derive(Clone, Debug)]
pub struct Variable<'a> {
    pub qualifiers: Rc<Qualifiers<'a>>,
    pub name: Cow<'a, str>,
    /// What stage interfaces match by: the block name of an interface block.
    pub link: Cow<'a, str>,
    pub ty: Cow<'a, str>,
    /// Outermost first. An unsized dimension is an empty span.
    pub dims: Vec<Span>,
    pub init: Option<Span>,
    pub line: u32,
}

#[derive(Clone, Debug)]
pub enum Item<'a> {
    Function {
        name: Cow<'a, str>,
        /// The return type, name and parameters.
        header: Span,
        /// Without the braces. `None` for a prototype.
        body: Option<Span>,
    },
    Struct {
        name: Cow<'a, str>,
        fields: Vec<Field<'a>>,
        line: u32,
    },
    /// A uniform or storage block.
    Block {
        name: Cow<'a, str>,
        qualifiers: Qualifiers<'a>,
        fields: Vec<Field<'a>>,
        instance: Option<(Cow<'a, str>, Vec<Span>)>,
        line: u32,
    },
    Variable(Variable<'a>),
}

/// A parsed source.
pub struct Unit<'a> {
    pub tokens: Vec<Token<'a>>,
    pub items: Vec<Item<'a>>,
    /// The entries of `layout(...) in;`, such as `local_size_x`.
    pub input_layout: LayoutEntries<'a>,
}

/// The tokens as text, on the lines of the source they came from.
pub fn source_text(tokens: &[Token<'_>]) -> String {
    let mut output = String::new();
    let mut line = 1;
    for token in tokens {
        if token.line > line {
            output.extend(std::iter::repeat_n('\n', (token.line - line) as usize));
            line = token.line;
        } else if !output.is_empty() {
            output.push(' ');
        }
        output.push_str(&token.text);
    }
    output
}

impl<'a> Unit<'a> {
    pub fn parse(tokens: Vec<Token<'a>>) -> Result<Self, String> {
        let mut nesting = 0_usize;
        for token in &tokens {
            match token.text.as_ref() {
                "(" | "[" | "{" => nesting += 1,
                ")" | "]" | "}" => nesting = nesting.saturating_sub(1),
                _ => {}
            }
            if nesting > MAX_NESTING {
                return Err(format!(
                    "line {}: brackets nest deeper than {MAX_NESTING} levels",
                    token.line
                ));
            }
        }
        let mut parser = Parser {
            tokens: &tokens,
            position: 0,
            items: Vec::new(),
            input_layout: Vec::new(),
        };
        while parser.position < tokens.len() {
            parser.declaration()?;
        }
        let Parser {
            items,
            input_layout,
            ..
        } = parser;
        Ok(Self {
            tokens,
            items,
            input_layout,
        })
    }

    pub fn text(&self, index: usize) -> &str {
        self.tokens
            .get(index)
            .map_or("", |token| token.text.as_ref())
    }

    /// The index of the bracket closing the one at `open`.
    pub fn closing(&self, open: usize) -> Result<usize, String> {
        closing(&self.tokens, open)
    }

    /// The comma-separated parts of a span.
    pub fn parts(&self, span: Span) -> Vec<Span> {
        let mut parts = Vec::new();
        let mut start = span.start;
        let mut nesting = 0_usize;
        for index in span.clone() {
            match self.text(index) {
                "(" | "[" | "{" => nesting += 1,
                ")" | "]" | "}" => nesting = nesting.saturating_sub(1),
                "," if nesting == 0 => {
                    parts.push(start..index);
                    start = index + 1;
                }
                _ => {}
            }
        }
        if start < span.end || !parts.is_empty() {
            parts.push(start..span.end);
        }
        parts
    }

    /// For each item, whether `main` can reach it. Names are matched without
    /// scopes, so an item sharing its name with a used local also counts.
    pub fn reachable(&self) -> Result<Vec<bool>, String> {
        let mut named: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
        for (index, item) in self.items.iter().enumerate() {
            match item {
                Item::Block {
                    fields,
                    instance: None,
                    ..
                } => {
                    for field in fields {
                        named.entry(&field.name).or_default().push(index);
                    }
                }
                Item::Block {
                    instance: Some((name, _)),
                    ..
                }
                | Item::Function { name, .. }
                | Item::Struct { name, .. }
                | Item::Variable(Variable { name, .. }) => {
                    named.entry(name).or_default().push(index);
                }
            }
        }

        let mut live = vec![false; self.items.len()];
        let mut queue = named.get("main").cloned().unwrap_or_default();
        if queue.is_empty() {
            return Err("there is no `main` function".to_owned());
        }
        let visit = |name: &str, queue: &mut Vec<usize>| {
            if let Some(items) = named.get(name) {
                queue.extend_from_slice(items);
            }
        };
        let scan = |span: &Span, queue: &mut Vec<usize>| {
            for index in span.clone() {
                let token = &self.tokens[index];
                let member = index > 0 && self.tokens[index - 1].is(".");
                if token.kind == Kind::Name && !member {
                    visit(&token.text, queue);
                }
            }
        };
        while let Some(index) = queue.pop() {
            if std::mem::replace(&mut live[index], true) {
                continue;
            }
            match &self.items[index] {
                Item::Function { header, body, .. } => {
                    scan(header, &mut queue);
                    if let Some(body) = body {
                        scan(body, &mut queue);
                    }
                }
                Item::Struct { fields, .. } | Item::Block { fields, .. } => {
                    for field in fields {
                        visit(&field.ty, &mut queue);
                        for dimension in &field.dims {
                            scan(dimension, &mut queue);
                        }
                    }
                }
                Item::Variable(variable) => {
                    visit(&variable.ty, &mut queue);
                    for span in variable.dims.iter().chain(&variable.init) {
                        scan(span, &mut queue);
                    }
                }
            }
        }
        Ok(live)
    }

    pub fn fields(&self, structure: &str) -> Option<&[Field<'a>]> {
        self.items.iter().find_map(|item| match item {
            Item::Struct { name, fields, .. } if name == structure => Some(fields.as_slice()),
            _ => None,
        })
    }

    /// Evaluates a constant scalar or vector expression.
    pub fn constant(&self, span: Span) -> Option<Constant> {
        let mut budget = MAX_OPERANDS;
        self.evaluate(span, 0, &mut budget)
    }

    /// Evaluates a constant expression to a non-negative integer.
    pub fn integer(&self, span: Span) -> Result<u32, String> {
        let line = self.tokens.get(span.start).map_or(0, |token| token.line);
        self.constant(span)
            .filter(|value| value.width == 1 && value.values[0] >= 0.0)
            .map(|value| value.values[0] as u32)
            .ok_or_else(|| format!("line {line}: expected a constant integer"))
    }

    fn evaluate(&self, span: Span, depth: usize, budget: &mut u32) -> Option<Constant> {
        let end = span.end;
        let mut evaluator = Evaluator {
            unit: self,
            position: span.start,
            end,
            depth,
            budget,
        };
        let value = evaluator.binary(0)?;
        (evaluator.position == end).then_some(value)
    }
}

fn closing(tokens: &[Token<'_>], open: usize) -> Result<usize, String> {
    let mut nesting = 0_usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token.text.as_ref() {
            "(" | "[" | "{" => nesting += 1,
            ")" | "]" | "}" => {
                nesting = nesting.saturating_sub(1);
                if nesting == 0 {
                    return Ok(index);
                }
            }
            _ => {}
        }
    }
    let (line, text) = tokens
        .get(open)
        .map_or((0, ""), |token| (token.line, token.text.as_ref()));
    Err(format!("line {line}: `{text}` is not closed"))
}

struct Parser<'t, 'a> {
    tokens: &'t [Token<'a>],
    position: usize,
    items: Vec<Item<'a>>,
    input_layout: LayoutEntries<'a>,
}

impl<'t, 'a> Parser<'t, 'a> {
    fn peek(&self, offset: usize) -> &'t str {
        let tokens: &'t [Token<'a>] = self.tokens;
        tokens
            .get(self.position + offset)
            .map_or("", |token| token.text.as_ref())
    }

    fn line(&self) -> u32 {
        self.tokens
            .get(self.position)
            .or(self.tokens.last())
            .map_or(0, |token| token.line)
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = self.peek(0) == text;
        self.position += usize::from(found);
        found
    }

    fn expect(&mut self, text: &str) -> Result<(), String> {
        if self.eat(text) {
            return Ok(());
        }
        Err(format!(
            "line {}: expected `{text}` before `{}`",
            self.line(),
            self.peek(0)
        ))
    }

    fn at_name(&self) -> bool {
        self.tokens
            .get(self.position)
            .is_some_and(|token| token.kind == Kind::Name)
    }

    fn name(&mut self) -> Result<Cow<'a, str>, String> {
        if !self.at_name() {
            return Err(format!(
                "line {}: expected a name before `{}`",
                self.line(),
                self.peek(0)
            ));
        }
        let name = self.tokens[self.position].text.clone();
        self.position += 1;
        Ok(name)
    }

    /// Skips a bracketed group and returns what is inside.
    fn group(&mut self) -> Result<Span, String> {
        let close = closing(self.tokens, self.position)?;
        let inner = self.position + 1..close;
        self.position = close + 1;
        Ok(inner)
    }

    fn dims(&mut self) -> Result<Vec<Span>, String> {
        let mut dims = Vec::new();
        while self.peek(0) == "[" {
            dims.push(self.group()?);
        }
        Ok(dims)
    }

    fn declaration(&mut self) -> Result<(), String> {
        if self.eat(";") {
            return Ok(());
        }
        let line = self.line();
        let qualifiers = self.qualifiers()?;
        if self.eat(";") {
            if qualifiers.storage == Storage::Input {
                self.input_layout.extend(qualifiers.layout);
            }
            return Ok(());
        }
        if self.eat("struct") {
            let name = self.name()?;
            let fields = self.fields()?;
            self.items.push(Item::Struct {
                name: name.clone(),
                fields,
                line,
            });
            if self.eat(";") {
                return Ok(());
            }
            return self.declarators(qualifiers, name, &[]);
        }
        if self.at_name() && self.peek(1) == "{" {
            return self.block(qualifiers, line);
        }
        if self.at_name() && matches!(self.peek(1), ";" | ",") {
            // `invariant gl_Position;` redeclares a name.
            while self.position < self.tokens.len() && !self.eat(";") {
                self.position += 1;
            }
            return Ok(());
        }

        let start = self.position;
        let ty = self.name()?;
        let dims = self.dims()?;
        if self.eat(";") {
            return Ok(());
        }
        if self.at_name() && self.peek(1) == "(" {
            let name = self.name()?;
            self.group()?;
            let header = start..self.position;
            let body = if self.peek(0) == "{" {
                Some(self.group()?)
            } else {
                self.expect(";")?;
                None
            };
            self.items.push(Item::Function { name, header, body });
            return Ok(());
        }
        self.declarators(qualifiers, ty, &dims)
    }

    fn qualifiers(&mut self) -> Result<Qualifiers<'a>, String> {
        let mut found = Qualifiers::default();
        loop {
            match self.peek(0) {
                "layout" => {
                    self.position += 1;
                    let inner = self.group()?;
                    let after = std::mem::replace(&mut self.position, inner.start);
                    while self.position < inner.end {
                        let name = self.name()?;
                        let value = self.eat("=").then(|| self.expression(inner.end));
                        found.layout.push((name, value));
                        self.eat(",");
                    }
                    self.position = after;
                    continue;
                }
                "const" => found.storage = Storage::Const,
                "uniform" => found.storage = Storage::Uniform,
                "in" | "attribute" => found.storage = Storage::Input,
                "out" => found.storage = Storage::Output,
                "varying" => found.storage = Storage::Varying,
                "shared" => found.storage = Storage::Shared,
                "buffer" => found.storage = Storage::Buffer,
                "flat" => found.interpolation = Some(Interpolation::Flat),
                "noperspective" => found.interpolation = Some(Interpolation::Linear),
                "centroid" => found.interpolation = Some(Interpolation::Centroid),
                "readonly" => found.read_only = true,
                "writeonly" => found.write_only = true,
                "smooth" | "sample" | "patch" | "invariant" | "precise" | "coherent"
                | "volatile" | "restrict" => {}
                _ => return Ok(found),
            }
            self.position += 1;
        }
    }

    /// Skips an expression that ends at a top-level `,` or `;`, or at `end`.
    fn expression(&mut self, end: usize) -> Span {
        let start = self.position;
        let mut nesting = 0_usize;
        while self.position < end {
            match self.peek(0) {
                "(" | "[" | "{" => nesting += 1,
                ")" | "]" | "}" => nesting = nesting.saturating_sub(1),
                "," | ";" if nesting == 0 => break,
                _ => {}
            }
            self.position += 1;
        }
        start..self.position
    }

    fn declarators(
        &mut self,
        qualifiers: Qualifiers<'a>,
        ty: Cow<'a, str>,
        ty_dims: &[Span],
    ) -> Result<(), String> {
        let qualifiers = Rc::new(qualifiers);
        loop {
            let line = self.line();
            let name = self.name()?;
            let mut dims = self.dims()?;
            dims.extend_from_slice(ty_dims);
            let end = self.tokens.len();
            let init = self.eat("=").then(|| self.expression(end));
            self.items.push(Item::Variable(Variable {
                qualifiers: Rc::clone(&qualifiers),
                link: name.clone(),
                name,
                ty: ty.clone(),
                dims,
                init,
                line,
            }));
            if !self.eat(",") {
                return self.expect(";");
            }
        }
    }

    /// Reads `{ ... }` with member declarations.
    fn fields(&mut self) -> Result<Vec<Field<'a>>, String> {
        let inner = self.group()?;
        let after = std::mem::replace(&mut self.position, inner.start);
        let mut fields = Vec::new();
        while self.position < inner.end {
            let interpolation = self.qualifiers()?.interpolation;
            let ty = self.name()?;
            let ty_dims = self.dims()?;
            loop {
                let name = self.name()?;
                let mut dims = self.dims()?;
                dims.extend_from_slice(&ty_dims);
                fields.push(Field {
                    name,
                    ty: ty.clone(),
                    dims,
                    interpolation,
                });
                if !self.eat(",") {
                    self.expect(";")?;
                    break;
                }
            }
        }
        self.position = after;
        Ok(fields)
    }

    fn block(&mut self, qualifiers: Qualifiers<'a>, line: u32) -> Result<(), String> {
        let name = self.name()?;
        let fields = self.fields()?;
        let mut instance = None;
        if self.at_name() {
            instance = Some((self.name()?, self.dims()?));
        }
        self.expect(";")?;
        if matches!(qualifiers.storage, Storage::Uniform | Storage::Buffer) {
            self.items.push(Item::Block {
                name,
                qualifiers,
                fields,
                instance,
                line,
            });
            return Ok(());
        }

        // A stage interface block: a structure, or loose variables without an instance.
        let Some((instance, dims)) = instance else {
            for field in fields {
                let qualifiers = Qualifiers {
                    interpolation: field.interpolation.or(qualifiers.interpolation),
                    ..qualifiers.clone()
                };
                self.items.push(Item::Variable(Variable {
                    qualifiers: Rc::new(qualifiers),
                    link: field.name.clone(),
                    name: field.name,
                    ty: field.ty,
                    dims: field.dims,
                    init: None,
                    line,
                }));
            }
            return Ok(());
        };
        self.items.push(Item::Struct {
            name: name.clone(),
            fields,
            line,
        });
        self.items.push(Item::Variable(Variable {
            qualifiers: Rc::new(qualifiers),
            name: instance,
            link: name.clone(),
            ty: name,
            dims,
            init: None,
            line,
        }));
        Ok(())
    }
}

/// The components of a scalar or vector type.
pub fn vector_type(name: &str) -> Option<(Scalar, u8)> {
    let (scalar, digits) = match name {
        "float" => return Some((Scalar::Float, 1)),
        "int" => return Some((Scalar::Int, 1)),
        "uint" => return Some((Scalar::Uint, 1)),
        "bool" => return Some((Scalar::Bool, 1)),
        _ => {
            if let Some(digits) = name.strip_prefix("vec") {
                (Scalar::Float, digits)
            } else if let Some(digits) = name.strip_prefix("ivec") {
                (Scalar::Int, digits)
            } else if let Some(digits) = name.strip_prefix("uvec") {
                (Scalar::Uint, digits)
            } else {
                (Scalar::Bool, name.strip_prefix("bvec")?)
            }
        }
    };
    Some((scalar, dimension(digits)?))
}

/// The columns and rows of a matrix type.
pub fn matrix_type(name: &str) -> Option<(u8, u8)> {
    let digits = name.strip_prefix("mat")?;
    match digits.split_once('x') {
        Some((columns, rows)) => Some((dimension(columns)?, dimension(rows)?)),
        None => dimension(digits).map(|size| (size, size)),
    }
}

fn dimension(digits: &str) -> Option<u8> {
    match digits {
        "2" => Some(2),
        "3" => Some(3),
        "4" => Some(4),
        _ => None,
    }
}

/// A constant scalar or vector. Booleans are 0 or 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Constant {
    pub scalar: Scalar,
    pub width: u8,
    pub values: [f64; 4],
}

impl Constant {
    fn new(scalar: Scalar, value: f64) -> Self {
        Self {
            scalar,
            width: 1,
            values: [value; 4],
        }
    }

    /// Converts to a type of `width` components, repeating a scalar.
    pub fn convert(self, scalar: Scalar, width: u8) -> Option<Self> {
        if self.width != 1 && self.width < width {
            return None;
        }
        let values = if width == 1 {
            [self.values[0]; 4]
        } else {
            self.values
        };
        Some(Self {
            scalar,
            width,
            values: values.map(|value| match scalar {
                Scalar::Float => value,
                Scalar::Int | Scalar::Uint => value.trunc(),
                Scalar::Bool => f64::from(u8::from(value != 0.0)),
            }),
        })
    }

    fn combine(self, operator: &str, right: Self) -> Option<Self> {
        let width = self.width.max(right.width);
        if self.width.min(right.width) != 1 && self.width != right.width {
            return None;
        }
        let scalar = match (self.scalar, right.scalar) {
            (Scalar::Float, _) | (_, Scalar::Float) => Scalar::Float,
            (Scalar::Uint, _) | (_, Scalar::Uint) => Scalar::Uint,
            _ => Scalar::Int,
        };
        let mut values = [0.0; 4];
        let used = if width == 1 { 4 } else { usize::from(width) };
        for (index, value) in values.iter_mut().enumerate().take(used) {
            let (a, b) = (self.values[index], right.values[index]);
            *value = if scalar == Scalar::Float {
                match operator {
                    "+" => a + b,
                    "-" => a - b,
                    "*" => a * b,
                    "/" => a / b,
                    _ => return None,
                }
            } else {
                let (a, b) = (a as i64, b as i64);
                let shift = u32::try_from(b).ok();
                (match operator {
                    "+" => a.checked_add(b)?,
                    "-" => a.checked_sub(b)?,
                    "*" => a.checked_mul(b)?,
                    "/" => a.checked_div(b)?,
                    "%" => a.checked_rem(b)?,
                    "&" => a & b,
                    "|" => a | b,
                    "^" => a ^ b,
                    "<<" => a.checked_shl(shift?)?,
                    ">>" => a.checked_shr(shift?)?,
                    _ => return None,
                }) as f64
            };
        }
        Some(Self {
            scalar,
            width,
            values,
        })
    }
}

struct Evaluator<'e, 'a> {
    unit: &'e Unit<'a>,
    position: usize,
    end: usize,
    depth: usize,
    budget: &'e mut u32,
}

impl Evaluator<'_, '_> {
    fn peek(&self) -> &str {
        if self.position < self.end {
            self.unit.text(self.position)
        } else {
            ""
        }
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = self.peek() == text;
        self.position += usize::from(found);
        found
    }

    fn binary(&mut self, lowest: u8) -> Option<Constant> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let mut left = self.unary()?;
        loop {
            let precedence = match self.peek() {
                "|" => 1,
                "^" => 2,
                "&" => 3,
                "<<" | ">>" => 4,
                "+" | "-" => 5,
                "*" | "/" | "%" => 6,
                _ => 0,
            };
            if precedence == 0 || precedence < lowest {
                break;
            }
            let operator = self.position;
            self.position += 1;
            let right = self.binary(precedence + 1)?;
            left = left.combine(self.unit.text(operator), right)?;
        }
        self.depth -= 1;
        Some(left)
    }

    fn unary(&mut self) -> Option<Constant> {
        let mut negative = false;
        loop {
            if self.eat("-") {
                negative = !negative;
            } else if !self.eat("+") {
                break;
            }
        }
        let mut value = self.operand()?;
        if negative {
            value.values = value.values.map(|value| -value);
        }
        Some(value)
    }

    fn operand(&mut self) -> Option<Constant> {
        *self.budget = self.budget.checked_sub(1)?;
        if self.eat("(") {
            let value = self.binary(0)?;
            return self.eat(")").then_some(value);
        }
        if self.position >= self.end {
            return None;
        }
        let unit = self.unit;
        let token = &unit.tokens[self.position];
        self.position += 1;
        match token.kind {
            Kind::Number => literal(&token.text),
            Kind::Name => self.named(&token.text),
            Kind::Symbol => None,
        }
    }

    fn named(&mut self, name: &str) -> Option<Constant> {
        match name {
            "true" => return Some(Constant::new(Scalar::Bool, 1.0)),
            "false" => return Some(Constant::new(Scalar::Bool, 0.0)),
            _ => {}
        }
        if let Some((scalar, width)) = vector_type(name) {
            if !self.eat("(") {
                return None;
            }
            let mut values = [0.0; 4];
            let mut count = 0;
            let mut arguments = 0;
            loop {
                let argument = self.binary(0)?;
                arguments += 1;
                for &value in &argument.values[..usize::from(argument.width)] {
                    if let Some(slot) = values.get_mut(count) {
                        *slot = value;
                        count += 1;
                    }
                }
                if !self.eat(",") {
                    break;
                }
            }
            if !self.eat(")") {
                return None;
            }
            if arguments == 1 && count == 1 {
                values = [values[0]; 4];
            } else if count < usize::from(width) {
                return None;
            }
            return Constant {
                scalar: Scalar::Float,
                width: 4,
                values,
            }
            .convert(scalar, width);
        }
        let unit = self.unit;
        let variable = unit.items.iter().find_map(|item| match item {
            Item::Variable(variable) if variable.name == name => Some(variable),
            _ => None,
        })?;
        if variable.qualifiers.storage != Storage::Const || !variable.dims.is_empty() {
            return None;
        }
        let (scalar, width) = vector_type(&variable.ty)?;
        unit.evaluate(variable.init.clone()?, self.depth, self.budget)?
            .convert(scalar, width)
    }
}

fn literal(text: &str) -> Option<Constant> {
    let digits = text.trim_end_matches(['u', 'U', 'l', 'L']);
    let integer = if text.ends_with(['u', 'U']) {
        Scalar::Uint
    } else {
        Scalar::Int
    };
    if let Some(digits) = digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        let value = u32::from_str_radix(digits, 16).ok()?;
        return Some(Constant::new(integer, f64::from(value)));
    }
    if text.contains(['.', 'e', 'E', 'f', 'F']) {
        let value = digits.trim_end_matches(['f', 'F']).parse().ok()?;
        return Some(Constant::new(Scalar::Float, value));
    }
    let radix = if digits.len() > 1 && digits.starts_with('0') {
        8
    } else {
        10
    };
    let value = u32::from_str_radix(digits, radix).ok()?;
    Some(Constant::new(integer, f64::from(value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(source: &str) -> Result<String, String> {
        let macros = BTreeMap::new();
        let tokens = preprocess(source, &macros)?;
        let words: Vec<&str> = tokens.iter().map(|token| token.text.as_ref()).collect();
        Ok(words.join(" "))
    }

    #[test]
    fn function_macros_expand_nested_calls_and_leave_bare_names() {
        let source = "#define twice(x) (x + x)\n#define id(x) x\ntwice(id(a, )";
        assert!(expand(source).is_err());
        let source = "#define twice(x) (x + x)\n#define id(x) x\ntwice(id((a, b))) twice";
        assert_eq!(expand(source).unwrap(), "( ( a , b ) + ( a , b ) ) twice");
    }

    #[test]
    fn a_macro_never_expands_inside_itself() {
        let source = "#define texture2D(a, b) texture2D(a, b * scale)\n#define scale scale.x\ntexture2D(t, uv)";
        assert_eq!(expand(source).unwrap(), "texture2D ( t , uv * scale . x )");
    }

    #[test]
    fn pasting_joins_raw_arguments() {
        let source = "#define n 4\n#define buffer(i) colortex##i\nbuffer(n) buffer(7)";
        assert_eq!(expand(source).unwrap(), "colortexn colortex7");
    }

    #[test]
    fn exponential_macros_are_an_error() {
        let mut source = String::from("#define m0 x x x x x x x x\n");
        for level in 1..12 {
            let previous = format!("m{} ", level - 1).repeat(8);
            source.push_str(&format!("#define m{level} {previous}\n"));
        }
        source.push_str("m11");
        assert!(expand(&source).is_err());
    }

    fn unit(source: &str) -> Unit<'_> {
        static NONE: BTreeMap<String, String> = BTreeMap::new();
        Unit::parse(preprocess(source, &NONE).unwrap()).unwrap()
    }

    #[test]
    fn declarators_share_qualifiers_and_keep_their_own_dimensions() {
        let unit = unit("flat in vec3[2] a, b[4]; float f(vec2 v[2]) { return v[0].x; }");
        let shapes: Vec<(String, usize)> = unit
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Variable(variable) => {
                    assert_eq!(variable.qualifiers.storage, Storage::Input);
                    assert_eq!(variable.qualifiers.interpolation, Some(Interpolation::Flat));
                    Some((variable.name.to_string(), variable.dims.len()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(shapes, [("a".to_owned(), 1), ("b".to_owned(), 2)]);
        assert!(matches!(&unit.items[2], Item::Function { name, .. } if name == "f"));
    }

    #[test]
    fn unused_functions_are_unreachable_even_when_a_member_shares_their_name() {
        let unit = unit(
            "float broken() { return nothing; } float used() { return 1.0; }
            void main() { vec4 color; color.broken = used(); }",
        );
        assert_eq!(unit.reachable().unwrap(), [false, true, true]);
    }

    #[test]
    fn constants_fold_through_other_constants() {
        let unit = unit(
            "const int size = 1 << 3; const vec2 half_size = vec2(size) * 0.5;
            const float cycle = cycle;",
        );
        let fold = |index: usize| match &unit.items[index] {
            Item::Variable(variable) => unit.constant(variable.init.clone().unwrap()),
            _ => None,
        };
        assert_eq!(fold(1).unwrap().values[..2], [4.0, 4.0]);
        assert_eq!(fold(2), None);
    }
}
