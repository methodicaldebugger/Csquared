//contents of lexer.rs

/*
Lexer — breaks text into tokens
The lexer, also called a scanner or tokenizer, reads the source code character by character
and groups characters into meaningful units called tokens.

Example:
let x = 10 + 20;
Tokens:
LET       "let"
IDENTIFIER "x"
EQUALS    "="
NUMBER    "10"
PLUS      "+"
NUMBER    "20"
SEMICOLON ";"

The lexer typically doesn't care whether the expression makes sense.
It just identifies the pieces.
*/

use std::collections::VecDeque;

use crate::span::Spanned;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockMode {
    Unknown,
    Indentation,
    Braces,
}

#[derive(Debug, Clone)]
pub struct LexError {
    pub message: String,
    pub position: usize,
    pub line: usize,
    pub column: usize,
}

impl std::fmt::Display for LexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "error: {} at {}:{}",
            self.message, self.line, self.column
        )
    }
}

impl std::error::Error for LexError {}

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Num(i64),
    /// Integer literal that does not fit `i64` (up to `u128::MAX`).
    WideNum(u128),
    Float(f64),
    Boolean(bool),
    String(String),
    Identifier(String),
    FloatType,
    NumType,
    BoolType,
    StringType,
    Main,
    Const,
    Fn,
    Return,
    If,
    Else,
    While,
    For,
    In,
    Defer,
    Break,
    Continue,
    And,
    Or,
    Not,
    Plus,
    Minus,
    Star,
    Slash,
    Equal,
    EqualEqual,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    AndAnd,
    Ampersand,
    OrOr,
    Pipe,
    Bang,
    At,
    /// `?`: error propagation, `value = parse(text)?`.
    Question,
    /// Compound assignment operators: `+=`, `-=`, `*=`, `/=`.
    PlusEqual,
    MinusEqual,
    StarEqual,
    SlashEqual,
    LeftParen,
    RightParen,
    LeftBracket,
    Hash,
    RightBracket,
    Comma,
    Semicolon,
    Colon,
    Dot,
    DotDot,
    DotDotEq,
    Arrow,
    Indent,
    Dedent,
    NewLine,
    Eof,
    FatArrow,
    DoubleColon,
    Struct,
    Trait,
    Impl,
    Match,
    Import,
    Pub,
    From,
    As,
    Try,
    Async,
    Await,
    LeftBrace,
    RightBrace,
    Enum,
}

pub struct Lexer {
    input: Vec<char>,
    position: usize,
    line: usize,
    column: usize,
    line_start: bool,
    indentation_stack: Vec<usize>,
    pending_tokens: VecDeque<Spanned<Token>>,
    block_mode: BlockMode,
    init_error: Option<LexError>,
    brace_depth: usize,
    line_leading_keyword: Option<String>,
    paren_depth: usize,
}

impl Lexer {
    fn is_block_keyword(ident: &str) -> bool {
        matches!(
            ident,
            "main"
                | "fn"
                | "struct"
                | "enum"
                | "trait"
                | "impl"
                | "match"
                | "if"
                | "else"
                | "while"
                | "for"
        )
    }

