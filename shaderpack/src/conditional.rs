//! The C preprocessor conditionals packs use in GLSL and `.properties` files.

use std::collections::BTreeMap;
use std::ops::Bound;

use crate::types::PackError;

/// Defined macros and their replacement text. An object-like macro is keyed by
/// its name, a function-like one by its name and parameters: `mix3(a,b,c)`.
pub type Macros = BTreeMap<String, String>;

/// Bounds nested macros, macro arguments and parentheses.
const MAX_DEPTH: usize = 64;
/// Bounds the tokens one expression may expand to.
const MAX_TOKENS: usize = 1 << 16;

/// Blanks inactive lines and the conditional directives themselves. Every other
/// line, comments included, stays on its line number.
///
/// - `macros` is the state before the first line; active `#define` and `#undef`
///   lines update it and are kept.
/// - Only directives continue over `\`. A directive below any other continued
///   line still counts, because packs end `.properties` values that way.
/// - When `origin` ends in `.properties`, `# if` with a space is prose.
pub fn filter(origin: &str, source: &str, macros: &Macros) -> Result<String, PackError> {
    let spaced = !origin.ends_with(".properties");
    let mut macros = macros.clone();
    let mut output = String::with_capacity(source.len());
    let mut branches: Vec<Branch> = Vec::new();
    let mut in_comment = false;
    let mut joined = String::new();
    let mut code = String::new();

    let mut lines = source.split('\n').enumerate();
    while let Some((index, line)) = lines.next() {
        if index > 0 {
            output.push('\n');
        }
        let active = branches.last().is_none_or(|branch| branch.active);
        let directive = if in_comment {
            None
        } else {
            Directive::parse(line, spaced)
        };
        let Some((directive, mut rest)) = directive else {
            split_comments(line, &mut in_comment, |_| {});
            if active {
                output.push_str(line);
            }
            continue;
        };

        let keep = active && matches!(directive, Directive::Define | Directive::Undef);
        if keep {
            output.push_str(line);
        }
        let mut next_line = || {
            let (_, next) = lines.next()?;
            output.push('\n');
            if keep {
                output.push_str(next);
            }
            Some(next)
        };
        code.clear();
        loop {
            joined.clear();
            joined.push_str(rest);
            while joined.ends_with('\\') {
                joined.pop();
                let Some(next) = next_line() else { break };
                joined.push_str(next);
            }
            split_comments(&joined, &mut in_comment, |part| {
                code.push_str(part);
                code.push(' ');
            });
            if !in_comment {
                break;
            }
            let Some(next) = next_line() else { break };
            rest = next;
        }

        let number = index + 1;
        let error = |message: &str| PackError::new(origin, format!("line {number}: {message}"));
        let operand = code.trim();
        match directive {
            Directive::If | Directive::Ifdef | Directive::Ifndef => {
                let holds = active
                    && match directive {
                        Directive::If => {
                            value(operand, &macros).map_err(|message| error(&message))? != 0
                        }
                        _ => {
                            let name = identifier(operand)
                                .ok_or_else(|| error("the condition needs a macro name"))?;
                            lookup(&macros, name).is_some() == (directive == Directive::Ifdef)
                        }
                    };
                branches.push(Branch {
                    line: number,
                    active: holds,
                    pending: active && !holds,
                    closing: false,
                });
            }
            Directive::Elif => {
                let branch = branches
                    .last_mut()
                    .ok_or_else(|| error("#elif without #if"))?;
                if branch.closing {
                    return Err(error("#elif after #else"));
                }
                branch.active = branch.pending
                    && value(operand, &macros).map_err(|message| error(&message))? != 0;
                branch.pending &= !branch.active;
            }
            Directive::Else => {
                let branch = branches
                    .last_mut()
                    .ok_or_else(|| error("#else without #if"))?;
                if branch.closing {
                    return Err(error("#else after #else"));
                }
                branch.active = branch.pending;
                branch.pending = false;
                branch.closing = true;
            }
            // OpenGL drivers accept a surplus #endif, and released packs contain them.
            Directive::Endif => {
                branches.pop();
            }
            Directive::Define if active => define(&mut macros, operand).map_err(error)?,
            Directive::Undef if active => {
                let name = identifier(operand).ok_or_else(|| error("#undef needs a macro name"))?;
                undefine(&mut macros, name);
            }
            Directive::Define | Directive::Undef => {}
        }
    }

    match branches.last() {
        Some(branch) => Err(PackError::new(
            origin,
            format!("line {}: #if without #endif", branch.line),
        )),
        None => Ok(output),
    }
}

/// Evaluates a C integer constant expression after macro expansion.
///
/// Undefined names are 0. An operation with a decimal operand is done in `f64`,
/// and a decimal result is returned as 1 unless it is zero.
pub fn evaluate(origin: &str, expression: &str, macros: &Macros) -> Result<i64, PackError> {
    value(expression, macros).map_err(|message| PackError::new(origin, message))
}

/// Hands every stretch of `line` outside comments to `code`. `in_block` says
/// whether a block comment is open, before and after the line.
pub(crate) fn split_comments(mut line: &str, in_block: &mut bool, mut code: impl FnMut(&str)) {
    loop {
        if *in_block {
            let Some(end) = line.find("*/") else { return };
            *in_block = false;
            line = &line[end + 2..];
        }
        let opening = line
            .match_indices('/')
            .map(|(at, _)| at)
            .find(|at| matches!(line.as_bytes().get(at + 1), Some(b'/' | b'*')));
        let Some(at) = opening else {
            code(line);
            return;
        };
        code(&line[..at]);
        if line.as_bytes()[at + 1] == b'/' {
            return;
        }
        *in_block = true;
        line = &line[at + 2..];
    }
}

/// An open `#if`.
struct Branch {
    line: usize,
    active: bool,
    /// A later branch may still become active.
    pending: bool,
    /// `#else` was seen.
    closing: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Directive {
    If,
    Ifdef,
    Ifndef,
    Elif,
    Else,
    Endif,
    Define,
    Undef,
}

impl Directive {
    /// The directive and the text after its name. `None` for lines this module
    /// passes through, such as `#version`.
    fn parse(line: &str, spaced: bool) -> Option<(Self, &str)> {
        let rest = line.trim_start().strip_prefix('#')?;
        let rest = if spaced { rest.trim_start() } else { rest };
        let name = identifier(rest)?;
        let directive = match name {
            "if" => Self::If,
            "ifdef" => Self::Ifdef,
            "ifndef" => Self::Ifndef,
            "elif" => Self::Elif,
            "else" => Self::Else,
            "endif" => Self::Endif,
            "define" => Self::Define,
            "undef" => Self::Undef,
            _ => return None,
        };
        Some((directive, &rest[name.len()..]))
    }
}

/// The identifier `text` starts with.
fn identifier(text: &str) -> Option<&str> {
    if text.starts_with(|first: char| first.is_ascii_digit()) {
        return None;
    }
    let end = text
        .find(|next: char| !next.is_ascii_alphanumeric() && next != '_')
        .unwrap_or(text.len());
    (end > 0).then(|| &text[..end])
}

/// The parameter list, empty for an object-like macro, and the replacement text.
fn lookup<'a>(macros: &'a Macros, name: &str) -> Option<(&'a str, &'a str)> {
    // `(` sorts before every identifier character, so `name(` directly follows `name`.
    let (key, body) = macros
        .range::<str, _>((Bound::Included(name), Bound::Unbounded))
        .next()?;
    let parameters = key.strip_prefix(name)?;
    (parameters.is_empty() || parameters.starts_with('(')).then_some((parameters, body.as_str()))
}

fn define(macros: &mut Macros, definition: &str) -> Result<(), &'static str> {
    let name = identifier(definition).ok_or("#define needs a macro name")?;
    let rest = &definition[name.len()..];
    let (key, body) = match rest.strip_prefix('(') {
        Some(rest) => {
            let (parameters, body) = rest
                .split_once(')')
                .ok_or("#define has an unclosed parameter list")?;
            let parameters: Vec<&str> = parameters.split(',').map(str::trim).collect();
            (format!("{name}({})", parameters.join(",")), body)
        }
        None => (name.to_owned(), rest),
    };
    undefine(macros, name);
    macros.insert(key, body.trim().to_owned());
    Ok(())
}