    /// Determine the file's block syntax from its first block declaration.
    ///
    /// `main` is required only in the executable entry module, not in imported
    /// modules. Therefore it must not be the lexer’s source of truth for block
    /// style. Imported files can establish their style with `fn`, `struct`,
    /// `enum`, etc. Files without any block declarations default to indentation
    /// mode (the choice is immaterial until a block is introduced).
    fn detect_block_mode(source: &str) -> Result<BlockMode, LexError> {
        let lines: Vec<&str> = source.lines().collect();
        let mut index = 0usize;
        while index < lines.len() {
            let trimmed = lines[index].trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
                index += 1;
                continue;
            }

            let declaration = trimmed.strip_prefix("pub ").unwrap_or(trimmed);

            // Foreign declaration groups use braces regardless of the file's
            // ordinary function/block style. Skip the complete group while
            // detecting that style so a `fn` prototype inside `extern "C"`
            // is not mistaken for a Fusion function definition.
            if declaration.starts_with("extern ") {
                let mut depth = 0usize;
                let mut opened = false;
                while index < lines.len() {
                    for ch in lines[index].chars() {
                        match ch {
                            '{' => {
                                depth += 1;
                                opened = true;
                            }
                            '}' if opened => {
                                depth = depth.saturating_sub(1);
                            }
                            _ => {}
                        }
                    }
                    index += 1;
                    if opened && depth == 0 {
                        break;
                    }
                }
                continue;
            }

            let is_block_declaration = declaration.starts_with("main")
                || declaration.starts_with("fn ")
                || declaration.starts_with("async fn ")
                || declaration.starts_with("trait ")
                || declaration.starts_with("impl ");
            if !is_block_declaration {
                index += 1;
                continue;
            }

            // `main:` / `main {` may put the delimiter immediately after the
            // keyword. Do not mistake identifiers such as `mainly` for it.
            let rest = if let Some(rest) = declaration.strip_prefix("main") {
                if rest.is_empty()
                    || rest.starts_with(':')
                    || rest.starts_with('{')
                    || rest
                        .chars()
                        .next()
                        .map(char::is_whitespace)
                        .unwrap_or(false)
                {
                    rest.trim_start()
                } else {
                    index += 1;
                    continue;
                }
            } else {
                declaration
            };

            // Function signatures may span several physical lines. Inspect the
            // complete declaration header until its block delimiter is found;
            // only an indented continuation may belong to this declaration.
            let mut header = rest.trim_end().to_string();
            let mut cursor = index;
            loop {
                let candidate = header.trim_end();
                if candidate.ends_with(':') {
                    return Ok(BlockMode::Indentation);
                }
                if candidate.contains('{') {
                    // Inline trait/impl declarations may put their complete
                    // contract body on the header line (`trait T { fn ... }`).
                    return Ok(BlockMode::Braces);
                }
                cursor += 1;
                if cursor >= lines.len() {
                    break;
                }
                let next = lines[cursor];
                let next_trimmed = next.trim();
                if next_trimmed.is_empty()
                    || next_trimmed.starts_with("//")
                    || next_trimmed.starts_with('#')
                {
                    continue;
                }
                let aligned_continuation = next_trimmed.starts_with(')')
                    || next_trimmed.starts_with("->")
                    || next_trimmed.starts_with("where ")
                    || next_trimmed == ":"
                    || next_trimmed == "{";
                if !next.starts_with(' ') && !next.starts_with('\t') && !aligned_continuation {
                    break;
                }
                header.push(' ');
                header.push_str(next_trimmed);
            }

            return Err(LexError {
                message: "expected ':' or '{' to establish this file's block style".into(),
                position: 0,
                line: index + 1,
                column: 1,
            });
        }
        Ok(BlockMode::Indentation)
    }

    pub fn new(source: &str, block_mode: BlockMode) -> Self {
        let (mode, init_error) = match block_mode {
            BlockMode::Unknown => match Self::detect_block_mode(source) {
                Ok(mode) => (mode, None),
                Err(error) => (BlockMode::Unknown, Some(error)),
            },
            mode => (mode, None),
        };
        Self {
            input: source.chars().collect(),
            position: 0,
            line: 1,
            column: 1,
            line_start: true,
            indentation_stack: vec![0],
            pending_tokens: VecDeque::new(),
            block_mode: mode,
            brace_depth: 0,
            paren_depth: 0,
            init_error,
            line_leading_keyword: None,
        }
    }

    fn peek(&self) -> Option<char> {
        self.input.get(self.position).copied()
    }
    fn peek_next(&self) -> Option<char> {
        self.input.get(self.position + 1).copied()
    }

    /// Whether only whitespace or a comment follows the current character on its line. A colon
    /// that ends its line starts an indentation-style block; a colon followed by more tokens is
    /// a type bound or annotation (`where T: Printable {`, `struct S<T: Printable> {`).
    fn rest_of_line_is_blank_or_comment(&self) -> bool {
        let mut index = self.position + 1;
        while let Some(&ch) = self.input.get(index) {
            match ch {
                ' ' | '\t' | '\r' => index += 1,
                '\n' | '#' => return true,
                '/' => return self.input.get(index + 1) == Some(&'/'),
                _ => return false,
            }
        }
        true
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.position += 1;
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn error<T>(&self, message: impl Into<String>) -> Result<T, LexError> {
        Err(LexError {
            message: message.into(),
            position: self.position,
            line: self.line,
            column: self.column,
        })
    }

    fn read_identifier(&mut self) -> String {
        let mut value = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_alphanumeric() || ch == '_' {
                value.push(ch);
                self.advance();
            } else {
                break;
            }
        }
        value
    }

    fn read_string(&mut self) -> Result<String, LexError> {
        self.advance();
        let mut value = String::new();
        while let Some(ch) = self.peek() {
            match ch {
                '"' => {
                    self.advance();
                    return Ok(value);
                }
                '\n' => return self.error("unterminated string literal"),
                '\\' => {
                    self.advance();
                    let escaped = match self.peek() {
                        Some('n') => '\n',
                        Some('r') => '\r',
                        Some('t') => '\t',
                        Some('"') => '"',
                        Some('\\') => '\\',
                        Some(other) => {
                            return self.error(format!("unknown escape sequence \\{}", other));
                        }
                        None => return self.error("unterminated string literal"),
                    };
                    self.advance();
                    value.push(escaped);
                }
                _ => {
                    value.push(ch);
                    self.advance();
                }
            }
        }
        self.error("unterminated string literal")
    }

    fn read_number(&mut self) -> Result<Token, LexError> {
        let start = self.position;
        let mut value = String::new();
        let mut has_dot = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                value.push(ch);
                self.advance();
            } else if ch == '.' && self.peek_next() != Some('.') {
                if has_dot {
                    return self.error("multiple decimal points in number literal");
                }
                has_dot = true;
                value.push(ch);
                self.advance();
            } else {
                break;
            }
        }
        if has_dot {
            value
                .parse::<f64>()
                .map(Token::Float)
                .map_err(|_| LexError {
                    message: "invalid float literal".into(),
                    position: start,
                    line: self.line,
                    column: self.column,
                })
        } else {
            match value.parse::<i64>() {
                Ok(number) => Ok(Token::Num(number)),
                Err(_) => value
                    .parse::<u128>()
                    .map(Token::WideNum)
                    .map_err(|_| LexError {
                        message: "integer literal is too large (maximum is 340282366920938463463374607431768211455)".into(),
                        position: start,
                        line: self.line,
                        column: self.column,
                    }),
            }
        }
    }

    fn read_indentation(&self) -> (usize, usize) {
        let mut index = self.position;
        let mut width = 0;
        while let Some(ch) = self.input.get(index).copied() {
            match ch {
                ' ' => {
                    width += 1;
                    index += 1;
                }
                '\t' => {
                    width += 8 - width % 8;
                    index += 1;
                }
                _ => break,
            }
        }
        (index, width)
    }

    fn handle_indentation(&mut self) -> Result<(), LexError> {
        if self.block_mode != BlockMode::Indentation || self.brace_depth > 0 {
            return Ok(());
        }
        let start = self.position;
        let (end, width) = self.read_indentation();
        while self.position < end {
            self.advance();
        }
        if matches!(self.peek(), Some('\n') | None) {
            return Ok(());
        }

        let current = *self.indentation_stack.last().unwrap();
        if width > current {
            self.indentation_stack.push(width);
            self.pending_tokens
                .push_back(Spanned::new(Token::Indent, start, end));
        } else if width < current {
            while self.indentation_stack.len() > 1
                && width < *self.indentation_stack.last().unwrap()
            {
                self.indentation_stack.pop();
                self.pending_tokens
                    .push_back(Spanned::new(Token::Dedent, start, end));
            }
            if width != *self.indentation_stack.last().unwrap() {
                return Err(LexError {
                    message: "unindent does not match any outer indentation level".into(),
                    position: start,
                    line: self.line,
                    column: self.column,
                });
            }
        }
        Ok(())
    }

    fn keyword(ident: &str) -> Token {
        match ident {
            "num" => Token::NumType,
            "float" => Token::FloatType,
            "bool" => Token::BoolType,
            "string" => Token::StringType,
            "const" => Token::Const,
            "enum" => Token::Enum,
            "fn" => Token::Fn,
            "main" => Token::Main,
            "defer" => Token::Defer,
            "if" => Token::If,
            "and" => Token::And,
            "or" => Token::Or,
            "not" => Token::Not,
            "for" => Token::For,
            "in" => Token::In,
            "else" => Token::Else,
            "while" => Token::While,
            "break" => Token::Break,
            "continue" => Token::Continue,
            "struct" => Token::Struct,
            "trait" => Token::Trait,
            "impl" => Token::Impl,
            "match" => Token::Match,
            "import" => Token::Import,
            "pub" => Token::Pub,
            "from" => Token::From,
            "as" => Token::As,
            "try" => Token::Try,
            "async" => Token::Async,
            "await" => Token::Await,
            "return" => Token::Return,
            "true" => Token::Boolean(true),
            "false" => Token::Boolean(false),
            _ => Token::Identifier(ident.into()),
        }
    }

    fn next_spanned(&mut self) -> Result<Spanned<Token>, LexError> {
        loop {
            if let Some(token) = self.pending_tokens.pop_front() {
                return Ok(token);
            }

            if self.line_start {
                let line_start = self.position;
                let (indent_end, _) = self.read_indentation();
                let mut look = indent_end;
                while let Some(' ' | '\t') = self.input.get(look).copied() {
                    look += 1;
                }
                if self.input.get(look) == Some(&'\n') {
                    while matches!(self.peek(), Some(' ' | '\t')) {
                        self.advance();
                    }
                    self.advance();
                    self.line_start = true;
                    continue;
                }
                if self.position == line_start { /* no indentation */ }
                self.handle_indentation()?;
                self.line_start = false;
                if let Some(token) = self.pending_tokens.pop_front() {
                    return Ok(token);
                }
            }

            while matches!(self.peek(), Some(' ' | '\t')) {
                self.advance();
            }
            let start = self.position;
            let ch = match self.peek() {
                Some(ch) => ch,
                None => {
                    if self.block_mode == BlockMode::Indentation && self.indentation_stack.len() > 1
                    {
                        self.indentation_stack.pop();
                        return Ok(Spanned::new(Token::Dedent, start, start));
                    }
                    return Ok(Spanned::new(Token::Eof, start, start));
                }
            };

            match ch {
                '\n' => {
                    self.advance();
                    self.line_start = true;
                    self.line_leading_keyword = None;

                    return Ok(Spanned::new(Token::NewLine, start, self.position));
                }
                '#' => {
                    self.advance();
                    if self.peek() == Some('[') {
                        return Ok(Spanned::new(Token::Hash, start, self.position));
                    }
                    while let Some(c) = self.peek() {
                        self.advance();
                        if c == '\n' {
                            self.line_start = true;
                            break;
                        }
                    }
                    continue;
                }
                '/' if self.peek_next() == Some('/') => {
                    self.advance();
                    self.advance();
                    // `///` doc comments are ordinary comments to the lexer; `fusion doc` reads them
                    // from the source text.
                    while let Some(c) = self.peek() {
                        self.advance();
                        if c == '\n' {
                            self.line_start = true;
                            break;
                        }
                    }
                    continue;
                }
                '/' if self.peek_next() == Some('*') => {
                    let comment_start = self.position;
                    self.advance();
                    self.advance();
                    if self.peek() == Some('*') {
                        return self.error("documentation comments are not supported");
                    }
                    let mut closed = false;
                    while let Some(c) = self.peek() {
                        if c == '*' && self.peek_next() == Some('/') {
                            self.advance();
                            self.advance();
                            closed = true;
                            break;
                        }
                        self.advance();
                    }
                    if !closed {
                        return Err(LexError {
                            message: "unterminated block comment".into(),
                            position: comment_start,
                            line: self.line,
                            column: self.column,
                        });
                    }
                    continue;
                }

                '{' => {
                    // In indentation mode, permit braces for inline struct
                    // declarations and named struct literals, but do not silently
                    // accept brace-delimited executable blocks or multiline
                    // brace-style struct declarations.
                    if self.block_mode == BlockMode::Indentation && self.brace_depth == 0 {
                        let prefix = self.input[..start].iter().collect::<String>();
                        let line = prefix.rsplit('\n').next().unwrap_or("");
                        let trimmed = line.trim();
                        let inline_declaration = ["struct ", "trait ", "impl "]
                            .iter().any(|prefix| trimmed.starts_with(prefix))
                            && self.input[start..].iter().position(|c| *c == '}').is_some_and(|end| {
                                !self.input[start..start + end].contains(&'\n')
                            });
                        let block_header = ["main", "fn ", "async fn ", "extern ", "if ", "else", "while ", "for ", "match ", "trait ", "impl "]
                            .iter().any(|prefix| trimmed.starts_with(prefix));
                        let named_literal = !trimmed.starts_with("struct ")
                            && !block_header
                            && trimmed.chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.');
                        // Block headers (including `extern "C"`) are allowed
                        // to open brace-delimited blocks even when the file's
                        // ordinary Fusion syntax uses indentation.
                        if !inline_declaration && !block_header && !named_literal {
                            return self.error("Braces are not allowed in indentation mode; use ':' for blocks");
                        }
                    }
                    self.advance();
                    self.brace_depth += 1;
                    return Ok(Spanned::new(Token::LeftBrace, start, self.position));
                }

                '}' => {
                    if self.brace_depth == 0 {
                        return self.error("Unexpected '}'");
                    }

                    self.advance();
                    self.brace_depth -= 1;

                    return Ok(Spanned::new(Token::RightBrace, start, self.position));
                }
                ';' => {
                    self.advance();
                    return Ok(Spanned::new(Token::Semicolon, start, self.position));
                }
                '"' => {
                    return Ok(Spanned::new(
                        Token::String(self.read_string()?),
                        start,
                        self.position,
                    ));
                }
                '[' => {
                    self.advance();
                    return Ok(Spanned::new(Token::LeftBracket, start, self.position));
                }
                ']' => {
                    self.advance();
                    return Ok(Spanned::new(Token::RightBracket, start, self.position));
                }
                '(' => {
                    self.advance();
                    self.paren_depth += 1;

                    return Ok(Spanned::new(Token::LeftParen, start, self.position));
                }
                ')' => {
                    if self.paren_depth == 0 {
                        return self.error("Unexpected ')'");
                    }

                    self.advance();
                    self.paren_depth -= 1;

                    return Ok(Spanned::new(Token::RightParen, start, self.position));
                }
                ',' => {
                    self.advance();
                    return Ok(Spanned::new(Token::Comma, start, self.position));
                }
                ':' => {
                    if self.peek_next() == Some(':') {
                        self.advance();
                        self.advance();

                        return Ok(Spanned::new(Token::DoubleColon, start, self.position));
                    }

                    // In brace mode, a colon after a block declaration is invalid.
                    // For example:
                    //
                    //     struct Person:
                    //         name: string
                    //
                    // But colons used for type annotations remain valid:
                    //
                    //     fn identity<T>(value: T) -> T {
                    //
                    if self.block_mode == BlockMode::Braces
                        && self.brace_depth == 0
                        && self.paren_depth == 0
                        && self.line_leading_keyword.is_some()
                        && self.rest_of_line_is_blank_or_comment()
                    {
                        return self.error(
                            "Indentation-style blocks are not allowed in brace mode; use '{'",
                        );
                    }

                    self.advance();

                    return Ok(Spanned::new(Token::Colon, start, self.position));
                }
                '.' => {
                    self.advance();
                    let token = if self.peek() == Some('.') {
                        self.advance();
                        if self.peek() == Some('=') {
                            self.advance();
                            Token::DotDotEq
                        } else {
                            Token::DotDot
                        }
                    } else {
                        Token::Dot
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '+' => {
                    self.advance();
                    let token = if self.peek() == Some('=') {
                        self.advance();
                        Token::PlusEqual
                    } else {
                        Token::Plus
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '-' => {
                    self.advance();
                    let token = if self.peek() == Some('>') {
                        self.advance();
                        Token::Arrow
                    } else if self.peek() == Some('=') {
                        self.advance();
                        Token::MinusEqual
                    } else {
                        Token::Minus
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '*' => {
                    self.advance();
                    let token = if self.peek() == Some('=') {
                        self.advance();
                        Token::StarEqual
                    } else {
                        Token::Star
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '/' => {
                    self.advance();
                    let token = if self.peek() == Some('=') {
                        self.advance();
                        Token::SlashEqual
                    } else {
                        Token::Slash
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '=' => {
                    self.advance();
                    let token = if self.peek() == Some('=') {
                        self.advance();
                        Token::EqualEqual
                    } else if self.peek() == Some('>') {
                        self.advance();
                        Token::FatArrow
                    } else {
                        Token::Equal
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '<' => {
                    self.advance();
                    let token = if self.peek() == Some('=') {
                        self.advance();
                        Token::LessEqual
                    } else {
                        Token::Less
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '>' => {
                    self.advance();
                    let token = if self.peek() == Some('=') {
                        self.advance();
                        Token::GreaterEqual
                    } else {
                        Token::Greater
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '!' => {
                    self.advance();
                    let token = if self.peek() == Some('=') {
                        self.advance();
                        Token::NotEqual
                    } else {
                        Token::Bang
                    };
                    return Ok(Spanned::new(token, start, self.position));
                }
                '&' => {
                    self.advance();
                    if self.peek() == Some('&') {
                        self.advance();
                        return Ok(Spanned::new(Token::AndAnd, start, self.position));
                    }
                    return Ok(Spanned::new(Token::Ampersand, start, self.position));
                }
                '@' => {
                    self.advance();
                    return Ok(Spanned::new(Token::At, start, self.position));
                }
                '?' => {
                    self.advance();
                    return Ok(Spanned::new(Token::Question, start, self.position));
                }
                '|' => {
                    self.advance();
                    if self.peek() == Some('|') {
                        self.advance();
                        return Ok(Spanned::new(Token::OrOr, start, self.position));
                    }
                    return Ok(Spanned::new(Token::Pipe, start, self.position));
                }
                c if c.is_ascii_digit() => {
                    return Ok(Spanned::new(self.read_number()?, start, self.position));
                }
                c if c.is_alphabetic() || c == '_' => {
                    let ident = self.read_identifier();

                    if self.line_leading_keyword.is_none() && Self::is_block_keyword(&ident) {
                        self.line_leading_keyword = Some(ident.clone());
                    }

                    return Ok(Spanned::new(Self::keyword(&ident), start, self.position));
                }
                _ => return self.error(format!("unexpected character `{}`", ch)),
            }
        }
    }

    pub fn tokenize(&mut self) -> Result<Vec<Spanned<Token>>, LexError> {
        if let Some(error) = self.init_error.take() {
            return Err(error);
        }
        let mut tokens = Vec::new();
        loop {
            let token = self.next_spanned()?;
            let eof = token.node == Token::Eof;
            tokens.push(token);
            if eof {
                break;
            }
        }
        Ok(tokens)
    }
}

#[cfg(test)]
mod multiline_block_header_tests {
    use super::*;

    #[test]
    fn multiline_function_signature_establishes_indentation_mode() {
        let source = "fn add(\n    left: num,\n    right: num\n) -> num:\n    return left + right\nmain:\n    print(add(1, 2))\n";
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        assert!(lexer.tokenize().is_ok());
    }


    #[test]
    fn inline_struct_braces_do_not_force_brace_block_mode() {
        let source = "pub struct Point { x: num }\nfn get_x(point: Point) -> num:\n    return point.x\n";
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        assert!(lexer.tokenize().is_ok());
    }

    #[test]
    fn struct_literal_braces_are_allowed_in_indentation_mode() {
        let source = "main:\n    point = Point { x: 1 }\n";
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        assert!(lexer.tokenize().is_ok());
    }


    #[test]
    fn struct_field_colons_are_allowed_inside_brace_mode() {
        let source = "main {\n    print(1)\n}\nstruct Point { x: num }\n";
        let mut lexer = Lexer::new(source, BlockMode::Unknown);
        assert!(lexer.tokenize().is_ok());
    }
}