fn undefine(macros: &mut Macros, name: &str) {
    if let Some((parameters, _)) = lookup(macros, name) {
        let key = format!("{name}{parameters}");
        macros.remove(&key);
    }
}

fn value(expression: &str, macros: &Macros) -> Result<i64, String> {
    let parse = || -> Result<i64, String> {
        let tokens = tokenize(expression)?;
        let mut expander = Expander {
            macros,
            open: Vec::new(),
            budget: MAX_TOKENS,
        };
        let tokens = expander.expand(tokens, 0)?;
        let mut parser = Parser {
            tokens: &tokens,
            position: 0,
        };
        let value = parser.ternary(true, 0)?;
        if parser.position < tokens.len() {
            return Err(parser.unexpected());
        }
        Ok(match value {
            Value::Int(value) => value,
            Value::Float(_) => i64::from(value.truth()),
        })
    };
    parse().map_err(|message| format!("`{}`: {message}", expression.trim()))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Value {
    Int(i64),
    Float(f64),
}

impl Value {
    fn truth(self) -> bool {
        match self {
            Self::Int(value) => value != 0,
            Self::Float(value) => value != 0.0,
        }
    }

    fn float(self) -> f64 {
        match self {
            Self::Int(value) => value as f64,
            Self::Float(value) => value,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Token<'a> {
    text: &'a str,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Number(Value),
    Name,
    Symbol(Symbol),
    /// Valid in a macro body, never in an expression.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Symbol {
    Open,
    Close,
    Comma,
    Question,
    Colon,
    Not,
    Complement,
    Binary(Binary),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Binary {
    Or,
    And,
    BitOr,
    BitXor,
    BitAnd,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    ShiftLeft,
    ShiftRight,
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
}

/// Longer symbols precede their prefixes.
const SYMBOLS: [(&str, Symbol); 25] = [
    ("||", Symbol::Binary(Binary::Or)),
    ("&&", Symbol::Binary(Binary::And)),
    ("==", Symbol::Binary(Binary::Equal)),
    ("!=", Symbol::Binary(Binary::NotEqual)),
    ("<<", Symbol::Binary(Binary::ShiftLeft)),
    (">>", Symbol::Binary(Binary::ShiftRight)),
    ("<=", Symbol::Binary(Binary::LessEqual)),
    (">=", Symbol::Binary(Binary::GreaterEqual)),
    ("<", Symbol::Binary(Binary::Less)),
    (">", Symbol::Binary(Binary::Greater)),
    ("|", Symbol::Binary(Binary::BitOr)),
    ("^", Symbol::Binary(Binary::BitXor)),
    ("&", Symbol::Binary(Binary::BitAnd)),
    ("+", Symbol::Binary(Binary::Add)),
    ("-", Symbol::Binary(Binary::Subtract)),
    ("*", Symbol::Binary(Binary::Multiply)),
    ("/", Symbol::Binary(Binary::Divide)),
    ("%", Symbol::Binary(Binary::Remainder)),
    ("(", Symbol::Open),
    (")", Symbol::Close),
    (",", Symbol::Comma),
    ("?", Symbol::Question),
    (":", Symbol::Colon),
    ("!", Symbol::Not),
    ("~", Symbol::Complement),
];

impl Binary {
    /// Higher binds tighter; the lowest is 1.
    fn precedence(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            Self::BitOr => 3,
            Self::BitXor => 4,
            Self::BitAnd => 5,
            Self::Equal | Self::NotEqual => 6,
            Self::Less | Self::LessEqual | Self::Greater | Self::GreaterEqual => 7,
            Self::ShiftLeft | Self::ShiftRight => 8,
            Self::Add | Self::Subtract => 9,
            Self::Multiply | Self::Divide | Self::Remainder => 10,
        }
    }

    /// `live` is false for an operand that C would not evaluate, where dividing
    /// by zero is allowed.
    fn apply(self, left: Value, right: Value, live: bool) -> Result<Value, String> {
        match (left, right) {
            (Value::Int(left), Value::Int(right)) => self.integers(left, right, live),
            _ => self.floats(left.float(), right.float()),
        }
    }

    fn integers(self, a: i64, b: i64, live: bool) -> Result<Value, String> {
        Ok(Value::Int(match self {
            Self::Or => i64::from(a != 0 || b != 0),
            Self::And => i64::from(a != 0 && b != 0),
            Self::BitOr => a | b,
            Self::BitXor => a ^ b,
            Self::BitAnd => a & b,
            Self::Equal => i64::from(a == b),
            Self::NotEqual => i64::from(a != b),
            Self::Less => i64::from(a < b),
            Self::LessEqual => i64::from(a <= b),
            Self::Greater => i64::from(a > b),
            Self::GreaterEqual => i64::from(a >= b),
            Self::ShiftLeft => a.wrapping_shl(b as u32),
            Self::ShiftRight => a.wrapping_shr(b as u32),
            Self::Add => a.wrapping_add(b),
            Self::Subtract => a.wrapping_sub(b),
            Self::Multiply => a.wrapping_mul(b),
            Self::Divide | Self::Remainder if b == 0 => {
                if live {
                    return Err("division by zero".to_owned());
                }
                0
            }
            Self::Divide => a.wrapping_div(b),
            Self::Remainder => a.wrapping_rem(b),
        }))
    }

    fn floats(self, a: f64, b: f64) -> Result<Value, String> {
        let truth = |holds: bool| Value::Int(i64::from(holds));
        Ok(match self {
            Self::Or => truth(a != 0.0 || b != 0.0),
            Self::And => truth(a != 0.0 && b != 0.0),
            Self::Equal => truth(a == b),
            Self::NotEqual => truth(a != b),
            Self::Less => truth(a < b),
            Self::LessEqual => truth(a <= b),
            Self::Greater => truth(a > b),
            Self::GreaterEqual => truth(a >= b),
            Self::Add => Value::Float(a + b),
            Self::Subtract => Value::Float(a - b),
            Self::Multiply => Value::Float(a * b),
            Self::Divide => Value::Float(a / b),
            Self::Remainder => Value::Float(a % b),
            Self::BitOr | Self::BitXor | Self::BitAnd | Self::ShiftLeft | Self::ShiftRight => {
                return Err("bitwise operators need integers".to_owned());
            }
        })
    }
}

fn tokenize(text: &str) -> Result<Vec<Token<'_>>, String> {
    let mut tokens = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if let Some(continued) = rest.strip_prefix("\\\n") {
            rest = continued;
            continue;
        }
        let Some(first) = rest.chars().next() else {
            return Ok(tokens);
        };
        let (kind, length) = if let Some(length) = number_length(rest) {
            let number = number(&rest[..length])
                .ok_or_else(|| format!("`{}` is not a number", &rest[..length]))?;
            (Kind::Number(number), length)
        } else if let Some(name) = identifier(rest) {
            (Kind::Name, name.len())
        } else if let Some((symbol, kind)) =
            SYMBOLS.iter().find(|(symbol, _)| rest.starts_with(symbol))
        {
            (Kind::Symbol(*kind), symbol.len())
        } else {
            (Kind::Other, first.len_utf8())
        };
        let (text, remaining) = rest.split_at(length);
        tokens.push(Token { text, kind });
        rest = remaining;
    }
}

/// The length of the number `text` starts with, suffix included.
fn number_length(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    if !digit(0) && !(bytes.first() == Some(&b'.') && digit(1)) {
        return None;
    }
    let hexadecimal = matches!(bytes, [b'0', b'x' | b'X', ..]);
    let mut length = 1;
    while let Some(&next) = bytes.get(length) {
        let exponent_sign =
            matches!(next, b'+' | b'-') && !hexadecimal && matches!(bytes[length - 1], b'e' | b'E');
        if !next.is_ascii_alphanumeric() && next != b'.' && !exponent_sign {
            break;
        }
        length += 1;
    }
    Some(length)
}

fn number(text: &str) -> Option<Value> {
    let integer = |digits: &str, radix: u32| {
        let digits = digits.trim_end_matches(['u', 'U', 'l', 'L']);
        let value = u64::from_str_radix(digits, radix).ok()?;
        Some(Value::Int(value as i64))
    };
    if let Some(digits) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return integer(digits, 16);
    }
    if text.contains(['.', 'e', 'E', 'f', 'F']) {
        let digits = text.trim_end_matches(['f', 'F', 'l', 'L']);
        return digits.parse().ok().map(Value::Float);
    }
    match text.strip_prefix('0') {
        Some(digits) if digits.starts_with(|next: char| next.is_ascii_digit()) => {
            integer(digits, 8)
        }
        _ => integer(text, 10),
    }
}

/// Tokens still to be expanded, last first.
enum Pending<'a> {
    Token(Token<'a>),
    /// The innermost open macro's replacement ends here.
    End,
}

struct Expander<'a> {
    macros: &'a Macros,
    /// Macros being replaced. Their names are not expanded again.
    open: Vec<&'a str>,
    budget: usize,
}

impl<'a> Expander<'a> {
    /// Resolves `defined` and replaces macros. Names left over are undefined.
    fn expand(&mut self, tokens: Vec<Token<'a>>, depth: usize) -> Result<Vec<Token<'a>>, String> {
        if depth > MAX_DEPTH {
            return Err(format!(
                "macro arguments nest deeper than {MAX_DEPTH} levels"
            ));
        }
        self.charge(tokens.len())?;
        let mut expanded = Vec::with_capacity(tokens.len());
        let mut pending: Vec<Pending<'a>> = Vec::with_capacity(tokens.len());
        pending.extend(tokens.into_iter().rev().map(Pending::Token));
        while let Some(token) = self.next(&mut pending) {
            if token.kind != Kind::Name {
                expanded.push(token);
                continue;
            }
            if token.text == "defined" {
                let defined = self.defined(&mut pending)?;
                expanded.push(Token {
                    kind: Kind::Number(Value::Int(i64::from(defined))),
                    ..token
                });
                continue;
            }
            let found = if self.open.contains(&token.text) {
                None
            } else {
                lookup(self.macros, token.text)
            };
            let Some((parameters, body)) = found else {
                expanded.push(token);
                continue;
            };
            let replacement = if parameters.is_empty() {
                let body = tokenize(body)?;
                self.charge(body.len())?;
                body
            } else {
                let called = self
                    .peek(&mut pending)
                    .is_some_and(|next| next.kind == Kind::Symbol(Symbol::Open));
                if !called {
                    expanded.push(token);
                    continue;
                }
                let arguments = self.arguments(&mut pending, token.text)?;
                self.substitute(token.text, parameters, body, arguments, depth)?
            };
            if self.open.len() >= MAX_DEPTH {
                return Err(format!("macros nest deeper than {MAX_DEPTH} levels"));
            }
            self.open.push(token.text);
            pending.push(Pending::End);
            pending.extend(replacement.into_iter().rev().map(Pending::Token));
        }
        Ok(expanded)
    }

    fn charge(&mut self, tokens: usize) -> Result<(), String> {
        self.budget = self
            .budget
            .checked_sub(tokens)
            .ok_or_else(|| format!("expands to more than {MAX_TOKENS} tokens"))?;
        Ok(())
    }

    fn peek(&mut self, pending: &mut Vec<Pending<'a>>) -> Option<Token<'a>> {
        loop {
            match pending.last()? {
                Pending::Token(token) => return Some(*token),
                Pending::End => {
                    pending.pop();
                    self.open.pop();
                }
            }
        }
    }

    fn next(&mut self, pending: &mut Vec<Pending<'a>>) -> Option<Token<'a>> {
        let token = self.peek(pending);
        pending.pop();
        token
    }

    /// Reads the operand of `defined`, with or without parentheses.
    fn defined(&mut self, pending: &mut Vec<Pending<'a>>) -> Result<bool, String> {
        let mut operand = self.next(pending);
        let enclosed = operand.is_some_and(|token| token.kind == Kind::Symbol(Symbol::Open));
        if enclosed {
            operand = self.next(pending);
        }
        let name = operand
            .filter(|token| token.kind == Kind::Name)
            .ok_or("`defined` needs a macro name")?;
        if enclosed {
            self.next(pending)
                .filter(|token| token.kind == Kind::Symbol(Symbol::Close))
                .ok_or("`defined(` is not closed")?;
        }
        Ok(lookup(self.macros, name.text).is_some())
    }

    /// Reads a parenthesised argument list.
    fn arguments(
        &mut self,
        pending: &mut Vec<Pending<'a>>,
        name: &str,
    ) -> Result<Vec<Vec<Token<'a>>>, String> {
        self.next(pending);
        let mut arguments = Vec::new();
        let mut argument = Vec::new();
        let mut nesting = 0_usize;
        loop {
            let token = self
                .next(pending)
                .ok_or_else(|| format!("the arguments of `{name}` are not closed"))?;
            match token.kind {
                Kind::Symbol(Symbol::Close) if nesting == 0 => {
                    arguments.push(argument);
                    return Ok(arguments);
                }
                Kind::Symbol(Symbol::Comma) if nesting == 0 => {
                    arguments.push(std::mem::take(&mut argument));
                    continue;
                }
                Kind::Symbol(Symbol::Open) => nesting += 1,
                Kind::Symbol(Symbol::Close) => nesting -= 1,
                _ => {}
            }
            argument.push(token);
        }
    }

    fn substitute(
        &mut self,
        name: &str,
        parameters: &str,
        body: &'a str,
        mut arguments: Vec<Vec<Token<'a>>>,
        depth: usize,
    ) -> Result<Vec<Token<'a>>, String> {
        let parameters: Vec<&str> = parameters
            .trim_matches(['(', ')'])
            .split(',')
            .filter(|parameter| !parameter.is_empty())
            .collect();
        if parameters.is_empty() && matches!(arguments.as_slice(), [only] if only.is_empty()) {
            arguments.clear();
        }
        if arguments.len() != parameters.len() {
            return Err(format!(
                "`{name}` takes {} arguments, not {}",
                parameters.len(),
                arguments.len()
            ));
        }
        let arguments = arguments
            .into_iter()
            .map(|argument| self.expand(argument, depth + 1))
            .collect::<Result<Vec<_>, _>>()?;

        let mut replacement = Vec::new();
        for token in tokenize(body)? {
            let argument = parameters
                .iter()
                .position(|parameter| *parameter == token.text);
            match argument {
                Some(index) => {
                    self.charge(arguments[index].len())?;
                    replacement.extend_from_slice(&arguments[index]);
                }
                None => {
                    self.charge(1)?;
                    replacement.push(token);
                }
            }
        }
        Ok(replacement)
    }
}

/// `live` has the meaning given at [`Binary::apply`].
struct Parser<'t> {
    tokens: &'t [Token<'t>],
    position: usize,
}

impl Parser<'_> {
    fn ternary(&mut self, live: bool, depth: usize) -> Result<Value, String> {
        let condition = self.binary(1, live, depth)?;
        if !self.accept(Symbol::Question) {
            return Ok(condition);
        }
        let holds = condition.truth();
        let accepted = self.ternary(live && holds, depth + 1)?;
        self.expect(Symbol::Colon)?;
        let rejected = self.ternary(live && !holds, depth + 1)?;
        Ok(if holds { accepted } else { rejected })
    }

    /// Parses operators of at least `minimum` precedence.
    fn binary(&mut self, minimum: u8, live: bool, depth: usize) -> Result<Value, String> {
        let mut left = self.unary(live, depth)?;
        while let Some(Kind::Symbol(Symbol::Binary(operator))) = self.kind()
            && operator.precedence() >= minimum
        {
            self.position += 1;
            let evaluated = match operator {
                Binary::And => left.truth(),
                Binary::Or => !left.truth(),
                _ => true,
            };
            let right = self.binary(operator.precedence() + 1, live && evaluated, depth)?;
            left = operator.apply(left, right, live)?;
        }
        Ok(left)
    }

    fn unary(&mut self, live: bool, depth: usize) -> Result<Value, String> {
        if depth > MAX_DEPTH {
            return Err(format!("nests deeper than {MAX_DEPTH} levels"));
        }
        let kind = self.kind().ok_or_else(|| self.unexpected())?;
        match kind {
            Kind::Number(value) => {
                self.position += 1;
                Ok(value)
            }
            Kind::Name => {
                self.position += 1;
                Ok(Value::Int(0))
            }
            Kind::Symbol(Symbol::Open) => {
                self.position += 1;
                let value = self.ternary(live, depth + 1)?;
                self.expect(Symbol::Close)?;
                Ok(value)
            }
            Kind::Symbol(Symbol::Not) => {
                self.position += 1;
                let value = self.unary(live, depth + 1)?;
                Ok(Value::Int(i64::from(!value.truth())))
            }
            Kind::Symbol(Symbol::Complement) => {
                self.position += 1;
                match self.unary(live, depth + 1)? {
                    Value::Int(value) => Ok(Value::Int(!value)),
                    Value::Float(_) => Err("bitwise operators need integers".to_owned()),
                }
            }
            Kind::Symbol(Symbol::Binary(Binary::Add)) => {
                self.position += 1;
                self.unary(live, depth + 1)
            }
            Kind::Symbol(Symbol::Binary(Binary::Subtract)) => {
                self.position += 1;
                Ok(match self.unary(live, depth + 1)? {
                    Value::Int(value) => Value::Int(value.wrapping_neg()),
                    Value::Float(value) => Value::Float(-value),
                })
            }
            Kind::Symbol(_) | Kind::Other => Err(self.unexpected()),
        }
    }

    fn kind(&self) -> Option<Kind> {
        self.tokens.get(self.position).map(|token| token.kind)
    }

    fn accept(&mut self, symbol: Symbol) -> bool {
        let found = self.kind() == Some(Kind::Symbol(symbol));
        self.position += usize::from(found);
        found
    }

    fn expect(&mut self, symbol: Symbol) -> Result<(), String> {
        if self.accept(symbol) {
            Ok(())
        } else {
            Err(self.unexpected())
        }
    }

    fn unexpected(&self) -> String {
        match self.tokens.get(self.position) {
            Some(token) => format!("unexpected `{}`", token.text),
            None => "the expression is incomplete".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn macros(entries: &[(&str, &str)]) -> Macros {
        entries
            .iter()
            .map(|(name, body)| ((*name).to_owned(), (*body).to_owned()))
            .collect()
    }

    fn eval(expression: &str, entries: &[(&str, &str)]) -> i64 {
        evaluate("test", expression, &macros(entries)).unwrap()
    }

    /// The lines `filter` keeps, each after its number.
    fn kept(origin: &str, source: &str, entries: &[(&str, &str)]) -> Vec<String> {
        let filtered = filter(origin, source, &macros(entries)).unwrap();
        assert_eq!(filtered.split('\n').count(), source.split('\n').count());
        filtered
            .split('\n')
            .enumerate()
            .filter(|(_, line)| !line.is_empty())
            .map(|(index, line)| format!("{} {line}", index + 1))
            .collect()
    }

    #[test]
    fn filter_tracks_macros_of_active_branches_only() {
        let source = "\
#version 330
#ifdef OUTER
#define A 2
#if A == 1
#define B
one
#elif A == 2 // chosen
two
#else
three
#endif
#else
#define C
#endif
#ifdef B
b
#endif
#ifndef C
/* RENDERTARGETS: 0,3 */
#endif
#undef A
#ifdef A
a
#endif
";
        assert_eq!(
            kept("test", source, &[("OUTER", "")]),
            [
                "1 #version 330",
                "3 #define A 2",
                "8 two",
                "19 /* RENDERTARGETS: 0,3 */",
                "21 #undef A",
            ]
        );
    }

    #[test]
    fn filter_never_evaluates_skipped_conditions() {
        let source = "#if 1\na\n#elif 1 / 0\nb\n#endif\n#if 0\n#if )\nc\n#elif (\n#endif\n#endif";
        assert_eq!(kept("test", source, &[]), ["2 a"]);
    }

    #[test]
    fn directives_span_continuations_and_comments() {
        let source = "\
#if defined A \\
    && B == 2 /* spans
    lines */
yes
#endif
/*
#if 0
*/
#define SUM 1 \\
    + 1
#if SUM == 2
sum
#endif";
        assert_eq!(
            kept("test", source, &[("A", ""), ("B", "2")]),
            [
                "4 yes",
                "6 /*",
                "7 #if 0",
                "8 */",
                "9 #define SUM 1 \\",
                "10     + 1",
                "12 sum",
            ]
        );
    }

    #[test]
    fn properties_keep_prose_and_end_continued_values_at_directives() {
        let source = "# if you change this\n#ifdef A\nx = 1 \\\n#else\nx = 2\n#endif";
        assert_eq!(
            kept("shaders.properties", source, &[("A", "")]),
            ["1 # if you change this", "3 x = 1 \\"]
        );
    }

    #[test]
    fn unbalanced_conditionals_report_their_line() {
        let message = |source: &str| {
            let error = filter("final", source, &Macros::new()).unwrap_err();
            assert_eq!(error.origin, "final");
            error.message
        };
        assert!(filter("final", "a\n#endif\nb", &Macros::new()).is_ok());
        assert!(message("a\n#else").starts_with("line 2: #else"));
        assert!(message("\n#if 1\n#if 1\n#endif\n").starts_with("line 2: #if"));
        assert!(message("#if 0\n#else\n#elif 1\n#endif").starts_with("line 3: #elif"));
        assert!(message("\n\n#if 1 +\n#endif").starts_with("line 3: "));
    }

    #[test]
    fn evaluate_follows_c_precedence() {
        for (expression, expected) in [
            ("1 + 2 * 3", 7),
            ("(1 + 2) * 3", 9),
            ("10 - 4 - 3", 3),
            ("1 | 2 ^ 3 & 2", 1),
            ("1 << 2 + 1", 8),
            ("4 & 4 == 4", 0),
            ("1 || 0 && 0", 1),
            ("-1 < 0 == 1", 1),
            ("!0 + ~0", 0),
            ("- -3 % 2", 1),
            ("0 ? 1 : 0 ? 2 : 3", 3),
            ("0x1F + 010 + 2u", 41),
            ("1 + \\\n 1", 2),
        ] {
            assert_eq!(eval(expression, &[]), expected, "{expression}");
        }
    }

    #[test]
    fn evaluate_handles_defined_and_undefined_names() {
        let entries = [("A", ""), ("F(x)", "x")];
        assert_eq!(eval("defined A && defined(F) && !defined B", &entries), 1);
        assert_eq!(eval("MISSING == 0", &[]), 1);
        assert_eq!(eval("defined B && 1 / B", &[]), 0);
        assert!(evaluate("test", "1 / B", &Macros::new()).is_err());
        assert!(evaluate("test", "A == 1", &macros(&entries)).is_err());
    }

    #[test]
    fn evaluate_compares_decimals_as_floats() {
        let entries = [("SCALE", "1.5"), ("HALF", ".5f")];
        assert_eq!(eval("SCALE > 1", &entries), 1);
        assert_eq!(eval("SCALE - 1 == HALF", &entries), 1);
        assert_eq!(eval("HALF", &entries), 1);
        assert_eq!(eval("1.0 == 1", &[]), 1);
        assert_eq!(eval("0.0", &[]), 0);
        assert_eq!(eval("1e-1 < 0.2", &[]), 1);
    }

    #[test]
    fn evaluate_expands_macros() {
        let entries = [("A", "B + 1"), ("B", "2"), ("SELF", "SELF + 1")];
        assert_eq!(eval("A * 2", &entries), 4);
        assert_eq!(eval("SELF", &entries), 1);
    }

    #[test]
    fn evaluate_expands_calls() {
        let entries = [
            ("A", "3"),
            ("MAX(a,b)", "((a) > (b) ? (a) : (b))"),
            ("ALIAS", "MAX"),
        ];
        assert_eq!(eval("MAX(MAX(1, A), 2)", &entries), 3);
        assert_eq!(eval("ALIAS(4, 1)", &entries), 4);
        assert!(evaluate("test", "MAX(1)", &macros(&entries)).is_err());
    }

    #[test]
    fn hostile_expressions_fail() {
        let mut doubling = macros(&[("L0", "1")]);
        for level in 1..40 {
            doubling.insert(format!("L{level}"), format!("L{0} + L{0}", level - 1));
        }
        assert!(evaluate("test", "L39", &doubling).is_err());
        assert!(evaluate("test", &"(".repeat(60_000), &Macros::new()).is_err());
        assert!(evaluate("test", &"!".repeat(60_000), &Macros::new()).is_err());
    }
}
