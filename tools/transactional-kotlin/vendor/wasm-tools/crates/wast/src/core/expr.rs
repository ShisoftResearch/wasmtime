use crate::annotation;
use crate::core::*;
use crate::encode::Encode;
use crate::kw;
use crate::lexer::{Lexer, Token, TokenKind};
use crate::parser::{Parse, Parser, Result};
use crate::token::*;
use std::mem;

/// An expression, or a list of instructions, in the WebAssembly text format.
///
/// This expression type will parse s-expression-folded instructions into a flat
/// list of instructions for emission later on. The implicit `end` instruction
/// at the end of an expression is not included in the `instrs` field.
#[derive(Debug)]
#[allow(missing_docs)]
pub struct Expression<'a> {
    /// Instructions in this expression.
    pub instrs: Box<[Instruction<'a>]>,

    /// Branch hints, if any, found while parsing instructions.
    pub branch_hints: Box<[BranchHint]>,

    /// Optionally parsed spans of all instructions in `instrs`.
    ///
    /// This value is `None` as it's disabled by default. This can be enabled
    /// through the
    /// [`ParseBuffer::track_instr_spans`](crate::parser::ParseBuffer::track_instr_spans)
    /// function.
    ///
    /// This is not tracked by default due to the memory overhead and limited
    /// use of this field.
    pub instr_spans: Option<Box<[Span]>>,
}

/// A `@metadata.code.branch_hint` in the code, associated with a If or BrIf
/// This instruction is a placeholder and won't produce anything. Its purpose
/// is to store the offset of the following instruction and check that
/// it's followed by `br_if` or `if`.
#[derive(Debug)]
pub struct BranchHint {
    /// Index of instructions in `instrs` field of `Expression` that this hint
    /// applies to.
    pub instr_index: usize,
    /// The value of this branch hint
    pub value: u32,
}

impl<'a> Parse<'a> for Expression<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let mut exprs = ExpressionParser::new(parser);
        exprs.parse(parser)?;
        Ok(Expression {
            instrs: exprs.raw_instrs.into(),
            branch_hints: exprs.branch_hints.into(),
            instr_spans: exprs.spans.map(|s| s.into()),
        })
    }
}

impl<'a> Expression<'a> {
    /// Creates an expression from the single `instr` specified.
    pub fn one(instr: Instruction<'a>) -> Expression<'a> {
        Expression {
            instrs: [instr].into(),
            branch_hints: Box::new([]),
            instr_spans: None,
        }
    }

    /// Parse an expression formed from a single folded instruction.
    ///
    /// Attempts to parse an expression formed from a single folded instruction.
    ///
    /// This method will mutate the state of `parser` after attempting to parse
    /// the expression. If an error happens then it is likely fatal and
    /// there is no guarantee of how many tokens have been consumed from
    /// `parser`.
    ///
    /// # Errors
    ///
    /// This function will return an error if the expression could not be
    /// parsed. Note that creating an [`crate::Error`] is not exactly a cheap
    /// operation, so [`crate::Error`] is typically fatal and propagated all the
    /// way back to the top parse call site.
    pub fn parse_folded_instruction(parser: Parser<'a>) -> Result<Self> {
        let mut exprs = ExpressionParser::new(parser);
        exprs.parse_folded_instruction(parser)?;
        Ok(Expression {
            instrs: exprs.raw_instrs.into(),
            branch_hints: exprs.branch_hints.into(),
            instr_spans: exprs.spans.map(|s| s.into()),
        })
    }
}

/// Helper struct used to parse an `Expression` with helper methods and such.
///
/// The primary purpose of this is to avoid defining expression parsing as a
/// call-thread-stack recursive function. Since we're parsing user input that
/// runs the risk of blowing the call stack, so we want to be sure to use a heap
/// stack structure wherever possible.
struct ExpressionParser<'a> {
    /// The flat list of instructions that we've parsed so far, and will
    /// eventually become the final `Expression`.
    ///
    /// Appended to with `push_instr` to ensure that this is the same length of
    /// `spans` if `spans` is used.
    raw_instrs: Vec<Instruction<'a>>,

    /// Descriptor of all our nested s-expr blocks. This only happens when
    /// instructions themselves are nested.
    stack: Vec<Level<'a>>,

    /// Related to the branch hints proposal.
    /// Will be used later to collect the offsets in the final binary.
    /// <(index of branch instructions, BranchHintAnnotation)>
    branch_hints: Vec<BranchHint>,

    /// A branch hint annotation that has been parsed but not yet attached to an
    /// instruction. The annotation applies to the instruction (or folded
    /// instruction) that immediately follows it. For a folded instruction the
    /// head instruction (e.g. the `if` or `br_if`) is pushed after its
    /// operands, so the hint's index cannot be known until that instruction is
    /// actually pushed. See `push_instr_with_hint`.
    pending_hint: Option<u32>,

    /// Storage for all span information in `raw_instrs`. Optionally disabled to
    /// reduce memory consumption of parsing expressions.
    spans: Option<Vec<Span>>,

    /// Flat control instructions do not have an enclosing s-expression to
    /// supply transaction handlers. Track their nesting so the `tblock` and
    /// `ttry` shorthand can synthesize the default `else drop` arm at `end`.
    flat_controls: Vec<FlatControl>,
}

#[derive(Copy, Clone)]
enum FlatControl {
    Ordinary,
    Transaction { has_handler: bool },
}

enum Paren {
    None,
    Left,
    Right(Span),
}

/// A "kind" of nested block that we can be parsing inside of.
enum Level<'a> {
    /// This is a normal `block` or `loop` or similar, where the instruction
    /// payload here is pushed when the block is exited.
    ///
    /// The final field is a pending branch hint that applies to the payload
    /// instruction, if the folded instruction was preceded by a branch hint
    /// annotation. It's recorded when the instruction is finally pushed.
    EndWith(Instruction<'a>, Option<Span>, Option<u32>),

    /// This is a pretty special variant which means that we're parsing an `if`
    /// statement, and the state of the `if` parsing is tracked internally in
    /// the payload.
    ///
    /// The final field is a pending branch hint that applies to the `if`
    /// instruction, if it was preceded by a branch hint annotation. It's
    /// recorded when the `if` instruction is finally pushed (see
    /// `handle_if_lparen`).
    If(If<'a>, Option<u32>),

    /// This means we're either parsing inside of `(then ...)` or `(else ...)`
    /// which don't correspond to terminating instructions, we're just in a
    /// nested block.
    IfArm,

    /// This means we are finishing the parsing of a branch hint annotation.
    BranchHint,
}

/// Possible states of "what is currently being parsed?" in an `if` expression.
enum If<'a> {
    /// Only the `if` instruction has been parsed, next thing to parse is the
    /// clause, if any, of the `if` instruction.
    ///
    /// This parse ends when `(then ...)` is encountered.
    Clause(Instruction<'a>, Span),
    /// Currently parsing the `then` block, and afterwards a closing paren is
    /// required or an `(else ...)` expression.
    Then,
    /// Parsing the `else` expression, nothing can come after.
    Else,
}

impl<'a> ExpressionParser<'a> {
    fn new(parser: Parser<'a>) -> ExpressionParser<'a> {
        ExpressionParser {
            raw_instrs: Vec::new(),
            stack: Vec::new(),
            branch_hints: Vec::new(),
            flat_controls: Vec::new(),
            pending_hint: None,
            spans: if parser.track_instr_spans() {
                Some(Vec::new())
            } else {
                None
            },
        }
    }

    fn parse(&mut self, parser: Parser<'a>) -> Result<()> {
        // Here we parse instructions in a loop, and we do not recursively
        // invoke this parse function to avoid blowing the stack on
        // deeply-recursive parses.
        //
        // Our loop generally only finishes once there's no more input left int
        // the `parser`. If there's some unclosed delimiters though (on our
        // `stack`), then we also keep parsing to generate error messages if
        // there's no input left.
        while !parser.is_empty() || !self.stack.is_empty() {
            // As a small ease-of-life adjustment here, if we're parsing inside
            // of an `if block then we require that all sub-components are
            // s-expressions surrounded by `(` and `)`, so verify that here.
            if let Some(Level::If(..)) = self.stack.last() {
                if !parser.is_empty() && !parser.peek::<LParen>()? {
                    return Err(parser.error("expected `(`"));
                }
            }

            match self.paren(parser)? {
                // No parenthesis seen? Then we just parse the next instruction
                // and move on.
                Paren::None => {
                    let span = parser.cur_span();
                    // A flat instruction is pushed immediately, so any pending
                    // branch hint applies directly to it.
                    let hint = self.pending_hint.take();
                    self.push_instr_with_hint(parser.parse()?, span, hint);
                }

                // If we see a left-parenthesis then things are a little
                // special. We handle block-like instructions specially
                // (`block`, `loop`, and `if`), and otherwise all other
                // instructions simply get appended once we reach the end of the
                // s-expression.
                //
                // In all cases here we push something onto the `stack` to get
                // popped when the `)` character is seen.
                Paren::Left => {
                    // First up is handling `if` parsing, which is funky in a
                    // whole bunch of ways. See the method internally for more
                    // information.
                    if self.handle_if_lparen(parser)? {
                        continue;
                    }
                    if self.handle_tblock_lparen(parser)? {
                        continue;
                    }
                    if self.handle_ttry_lparen(parser)? {
                        continue;
                    }
                    if self.handle_tfail_lparen(parser)? {
                        continue;
                    }

                    // Handle the case of a branch hint annotation
                    if parser.peek::<annotation::metadata_code_branch_hint>()? {
                        self.parse_branch_hint(parser)?;
                        self.stack.push(Level::BranchHint);
                        continue;
                    }

                    let span = parser.cur_span();
                    // Any pending branch hint applies to the head of this folded
                    // instruction, so take it here and route it to wherever the
                    // head instruction is pushed.
                    let hint = self.pending_hint.take();
                    match parser.parse()? {
                        // If block/loop show up then we just need to be sure to
                        // push an `end` instruction whenever the `)` token is
                        // seen. The head instruction is pushed immediately, so
                        // the hint is recorded now.
                        i @ Instruction::Block(_)
                        | i @ Instruction::Loop(_)
                        | i @ Instruction::TryTable(_) => {
                            self.push_instr_with_hint(i, span, hint);
                            self.stack
                                .push(Level::EndWith(Instruction::End(None), None, None));
                        }

                        // Parsing an `if` instruction is super tricky, so we
                        // push an `If` scope and we let all our scope-based
                        // parsing handle the remaining items. The `if`
                        // instruction is pushed only once `(then` is reached, so
                        // stash the pending hint until then.
                        i @ Instruction::If(_) => {
                            self.stack.push(Level::If(If::Clause(i, span), hint));
                        }

                        // Anything else means that we're parsing a nested form
                        // such as `(i32.add ...)` which means that the
                        // instruction we parsed will be coming at the end, so
                        // stash the pending hint until the closing `)`.
                        other => self.stack.push(Level::EndWith(other, Some(span), hint)),
                    }
                }

                // If we registered a `)` token as being seen, then we're
                // guaranteed there's an item in the `stack` stack for us to
                // pop. We peel that off and take a look at what it says to do.
                Paren::Right(span) => {
                    let level = self.stack.pop().unwrap();
                    // A pending hint at a closing `)` had no instruction after
                    // it (e.g. `(br_if ... (@...))` or a dangling annotation), so
                    // it's misplaced — except for the `)` closing the annotation.
                    if !matches!(level, Level::BranchHint) {
                        self.check_hint_consumed(parser)?;
                    }
                    match level {
                        Level::EndWith(i, s, hint) => {
                            self.push_instr_with_hint(i, s.unwrap_or(span), hint)
                        }
                        Level::IfArm => {}
                        Level::BranchHint => {}

                        // If an `if` statement hasn't parsed the clause or `then`
                        // block, then that's an error because there weren't enough
                        // items in the `if` statement. Otherwise we're just careful
                        // to terminate with an `end` instruction.
                        Level::If(If::Clause(..), _) => {
                            return Err(parser.error("previous `if` had no `then`"));
                        }
                        Level::If(_, _) => {
                            self.push_instr(Instruction::End(None), span);
                        }
                    }
                }
            }
        }
        // A trailing annotation with no following instruction is likewise
        // misplaced.
        self.check_hint_consumed(parser)?;
        Ok(())
    }

    fn parse_folded_instruction(&mut self, parser: Parser<'a>) -> Result<()> {
        let mut done = false;
        while !done {
            match self.paren(parser)? {
                Paren::Left => {
                    let span = parser.cur_span();
                    self.stack
                        .push(Level::EndWith(parser.parse()?, Some(span), None));
                }
                Paren::Right(span) => {
                    let (top_instr, span) = match self.stack.pop().unwrap() {
                        Level::EndWith(i, s, _) => (i, s.unwrap_or(span)),
                        _ => panic!("unknown level type"),
                    };
                    self.push_instr(top_instr, span);
                    if self.stack.is_empty() {
                        done = true;
                    }
                }
                Paren::None => {
                    return Err(parser.error("expected to continue a folded instruction"));
                }
            }
        }
        Ok(())
    }

    /// Parses either `(`, `)`, or nothing.
    fn paren(&self, parser: Parser<'a>) -> Result<Paren> {
        parser.step(|cursor| {
            Ok(match cursor.lparen()? {
                Some(rest) => (Paren::Left, rest),
                None if self.stack.is_empty() => (Paren::None, cursor),
                None => match cursor.rparen()? {
                    Some(rest) => (Paren::Right(cursor.cur_span()), rest),
                    None => (Paren::None, cursor),
                },
            })
        })
    }

    /// State transitions with parsing an `if` statement.
    ///
    /// The syntactical form of an `if` statement looks like:
    ///
    /// ```wat
    /// (if ($clause)... (then $then) (else $else))
    /// ```
    ///
    /// THis method is called after a `(` is parsed within the `(if ...` block.
    /// This determines what to do next.
    ///
    /// Returns `true` if the rest of the arm above should be skipped, or
    /// `false` if we should parse the next item as an instruction (because we
    /// didn't handle the lparen here).
    fn handle_if_lparen(&mut self, parser: Parser<'a>) -> Result<bool> {
        // Only execute the code below if there's an `If` listed last.
        let (i, pending) = match self.stack.last_mut() {
            Some(Level::If(i, pending)) => (i, pending),
            _ => return Ok(false),
        };

        match i {
            // If the clause is still being parsed then interpret this `(` as a
            // folded instruction unless it starts with `then`, in which case
            // this transitions to the `Then` state and a new level has been
            // reached.
            If::Clause(if_instr, if_instr_span) => {
                if !parser.peek::<kw::then>()? {
                    return Ok(false);
                }
                // A pending hint here isn't followed by an instruction (the
                // next token is `(then`), so it's misplaced.
                if self.pending_hint.is_some() {
                    return Err(Self::hint_placement_error(parser));
                }
                parser.parse::<kw::then>()?;
                let instr = mem::replace(if_instr, Instruction::End(None));
                let span = *if_instr_span;
                let hint = pending.take();
                *i = If::Then;
                self.push_instr_with_hint(instr, span, hint);
                self.stack.push(Level::IfArm);
                Ok(true)
            }

            // Previously we were parsing the `(then ...)` clause so this next
            // `(` must be followed by `else`.
            If::Then => {
                let span = parser.parse::<kw::r#else>()?.0;
                *i = If::Else;
                self.push_instr(Instruction::Else(None), span);
                self.stack.push(Level::IfArm);
                Ok(true)
            }

            // If after a `(else ...` clause is parsed there's another `(` then
            // that's not syntactically allowed.
            If::Else => Err(parser.error("unexpected token: too many payloads inside of `(if)`")),
        }
    }

    fn handle_tblock_lparen(&mut self, parser: Parser<'a>) -> Result<bool> {
        if !parser.peek::<kw::tblock>()? {
            return Ok(false);
        }

        let span = parser.parse::<kw::tblock>()?.0;
        let block_ty = parser.parse::<BlockType>()?;
        self.push_instr(Instruction::TBlock(Box::new(block_ty)), span);

        let body = parser.parens(|p| p.parse::<Expression<'a>>())?;
        self.append_expression(body, span);
        if parser.peek2::<kw::r#else>()? {
            let (else_span, handler) = parser.parens(|p| {
                let else_span = p.parse::<kw::r#else>()?.0;
                let handler = p.parse::<Expression<'a>>()?;
                Ok((else_span, handler))
            })?;
            self.push_instr(Instruction::Else(None), else_span);
            self.append_expression(handler, else_span);
        } else {
            // Transaction handlers always receive the abort code. The text
            // abbreviation without an explicit handler uses the default
            // handler, which discards that code.
            let synthetic_span = parser.cur_span();
            self.push_instr(Instruction::Else(None), synthetic_span);
            self.push_instr(Instruction::Drop, synthetic_span);
        }

        let end_span = parser.cur_span();
        parser.step(|cursor| match cursor.rparen()? {
            Some(rest) => Ok(((), rest)),
            None => Err(cursor.error("expected `)`")),
        })?;
        self.push_instr(Instruction::End(None), end_span);
        Ok(true)
    }

    fn handle_ttry_lparen(&mut self, parser: Parser<'a>) -> Result<bool> {
        if !parser.peek::<kw::ttry>()? {
            return Ok(false);
        }
        let span = parser.parse::<kw::ttry>()?.0;
        let block_ty = parser.parse::<BlockType>()?;
        self.push_instr(Instruction::TTry(Box::new(block_ty)), span);

        let body = parser.parens(|p| p.parse::<Expression<'a>>())?;
        self.append_expression(body, span);

        if parser.peek2::<kw::r#else>()? {
            let (else_span, handler) = parser.parens(|p| {
                let else_span = p.parse::<kw::r#else>()?.0;
                let body = p.parse::<Expression<'a>>()?;
                Ok((else_span, body))
            })?;
            self.push_instr(Instruction::Else(None), else_span);
            self.append_expression(handler, else_span);
        } else {
            let synthetic_span = parser.cur_span();
            self.push_instr(Instruction::Else(None), synthetic_span);
            self.push_instr(Instruction::Drop, synthetic_span);
        }

        let end_span = parser.cur_span();
        parser.step(|cursor| match cursor.rparen()? {
            Some(rest) => Ok(((), rest)),
            None => Err(cursor.error("expected `)`")),
        })?;
        self.push_instr(Instruction::End(None), end_span);
        Ok(true)
    }

    fn handle_tfail_lparen(&mut self, parser: Parser<'a>) -> Result<bool> {
        if !parser.peek::<kw::tfail>()? {
            return Ok(false);
        }
        let span = parser.parse::<kw::tfail>()?.0;
        while parser.peek::<LParen>()? {
            let expr = parser.parens(|p| p.parse::<Expression<'a>>())?;
            self.append_expression(expr, span);
        }
        parser.step(|cursor| match cursor.rparen()? {
            Some(rest) => Ok(((), rest)),
            None => Err(cursor.error("expected `)`")),
        })?;
        self.push_instr(Instruction::TFail, span);
        Ok(true)
    }

    fn parse_branch_hint(&mut self, parser: Parser<'a>) -> Result<()> {
        parser.parse::<annotation::metadata_code_branch_hint>()?;

        let hint = parser.parse::<String>()?;

        let value = match hint.as_bytes() {
            [0] => 0,
            [1] => 1,
            _ => return Err(parser.error("invalid value for branch hint")),
        };

        // A pending hint that hasn't yet been attached to an instruction means
        // two annotations are targeting the same instruction, which is a
        // duplicate.
        if self.pending_hint.is_some() {
            return Err(parser.error("@metadata.code.branch_hint annotation: duplicate annotation"));
        }
        self.pending_hint = Some(value);
        Ok(())
    }

    fn append_expression(&mut self, expression: Expression<'a>, fallback_span: Span) {
        let Expression {
            instrs,
            branch_hints,
            instr_spans,
        } = expression;
        let base = self.raw_instrs.len();
        self.branch_hints
            .extend(branch_hints.into_vec().into_iter().map(|hint| BranchHint {
                instr_index: base + hint.instr_index,
                value: hint.value,
            }));

        let spans = instr_spans.map(Vec::from);
        for (index, instr) in instrs.into_vec().into_iter().enumerate() {
            let span = spans.as_ref().map_or(fallback_span, |spans| spans[index]);
            self.push_instr(instr, span);
        }
    }

    fn push_instr(&mut self, instr: Instruction<'a>, span: Span) {
        match instr {
            Instruction::End(_) => {
                if matches!(
                    self.flat_controls.pop(),
                    Some(FlatControl::Transaction { has_handler: false })
                ) {
                    self.push_raw_instr(Instruction::Else(None), span);
                    self.push_raw_instr(Instruction::Drop, span);
                }
            }
            Instruction::Else(_) => {
                if let Some(FlatControl::Transaction { has_handler }) =
                    self.flat_controls.last_mut()
                {
                    *has_handler = true;
                }
            }
            _ => {}
        }

        let control = match &instr {
            Instruction::Block(_)
            | Instruction::Loop(_)
            | Instruction::If(_)
            | Instruction::Try(_)
            | Instruction::TryTable(_) => Some(FlatControl::Ordinary),
            Instruction::TBlock(_) | Instruction::TTry(_) => {
                Some(FlatControl::Transaction { has_handler: false })
            }
            _ => None,
        };

        self.push_raw_instr(instr, span);
        if let Some(control) = control {
            self.flat_controls.push(control);
        }
    }

    fn push_raw_instr(&mut self, instr: Instruction<'a>, span: Span) {
        self.raw_instrs.push(instr);
        if let Some(spans) = &mut self.spans {
            spans.push(span);
        }
    }

    /// Errors if a branch hint annotation has been parsed but not attached to an
    /// instruction. A branch hint must immediately precede the instruction it
    /// applies to, so an unconsumed hint means the annotation was misplaced
    /// (inside a folded form or with no following instruction).
    fn check_hint_consumed(&self, parser: Parser<'a>) -> Result<()> {
        if self.pending_hint.is_some() {
            return Err(Self::hint_placement_error(parser));
        }
        Ok(())
    }

    fn hint_placement_error(parser: Parser<'a>) -> crate::Error {
        parser.error("@metadata.code.branch_hint annotation: must precede an instruction")
    }

    /// Pushes an instruction, recording a branch hint for it if `hint` is a
    /// pending branch hint value. The hint's `instr_index` is the index this
    /// instruction is pushed at, so branch hints end up sorted by increasing
    /// index (instructions are only ever appended) as the encoder requires.
    fn push_instr_with_hint(&mut self, instr: Instruction<'a>, span: Span, hint: Option<u32>) {
        if let Some(value) = hint {
            self.branch_hints.push(BranchHint {
                instr_index: self.raw_instrs.len(),
                value,
            });
        }
        self.push_instr(instr, span);
    }
}

// TODO: document this obscenity
macro_rules! instructions {
    (pub enum Instruction<'a> {
        $(
            $(#[$doc:meta])*
            $name:ident $(($($arg:tt)*))? : [$($binary:tt)*] : $instr:tt $( | $deprecated:tt )*,
        )*
    }) => (
        /// A listing of all WebAssembly instructions that can be in a module
        /// that this crate currently parses.
        #[derive(Debug, Clone)]
        #[allow(missing_docs)]
        pub enum Instruction<'a> {
            $(
                $(#[$doc])*
                $name $(( instructions!(@ty $($arg)*) ))?,
            )*
        }

        #[allow(non_snake_case)]
        impl<'a> Parse<'a> for Instruction<'a> {
            fn parse(parser: Parser<'a>) -> Result<Self> {
                $(
                    fn $name<'a>(_parser: Parser<'a>) -> Result<Instruction<'a>> {
                        Ok(Instruction::$name $((
                            instructions!(@parse _parser $($arg)*)?
                        ))?)
                    }
                )*
                let parse_remainder = parser.step(|c| {
                    let (kw, rest) = match c.keyword() ?{
                        Some(pair) => pair,
                        None => return Err(c.error("expected an instruction")),
                    };
                    match kw {
                        $($instr $( | $deprecated )* => Ok(($name as fn(_) -> _, rest)),)*
                        _ => return Err(c.error("unknown operator or unexpected token")),
                    }
                })?;
                parse_remainder(parser)
            }
        }

        impl Encode for Instruction<'_> {
            #[allow(non_snake_case, unused_lifetimes)]
            fn encode(&self, v: &mut Vec<u8>) {
                match self {
                    $(
                        Instruction::$name $((instructions!(@first x $($arg)*)))? => {
                            fn encode<'a>($(arg: &instructions!(@ty $($arg)*),)? v: &mut Vec<u8>) {
                                instructions!(@encode v $($binary)*);
                                $(<instructions!(@ty $($arg)*) as Encode>::encode(arg, v);)?
                            }
                            encode($( instructions!(@first x $($arg)*), )? v)
                        }
                    )*
                }
            }
        }

        impl<'a> Instruction<'a> {
            /// Returns the associated [`MemArg`] if one is available for this
            /// instruction.
            #[allow(unused_variables, non_snake_case)]
            pub fn memarg_mut(&mut self) -> Option<&mut MemArg<'a>> {
                match self {
                    $(
                        Instruction::$name $((instructions!(@memarg_binding a $($arg)*)))? => {
                            instructions!(@get_memarg a $($($arg)*)?)
                        }
                    )*
                }
            }
        }
    );

    (@ty MemArg<$amt:tt>) => (MemArg<'a>);
    (@ty LoadOrStoreLane<$amt:tt>) => (LoadOrStoreLane<'a>);
    (@ty $other:ty) => ($other);

    (@first $first:ident $($t:tt)*) => ($first);

    (@parse $parser:ident MemArg<$amt:tt>) => (MemArg::parse($parser, $amt));
    (@parse $parser:ident MemArg) => (compile_error!("must specify `MemArg` default"));
    (@parse $parser:ident LoadOrStoreLane<$amt:tt>) => (LoadOrStoreLane::parse($parser, $amt));
    (@parse $parser:ident LoadOrStoreLane) => (compile_error!("must specify `LoadOrStoreLane` default"));
    (@parse $parser:ident $other:ty) => ($parser.parse::<$other>());

    // simd opcodes prefixed with `0xfd` get a varuint32 encoding for their payload
    (@encode $dst:ident 0xfd, $simd:tt) => ({
        $dst.push(0xfd);
        <u32 as Encode>::encode(&$simd, $dst);
    });
    // Transaction GC/SIMD opcodes use one packed LEB after `fa`: the low
    // byte is the transaction prefix and the remaining bits are the opcode.
    (@encode $dst:ident 0xfa, 0xfb, $op:tt) => ({
        $dst.push(0xfa);
        <u32 as Encode>::encode(&(0x7b | (($op as u32) << 8)), $dst);
    });
    (@encode $dst:ident 0xfa, 0xfc, $op:tt) => ({
        $dst.push(0xfa);
        <u32 as Encode>::encode(&(0x7c | (($op as u32) << 8)), $dst);
    });
    (@encode $dst:ident 0xfa, 0xfd, $op:tt) => ({
        $dst.push(0xfa);
        <u32 as Encode>::encode(&(0x7d | (($op as u32) << 8)), $dst);
    });
    (@encode $dst:ident $($bytes:tt)*) => ($dst.extend_from_slice(&[$($bytes)*]););

    (@get_memarg $name:ident MemArg<$amt:tt>) => (Some($name));
    (@get_memarg $name:ident LoadOrStoreLane<$amt:tt>) => (Some(&mut $name.memarg));
    (@get_memarg $($other:tt)*) => (None);

    (@memarg_binding $name:ident MemArg<$amt:tt>) => ($name);
    (@memarg_binding $name:ident LoadOrStoreLane<$amt:tt>) => ($name);
    (@memarg_binding $name:ident $other:ty) => (_);
}

instructions! {
    pub enum Instruction<'a> {
        Block(Box<BlockType<'a>>) : [0x02] : "block",
        If(Box<BlockType<'a>>) : [0x04] : "if" | "tif",
        Else(Option<Id<'a>>) : [0x05] : "else",
        Loop(Box<BlockType<'a>>) : [0x03] : "loop" | "tloop",
        End(Option<Id<'a>>) : [0x0b] : "end",

        Unreachable : [0x00] : "unreachable",
        Nop : [0x01] : "nop",
        TBlock(Box<BlockType<'a>>) : [0xfa, 0x02] : "tblock",
        TTry(Box<BlockType<'a>>) : [0xfa, 0x04] : "ttry",
        TFail : [0xfa, 0x0f] : "tfail",
        Br(Index<'a>) : [0x0c] : "br",
        BrIf(Index<'a>) : [0x0d] : "br_if",
        BrTable(BrTableIndices<'a>) : [0x0e] : "br_table",
        Return : [0x0f] : "return",
        Call(Index<'a>) : [0x10] : "call",
        TCall(Index<'a>) : [0xfa, 0x10] : "tcall",
        CallIndirect(Box<CallIndirect<'a>>) : [0x11] : "call_indirect",
        TCallIndirect(Box<CallIndirect<'a>>) : [0xfa, 0x11] : "tcall_indirect",

        // tail-call proposal
        ReturnCall(Index<'a>) : [0x12] : "return_call",
        ReturnTCall(Index<'a>) : [0xfa, 0x12] : "return_tcall",
        ReturnCallIndirect(Box<CallIndirect<'a>>) : [0x13] : "return_call_indirect",
        ReturnTCallIndirect(Box<CallIndirect<'a>>) : [0xfa, 0x13] : "return_tcall_indirect",

        // function-references proposal
        CallRef(Index<'a>) : [0x14] : "call_ref",
        TCallRef(Index<'a>) : [0xfa, 0x14] : "tcall_ref",
        ReturnCallRef(Index<'a>) : [0x15] : "return_call_ref",
        ReturnTCallRef(Index<'a>) : [0xfa, 0x15] : "return_tcall_ref",

        Drop : [0x1a] : "drop",
        Select(SelectTypes<'a>) : [] : "select",
        LocalGet(Index<'a>) : [0x20] : "local.get",
        LocalSet(Index<'a>) : [0x21] : "local.set",
        LocalTee(Index<'a>) : [0x22] : "local.tee",
        GlobalGet(Index<'a>) : [0x23] : "global.get",
        GlobalSet(Index<'a>) : [0x24] : "global.set",
        TGlobalGet(Index<'a>) : [0xfa, 0x23] : "tglobal.get",
        TGlobalSet(Index<'a>) : [0xfa, 0x24] : "tglobal.set",

        TableGet(TableArg<'a>) : [0x25] : "table.get",
        TableSet(TableArg<'a>) : [0x26] : "table.set",
        TTableGet(TableArg<'a>) : [0xfa, 0x25] : "ttable.get",
        TTableSet(TableArg<'a>) : [0xfa, 0x26] : "ttable.set",

        I32Load(MemArg<4>) : [0x28] : "i32.load",
        I64Load(MemArg<8>) : [0x29] : "i64.load",
        F32Load(MemArg<4>) : [0x2a] : "f32.load",
        F64Load(MemArg<8>) : [0x2b] : "f64.load",
        I32Load8s(MemArg<1>) : [0x2c] : "i32.load8_s",
        I32Load8u(MemArg<1>) : [0x2d] : "i32.load8_u",
        I32Load16s(MemArg<2>) : [0x2e] : "i32.load16_s",
        I32Load16u(MemArg<2>) : [0x2f] : "i32.load16_u",
        I64Load8s(MemArg<1>) : [0x30] : "i64.load8_s",
        I64Load8u(MemArg<1>) : [0x31] : "i64.load8_u",
        I64Load16s(MemArg<2>) : [0x32] : "i64.load16_s",
        I64Load16u(MemArg<2>) : [0x33] : "i64.load16_u",
        I64Load32s(MemArg<4>) : [0x34] : "i64.load32_s",
        I64Load32u(MemArg<4>) : [0x35] : "i64.load32_u",
        I32Store(MemArg<4>) : [0x36] : "i32.store",
        I64Store(MemArg<8>) : [0x37] : "i64.store",
        F32Store(MemArg<4>) : [0x38] : "f32.store",
        F64Store(MemArg<8>) : [0x39] : "f64.store",
        I32Store8(MemArg<1>) : [0x3a] : "i32.store8",
        I32Store16(MemArg<2>) : [0x3b] : "i32.store16",
        I64Store8(MemArg<1>) : [0x3c] : "i64.store8",
        I64Store16(MemArg<2>) : [0x3d] : "i64.store16",
        I64Store32(MemArg<4>) : [0x3e] : "i64.store32",
        I32TLoad(MemArg<4>) : [0xfa, 0x28] : "i32.tload",
        I64TLoad(MemArg<8>) : [0xfa, 0x29] : "i64.tload",
        F32TLoad(MemArg<4>) : [0xfa, 0x2a] : "f32.tload",
        F64TLoad(MemArg<8>) : [0xfa, 0x2b] : "f64.tload",
        I32TLoad8s(MemArg<1>) : [0xfa, 0x2c] : "i32.tload8_s",
        I32TLoad8u(MemArg<1>) : [0xfa, 0x2d] : "i32.tload8_u",
        I32TLoad16s(MemArg<2>) : [0xfa, 0x2e] : "i32.tload16_s",
        I32TLoad16u(MemArg<2>) : [0xfa, 0x2f] : "i32.tload16_u",
        I64TLoad8s(MemArg<1>) : [0xfa, 0x30] : "i64.tload8_s",
        I64TLoad8u(MemArg<1>) : [0xfa, 0x31] : "i64.tload8_u",
        I64TLoad16s(MemArg<2>) : [0xfa, 0x32] : "i64.tload16_s",
        I64TLoad16u(MemArg<2>) : [0xfa, 0x33] : "i64.tload16_u",
        I64TLoad32s(MemArg<4>) : [0xfa, 0x34] : "i64.tload32_s",
        I64TLoad32u(MemArg<4>) : [0xfa, 0x35] : "i64.tload32_u",
        I32TStore(MemArg<4>) : [0xfa, 0x36] : "i32.tstore",
        I64TStore(MemArg<8>) : [0xfa, 0x37] : "i64.tstore",
        F32TStore(MemArg<4>) : [0xfa, 0x38] : "f32.tstore",
        F64TStore(MemArg<8>) : [0xfa, 0x39] : "f64.tstore",
        I32TStore8(MemArg<1>) : [0xfa, 0x3a] : "i32.tstore8",
        I32TStore16(MemArg<2>) : [0xfa, 0x3b] : "i32.tstore16",
        I64TStore8(MemArg<1>) : [0xfa, 0x3c] : "i64.tstore8",
        I64TStore16(MemArg<2>) : [0xfa, 0x3d] : "i64.tstore16",
        I64TStore32(MemArg<4>) : [0xfa, 0x3e] : "i64.tstore32",

        // Lots of bulk memory proposal here as well
        MemorySize(MemoryArg<'a>) : [0x3f] : "memory.size",
        MemoryGrow(MemoryArg<'a>) : [0x40] : "memory.grow",
        TMemorySize(MemoryArg<'a>) : [0xfa, 0x3f] : "tmemory.size",
        TMemoryGrow(MemoryArg<'a>) : [0xfa, 0x40] : "tmemory.grow",
        MemoryInit(MemoryInit<'a>) : [0xfc, 0x08] : "memory.init",
        MemoryCopy(MemoryCopy<'a>) : [0xfc, 0x0a] : "memory.copy",
        MemoryFill(MemoryArg<'a>) : [0xfc, 0x0b] : "memory.fill",
        MemoryDiscard(MemoryArg<'a>) : [0xfc, 0x12] : "memory.discard",
        DataDrop(Index<'a>) : [0xfc, 0x09] : "data.drop",
        TMemoryInit(MemoryInit<'a>) : [0xfa, 0xfc, 0x08] : "tmemory.init",
        TDataDrop(Index<'a>) : [0xfa, 0xfc, 0x09] : "tdata.drop",
        TMemoryCopy(MemoryCopy<'a>) : [0xfa, 0xfc, 0x0a] : "tmemory.copy",
        TMemoryFill(MemoryArg<'a>) : [0xfa, 0xfc, 0x0b] : "tmemory.fill",
        ElemDrop(Index<'a>) : [0xfc, 0x0d] : "elem.drop",
        TElemDrop(Index<'a>) : [0xfa, 0xfc, 0x0d] : "telem.drop",
        TableInit(TableInit<'a>) : [0xfc, 0x0c] : "table.init",
        TableCopy(TableCopy<'a>) : [0xfc, 0x0e] : "table.copy",
        TableFill(TableArg<'a>) : [0xfc, 0x11] : "table.fill",
        TableSize(TableArg<'a>) : [0xfc, 0x10] : "table.size",
        TableGrow(TableArg<'a>) : [0xfc, 0x0f] : "table.grow",
        TTableInit(TableInit<'a>) : [0xfa, 0xfc, 0x0c] : "ttable.init",
        TTableCopy(TableCopy<'a>) : [0xfa, 0xfc, 0x0e] : "ttable.copy",
        TTableFill(TableArg<'a>) : [0xfa, 0xfc, 0x11] : "ttable.fill",
        TTableSize(TableArg<'a>) : [0xfa, 0xfc, 0x10] : "ttable.size",
        TTableGrow(TableArg<'a>) : [0xfa, 0xfc, 0x0f] : "ttable.grow",

        RefNull(HeapType<'a>) : [0xd0] : "ref.null",
        RefIsNull : [0xd1] : "ref.is_null",
        RefFunc(Index<'a>) : [0xd2] : "ref.func",
        TRefNull(HeapType<'a>) : [0xfa, 0x50] : "tref.null",
        TRefIsNull : [0xfa, 0x51] : "tref.is_null",
        TRefFunc(Index<'a>) : [0xfa, 0x52] : "tref.tfunc",
        TRefEq : [0xfa, 0x53] : "tref.eq",
        TRefAsNonNull : [0xfa, 0x54] : "tref.as_non_null",
        TBrOnNull(Index<'a>) : [0xfa, 0x55] : "br_on_tnull",
        TBrOnNonNull(Index<'a>) : [0xfa, 0x56] : "br_on_tnon_null",

        // function-references proposal
        RefAsNonNull : [0xd4] : "ref.as_non_null",
        BrOnNull(Index<'a>) : [0xd5] : "br_on_null",
        BrOnNonNull(Index<'a>) : [0xd6] : "br_on_non_null",

        // gc proposal: eqref
        RefEq : [0xd3] : "ref.eq",

        // gc proposal: struct
        StructNew(Index<'a>) : [0xfb, 0x00] : "struct.new",
        StructNewDefault(Index<'a>) : [0xfb, 0x01] : "struct.new_default",
        StructGet(StructAccess<'a>) : [0xfb, 0x02] : "struct.get",
        StructGetS(StructAccess<'a>) : [0xfb, 0x03] : "struct.get_s",
        StructGetU(StructAccess<'a>) : [0xfb, 0x04] : "struct.get_u",
        StructSet(StructAccess<'a>) : [0xfb, 0x05] : "struct.set",
        TStructNew(Index<'a>) : [0xfa, 0xfb, 0x00] : "tstruct.new",
        TStructNewDefault(Index<'a>) : [0xfa, 0xfb, 0x01] : "tstruct.new_default",
        TStructGet(StructAccess<'a>) : [0xfa, 0xfb, 0x02] : "tstruct.get",
        TStructGetS(StructAccess<'a>) : [0xfa, 0xfb, 0x03] : "tstruct.get_s",
        TStructGetU(StructAccess<'a>) : [0xfa, 0xfb, 0x04] : "tstruct.get_u",
        TStructSet(StructAccess<'a>) : [0xfa, 0xfb, 0x05] : "tstruct.set",

        // gc proposal: array
        ArrayNew(Index<'a>) : [0xfb, 0x06] : "array.new",
        ArrayNewDefault(Index<'a>) : [0xfb, 0x07] : "array.new_default",
        ArrayNewFixed(ArrayNewFixed<'a>) : [0xfb, 0x08] : "array.new_fixed",
        ArrayNewData(ArrayNewData<'a>) : [0xfb, 0x09] : "array.new_data",
        ArrayNewElem(ArrayNewElem<'a>) : [0xfb, 0x0a] : "array.new_elem",
        ArrayGet(Index<'a>) : [0xfb, 0x0b] : "array.get",
        ArrayGetS(Index<'a>) : [0xfb, 0x0c] : "array.get_s",
        ArrayGetU(Index<'a>) : [0xfb, 0x0d] : "array.get_u",
        ArraySet(Index<'a>) : [0xfb, 0x0e] : "array.set",
        ArrayLen : [0xfb, 0x0f] : "array.len",
        ArrayFill(ArrayFill<'a>) : [0xfb, 0x10] : "array.fill",
        ArrayCopy(ArrayCopy<'a>) : [0xfb, 0x11] : "array.copy",
        ArrayInitData(ArrayInit<'a>) : [0xfb, 0x12] : "array.init_data",
        ArrayInitElem(ArrayInit<'a>) : [0xfb, 0x13] : "array.init_elem",
        TArrayNew(Index<'a>) : [0xfa, 0xfb, 0x06] : "tarray.new",
        TArrayNewDefault(Index<'a>) : [0xfa, 0xfb, 0x07] : "tarray.new_default",
        TArrayNewFixed(ArrayNewFixed<'a>) : [0xfa, 0xfb, 0x08] : "tarray.new_fixed",
        TArrayNewData(ArrayNewData<'a>) : [0xfa, 0xfb, 0x09] : "tarray.new_data",
        TArrayNewElem(ArrayNewElem<'a>) : [0xfa, 0xfb, 0x0a] : "tarray.new_elem",
        TArrayGet(Index<'a>) : [0xfa, 0xfb, 0x0b] : "tarray.get",
        TArrayGetS(Index<'a>) : [0xfa, 0xfb, 0x0c] : "tarray.get_s",
        TArrayGetU(Index<'a>) : [0xfa, 0xfb, 0x0d] : "tarray.get_u",
        TArraySet(Index<'a>) : [0xfa, 0xfb, 0x0e] : "tarray.set",
        TArrayLen : [0xfa, 0xfb, 0x0f] : "tarray.len",
        TArrayFill(ArrayFill<'a>) : [0xfa, 0xfb, 0x10] : "tarray.fill",
        TArrayCopy(ArrayCopy<'a>) : [0xfa, 0xfb, 0x11] : "tarray.copy",
        TArrayInitData(ArrayInit<'a>) : [0xfa, 0xfb, 0x12] : "tarray.init_data",
        TArrayInitElem(ArrayInit<'a>) : [0xfa, 0xfb, 0x13] : "tarray.init_elem",

        // gc proposal, i31
        RefI31 : [0xfb, 0x1c] : "ref.i31",
        TRefI31 : [0xfa, 0xfb, 0x1c] : "tref.ti31",
        I31GetS : [0xfb, 0x1d] : "i31.get_s",
        TI31GetS : [0xfa, 0xfb, 0x1d] : "ti31.get_s",
        I31GetU : [0xfb, 0x1e] : "i31.get_u",
        TI31GetU : [0xfa, 0xfb, 0x1e] : "ti31.get_u",
        TRefCastRead : [0xfa, 0xfb, 0x1f] : "tref.cast_read",
        TRefCastWrite : [0xfa, 0xfb, 0x20] : "tref.cast_write",

        // gc proposal, concrete casting
        RefTest(RefTest<'a>) : [] : "ref.test",
        TRefTest(TransactionalRefTest<'a>) : [] : "tref.test",
        RefCast(RefCast<'a>) : [] : "ref.cast",
        TRefCast(TransactionalRefCast<'a>) : [] : "tref.cast",
        BrOnCast(Box<BrOnCast<'a>>) : [] : "br_on_cast",
        TBrOnCast(Box<TransactionalBrOnCast<'a>>) : [] : "br_on_tcast",
        BrOnCastFail(Box<BrOnCastFail<'a>>) : [] : "br_on_cast_fail",
        TBrOnCastFail(Box<TransactionalBrOnCastFail<'a>>) : [] : "br_on_tcast_fail",

        // gc proposal extern/any coercion operations
        AnyConvertExtern : [0xfb, 0x1a] : "any.convert_extern",
        TAnyConvertTExtern : [0xfa, 0xfb, 0x1a] : "tany.convert_textern",
        ExternConvertAny : [0xfb, 0x1b] : "extern.convert_any",
        TExternConvertTAny : [0xfa, 0xfb, 0x1b] : "textern.convert_tany",

        I32Const(i32) : [0x41] : "i32.const",
        I64Const(i64) : [0x42] : "i64.const",
        F32Const(F32) : [0x43] : "f32.const",
        F64Const(F64) : [0x44] : "f64.const",

        I32Clz : [0x67] : "i32.clz",
        I32Ctz : [0x68] : "i32.ctz",
        I32Popcnt : [0x69] : "i32.popcnt",
        I32Add : [0x6a] : "i32.add",
        I32Sub : [0x6b] : "i32.sub",
        I32Mul : [0x6c] : "i32.mul",
        I32DivS : [0x6d] : "i32.div_s",
        I32DivU : [0x6e] : "i32.div_u",
        I32RemS : [0x6f] : "i32.rem_s",
        I32RemU : [0x70] : "i32.rem_u",
        I32And : [0x71] : "i32.and",
        I32Or : [0x72] : "i32.or",
        I32Xor : [0x73] : "i32.xor",
        I32Shl : [0x74] : "i32.shl",
        I32ShrS : [0x75] : "i32.shr_s",
        I32ShrU : [0x76] : "i32.shr_u",
        I32Rotl : [0x77] : "i32.rotl",
        I32Rotr : [0x78] : "i32.rotr",

        I64Clz : [0x79] : "i64.clz",
        I64Ctz : [0x7a] : "i64.ctz",
        I64Popcnt : [0x7b] : "i64.popcnt",
        I64Add : [0x7c] : "i64.add",
        I64Sub : [0x7d] : "i64.sub",
        I64Mul : [0x7e] : "i64.mul",
        I64DivS : [0x7f] : "i64.div_s",
        I64DivU : [0x80] : "i64.div_u",
        I64RemS : [0x81] : "i64.rem_s",
        I64RemU : [0x82] : "i64.rem_u",
        I64And : [0x83] : "i64.and",
        I64Or : [0x84] : "i64.or",
        I64Xor : [0x85] : "i64.xor",
        I64Shl : [0x86] : "i64.shl",
        I64ShrS : [0x87] : "i64.shr_s",
        I64ShrU : [0x88] : "i64.shr_u",
        I64Rotl : [0x89] : "i64.rotl",
        I64Rotr : [0x8a] : "i64.rotr",

        F32Abs : [0x8b] : "f32.abs",
        F32Neg : [0x8c] : "f32.neg",
        F32Ceil : [0x8d] : "f32.ceil",
        F32Floor : [0x8e] : "f32.floor",
        F32Trunc : [0x8f] : "f32.trunc",
        F32Nearest : [0x90] : "f32.nearest",
        F32Sqrt : [0x91] : "f32.sqrt",
        F32Add : [0x92] : "f32.add",
        F32Sub : [0x93] : "f32.sub",
        F32Mul : [0x94] : "f32.mul",
        F32Div : [0x95] : "f32.div",
        F32Min : [0x96] : "f32.min",
        F32Max : [0x97] : "f32.max",
        F32Copysign : [0x98] : "f32.copysign",

        F64Abs : [0x99] : "f64.abs",
        F64Neg : [0x9a] : "f64.neg",
        F64Ceil : [0x9b] : "f64.ceil",
        F64Floor : [0x9c] : "f64.floor",
        F64Trunc : [0x9d] : "f64.trunc",
        F64Nearest : [0x9e] : "f64.nearest",
        F64Sqrt : [0x9f] : "f64.sqrt",
        F64Add : [0xa0] : "f64.add",
        F64Sub : [0xa1] : "f64.sub",
        F64Mul : [0xa2] : "f64.mul",
        F64Div : [0xa3] : "f64.div",
        F64Min : [0xa4] : "f64.min",
        F64Max : [0xa5] : "f64.max",
        F64Copysign : [0xa6] : "f64.copysign",

        I32Eqz : [0x45] : "i32.eqz",
        I32Eq : [0x46] : "i32.eq",
        I32Ne : [0x47] : "i32.ne",
        I32LtS : [0x48] : "i32.lt_s",
        I32LtU : [0x49] : "i32.lt_u",
        I32GtS : [0x4a] : "i32.gt_s",
        I32GtU : [0x4b] : "i32.gt_u",
        I32LeS : [0x4c] : "i32.le_s",
        I32LeU : [0x4d] : "i32.le_u",
        I32GeS : [0x4e] : "i32.ge_s",
        I32GeU : [0x4f] : "i32.ge_u",

        I64Eqz : [0x50] : "i64.eqz",
        I64Eq : [0x51] : "i64.eq",
        I64Ne : [0x52] : "i64.ne",
        I64LtS : [0x53] : "i64.lt_s",
        I64LtU : [0x54] : "i64.lt_u",
        I64GtS : [0x55] : "i64.gt_s",
        I64GtU : [0x56] : "i64.gt_u",
        I64LeS : [0x57] : "i64.le_s",
        I64LeU : [0x58] : "i64.le_u",
        I64GeS : [0x59] : "i64.ge_s",
        I64GeU : [0x5a] : "i64.ge_u",

        F32Eq : [0x5b] : "f32.eq",
        F32Ne : [0x5c] : "f32.ne",
        F32Lt : [0x5d] : "f32.lt",
        F32Gt : [0x5e] : "f32.gt",
        F32Le : [0x5f] : "f32.le",
        F32Ge : [0x60] : "f32.ge",

        F64Eq : [0x61] : "f64.eq",
        F64Ne : [0x62] : "f64.ne",
        F64Lt : [0x63] : "f64.lt",
        F64Gt : [0x64] : "f64.gt",
        F64Le : [0x65] : "f64.le",
        F64Ge : [0x66] : "f64.ge",

        I32WrapI64 : [0xa7] : "i32.wrap_i64",
        I32TruncF32S : [0xa8] : "i32.trunc_f32_s",
        I32TruncF32U : [0xa9] : "i32.trunc_f32_u",
        I32TruncF64S : [0xaa] : "i32.trunc_f64_s",
        I32TruncF64U : [0xab] : "i32.trunc_f64_u",
        I64ExtendI32S : [0xac] : "i64.extend_i32_s",
        I64ExtendI32U : [0xad] : "i64.extend_i32_u",
        I64TruncF32S : [0xae] : "i64.trunc_f32_s",
        I64TruncF32U : [0xaf] : "i64.trunc_f32_u",
        I64TruncF64S : [0xb0] : "i64.trunc_f64_s",
        I64TruncF64U : [0xb1] : "i64.trunc_f64_u",
        F32ConvertI32S : [0xb2] : "f32.convert_i32_s",
        F32ConvertI32U : [0xb3] : "f32.convert_i32_u",
        F32ConvertI64S : [0xb4] : "f32.convert_i64_s",
        F32ConvertI64U : [0xb5] : "f32.convert_i64_u",
        F32DemoteF64 : [0xb6] : "f32.demote_f64",
        F64ConvertI32S : [0xb7] : "f64.convert_i32_s",
        F64ConvertI32U : [0xb8] : "f64.convert_i32_u",
        F64ConvertI64S : [0xb9] : "f64.convert_i64_s",
        F64ConvertI64U : [0xba] : "f64.convert_i64_u",
        F64PromoteF32 : [0xbb] : "f64.promote_f32",
        I32ReinterpretF32 : [0xbc] : "i32.reinterpret_f32",
        I64ReinterpretF64 : [0xbd] : "i64.reinterpret_f64",
        F32ReinterpretI32 : [0xbe] : "f32.reinterpret_i32",
        F64ReinterpretI64 : [0xbf] : "f64.reinterpret_i64",

        // non-trapping float to int
        I32TruncSatF32S : [0xfc, 0x00] : "i32.trunc_sat_f32_s",
        I32TruncSatF32U : [0xfc, 0x01] : "i32.trunc_sat_f32_u",
        I32TruncSatF64S : [0xfc, 0x02] : "i32.trunc_sat_f64_s",
        I32TruncSatF64U : [0xfc, 0x03] : "i32.trunc_sat_f64_u",
        I64TruncSatF32S : [0xfc, 0x04] : "i64.trunc_sat_f32_s",
        I64TruncSatF32U : [0xfc, 0x05] : "i64.trunc_sat_f32_u",
        I64TruncSatF64S : [0xfc, 0x06] : "i64.trunc_sat_f64_s",
        I64TruncSatF64U : [0xfc, 0x07] : "i64.trunc_sat_f64_u",

        // sign extension proposal
        I32Extend8S : [0xc0] : "i32.extend8_s",
        I32Extend16S : [0xc1] : "i32.extend16_s",
        I64Extend8S : [0xc2] : "i64.extend8_s",
        I64Extend16S : [0xc3] : "i64.extend16_s",
        I64Extend32S : [0xc4] : "i64.extend32_s",

        // atomics proposal
        MemoryAtomicNotify(MemArg<4>) : [0xfe, 0x00] : "memory.atomic.notify",
        MemoryAtomicWait32(MemArg<4>) : [0xfe, 0x01] : "memory.atomic.wait32",
        MemoryAtomicWait64(MemArg<8>) : [0xfe, 0x02] : "memory.atomic.wait64",
        AtomicFence : [0xfe, 0x03, 0x00] : "atomic.fence",

        I32AtomicLoad(MemArg<4>) : [0xfe, 0x10] : "i32.atomic.load",
        I64AtomicLoad(MemArg<8>) : [0xfe, 0x11] : "i64.atomic.load",
        I32AtomicLoad8u(MemArg<1>) : [0xfe, 0x12] : "i32.atomic.load8_u",
        I32AtomicLoad16u(MemArg<2>) : [0xfe, 0x13] : "i32.atomic.load16_u",
        I64AtomicLoad8u(MemArg<1>) : [0xfe, 0x14] : "i64.atomic.load8_u",
        I64AtomicLoad16u(MemArg<2>) : [0xfe, 0x15] : "i64.atomic.load16_u",
        I64AtomicLoad32u(MemArg<4>) : [0xfe, 0x16] : "i64.atomic.load32_u",
        I32AtomicStore(MemArg<4>) : [0xfe, 0x17] : "i32.atomic.store",
        I64AtomicStore(MemArg<8>) : [0xfe, 0x18] : "i64.atomic.store",
        I32AtomicStore8(MemArg<1>) : [0xfe, 0x19] : "i32.atomic.store8",
        I32AtomicStore16(MemArg<2>) : [0xfe, 0x1a] : "i32.atomic.store16",
        I64AtomicStore8(MemArg<1>) : [0xfe, 0x1b] : "i64.atomic.store8",
        I64AtomicStore16(MemArg<2>) : [0xfe, 0x1c] : "i64.atomic.store16",
        I64AtomicStore32(MemArg<4>) : [0xfe, 0x1d] : "i64.atomic.store32",

        I32AtomicRmwAdd(MemArg<4>) : [0xfe, 0x1e] : "i32.atomic.rmw.add",
        I64AtomicRmwAdd(MemArg<8>) : [0xfe, 0x1f] : "i64.atomic.rmw.add",
        I32AtomicRmw8AddU(MemArg<1>) : [0xfe, 0x20] : "i32.atomic.rmw8.add_u",
        I32AtomicRmw16AddU(MemArg<2>) : [0xfe, 0x21] : "i32.atomic.rmw16.add_u",
        I64AtomicRmw8AddU(MemArg<1>) : [0xfe, 0x22] : "i64.atomic.rmw8.add_u",
        I64AtomicRmw16AddU(MemArg<2>) : [0xfe, 0x23] : "i64.atomic.rmw16.add_u",
        I64AtomicRmw32AddU(MemArg<4>) : [0xfe, 0x24] : "i64.atomic.rmw32.add_u",

        I32AtomicRmwSub(MemArg<4>) : [0xfe, 0x25] : "i32.atomic.rmw.sub",
        I64AtomicRmwSub(MemArg<8>) : [0xfe, 0x26] : "i64.atomic.rmw.sub",
        I32AtomicRmw8SubU(MemArg<1>) : [0xfe, 0x27] : "i32.atomic.rmw8.sub_u",
        I32AtomicRmw16SubU(MemArg<2>) : [0xfe, 0x28] : "i32.atomic.rmw16.sub_u",
        I64AtomicRmw8SubU(MemArg<1>) : [0xfe, 0x29] : "i64.atomic.rmw8.sub_u",
        I64AtomicRmw16SubU(MemArg<2>) : [0xfe, 0x2a] : "i64.atomic.rmw16.sub_u",
        I64AtomicRmw32SubU(MemArg<4>) : [0xfe, 0x2b] : "i64.atomic.rmw32.sub_u",

        I32AtomicRmwAnd(MemArg<4>) : [0xfe, 0x2c] : "i32.atomic.rmw.and",
        I64AtomicRmwAnd(MemArg<8>) : [0xfe, 0x2d] : "i64.atomic.rmw.and",
        I32AtomicRmw8AndU(MemArg<1>) : [0xfe, 0x2e] : "i32.atomic.rmw8.and_u",
        I32AtomicRmw16AndU(MemArg<2>) : [0xfe, 0x2f] : "i32.atomic.rmw16.and_u",
        I64AtomicRmw8AndU(MemArg<1>) : [0xfe, 0x30] : "i64.atomic.rmw8.and_u",
        I64AtomicRmw16AndU(MemArg<2>) : [0xfe, 0x31] : "i64.atomic.rmw16.and_u",
        I64AtomicRmw32AndU(MemArg<4>) : [0xfe, 0x32] : "i64.atomic.rmw32.and_u",

        I32AtomicRmwOr(MemArg<4>) : [0xfe, 0x33] : "i32.atomic.rmw.or",
        I64AtomicRmwOr(MemArg<8>) : [0xfe, 0x34] : "i64.atomic.rmw.or",
        I32AtomicRmw8OrU(MemArg<1>) : [0xfe, 0x35] : "i32.atomic.rmw8.or_u",
        I32AtomicRmw16OrU(MemArg<2>) : [0xfe, 0x36] : "i32.atomic.rmw16.or_u",
        I64AtomicRmw8OrU(MemArg<1>) : [0xfe, 0x37] : "i64.atomic.rmw8.or_u",
        I64AtomicRmw16OrU(MemArg<2>) : [0xfe, 0x38] : "i64.atomic.rmw16.or_u",
        I64AtomicRmw32OrU(MemArg<4>) : [0xfe, 0x39] : "i64.atomic.rmw32.or_u",

        I32AtomicRmwXor(MemArg<4>) : [0xfe, 0x3a] : "i32.atomic.rmw.xor",
        I64AtomicRmwXor(MemArg<8>) : [0xfe, 0x3b] : "i64.atomic.rmw.xor",
        I32AtomicRmw8XorU(MemArg<1>) : [0xfe, 0x3c] : "i32.atomic.rmw8.xor_u",
        I32AtomicRmw16XorU(MemArg<2>) : [0xfe, 0x3d] : "i32.atomic.rmw16.xor_u",
        I64AtomicRmw8XorU(MemArg<1>) : [0xfe, 0x3e] : "i64.atomic.rmw8.xor_u",
        I64AtomicRmw16XorU(MemArg<2>) : [0xfe, 0x3f] : "i64.atomic.rmw16.xor_u",
        I64AtomicRmw32XorU(MemArg<4>) : [0xfe, 0x40] : "i64.atomic.rmw32.xor_u",

        I32AtomicRmwXchg(MemArg<4>) : [0xfe, 0x41] : "i32.atomic.rmw.xchg",
        I64AtomicRmwXchg(MemArg<8>) : [0xfe, 0x42] : "i64.atomic.rmw.xchg",
        I32AtomicRmw8XchgU(MemArg<1>) : [0xfe, 0x43] : "i32.atomic.rmw8.xchg_u",
        I32AtomicRmw16XchgU(MemArg<2>) : [0xfe, 0x44] : "i32.atomic.rmw16.xchg_u",
        I64AtomicRmw8XchgU(MemArg<1>) : [0xfe, 0x45] : "i64.atomic.rmw8.xchg_u",
        I64AtomicRmw16XchgU(MemArg<2>) : [0xfe, 0x46] : "i64.atomic.rmw16.xchg_u",
        I64AtomicRmw32XchgU(MemArg<4>) : [0xfe, 0x47] : "i64.atomic.rmw32.xchg_u",

        I32AtomicRmwCmpxchg(MemArg<4>) : [0xfe, 0x48] : "i32.atomic.rmw.cmpxchg",
        I64AtomicRmwCmpxchg(MemArg<8>) : [0xfe, 0x49] : "i64.atomic.rmw.cmpxchg",
        I32AtomicRmw8CmpxchgU(MemArg<1>) : [0xfe, 0x4a] : "i32.atomic.rmw8.cmpxchg_u",
        I32AtomicRmw16CmpxchgU(MemArg<2>) : [0xfe, 0x4b] : "i32.atomic.rmw16.cmpxchg_u",
        I64AtomicRmw8CmpxchgU(MemArg<1>) : [0xfe, 0x4c] : "i64.atomic.rmw8.cmpxchg_u",
        I64AtomicRmw16CmpxchgU(MemArg<2>) : [0xfe, 0x4d] : "i64.atomic.rmw16.cmpxchg_u",
        I64AtomicRmw32CmpxchgU(MemArg<4>) : [0xfe, 0x4e] : "i64.atomic.rmw32.cmpxchg_u",

        // proposal: shared-everything-threads
        GlobalAtomicGet(Ordered<Index<'a>>) : [0xfe, 0x4f] : "global.atomic.get",
        GlobalAtomicSet(Ordered<Index<'a>>) : [0xfe, 0x50] : "global.atomic.set",
        GlobalAtomicRmwAdd(Ordered<Index<'a>>) : [0xfe, 0x51] : "global.atomic.rmw.add",
        GlobalAtomicRmwSub(Ordered<Index<'a>>) : [0xfe, 0x52] : "global.atomic.rmw.sub",
        GlobalAtomicRmwAnd(Ordered<Index<'a>>) : [0xfe, 0x53] : "global.atomic.rmw.and",
        GlobalAtomicRmwOr(Ordered<Index<'a>>) : [0xfe, 0x54] : "global.atomic.rmw.or",
        GlobalAtomicRmwXor(Ordered<Index<'a>>) : [0xfe, 0x55] : "global.atomic.rmw.xor",
        GlobalAtomicRmwXchg(Ordered<Index<'a>>) : [0xfe, 0x56] : "global.atomic.rmw.xchg",
        GlobalAtomicRmwCmpxchg(Ordered<Index<'a>>) : [0xfe, 0x57] : "global.atomic.rmw.cmpxchg",
        TableAtomicGet(Ordered<TableArg<'a>>) : [0xfe, 0x58] : "table.atomic.get",
        TableAtomicSet(Ordered<TableArg<'a>>) : [0xfe, 0x59] : "table.atomic.set",
        TableAtomicRmwXchg(Ordered<TableArg<'a>>) : [0xfe, 0x5a] : "table.atomic.rmw.xchg",
        TableAtomicRmwCmpxchg(Ordered<TableArg<'a>>) : [0xfe, 0x5b] : "table.atomic.rmw.cmpxchg",
        StructAtomicGet(Ordered<StructAccess<'a>>) : [0xfe, 0x5c] : "struct.atomic.get",
        StructAtomicGetS(Ordered<StructAccess<'a>>) : [0xfe, 0x5d] : "struct.atomic.get_s",
        StructAtomicGetU(Ordered<StructAccess<'a>>) : [0xfe, 0x5e] : "struct.atomic.get_u",
        StructAtomicSet(Ordered<StructAccess<'a>>) : [0xfe, 0x5f] : "struct.atomic.set",
        StructAtomicRmwAdd(Ordered<StructAccess<'a>>) : [0xfe, 0x60] : "struct.atomic.rmw.add",
        StructAtomicRmwSub(Ordered<StructAccess<'a>>) : [0xfe, 0x61] : "struct.atomic.rmw.sub",
        StructAtomicRmwAnd(Ordered<StructAccess<'a>>) : [0xfe, 0x62] : "struct.atomic.rmw.and",
        StructAtomicRmwOr(Ordered<StructAccess<'a>>) : [0xfe, 0x63] : "struct.atomic.rmw.or",
        StructAtomicRmwXor(Ordered<StructAccess<'a>>) : [0xfe, 0x64] : "struct.atomic.rmw.xor",
        StructAtomicRmwXchg(Ordered<StructAccess<'a>>) : [0xfe, 0x65] : "struct.atomic.rmw.xchg",
        StructAtomicRmwCmpxchg(Ordered<StructAccess<'a>>) : [0xfe, 0x66] : "struct.atomic.rmw.cmpxchg",
        ArrayAtomicGet(Ordered<Index<'a>>) : [0xfe, 0x67] : "array.atomic.get",
        ArrayAtomicGetS(Ordered<Index<'a>>) : [0xfe, 0x68] : "array.atomic.get_s",
        ArrayAtomicGetU(Ordered<Index<'a>>) : [0xfe, 0x69] : "array.atomic.get_u",
        ArrayAtomicSet(Ordered<Index<'a>>) : [0xfe, 0x6a] : "array.atomic.set",
        ArrayAtomicRmwAdd(Ordered<Index<'a>>) : [0xfe, 0x6b] : "array.atomic.rmw.add",
        ArrayAtomicRmwSub(Ordered<Index<'a>>) : [0xfe, 0x6c] : "array.atomic.rmw.sub",
        ArrayAtomicRmwAnd(Ordered<Index<'a>>) : [0xfe, 0x6d] : "array.atomic.rmw.and",
        ArrayAtomicRmwOr(Ordered<Index<'a>>) : [0xfe, 0x6e] : "array.atomic.rmw.or",
        ArrayAtomicRmwXor(Ordered<Index<'a>>) : [0xfe, 0x6f] : "array.atomic.rmw.xor",
        ArrayAtomicRmwXchg(Ordered<Index<'a>>) : [0xfe, 0x70] : "array.atomic.rmw.xchg",
        ArrayAtomicRmwCmpxchg(Ordered<Index<'a>>) : [0xfe, 0x71] : "array.atomic.rmw.cmpxchg",
        RefI31Shared : [0xfe, 0x72] : "ref.i31_shared",

        // proposal: simd
        //
        // https://webassembly.github.io/simd/core/binary/instructions.html
        V128Load(MemArg<16>) : [0xfd, 0] : "v128.load",
        V128Load8x8S(MemArg<8>) : [0xfd, 1] : "v128.load8x8_s",
        V128Load8x8U(MemArg<8>) : [0xfd, 2] : "v128.load8x8_u",
        V128Load16x4S(MemArg<8>) : [0xfd, 3] : "v128.load16x4_s",
        V128Load16x4U(MemArg<8>) : [0xfd, 4] : "v128.load16x4_u",
        V128Load32x2S(MemArg<8>) : [0xfd, 5] : "v128.load32x2_s",
        V128Load32x2U(MemArg<8>) : [0xfd, 6] : "v128.load32x2_u",
        V128Load8Splat(MemArg<1>) : [0xfd, 7] : "v128.load8_splat",
        V128Load16Splat(MemArg<2>) : [0xfd, 8] : "v128.load16_splat",
        V128Load32Splat(MemArg<4>) : [0xfd, 9] : "v128.load32_splat",
        V128Load64Splat(MemArg<8>) : [0xfd, 10] : "v128.load64_splat",
        V128Load32Zero(MemArg<4>) : [0xfd, 92] : "v128.load32_zero",
        V128Load64Zero(MemArg<8>) : [0xfd, 93] : "v128.load64_zero",
        V128Store(MemArg<16>) : [0xfd, 11] : "v128.store",

        V128Load8Lane(LoadOrStoreLane<1>) : [0xfd, 84] : "v128.load8_lane",
        V128Load16Lane(LoadOrStoreLane<2>) : [0xfd, 85] : "v128.load16_lane",
        V128Load32Lane(LoadOrStoreLane<4>) : [0xfd, 86] : "v128.load32_lane",
        V128Load64Lane(LoadOrStoreLane<8>): [0xfd, 87] : "v128.load64_lane",
        V128Store8Lane(LoadOrStoreLane<1>) : [0xfd, 88] : "v128.store8_lane",
        V128Store16Lane(LoadOrStoreLane<2>) : [0xfd, 89] : "v128.store16_lane",
        V128Store32Lane(LoadOrStoreLane<4>) : [0xfd, 90] : "v128.store32_lane",
        V128Store64Lane(LoadOrStoreLane<8>) : [0xfd, 91] : "v128.store64_lane",
        V128TLoad(MemArg<16>) : [0xfa, 0xfd, 0] : "v128.tload",
        V128TLoad8x8S(MemArg<8>) : [0xfa, 0xfd, 1] : "v128.tload8x8_s",
        V128TLoad8x8U(MemArg<8>) : [0xfa, 0xfd, 2] : "v128.tload8x8_u",
        V128TLoad16x4S(MemArg<8>) : [0xfa, 0xfd, 3] : "v128.tload16x4_s",
        V128TLoad16x4U(MemArg<8>) : [0xfa, 0xfd, 4] : "v128.tload16x4_u",
        V128TLoad32x2S(MemArg<8>) : [0xfa, 0xfd, 5] : "v128.tload32x2_s",
        V128TLoad32x2U(MemArg<8>) : [0xfa, 0xfd, 6] : "v128.tload32x2_u",
        V128TLoad8Splat(MemArg<1>) : [0xfa, 0xfd, 7] : "v128.tload8_splat",
        V128TLoad16Splat(MemArg<2>) : [0xfa, 0xfd, 8] : "v128.tload16_splat",
        V128TLoad32Splat(MemArg<4>) : [0xfa, 0xfd, 9] : "v128.tload32_splat",
        V128TLoad64Splat(MemArg<8>) : [0xfa, 0xfd, 10] : "v128.tload64_splat",
        V128TLoad32Zero(MemArg<4>) : [0xfa, 0xfd, 92] : "v128.tload32_zero",
        V128TLoad64Zero(MemArg<8>) : [0xfa, 0xfd, 93] : "v128.tload64_zero",
        V128TStore(MemArg<16>) : [0xfa, 0xfd, 11] : "v128.tstore",

        V128TLoad8Lane(LoadOrStoreLane<1>) : [0xfa, 0xfd, 84] : "v128.tload8_lane",
        V128TLoad16Lane(LoadOrStoreLane<2>) : [0xfa, 0xfd, 85] : "v128.tload16_lane",
        V128TLoad32Lane(LoadOrStoreLane<4>) : [0xfa, 0xfd, 86] : "v128.tload32_lane",
        V128TLoad64Lane(LoadOrStoreLane<8>): [0xfa, 0xfd, 87] : "v128.tload64_lane",
        V128TStore8Lane(LoadOrStoreLane<1>) : [0xfa, 0xfd, 88] : "v128.tstore8_lane",
        V128TStore16Lane(LoadOrStoreLane<2>) : [0xfa, 0xfd, 89] : "v128.tstore16_lane",
        V128TStore32Lane(LoadOrStoreLane<4>) : [0xfa, 0xfd, 90] : "v128.tstore32_lane",
        V128TStore64Lane(LoadOrStoreLane<8>) : [0xfa, 0xfd, 91] : "v128.tstore64_lane",

        V128Const(V128Const) : [0xfd, 12] : "v128.const",
        I8x16Shuffle(I8x16Shuffle) : [0xfd, 13] : "i8x16.shuffle",

        I8x16ExtractLaneS(LaneArg) : [0xfd, 21] : "i8x16.extract_lane_s",
        I8x16ExtractLaneU(LaneArg) : [0xfd, 22] : "i8x16.extract_lane_u",
        I8x16ReplaceLane(LaneArg) : [0xfd, 23] : "i8x16.replace_lane",
        I16x8ExtractLaneS(LaneArg) : [0xfd, 24] : "i16x8.extract_lane_s",
        I16x8ExtractLaneU(LaneArg) : [0xfd, 25] : "i16x8.extract_lane_u",
        I16x8ReplaceLane(LaneArg) : [0xfd, 26] : "i16x8.replace_lane",
        I32x4ExtractLane(LaneArg) : [0xfd, 27] : "i32x4.extract_lane",
        I32x4ReplaceLane(LaneArg) : [0xfd, 28] : "i32x4.replace_lane",
        I64x2ExtractLane(LaneArg) : [0xfd, 29] : "i64x2.extract_lane",
        I64x2ReplaceLane(LaneArg) : [0xfd, 30] : "i64x2.replace_lane",
        F32x4ExtractLane(LaneArg) : [0xfd, 31] : "f32x4.extract_lane",
        F32x4ReplaceLane(LaneArg) : [0xfd, 32] : "f32x4.replace_lane",
        F64x2ExtractLane(LaneArg) : [0xfd, 33] : "f64x2.extract_lane",
        F64x2ReplaceLane(LaneArg) : [0xfd, 34] : "f64x2.replace_lane",

        I8x16Swizzle : [0xfd, 14] : "i8x16.swizzle",
        I8x16Splat : [0xfd, 15] : "i8x16.splat",
        I16x8Splat : [0xfd, 16] : "i16x8.splat",
        I32x4Splat : [0xfd, 17] : "i32x4.splat",
        I64x2Splat : [0xfd, 18] : "i64x2.splat",
        F32x4Splat : [0xfd, 19] : "f32x4.splat",
        F64x2Splat : [0xfd, 20] : "f64x2.splat",

        I8x16Eq : [0xfd, 35] : "i8x16.eq",
        I8x16Ne : [0xfd, 36] : "i8x16.ne",
        I8x16LtS : [0xfd, 37] : "i8x16.lt_s",
        I8x16LtU : [0xfd, 38] : "i8x16.lt_u",
        I8x16GtS : [0xfd, 39] : "i8x16.gt_s",
        I8x16GtU : [0xfd, 40] : "i8x16.gt_u",
        I8x16LeS : [0xfd, 41] : "i8x16.le_s",
        I8x16LeU : [0xfd, 42] : "i8x16.le_u",
        I8x16GeS : [0xfd, 43] : "i8x16.ge_s",
        I8x16GeU : [0xfd, 44] : "i8x16.ge_u",

        I16x8Eq : [0xfd, 45] : "i16x8.eq",
        I16x8Ne : [0xfd, 46] : "i16x8.ne",
        I16x8LtS : [0xfd, 47] : "i16x8.lt_s",
        I16x8LtU : [0xfd, 48] : "i16x8.lt_u",
        I16x8GtS : [0xfd, 49] : "i16x8.gt_s",
        I16x8GtU : [0xfd, 50] : "i16x8.gt_u",
        I16x8LeS : [0xfd, 51] : "i16x8.le_s",
        I16x8LeU : [0xfd, 52] : "i16x8.le_u",
        I16x8GeS : [0xfd, 53] : "i16x8.ge_s",
        I16x8GeU : [0xfd, 54] : "i16x8.ge_u",

        I32x4Eq : [0xfd, 55] : "i32x4.eq",
        I32x4Ne : [0xfd, 56] : "i32x4.ne",
        I32x4LtS : [0xfd, 57] : "i32x4.lt_s",
        I32x4LtU : [0xfd, 58] : "i32x4.lt_u",
        I32x4GtS : [0xfd, 59] : "i32x4.gt_s",
        I32x4GtU : [0xfd, 60] : "i32x4.gt_u",
        I32x4LeS : [0xfd, 61] : "i32x4.le_s",
        I32x4LeU : [0xfd, 62] : "i32x4.le_u",
        I32x4GeS : [0xfd, 63] : "i32x4.ge_s",
        I32x4GeU : [0xfd, 64] : "i32x4.ge_u",

        I64x2Eq : [0xfd, 214] : "i64x2.eq",
        I64x2Ne : [0xfd, 215] : "i64x2.ne",
        I64x2LtS : [0xfd, 216] : "i64x2.lt_s",
        I64x2GtS : [0xfd, 217] : "i64x2.gt_s",
        I64x2LeS : [0xfd, 218] : "i64x2.le_s",
        I64x2GeS : [0xfd, 219] : "i64x2.ge_s",

        F32x4Eq : [0xfd, 65] : "f32x4.eq",
        F32x4Ne : [0xfd, 66] : "f32x4.ne",
        F32x4Lt : [0xfd, 67] : "f32x4.lt",
        F32x4Gt : [0xfd, 68] : "f32x4.gt",
        F32x4Le : [0xfd, 69] : "f32x4.le",
        F32x4Ge : [0xfd, 70] : "f32x4.ge",

        F64x2Eq : [0xfd, 71] : "f64x2.eq",
        F64x2Ne : [0xfd, 72] : "f64x2.ne",
        F64x2Lt : [0xfd, 73] : "f64x2.lt",
        F64x2Gt : [0xfd, 74] : "f64x2.gt",
        F64x2Le : [0xfd, 75] : "f64x2.le",
        F64x2Ge : [0xfd, 76] : "f64x2.ge",

        V128Not : [0xfd, 77] : "v128.not",
        V128And : [0xfd, 78] : "v128.and",
        V128Andnot : [0xfd, 79] : "v128.andnot",
        V128Or : [0xfd, 80] : "v128.or",
        V128Xor : [0xfd, 81] : "v128.xor",
        V128Bitselect : [0xfd, 82] : "v128.bitselect",
        V128AnyTrue : [0xfd, 83] : "v128.any_true",

        I8x16Abs : [0xfd, 96] : "i8x16.abs",
        I8x16Neg : [0xfd, 97] : "i8x16.neg",
        I8x16Popcnt : [0xfd, 98] : "i8x16.popcnt",
        I8x16AllTrue : [0xfd, 99] : "i8x16.all_true",
        I8x16Bitmask : [0xfd, 100] : "i8x16.bitmask",
        I8x16NarrowI16x8S : [0xfd, 101] : "i8x16.narrow_i16x8_s",
        I8x16NarrowI16x8U : [0xfd, 102] : "i8x16.narrow_i16x8_u",
        I8x16Shl : [0xfd, 107] : "i8x16.shl",
        I8x16ShrS : [0xfd, 108] : "i8x16.shr_s",
        I8x16ShrU : [0xfd, 109] : "i8x16.shr_u",
        I8x16Add : [0xfd, 110] : "i8x16.add",
        I8x16AddSatS : [0xfd, 111] : "i8x16.add_sat_s",
        I8x16AddSatU : [0xfd, 112] : "i8x16.add_sat_u",
        I8x16Sub : [0xfd, 113] : "i8x16.sub",
        I8x16SubSatS : [0xfd, 114] : "i8x16.sub_sat_s",
        I8x16SubSatU : [0xfd, 115] : "i8x16.sub_sat_u",
        I8x16MinS : [0xfd, 118] : "i8x16.min_s",
        I8x16MinU : [0xfd, 119] : "i8x16.min_u",
        I8x16MaxS : [0xfd, 120] : "i8x16.max_s",
        I8x16MaxU : [0xfd, 121] : "i8x16.max_u",
        I8x16AvgrU : [0xfd, 123] : "i8x16.avgr_u",

        I16x8ExtAddPairwiseI8x16S : [0xfd, 124] : "i16x8.extadd_pairwise_i8x16_s",
        I16x8ExtAddPairwiseI8x16U : [0xfd, 125] : "i16x8.extadd_pairwise_i8x16_u",
        I16x8Abs : [0xfd, 128] : "i16x8.abs",
        I16x8Neg : [0xfd, 129] : "i16x8.neg",
        I16x8Q15MulrSatS : [0xfd, 130] : "i16x8.q15mulr_sat_s",
        I16x8AllTrue : [0xfd, 131] : "i16x8.all_true",
        I16x8Bitmask : [0xfd, 132] : "i16x8.bitmask",
        I16x8NarrowI32x4S : [0xfd, 133] : "i16x8.narrow_i32x4_s",
        I16x8NarrowI32x4U : [0xfd, 134] : "i16x8.narrow_i32x4_u",
        I16x8ExtendLowI8x16S : [0xfd, 135] : "i16x8.extend_low_i8x16_s",
        I16x8ExtendHighI8x16S : [0xfd, 136] : "i16x8.extend_high_i8x16_s",
        I16x8ExtendLowI8x16U : [0xfd, 137] : "i16x8.extend_low_i8x16_u",
        I16x8ExtendHighI8x16u : [0xfd, 138] : "i16x8.extend_high_i8x16_u",
        I16x8Shl : [0xfd, 139] : "i16x8.shl",
        I16x8ShrS : [0xfd, 140] : "i16x8.shr_s",
        I16x8ShrU : [0xfd, 141] : "i16x8.shr_u",
        I16x8Add : [0xfd, 142] : "i16x8.add",
        I16x8AddSatS : [0xfd, 143] : "i16x8.add_sat_s",
        I16x8AddSatU : [0xfd, 144] : "i16x8.add_sat_u",
        I16x8Sub : [0xfd, 145] : "i16x8.sub",
        I16x8SubSatS : [0xfd, 146] : "i16x8.sub_sat_s",
        I16x8SubSatU : [0xfd, 147] : "i16x8.sub_sat_u",
        I16x8Mul : [0xfd, 149] : "i16x8.mul",
        I16x8MinS : [0xfd, 150] : "i16x8.min_s",
        I16x8MinU : [0xfd, 151] : "i16x8.min_u",
        I16x8MaxS : [0xfd, 152] : "i16x8.max_s",
        I16x8MaxU : [0xfd, 153] : "i16x8.max_u",
        I16x8AvgrU : [0xfd, 155] : "i16x8.avgr_u",
        I16x8ExtMulLowI8x16S : [0xfd, 156] : "i16x8.extmul_low_i8x16_s",
        I16x8ExtMulHighI8x16S : [0xfd, 157] : "i16x8.extmul_high_i8x16_s",
        I16x8ExtMulLowI8x16U : [0xfd, 158] : "i16x8.extmul_low_i8x16_u",
        I16x8ExtMulHighI8x16U : [0xfd, 159] : "i16x8.extmul_high_i8x16_u",

        I32x4ExtAddPairwiseI16x8S : [0xfd, 126] : "i32x4.extadd_pairwise_i16x8_s",
        I32x4ExtAddPairwiseI16x8U : [0xfd, 127] : "i32x4.extadd_pairwise_i16x8_u",
        I32x4Abs : [0xfd, 160] : "i32x4.abs",
        I32x4Neg : [0xfd, 161] : "i32x4.neg",
        I32x4AllTrue : [0xfd, 163] : "i32x4.all_true",
        I32x4Bitmask : [0xfd, 164] : "i32x4.bitmask",
        I32x4ExtendLowI16x8S : [0xfd, 167] : "i32x4.extend_low_i16x8_s",
        I32x4ExtendHighI16x8S : [0xfd, 168] : "i32x4.extend_high_i16x8_s",
        I32x4ExtendLowI16x8U : [0xfd, 169] : "i32x4.extend_low_i16x8_u",
        I32x4ExtendHighI16x8U : [0xfd, 170] : "i32x4.extend_high_i16x8_u",
        I32x4Shl : [0xfd, 171] : "i32x4.shl",
        I32x4ShrS : [0xfd, 172] : "i32x4.shr_s",
        I32x4ShrU : [0xfd, 173] : "i32x4.shr_u",
        I32x4Add : [0xfd, 174] : "i32x4.add",
        I32x4Sub : [0xfd, 177] : "i32x4.sub",
        I32x4Mul : [0xfd, 181] : "i32x4.mul",
        I32x4MinS : [0xfd, 182] : "i32x4.min_s",
        I32x4MinU : [0xfd, 183] : "i32x4.min_u",
        I32x4MaxS : [0xfd, 184] : "i32x4.max_s",
        I32x4MaxU : [0xfd, 185] : "i32x4.max_u",
        I32x4DotI16x8S : [0xfd, 186] : "i32x4.dot_i16x8_s",
        I32x4ExtMulLowI16x8S : [0xfd, 188] : "i32x4.extmul_low_i16x8_s",
        I32x4ExtMulHighI16x8S : [0xfd, 189] : "i32x4.extmul_high_i16x8_s",
        I32x4ExtMulLowI16x8U : [0xfd, 190] : "i32x4.extmul_low_i16x8_u",
        I32x4ExtMulHighI16x8U : [0xfd, 191] : "i32x4.extmul_high_i16x8_u",

        I64x2Abs : [0xfd, 192] : "i64x2.abs",
        I64x2Neg : [0xfd, 193] : "i64x2.neg",
        I64x2AllTrue : [0xfd, 195] : "i64x2.all_true",
        I64x2Bitmask : [0xfd, 196] : "i64x2.bitmask",
        I64x2ExtendLowI32x4S : [0xfd, 199] : "i64x2.extend_low_i32x4_s",
        I64x2ExtendHighI32x4S : [0xfd, 200] : "i64x2.extend_high_i32x4_s",
        I64x2ExtendLowI32x4U : [0xfd, 201] : "i64x2.extend_low_i32x4_u",
        I64x2ExtendHighI32x4U : [0xfd, 202] : "i64x2.extend_high_i32x4_u",
        I64x2Shl : [0xfd, 203] : "i64x2.shl",
        I64x2ShrS : [0xfd, 204] : "i64x2.shr_s",
        I64x2ShrU : [0xfd, 205] : "i64x2.shr_u",
        I64x2Add : [0xfd, 206] : "i64x2.add",
        I64x2Sub : [0xfd, 209] : "i64x2.sub",
        I64x2Mul : [0xfd, 213] : "i64x2.mul",
        I64x2ExtMulLowI32x4S : [0xfd, 220] : "i64x2.extmul_low_i32x4_s",
        I64x2ExtMulHighI32x4S : [0xfd, 221] : "i64x2.extmul_high_i32x4_s",
        I64x2ExtMulLowI32x4U : [0xfd, 222] : "i64x2.extmul_low_i32x4_u",
        I64x2ExtMulHighI32x4U : [0xfd, 223] : "i64x2.extmul_high_i32x4_u",

        F32x4Ceil : [0xfd, 103] : "f32x4.ceil",
        F32x4Floor : [0xfd, 104] : "f32x4.floor",
        F32x4Trunc : [0xfd, 105] : "f32x4.trunc",
        F32x4Nearest : [0xfd, 106] : "f32x4.nearest",
        F32x4Abs : [0xfd, 224] : "f32x4.abs",
        F32x4Neg : [0xfd, 225] : "f32x4.neg",
        F32x4Sqrt : [0xfd, 227] : "f32x4.sqrt",
        F32x4Add : [0xfd, 228] : "f32x4.add",
        F32x4Sub : [0xfd, 229] : "f32x4.sub",
        F32x4Mul : [0xfd, 230] : "f32x4.mul",
        F32x4Div : [0xfd, 231] : "f32x4.div",
        F32x4Min : [0xfd, 232] : "f32x4.min",
        F32x4Max : [0xfd, 233] : "f32x4.max",
        F32x4PMin : [0xfd, 234] : "f32x4.pmin",
        F32x4PMax : [0xfd, 235] : "f32x4.pmax",

        F64x2Ceil : [0xfd, 116] : "f64x2.ceil",
        F64x2Floor : [0xfd, 117] : "f64x2.floor",
        F64x2Trunc : [0xfd, 122] : "f64x2.trunc",
        F64x2Nearest : [0xfd, 148] : "f64x2.nearest",
        F64x2Abs : [0xfd, 236] : "f64x2.abs",
        F64x2Neg : [0xfd, 237] : "f64x2.neg",
        F64x2Sqrt : [0xfd, 239] : "f64x2.sqrt",
        F64x2Add : [0xfd, 240] : "f64x2.add",
        F64x2Sub : [0xfd, 241] : "f64x2.sub",
        F64x2Mul : [0xfd, 242] : "f64x2.mul",
        F64x2Div : [0xfd, 243] : "f64x2.div",
        F64x2Min : [0xfd, 244] : "f64x2.min",
        F64x2Max : [0xfd, 245] : "f64x2.max",
        F64x2PMin : [0xfd, 246] : "f64x2.pmin",
        F64x2PMax : [0xfd, 247] : "f64x2.pmax",

        I32x4TruncSatF32x4S : [0xfd, 248] : "i32x4.trunc_sat_f32x4_s",
        I32x4TruncSatF32x4U : [0xfd, 249] : "i32x4.trunc_sat_f32x4_u",
        F32x4ConvertI32x4S : [0xfd, 250] : "f32x4.convert_i32x4_s",
        F32x4ConvertI32x4U : [0xfd, 251] : "f32x4.convert_i32x4_u",
        I32x4TruncSatF64x2SZero : [0xfd, 252] : "i32x4.trunc_sat_f64x2_s_zero",
        I32x4TruncSatF64x2UZero : [0xfd, 253] : "i32x4.trunc_sat_f64x2_u_zero",
        F64x2ConvertLowI32x4S : [0xfd, 254] : "f64x2.convert_low_i32x4_s",
        F64x2ConvertLowI32x4U : [0xfd, 255] : "f64x2.convert_low_i32x4_u",
        F32x4DemoteF64x2Zero : [0xfd, 94] : "f32x4.demote_f64x2_zero",
        F64x2PromoteLowF32x4 : [0xfd, 95] : "f64x2.promote_low_f32x4",

        // Exception handling proposal
        ThrowRef : [0x0a] : "throw_ref",
        TryTable(TryTable<'a>) : [0x1f] : "try_table",
        Throw(Index<'a>) : [0x08] : "throw",

        // Deprecated exception handling opcodes
        Try(Box<BlockType<'a>>) : [0x06] : "try",
        Catch(Index<'a>) : [0x07] : "catch",
        Rethrow(Index<'a>) : [0x09] : "rethrow",
        Delegate(Index<'a>) : [0x18] : "delegate",
        CatchAll : [0x19] : "catch_all",

        // Relaxed SIMD proposal
        I8x16RelaxedSwizzle : [0xfd, 0x100]: "i8x16.relaxed_swizzle",
        I32x4RelaxedTruncF32x4S : [0xfd, 0x101]: "i32x4.relaxed_trunc_f32x4_s",
        I32x4RelaxedTruncF32x4U : [0xfd, 0x102]: "i32x4.relaxed_trunc_f32x4_u",
        I32x4RelaxedTruncF64x2SZero : [0xfd, 0x103]: "i32x4.relaxed_trunc_f64x2_s_zero",
        I32x4RelaxedTruncF64x2UZero : [0xfd, 0x104]: "i32x4.relaxed_trunc_f64x2_u_zero",
        F32x4RelaxedMadd : [0xfd, 0x105]: "f32x4.relaxed_madd",
        F32x4RelaxedNmadd : [0xfd, 0x106]: "f32x4.relaxed_nmadd",
        F64x2RelaxedMadd : [0xfd, 0x107]: "f64x2.relaxed_madd",
        F64x2RelaxedNmadd : [0xfd, 0x108]: "f64x2.relaxed_nmadd",
        I8x16RelaxedLaneselect : [0xfd, 0x109]: "i8x16.relaxed_laneselect",
        I16x8RelaxedLaneselect : [0xfd, 0x10A]: "i16x8.relaxed_laneselect",
        I32x4RelaxedLaneselect : [0xfd, 0x10B]: "i32x4.relaxed_laneselect",
        I64x2RelaxedLaneselect : [0xfd, 0x10C]: "i64x2.relaxed_laneselect",
        F32x4RelaxedMin : [0xfd, 0x10D]: "f32x4.relaxed_min",
        F32x4RelaxedMax : [0xfd, 0x10E]: "f32x4.relaxed_max",
        F64x2RelaxedMin : [0xfd, 0x10F]: "f64x2.relaxed_min",
        F64x2RelaxedMax : [0xfd, 0x110]: "f64x2.relaxed_max",
        I16x8RelaxedQ15mulrS: [0xfd, 0x111]: "i16x8.relaxed_q15mulr_s",
        I16x8RelaxedDotI8x16I7x16S: [0xfd, 0x112]: "i16x8.relaxed_dot_i8x16_i7x16_s",
        I32x4RelaxedDotI8x16I7x16AddS: [0xfd, 0x113]: "i32x4.relaxed_dot_i8x16_i7x16_add_s",

        // Stack switching proposal
        ContNew(Index<'a>)             : [0xe0] : "cont.new",
        ContBind(ContBind<'a>)         : [0xe1] : "cont.bind",
        Suspend(Index<'a>)             : [0xe2] : "suspend",
        Resume(Resume<'a>)             : [0xe3] : "resume",
        ResumeThrow(ResumeThrow<'a>)   : [0xe4] : "resume_throw",
        ResumeThrowRef(ResumeThrowRef<'a>) : [0xe5] : "resume_throw_ref",
        Switch(Switch<'a>)             : [0xe6] : "switch",

        // Wide arithmetic proposal
        I64Add128   : [0xfc, 19] : "i64.add128",
        I64Sub128   : [0xfc, 20] : "i64.sub128",
        I64MulWideS : [0xfc, 21] : "i64.mul_wide_s",
        I64MulWideU : [0xfc, 22] : "i64.mul_wide_u",

        // Custom descriptors
        StructNewDesc(Index<'a>) : [0xfb, 32] : "struct.new_desc",
        StructNewDefaultDesc(Index<'a>) : [0xfb, 33] : "struct.new_default_desc",
        RefGetDesc(Index<'a>): [0xfb, 34] : "ref.get_desc",
        RefCastDescEq(RefCastDescEq<'a>) : [] : "ref.cast_desc_eq",
        BrOnCastDescEq(Box<BrOnCastDescEq<'a>>) : [] : "br_on_cast_desc_eq",
        BrOnCastDescEqFail(Box<BrOnCastDescEqFail<'a>>) : [] : "br_on_cast_desc_eq_fail",
    }
}

// As shown in #1095 the size of this variant is somewhat performance-sensitive
// since big `*.wat` files will have a lot of these. This is a small ratchet to
// make sure that this enum doesn't become larger than it already is, although
// ideally it also wouldn't be as large as it is now.
#[test]
fn assert_instruction_not_too_large() {
    let size = std::mem::size_of::<Instruction<'_>>();
    let pointer = std::mem::size_of::<u64>();
    assert!(size <= pointer * 11);
}

impl<'a> Instruction<'a> {
    pub(crate) fn needs_data_count(&self) -> bool {
        match self {
            Instruction::MemoryInit(_)
            | Instruction::DataDrop(_)
            | Instruction::TMemoryInit(_)
            | Instruction::TDataDrop(_)
            | Instruction::ArrayNewData(_)
            | Instruction::TArrayNewData(_)
            | Instruction::ArrayInitData(_)
            | Instruction::TArrayInitData(_) => true,
            _ => false,
        }
    }
}

/// Extra information associated with block-related instructions.
///
/// This is used to label blocks and also annotate what types are expected for
/// the block.
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct BlockType<'a> {
    pub label: Option<Id<'a>>,
    pub label_name: Option<NameAnnotation<'a>>,
    pub ty: TypeUse<'a, FunctionType<'a>>,
}

impl<'a> Parse<'a> for BlockType<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(BlockType {
            label: parser.parse()?,
            label_name: parser.parse()?,
            ty: parser
                .parse::<TypeUse<'a, FunctionTypeNoNames<'a>>>()?
                .into(),
        })
    }
}

/// Extra information associated with the cont.bind instruction
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct ContBind<'a> {
    pub argument_index: Index<'a>,
    pub result_index: Index<'a>,
}

impl<'a> Parse<'a> for ContBind<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ContBind {
            argument_index: parser.parse()?,
            result_index: parser.parse()?,
        })
    }
}

/// Extra information associated with the resume instruction
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct Resume<'a> {
    pub type_index: Index<'a>,
    pub table: ResumeTable<'a>,
}

impl<'a> Parse<'a> for Resume<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(Resume {
            type_index: parser.parse()?,
            table: parser.parse()?,
        })
    }
}

/// Extra information associated with the resume_throw instruction
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct ResumeThrow<'a> {
    pub type_index: Index<'a>,
    pub tag_index: Index<'a>,
    pub table: ResumeTable<'a>,
}

impl<'a> Parse<'a> for ResumeThrow<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ResumeThrow {
            type_index: parser.parse()?,
            tag_index: parser.parse()?,
            table: parser.parse()?,
        })
    }
}

/// Extra information associated with the resume_throw_ref instruction
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct ResumeThrowRef<'a> {
    pub type_index: Index<'a>,
    pub table: ResumeTable<'a>,
}

impl<'a> Parse<'a> for ResumeThrowRef<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ResumeThrowRef {
            type_index: parser.parse()?,
            table: parser.parse()?,
        })
    }
}

/// Extra information associated with the switch instruction
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct Switch<'a> {
    pub type_index: Index<'a>,
    pub tag_index: Index<'a>,
}

impl<'a> Parse<'a> for Switch<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(Switch {
            type_index: parser.parse()?,
            tag_index: parser.parse()?,
        })
    }
}

/// A representation of resume tables
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct ResumeTable<'a> {
    pub handlers: Vec<Handle<'a>>,
}

/// A representation of resume table entries
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub enum Handle<'a> {
    OnLabel { tag: Index<'a>, label: Index<'a> },
    OnSwitch { tag: Index<'a> },
}

impl<'a> Parse<'a> for ResumeTable<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let mut handlers = Vec::new();
        while parser.peek::<LParen>()? && parser.peek2::<kw::on>()? {
            handlers.push(parser.parens(|p| {
                p.parse::<kw::on>()?;
                let tag: Index<'a> = p.parse()?;
                if p.peek::<kw::switch>()? {
                    p.parse::<kw::switch>()?;
                    Ok(Handle::OnSwitch { tag })
                } else {
                    Ok(Handle::OnLabel {
                        tag,
                        label: p.parse()?,
                    })
                }
            })?);
        }
        Ok(ResumeTable { handlers })
    }
}

#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct TryTable<'a> {
    pub block: Box<BlockType<'a>>,
    pub catches: Vec<TryTableCatch<'a>>,
}

impl<'a> Parse<'a> for TryTable<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let block = parser.parse()?;

        let mut catches = Vec::new();
        while parser.peek::<LParen>()?
            && (parser.peek2::<kw::catch>()?
                || parser.peek2::<kw::catch_ref>()?
                || parser.peek2::<kw::catch_all>()?
                || parser.peek2::<kw::catch_all_ref>()?)
        {
            catches.push(parser.parens(|p| {
                let kind = if parser.peek::<kw::catch_ref>()? {
                    p.parse::<kw::catch_ref>()?;
                    TryTableCatchKind::CatchRef(p.parse()?)
                } else if parser.peek::<kw::catch>()? {
                    p.parse::<kw::catch>()?;
                    TryTableCatchKind::Catch(p.parse()?)
                } else if parser.peek::<kw::catch_all>()? {
                    p.parse::<kw::catch_all>()?;
                    TryTableCatchKind::CatchAll
                } else {
                    p.parse::<kw::catch_all_ref>()?;
                    TryTableCatchKind::CatchAllRef
                };

                Ok(TryTableCatch {
                    kind,
                    label: p.parse()?,
                })
            })?);
        }

        Ok(TryTable { block, catches })
    }
}

#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub enum TryTableCatchKind<'a> {
    // Catch a tagged exception, do not capture an exnref.
    Catch(Index<'a>),
    // Catch a tagged exception, and capture the exnref.
    CatchRef(Index<'a>),
    // Catch any exception, do not capture an exnref.
    CatchAll,
    // Catch any exception, and capture the exnref.
    CatchAllRef,
}

impl<'a> TryTableCatchKind<'a> {
    #[allow(missing_docs)]
    pub fn tag_index_mut(&mut self) -> Option<&mut Index<'a>> {
        match self {
            TryTableCatchKind::Catch(tag) | TryTableCatchKind::CatchRef(tag) => Some(tag),
            TryTableCatchKind::CatchAll | TryTableCatchKind::CatchAllRef => None,
        }
    }
}

#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct TryTableCatch<'a> {
    pub kind: TryTableCatchKind<'a>,
    pub label: Index<'a>,
}

/// Extra information associated with the `br_table` instruction.
#[allow(missing_docs)]
#[derive(Debug, Clone)]
pub struct BrTableIndices<'a> {
    pub labels: Vec<Index<'a>>,
    pub default: Index<'a>,
}

impl<'a> Parse<'a> for BrTableIndices<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let mut labels = vec![parser.parse()?];
        while parser.peek::<Index>()? {
            labels.push(parser.parse()?);
        }
        let default = labels.pop().unwrap();
        Ok(BrTableIndices { labels, default })
    }
}

/// Payload for lane-related instructions. Unsigned with no + prefix.
#[derive(Debug, Clone)]
pub struct LaneArg {
    /// The lane argument.
    pub lane: u8,
}

impl<'a> Parse<'a> for LaneArg {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let lane = parser.step(|c| {
            if let Some((i, rest)) = c.integer()? {
                if i.sign() == None {
                    let (src, radix) = i.val();
                    let val = u8::from_str_radix(src, radix)
                        .map_err(|_| c.error("malformed lane index"))?;
                    Ok((val, rest))
                } else {
                    Err(c.error("unexpected token"))
                }
            } else {
                Err(c.error("expected a lane index"))
            }
        })?;
        Ok(LaneArg { lane })
    }
}

/// Payload for memory-related instructions indicating offset/alignment of
/// memory accesses.
#[derive(Debug, Clone)]
pub struct MemArg<'a> {
    /// The alignment of this access.
    ///
    /// This is not stored as a log, this is the actual alignment (e.g. 1, 2, 4,
    /// 8, etc).
    pub align: u64,
    /// The offset, in bytes of this access.
    pub offset: u64,
    /// The memory index we're accessing
    pub memory: Index<'a>,
}

impl<'a> MemArg<'a> {
    fn parse(parser: Parser<'a>, default_align: u64) -> Result<Self> {
        fn parse_field(name: &str, parser: Parser<'_>) -> Result<Option<u64>> {
            parser.step(|c| {
                let (kw, rest) = match c.keyword()? {
                    Some(p) => p,
                    None => return Ok((None, c)),
                };
                if !kw.starts_with(name) {
                    return Ok((None, c));
                }
                let kw = &kw[name.len()..];
                if !kw.starts_with('=') {
                    return Ok((None, c));
                }
                let num = &kw[1..];
                let lexer = Lexer::new(num);
                let mut pos = 0;
                if let Ok(Some(
                    token @ Token {
                        kind: TokenKind::Integer(integer_kind),
                        ..
                    },
                )) = lexer.parse(&mut pos)
                {
                    let int = token.integer(lexer.input(), integer_kind);
                    let (s, base) = int.val();
                    let value = u64::from_str_radix(s, base);
                    return match value {
                        Ok(n) => Ok((Some(n), rest)),
                        Err(_) => Err(c.error("u64 constant out of range")),
                    };
                }
                Err(c.error("expected u64 integer constant"))
            })
        }

        let memory = parser
            .parse::<Option<_>>()?
            .unwrap_or_else(|| Index::Num(0, parser.prev_span()));
        let offset = parse_field("offset", parser)?.unwrap_or(0);
        let align = match parse_field("align", parser)? {
            Some(n) if !n.is_power_of_two() => {
                return Err(parser.error("alignment must be a power of two"));
            }
            n => n.unwrap_or(default_align),
        };

        Ok(MemArg {
            offset,
            align,
            memory,
        })
    }
}

/// Extra data associated with the `loadN_lane` and `storeN_lane` instructions.
#[derive(Debug, Clone)]
pub struct LoadOrStoreLane<'a> {
    /// The memory argument for this instruction.
    pub memarg: MemArg<'a>,
    /// The lane argument for this instruction.
    pub lane: LaneArg,
}

impl<'a> LoadOrStoreLane<'a> {
    fn parse(parser: Parser<'a>, default_align: u64) -> Result<Self> {
        // This is sort of funky. The first integer we see could be the lane
        // index, but it could also be the memory index. To determine what it is
        // then if we see a second integer we need to look further.
        let has_memarg = parser.step(|c| match c.integer()? {
            Some((_, after_int)) => {
                // Two integers in a row? That means that the first one is the
                // memory index and the second must be the lane index.
                if after_int.integer()?.is_some() {
                    return Ok((true, c));
                }

                // If the first integer is trailed by `offset=...` or
                // `align=...` then this is definitely a memarg.
                if let Some((kw, _)) = after_int.keyword()? {
                    if kw.starts_with("offset=") || kw.starts_with("align=") {
                        return Ok((true, c));
                    }
                }

                // Otherwise the first integer was trailed by something that
                // didn't look like a memarg, so this must be the lane index.
                Ok((false, c))
            }

            // Not an integer here? That must mean that this must be the memarg
            // first followed by the trailing index.
            None => Ok((true, c)),
        })?;
        Ok(LoadOrStoreLane {
            memarg: if has_memarg {
                MemArg::parse(parser, default_align)?
            } else {
                MemArg {
                    align: default_align,
                    offset: 0,
                    memory: Index::Num(0, parser.prev_span()),
                }
            },
            lane: LaneArg::parse(parser)?,
        })
    }
}

/// Extra data associated with the `call_indirect` instruction.
#[derive(Debug, Clone)]
pub struct CallIndirect<'a> {
    /// The optional transaction proposal flags. The low bit selects the table
    /// namespace, while an absent value uses the instruction's default.
    pub flags: Option<u32>,
    /// The table that this call is going to be indexing.
    pub table: TableIndex<'a>,
    /// Type type signature that this `call_indirect` instruction is using.
    pub ty: TypeUse<'a, FunctionType<'a>>,
}

impl<'a> Parse<'a> for CallIndirect<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let prev_span = parser.prev_span();
        let flags = parser.step(|cursor| {
            let Some((keyword, rest)) = cursor.keyword()? else {
                return Ok((None, cursor));
            };
            let Some(value) = keyword.strip_prefix("flags=") else {
                return Ok((None, cursor));
            };
            let lexer = Lexer::new(value);
            let mut pos = 0;
            let Some(
                token @ Token {
                    kind: TokenKind::Integer(kind),
                    ..
                },
            ) = lexer
                .parse(&mut pos)
                .map_err(|_| cursor.error("expected `flags` to be a u31"))?
            else {
                return Err(cursor.error("expected `flags` to be a u31"));
            };
            if pos != value.len() || token.integer(lexer.input(), kind).sign().is_some() {
                return Err(cursor.error("expected `flags` to be a u31"));
            }
            let integer = token.integer(lexer.input(), kind);
            let (value, radix) = integer.val();
            let value = u32::from_str_radix(value, radix)
                .map_err(|_| cursor.error("expected `flags` to be a u31"))?;
            if value > 0x7fff_ffff {
                return Err(cursor.error("expected `flags` to be a u31"));
            }
            Ok((Some(value), rest))
        })?;
        let table = parser.parse::<Option<Index<'a>>>()?;
        let ty = parser.parse::<TypeUse<'a, FunctionTypeNoNames<'a>>>()?;
        Ok(CallIndirect {
            flags,
            table: TableIndex {
                index: table.unwrap_or(Index::Num(0, prev_span)),
                namespace: match flags.unwrap_or(0) {
                    0 => EntityNamespace::Ordinary,
                    1 => EntityNamespace::Transactional,
                    _ => EntityNamespace::Ordinary,
                },
            },
            ty: ty.into(),
        })
    }
}

/// A table operand whose namespace remains explicit through resolution.
#[derive(Debug, Clone)]
pub struct TableIndex<'a> {
    /// The index in the selected table namespace.
    pub index: Index<'a>,
    /// The selected table namespace.
    pub namespace: EntityNamespace,
}

/// Extra data associated with the `table.init` instruction
#[derive(Debug, Clone)]
pub struct TableInit<'a> {
    /// The index of the table we're copying into.
    pub table: Index<'a>,
    /// The index of the element segment we're copying into a table.
    pub elem: Index<'a>,
}

impl<'a> Parse<'a> for TableInit<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let prev_span = parser.prev_span();
        let (elem, table) = if parser.peek2::<Index>()? {
            let table = parser.parse()?;
            (parser.parse()?, table)
        } else {
            (parser.parse()?, Index::Num(0, prev_span))
        };
        Ok(TableInit { table, elem })
    }
}

/// Extra data associated with the `table.copy` instruction.
#[derive(Debug, Clone)]
pub struct TableCopy<'a> {
    /// The index of the destination table to copy into.
    pub dst: Index<'a>,
    /// The index of the source table to copy from.
    pub src: Index<'a>,
}

impl<'a> Parse<'a> for TableCopy<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let (dst, src) = match parser.parse::<Option<_>>()? {
            Some(dst) => (dst, parser.parse()?),
            None => (
                Index::Num(0, parser.prev_span()),
                Index::Num(0, parser.prev_span()),
            ),
        };
        Ok(TableCopy { dst, src })
    }
}

/// Extra data associated with unary table instructions.
#[derive(Debug, Clone)]
pub struct TableArg<'a> {
    /// The index of the table argument.
    pub dst: Index<'a>,
}

// `TableArg` could be an unwrapped as an `Index` if not for this custom parse
// behavior: if we cannot parse a table index, we default to table `0`.
impl<'a> Parse<'a> for TableArg<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let dst = if let Some(dst) = parser.parse()? {
            dst
        } else {
            Index::Num(0, parser.prev_span())
        };
        Ok(TableArg { dst })
    }
}

/// Extra data associated with unary memory instructions.
#[derive(Debug, Clone)]
pub struct MemoryArg<'a> {
    /// The index of the memory space.
    pub mem: Index<'a>,
}

impl<'a> Parse<'a> for MemoryArg<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let mem = if let Some(mem) = parser.parse()? {
            mem
        } else {
            Index::Num(0, parser.prev_span())
        };
        Ok(MemoryArg { mem })
    }
}

/// Extra data associated with the `memory.init` instruction
#[derive(Debug, Clone)]
pub struct MemoryInit<'a> {
    /// The index of the data segment we're copying into memory.
    pub data: Index<'a>,
    /// The index of the memory we're copying into,
    pub mem: Index<'a>,
}

impl<'a> Parse<'a> for MemoryInit<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let prev_span = parser.prev_span();
        let (data, mem) = if parser.peek2::<Index>()? {
            let memory = parser.parse()?;
            (parser.parse()?, memory)
        } else {
            (parser.parse()?, Index::Num(0, prev_span))
        };
        Ok(MemoryInit { data, mem })
    }
}

/// Extra data associated with the `memory.copy` instruction
#[derive(Debug, Clone)]
pub struct MemoryCopy<'a> {
    /// The index of the memory we're copying from.
    pub src: Index<'a>,
    /// The index of the memory we're copying to.
    pub dst: Index<'a>,
}

impl<'a> Parse<'a> for MemoryCopy<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let (src, dst) = match parser.parse()? {
            Some(dst) => (parser.parse()?, dst),
            None => (
                Index::Num(0, parser.prev_span()),
                Index::Num(0, parser.prev_span()),
            ),
        };
        Ok(MemoryCopy { src, dst })
    }
}

/// Extra data associated with the `struct.get/set` instructions
#[derive(Debug, Clone)]
pub struct StructAccess<'a> {
    /// The index of the struct type we're accessing.
    pub r#struct: Index<'a>,
    /// The index of the field of the struct we're accessing
    pub field: Index<'a>,
}

impl<'a> Parse<'a> for StructAccess<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(StructAccess {
            r#struct: parser.parse()?,
            field: parser.parse()?,
        })
    }
}

/// Extra data associated with the `array.fill` instruction
#[derive(Debug, Clone)]
pub struct ArrayFill<'a> {
    /// The index of the array type we're filling.
    pub array: Index<'a>,
}

impl<'a> Parse<'a> for ArrayFill<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ArrayFill {
            array: parser.parse()?,
        })
    }
}

/// Extra data associated with the `array.copy` instruction
#[derive(Debug, Clone)]
pub struct ArrayCopy<'a> {
    /// The index of the array type we're copying to.
    pub dest_array: Index<'a>,
    /// The index of the array type we're copying from.
    pub src_array: Index<'a>,
}

impl<'a> Parse<'a> for ArrayCopy<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ArrayCopy {
            dest_array: parser.parse()?,
            src_array: parser.parse()?,
        })
    }
}

/// Extra data associated with the `array.init_[data/elem]` instruction
#[derive(Debug, Clone)]
pub struct ArrayInit<'a> {
    /// The index of the array type we're initializing.
    pub array: Index<'a>,
    /// The index of the data or elem segment we're reading from.
    pub segment: Index<'a>,
}

impl<'a> Parse<'a> for ArrayInit<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ArrayInit {
            array: parser.parse()?,
            segment: parser.parse()?,
        })
    }
}

/// Extra data associated with the `array.new_fixed` instruction
#[derive(Debug, Clone)]
pub struct ArrayNewFixed<'a> {
    /// The index of the array type we're accessing.
    pub array: Index<'a>,
    /// The amount of values to initialize the array with.
    pub length: u32,
}

impl<'a> Parse<'a> for ArrayNewFixed<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ArrayNewFixed {
            array: parser.parse()?,
            length: parser.parse()?,
        })
    }
}

/// Extra data associated with the `array.new_data` instruction
#[derive(Debug, Clone)]
pub struct ArrayNewData<'a> {
    /// The index of the array type we're accessing.
    pub array: Index<'a>,
    /// The data segment to initialize from.
    pub data_idx: Index<'a>,
}

impl<'a> Parse<'a> for ArrayNewData<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ArrayNewData {
            array: parser.parse()?,
            data_idx: parser.parse()?,
        })
    }
}

/// Extra data associated with the `array.new_elem` instruction
#[derive(Debug, Clone)]
pub struct ArrayNewElem<'a> {
    /// The index of the array type we're accessing.
    pub array: Index<'a>,
    /// The elem segment to initialize from.
    pub elem_idx: Index<'a>,
}

impl<'a> Parse<'a> for ArrayNewElem<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(ArrayNewElem {
            array: parser.parse()?,
            elem_idx: parser.parse()?,
        })
    }
}

/// Extra data associated with the `ref.cast` instruction
#[derive(Debug, Clone)]
pub struct RefCast<'a> {
    /// The type to cast to.
    pub r#type: RefType<'a>,
}

impl<'a> Parse<'a> for RefCast<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(RefCast {
            r#type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `tref.cast` instruction.
#[derive(Debug, Clone)]
pub struct TransactionalRefCast<'a> {
    /// The transactional reference type to cast to.
    pub r#type: RefType<'a>,
}

impl<'a> Parse<'a> for TransactionalRefCast<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(Self {
            r#type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `ref.test` instruction
#[derive(Debug, Clone)]
pub struct RefTest<'a> {
    /// The type to test for.
    pub r#type: RefType<'a>,
}

impl<'a> Parse<'a> for RefTest<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(RefTest {
            r#type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `tref.test` instruction.
#[derive(Debug, Clone)]
pub struct TransactionalRefTest<'a> {
    /// The transactional reference type to test for.
    pub r#type: RefType<'a>,
}

impl<'a> Parse<'a> for TransactionalRefTest<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(Self {
            r#type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `br_on_cast` instruction
#[derive(Debug, Clone)]
pub struct BrOnCast<'a> {
    /// The label to branch to.
    pub label: Index<'a>,
    /// The type we're casting from.
    pub from_type: RefType<'a>,
    /// The type we're casting to.
    pub to_type: RefType<'a>,
}

impl<'a> Parse<'a> for BrOnCast<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(BrOnCast {
            label: parser.parse()?,
            from_type: parser.parse()?,
            to_type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `br_on_cast_fail` instruction
#[derive(Debug, Clone)]
pub struct BrOnCastFail<'a> {
    /// The label to branch to.
    pub label: Index<'a>,
    /// The type we're casting from.
    pub from_type: RefType<'a>,
    /// The type we're casting to.
    pub to_type: RefType<'a>,
}

impl<'a> Parse<'a> for BrOnCastFail<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(BrOnCastFail {
            label: parser.parse()?,
            from_type: parser.parse()?,
            to_type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `br_on_tcast` instruction.
#[derive(Debug, Clone)]
pub struct TransactionalBrOnCast<'a> {
    /// The label to branch to.
    pub label: Index<'a>,
    /// The transactional type being cast from.
    pub from_type: RefType<'a>,
    /// The transactional type being cast to.
    pub to_type: RefType<'a>,
}

impl<'a> Parse<'a> for TransactionalBrOnCast<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(Self {
            label: parser.parse()?,
            from_type: parser.parse()?,
            to_type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `br_on_tcast_fail` instruction.
#[derive(Debug, Clone)]
pub struct TransactionalBrOnCastFail<'a> {
    /// The label to branch to.
    pub label: Index<'a>,
    /// The transactional type being cast from.
    pub from_type: RefType<'a>,
    /// The transactional type being cast to.
    pub to_type: RefType<'a>,
}

impl<'a> Parse<'a> for TransactionalBrOnCastFail<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(Self {
            label: parser.parse()?,
            from_type: parser.parse()?,
            to_type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `ref.cast_desc` instruction
#[derive(Debug, Clone)]
pub struct RefCastDescEq<'a> {
    /// The type to cast to.
    pub r#type: RefType<'a>,
}

impl<'a> Parse<'a> for RefCastDescEq<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(RefCastDescEq {
            r#type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `br_on_cast_desc_eq` instruction
#[derive(Debug, Clone)]
pub struct BrOnCastDescEq<'a> {
    /// The label to branch to.
    pub label: Index<'a>,
    /// The type we're casting from.
    pub from_type: RefType<'a>,
    /// The type we're casting to.
    pub to_type: RefType<'a>,
}

impl<'a> Parse<'a> for BrOnCastDescEq<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(BrOnCastDescEq {
            label: parser.parse()?,
            from_type: parser.parse()?,
            to_type: parser.parse()?,
        })
    }
}

/// Extra data associated with the `br_on_cast_desc_fail` instruction
#[derive(Debug, Clone)]
pub struct BrOnCastDescEqFail<'a> {
    /// The label to branch to.
    pub label: Index<'a>,
    /// The type we're casting from.
    pub from_type: RefType<'a>,
    /// The type we're casting to.
    pub to_type: RefType<'a>,
}

impl<'a> Parse<'a> for BrOnCastDescEqFail<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(BrOnCastDescEqFail {
            label: parser.parse()?,
            from_type: parser.parse()?,
            to_type: parser.parse()?,
        })
    }
}

/// The memory ordering for atomic instructions.
///
/// For an in-depth explanation of memory orderings, see the C++ documentation
/// for [`memory_order`] or the Rust documentation for [`atomic::Ordering`].
///
/// [`memory_order`]: https://en.cppreference.com/w/cpp/atomic/memory_order
/// [`atomic::Ordering`]: https://doc.rust-lang.org/std/sync/atomic/enum.Ordering.html
#[derive(Clone, Debug)]
pub enum Ordering {
    /// Like `AcqRel` but all threads see all sequentially consistent operations
    /// in the same order.
    AcqRel,
    /// For a load, it acquires; this orders all operations before the last
    /// "releasing" store. For a store, it releases; this orders all operations
    /// before it at the next "acquiring" load.
    SeqCst,
}

impl<'a> Parse<'a> for Ordering {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        if parser.peek::<kw::seq_cst>()? {
            parser.parse::<kw::seq_cst>()?;
            Ok(Ordering::SeqCst)
        } else if parser.peek::<kw::acq_rel>()? {
            parser.parse::<kw::acq_rel>()?;
            Ok(Ordering::AcqRel)
        } else {
            Err(parser.error("expected a memory ordering: `seq_cst` or `acq_rel`"))
        }
    }
}

/// Add a memory [`Ordering`] to the argument `T` of some instruction.
///
/// This is helpful for many kinds of `*.atomic.*` instructions introduced by
/// the shared-everything-threads proposal. Many of these instructions "build
/// on" existing instructions by simply adding a memory order to them.
#[derive(Clone, Debug)]
pub struct Ordered<T> {
    /// The memory ordering for this atomic instruction.
    pub ordering: Ordering,
    /// The original argument type.
    pub inner: T,
}

impl<'a, T> Parse<'a> for Ordered<T>
where
    T: Parse<'a>,
{
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let ordering = parser.parse()?;
        let inner = parser.parse()?;
        Ok(Ordered { ordering, inner })
    }
}

/// Different ways to specify a `v128.const` instruction
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub enum V128Const {
    I8x16([i8; 16]),
    I16x8([i16; 8]),
    I32x4([i32; 4]),
    I64x2([i64; 2]),
    F32x4([F32; 4]),
    F64x2([F64; 2]),
}

impl V128Const {
    /// Returns the raw little-ended byte sequence used to represent this
    /// `v128` constant`
    ///
    /// This is typically suitable for encoding as the payload of the
    /// `v128.const` instruction.
    #[rustfmt::skip]
    pub fn to_le_bytes(&self) -> [u8; 16] {
        match self {
            V128Const::I8x16(arr) => [
                arr[0] as u8,
                arr[1] as u8,
                arr[2] as u8,
                arr[3] as u8,
                arr[4] as u8,
                arr[5] as u8,
                arr[6] as u8,
                arr[7] as u8,
                arr[8] as u8,
                arr[9] as u8,
                arr[10] as u8,
                arr[11] as u8,
                arr[12] as u8,
                arr[13] as u8,
                arr[14] as u8,
                arr[15] as u8,
            ],
            V128Const::I16x8(arr) => {
                let a1 = arr[0].to_le_bytes();
                let a2 = arr[1].to_le_bytes();
                let a3 = arr[2].to_le_bytes();
                let a4 = arr[3].to_le_bytes();
                let a5 = arr[4].to_le_bytes();
                let a6 = arr[5].to_le_bytes();
                let a7 = arr[6].to_le_bytes();
                let a8 = arr[7].to_le_bytes();
                [
                    a1[0], a1[1],
                    a2[0], a2[1],
                    a3[0], a3[1],
                    a4[0], a4[1],
                    a5[0], a5[1],
                    a6[0], a6[1],
                    a7[0], a7[1],
                    a8[0], a8[1],
                ]
            }
            V128Const::I32x4(arr) => {
                let a1 = arr[0].to_le_bytes();
                let a2 = arr[1].to_le_bytes();
                let a3 = arr[2].to_le_bytes();
                let a4 = arr[3].to_le_bytes();
                [
                    a1[0], a1[1], a1[2], a1[3],
                    a2[0], a2[1], a2[2], a2[3],
                    a3[0], a3[1], a3[2], a3[3],
                    a4[0], a4[1], a4[2], a4[3],
                ]
            }
            V128Const::I64x2(arr) => {
                let a1 = arr[0].to_le_bytes();
                let a2 = arr[1].to_le_bytes();
                [
                    a1[0], a1[1], a1[2], a1[3], a1[4], a1[5], a1[6], a1[7],
                    a2[0], a2[1], a2[2], a2[3], a2[4], a2[5], a2[6], a2[7],
                ]
            }
            V128Const::F32x4(arr) => {
                let a1 = arr[0].bits.to_le_bytes();
                let a2 = arr[1].bits.to_le_bytes();
                let a3 = arr[2].bits.to_le_bytes();
                let a4 = arr[3].bits.to_le_bytes();
                [
                    a1[0], a1[1], a1[2], a1[3],
                    a2[0], a2[1], a2[2], a2[3],
                    a3[0], a3[1], a3[2], a3[3],
                    a4[0], a4[1], a4[2], a4[3],
                ]
            }
            V128Const::F64x2(arr) => {
                let a1 = arr[0].bits.to_le_bytes();
                let a2 = arr[1].bits.to_le_bytes();
                [
                    a1[0], a1[1], a1[2], a1[3], a1[4], a1[5], a1[6], a1[7],
                    a2[0], a2[1], a2[2], a2[3], a2[4], a2[5], a2[6], a2[7],
                ]
            }
        }
    }
}

impl<'a> Parse<'a> for V128Const {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let mut l = parser.lookahead1();
        if l.peek::<kw::i8x16>()? {
            parser.parse::<kw::i8x16>()?;
            Ok(V128Const::I8x16([
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
            ]))
        } else if l.peek::<kw::i16x8>()? {
            parser.parse::<kw::i16x8>()?;
            Ok(V128Const::I16x8([
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
            ]))
        } else if l.peek::<kw::i32x4>()? {
            parser.parse::<kw::i32x4>()?;
            Ok(V128Const::I32x4([
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
            ]))
        } else if l.peek::<kw::i64x2>()? {
            parser.parse::<kw::i64x2>()?;
            Ok(V128Const::I64x2([parser.parse()?, parser.parse()?]))
        } else if l.peek::<kw::f32x4>()? {
            parser.parse::<kw::f32x4>()?;
            Ok(V128Const::F32x4([
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
            ]))
        } else if l.peek::<kw::f64x2>()? {
            parser.parse::<kw::f64x2>()?;
            Ok(V128Const::F64x2([parser.parse()?, parser.parse()?]))
        } else {
            Err(l.error())
        }
    }
}

/// Lanes being shuffled in the `i8x16.shuffle` instruction
#[derive(Debug, Clone)]
pub struct I8x16Shuffle {
    #[allow(missing_docs)]
    pub lanes: [u8; 16],
}

impl<'a> Parse<'a> for I8x16Shuffle {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        Ok(I8x16Shuffle {
            lanes: [
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
                parser.parse()?,
            ],
        })
    }
}

/// Payload of the `select` instructions
#[derive(Debug, Clone)]
pub struct SelectTypes<'a> {
    #[allow(missing_docs)]
    pub tys: Option<Vec<ValType<'a>>>,
}

impl<'a> Parse<'a> for SelectTypes<'a> {
    fn parse(parser: Parser<'a>) -> Result<Self> {
        let mut found = false;
        let mut list = Vec::new();
        while parser.peek2::<kw::result>()? {
            found = true;
            parser.parens(|p| {
                p.parse::<kw::result>()?;
                while !p.is_empty() {
                    list.push(p.parse()?);
                }
                Ok(())
            })?;
        }
        Ok(SelectTypes {
            tys: if found { Some(list) } else { None },
        })
    }
}

#[cfg(test)]
mod tests {

    macro_rules! global_kind_test {
        ($(#[$attribute:meta])* fn $name:ident($parse:ident, $persistent:ident) $body:block) => {
            $(#[$attribute])*
            fn $name($persistent: bool) {
                let $parse = |source: &str| {
                    let source = source.replace("(tglobal ", if $persistent { "(pglobal " } else { "(tglobal " });
                    self::parse_transaction_text(&source)
                };
                $body
            }

            $(#[$attribute])*
            mod $name {
                #[test]
                fn tglobal() { super::$name(false); }
                #[test]
                fn pglobal() { super::$name(true); }
            }
        };
    }

    use crate::encode::Encode;
    use crate::parser::{ParseBuffer, parse};

    fn parse_transaction_text(wat: &str) -> Vec<u8> {
        wat::parse_str(wat).unwrap()
    }

    fn has_transaction_objects_custom_section(wasm: &[u8]) -> bool {
        for payload in wasmparser::Parser::new(0).parse_all(wasm) {
            if let wasmparser::Payload::CustomSection(section) = payload.unwrap() {
                if section.name() == "shisoft.transaction.objects" {
                    return true;
                }
            }
        }
        false
    }

    #[test]
    fn transaction_text_control_operators_encode() {
        let wasm = parse_transaction_text("(module (tfunc (tfail (i32.const 7))))");
        assert!(wasm.windows(2).any(|window| window == [0xfa, 0x0f]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_text_inline_tfunc_import_synthesizes_transactional_type() {
        let wasm = parse_transaction_text(
            r#"(module
                (import "m" "f" (tfunc $f (param i32) (result i32)))
                (tfunc (param i32) (result i32)
                    (local.get 0)
                    (tcall $f)))"#,
        );
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_text_empty_inline_tfunc_import_synthesizes_transactional_type() {
        let wasm = parse_transaction_text(
            r#"(module
                (import "m" "f" (tfunc $f))
                (tfunc (tcall $f)))"#,
        );
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_text_tfunc_import_rejects_ordinary_explicit_type() {
        let error = wat::parse_str(
            r#"(module
                (type $ordinary (func))
                (import "m" "f" (tfunc (type $ordinary))))"#,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("transactional function type doesn't match type reference"),
            "unexpected diagnostic: {error}",
        );
    }

    #[test]
    fn transaction_text_ttry_body_shape_parses() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (tfunc (export "run") (result i32)
                (ttry (result i32)
                      ((i32.const 1))
                      (else (drop) (i32.const 2)))))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x04, 0x7f]));
        assert!(wasm.windows(2).any(|window| window == [0x05, 0x1a]));
        assert!(!wasm.windows(2).any(|window| window == [0xfa, 0x06]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn folded_transaction_arms_preserve_child_spans_and_branch_hints() {
        for control in ["tblock", "ttry"] {
            let text = format!(
                r#"(module
                      (func
                        ({control}
                          ((i32.const 1)
                           (@metadata.code.branch_hint "\01")
                           (br_if 0))
                          (else
                           (drop)
                           (i32.const 0)
                           (@metadata.code.branch_hint "\00")
                           (br_if 0)))))"#,
            );
            let mut buf = ParseBuffer::new(&text).unwrap();
            buf.track_instr_spans(true);
            let crate::Wat::Module(module) = parse::<crate::Wat<'_>>(&buf).unwrap() else {
                unreachable!()
            };
            let crate::core::ModuleKind::Text(fields) = module.kind else {
                unreachable!()
            };
            let expression = fields
                .into_iter()
                .find_map(|field| match field {
                    crate::core::ModuleField::Func(func) => match func.kind {
                        crate::core::FuncKind::Inline { expression, .. } => Some(expression),
                        crate::core::FuncKind::Import(..) => None,
                    },
                    _ => None,
                })
                .unwrap();

            let hints = expression
                .branch_hints
                .iter()
                .map(|hint| (hint.instr_index, hint.value))
                .collect::<Vec<_>>();
            assert_eq!(hints, [(2, 1), (6, 0)], "{control}");

            let spans = expression.instr_spans.unwrap();
            let br_if_offsets = text
                .match_indices("br_if")
                .map(|(offset, _)| offset)
                .collect::<Vec<_>>();
            assert_eq!(spans[1].offset(), text.find("i32.const 1").unwrap());
            assert_eq!(spans[2].offset(), br_if_offsets[0]);
            assert_eq!(spans[3].offset(), text.find("else").unwrap());
            assert_eq!(spans[4].offset(), text.find("drop").unwrap());
            assert_eq!(spans[5].offset(), text.find("i32.const 0").unwrap());
            assert_eq!(spans[6].offset(), br_if_offsets[1]);
        }
    }

    #[test]
    fn transaction_text_tblock_body_shape_encodes_block_and_handler() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (tfunc (export "run") (result i32)
                (tblock (result i32)
                  ((i32.const 1))
                  (else (drop) (i32.const 2)))))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x02, 0x7f]));
        assert!(wasm.windows(2).any(|window| window == [0x05, 0x1a]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_text_tblock_default_handler_discards_abort_code() {
        let wasm = parse_transaction_text("(module (tfunc (tblock ((nop)))))");
        assert!(wasm.windows(3).any(|window| window == [0x05, 0x1a, 0x0b]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();

        let mut raw_without_handler = wasm;
        let handler = raw_without_handler
            .windows(3)
            .position(|bytes| bytes == [0x05, 0x1a, 0x0b])
            .unwrap();
        raw_without_handler.drain(handler..handler + 2);
        assert!(
            raw_without_handler
                .windows(4)
                .any(|bytes| bytes == [0xfa, 0x02, 0x40, 0x01])
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&raw_without_handler)
                .is_err()
        );
    }

    #[test]
    fn transaction_text_ttry_default_handler_discards_abort_code() {
        let wasm = parse_transaction_text("(module (func (ttry ((nop)))))");
        assert!(wasm.windows(3).any(|window| window == [0x05, 0x1a, 0x0b]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();

        let mut raw_without_handler = wasm;
        let handler = raw_without_handler
            .windows(3)
            .position(|bytes| bytes == [0x05, 0x1a, 0x0b])
            .unwrap();
        raw_without_handler.drain(handler..handler + 2);
        assert!(
            wasmparser::Validator::new()
                .validate_all(&raw_without_handler)
                .is_err()
        );
    }

    #[test]
    fn transaction_text_flat_transaction_controls_expand_default_handler() {
        for control in ["tblock", "ttry"] {
            let wasm = parse_transaction_text(&format!("(module (func {control} nop end))"));
            assert!(
                wasm.windows(3).any(|bytes| bytes == [0x05, 0x1a, 0x0b]),
                "flat {control} did not synthesize `else drop`",
            );
            wasmparser::Validator::new().validate_all(&wasm).unwrap();
        }
    }

    #[test]
    fn transaction_text_folded_labeled_ttry_resolves_branches() {
        let wasm = parse_transaction_text("(module (func (ttry $tx ((br $tx)) (else (drop)))))");
        assert!(wasm.windows(2).any(|bytes| bytes == [0x0c, 0x00]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_text_transaction_controls_resolve_named_block_types_and_labels() {
        for control in ["tblock", "ttry"] {
            let wasm = parse_transaction_text(&format!(
                r#"(module
                      (type $b (func (param i32) (result i32)))
                      (func (param i32) (result i32)
                        (local.get 0)
                        ({control} $tx (type $b)
                          ((br $tx))
                          (else (drop)))))"#,
            ));
            assert!(
                wasm.windows(4).any(|bytes| {
                    bytes
                        == [
                            0xfa,
                            if control == "tblock" { 0x02 } else { 0x04 },
                            0x00,
                            0x0c,
                        ]
                }),
                "{control} did not encode the resolved named block type",
            );
            wasmparser::Validator::new().validate_all(&wasm).unwrap();
        }

        for control in ["tblock", "ttry"] {
            let wasm = parse_transaction_text(&format!(
                "(module (type $b (tfunc)) (func ({control} (type $b) ((nop)))))"
            ));
            assert!(
                wasmparser::Validator::new().validate_all(&wasm).is_err(),
                "{control} accepted a transactional function as its block type",
            );
        }
    }

    #[test]
    fn transaction_text_tblock_handler_must_discard_abort_code() {
        let wasm = parse_transaction_text(
            "(module (tfunc (result i32) (tblock (result i32) ((i32.const 1)) (else (i32.const 2)))))",
        );
        assert!(wasmparser::Validator::new().validate_all(&wasm).is_err());
    }

    #[test]
    fn transaction_text_tblock_handler_receives_abort_code_above_params() {
        let wasm = parse_transaction_text(
            "(module (type $b (func (param i64) (result i64)))
                (func (param i64) (result i64)
                  (local.get 0)
                  (tblock (type $b) ((nop)) (else (drop)))))",
        );
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_tblock_strips_permissions_when_crossing_to_ordinary_context() {
        let handler_input = parse_transaction_text(
            r#"(module
                  (type $s (tstruct))
                  (type $input (func (param (tref write $s))))
                  (func $needs_write (param (tref write $s)))
                  (func (param (tref write $s))
                    (local.get 0)
                    (tblock (type $input)
                      ((drop))
                      (else (drop) (call $needs_write)))))"#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&handler_input)
                .is_err(),
            "tblock handler retained the main arm's transaction permission",
        );

        let block_result = parse_transaction_text(
            r#"(module
                  (type $s (tstruct))
                  (type $output (func (result (tref write $s))))
                  (func $needs_write (param (tref write $s)))
                  (func (param (tref write $s))
                    (tblock (type $output)
                      ((local.get 0))
                      (else (drop) (local.get 0)))
                    (call $needs_write)))"#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&block_result)
                .is_err(),
            "tblock result retained its transaction permission in ordinary context",
        );

        let abstract_handler_input = parse_transaction_text(
            r#"(module
                  (type $input (func (param (tref write tany))))
                  (func $needs_write (param (tref write tany)))
                  (func (param (tref write tany))
                    (local.get 0)
                    (tblock (type $input)
                      ((drop))
                      (else (drop) (call $needs_write)))))"#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&abstract_handler_input)
                .is_err(),
            "tblock handler retained an abstract transaction permission",
        );

        let abstract_block_result = parse_transaction_text(
            r#"(module
                  (type $output (func (result (tref write tany))))
                  (func $needs_write (param (tref write tany)))
                  (func (param (tref write tany))
                    (tblock (type $output)
                      ((local.get 0))
                      (else (drop) (local.get 0)))
                    (call $needs_write)))"#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&abstract_block_result)
                .is_err(),
            "tblock result retained an abstract transaction permission",
        );

        let stripped_permissions_are_usable = parse_transaction_text(
            r#"(module
                  (type $s (tstruct))
                  (type $input (func (param (tref write $s))))
                  (type $output (func (result (tref write $s))))
                  (func $accept_none (param (tref none $s)))
                  (func (param (tref write $s))
                    (local.get 0)
                    (tblock (type $input)
                      ((drop))
                      (else (drop) (call $accept_none)))
                    (tblock (type $output)
                      ((local.get 0))
                      (else (drop) (local.get 0)))
                    (call $accept_none)))"#,
        );
        wasmparser::Validator::new()
            .validate_all(&stripped_permissions_are_usable)
            .unwrap();

        // `ttry` never creates a transaction context of its own, so its
        // handler and result preserve the permissions of the enclosing arm.
        let ttry_preserves_permissions = parse_transaction_text(
            r#"(module
                  (type $s (tstruct))
                  (type $input (func (param (tref write $s))))
                  (type $output (func (result (tref write $s))))
                  (func $needs_write (param (tref write $s)))
                  (func (param (tref write $s))
                    (local.get 0)
                    (ttry (type $input)
                      ((drop))
                      (else (drop) (call $needs_write)))
                    (ttry (type $output)
                      ((local.get 0))
                      (else (drop) (local.get 0)))
                    (call $needs_write)))"#,
        );
        wasmparser::Validator::new()
            .validate_all(&ttry_preserves_permissions)
            .unwrap();
    }

    #[test]
    fn transaction_text_tfail_rejects_ordinary_function() {
        let wasm = parse_transaction_text("(module (func (tfail (i32.const 7))))");
        assert!(wasmparser::Validator::new().validate_all(&wasm).is_err());
    }

    #[test]
    fn transaction_text_tblock_main_enters_transaction_context_but_ttry_does_not() {
        let tblock =
            parse_transaction_text("(module (tmemory 1) (func (tblock ((tmemory.size) drop))))");
        wasmparser::Validator::new().validate_all(&tblock).unwrap();

        let ttry = parse_transaction_text(
            "(module (tmemory 1) (func (ttry ((tmemory.size) drop) (else (drop)))))",
        );
        assert!(wasmparser::Validator::new().validate_all(&ttry).is_err());
    }

    #[test]
    fn transaction_dynamic_context_accepts_all_ordinary_call_forms() {
        for body in [
            "(call $f)",
            "(return_call $f)",
            "(ref.func $f) (call_ref $sig)",
            "(ref.func $f) (return_call_ref $sig)",
            "(i32.const 0) (call_indirect (type $sig))",
            "(i32.const 0) (return_call_indirect (type $sig))",
        ] {
            let wasm = parse_transaction_text(&format!(
                r#"(module
                      (type $sig (func))
                      (func $f (type $sig))
                      (table 1 funcref)
                      (elem (i32.const 0) func $f)
                      (func (tblock ((nop) {body}))))"#,
            ));
            wasmparser::Validator::new()
                .validate_all(&wasm)
                .unwrap_or_else(|error| {
                    panic!("ordinary call form was rejected in a tblock main arm: {body}: {error}")
                });
        }
    }

    #[test]
    fn transaction_calls_strip_result_permissions_in_ordinary_context() {
        for body in [
            "(tcall $callee)",
            "(tcall_ref $sig (tref.tfunc $callee))",
            "(tcall_indirect flags=0 $table (type $sig) (i32.const 0))",
        ] {
            let wasm = parse_transaction_text(&format!(
                r#"(module
                      (type $s (tstruct))
                      (type $sig (tfunc (result (tref write $s))))
                      (func $callee (type $sig) (tstruct.new_default $s))
                      (table $table 1 tfuncref)
                      (elem (table $table) (i32.const 0) tfuncref (tref.tfunc $callee))
                      (func $needs_write (param (tref write $s)))
                      (func {body} (call $needs_write)))"#,
            ));
            assert!(
                wasmparser::Validator::new().validate_all(&wasm).is_err(),
                "transaction call result retained its permission in ordinary context: {body}",
            );
        }

        let stripped_result = parse_transaction_text(
            r#"(module
                  (type $s (tstruct))
                  (type $sig (tfunc (result (tref write $s))))
                  (func $callee (type $sig) (tstruct.new_default $s))
                  (func $accept_none (param (tref none $s)))
                  (func (tcall $callee) (call $accept_none)))"#,
        );
        wasmparser::Validator::new()
            .validate_all(&stripped_result)
            .unwrap();
    }

    #[test]
    fn tail_calls_preserve_result_permissions_in_ordinary_context() {
        let wasm = parse_transaction_text(
            r#"(module
                  (type $s (tstruct))
                  (type $osig
                    (func (param (tref write $s)) (result (tref write $s))))
                  (type $tsig (tfunc (result (tref write $s))))
                  (func $ordinary (type $osig) (local.get 0))
                  (func $transaction (type $tsig) (tstruct.new_default $s))
                  (table $ordinary_table 1 funcref)
                  (elem (table $ordinary_table) (i32.const 0) func $ordinary)
                  (table $transaction_table 1 tfuncref)
                  (elem (table $transaction_table) (i32.const 0)
                    tfuncref (tref.tfunc $transaction))

                  (func (param (tref write $s)) (result (tref write $s))
                    (return_call $ordinary (local.get 0)))
                  (func (param (tref write $s)) (result (tref write $s))
                    (return_call_indirect $ordinary_table (type $osig)
                      (local.get 0) (i32.const 0)))
                  (func (param (tref write $s)) (result (tref write $s))
                    (return_call_ref $osig (local.get 0) (ref.func $ordinary)))
                  (func (result (tref write $s))
                    (return_tcall $transaction))
                  (func (result (tref write $s))
                    (return_tcall_indirect flags=0 $transaction_table (type $tsig)
                      (i32.const 0)))
                  (func (result (tref write $s))
                    (return_tcall_ref $tsig (tref.tfunc $transaction))))"#,
        );
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_dynamic_context_accepts_ordinary_entity_and_gc_operations() {
        for module in [
            r#"(module
                  (global $g (mut i32) (i32.const 0))
                  (func (tblock ((drop (global.get $g))))))"#,
            r#"(module
                  (table $t 1 funcref)
                  (func (tblock ((drop (table.size $t))))))"#,
            r#"(module
                  (memory $m 1)
                  (func (tblock ((drop (memory.size $m))))))"#,
            r#"(module
                  (type $s (struct (field (mut i32))))
                  (func (tblock ((drop (struct.new_default $s))))))"#,
            r#"(module
                  (type $a (array (mut i32)))
                  (func (tblock ((drop (array.new_default $a (i32.const 1)))))))"#,
            r#"(module
                  (type $a (array i32))
                  (func (param (ref null $a))
                    (tblock ((drop (array.get $a (local.get 0) (i32.const 0)))))))"#,
        ] {
            let wasm = parse_transaction_text(module);
            wasmparser::Validator::new()
                .validate_all(&wasm)
                .unwrap_or_else(|error| {
                    panic!(
                        "ordinary entity/GC operation was rejected in a tblock main arm: {module}: {error}"
                    )
                });
        }

        // Immutable ordinary globals and immutable ordinary array allocation
        // are valid in transaction contexts as well.
        for module in [
            r#"(module
                  (global $g i32 (i32.const 0))
                  (func (tblock ((drop (global.get $g))))))"#,
            r#"(module
                  (type $a (array i32))
                  (func (tblock ((drop (array.new_default $a (i32.const 1)))))))"#,
        ] {
            let wasm = parse_transaction_text(module);
            wasmparser::Validator::new().validate_all(&wasm).unwrap();
        }
    }

    #[test]
    fn transaction_dynamic_context_accepts_ordinary_operation_variants() {
        let cases = [
            (
                "(global $g (mut i32) (i32.const 0))",
                "(global.set $g (i32.const 1))",
            ),
            (
                "(table $t 1 funcref)",
                "(drop (table.get $t (i32.const 0)))",
            ),
            (
                "(table $t 1 funcref)",
                "(table.set $t (i32.const 0) (ref.null func))",
            ),
            (
                "(table $t 1 funcref)",
                "(drop (table.grow $t (ref.null func) (i32.const 1)))",
            ),
            (
                "(table $t 1 funcref)",
                "(table.fill $t (i32.const 0) (ref.null func) (i32.const 1))",
            ),
            (
                "(table $t 1 funcref)",
                "(table.copy $t $t (i32.const 0) (i32.const 0) (i32.const 1))",
            ),
            (
                "(table $t 1 funcref) (elem $e funcref (ref.null func))",
                "(table.init $t $e (i32.const 0) (i32.const 0) (i32.const 1))",
            ),
            ("(elem $e funcref (ref.null func))", "(elem.drop $e)"),
            ("(memory $m 1)", "(drop (i32.load (i32.const 0)))"),
            ("(memory $m 1)", "(i32.store (i32.const 0) (i32.const 1))"),
            ("(memory $m 1)", "(drop (memory.grow $m (i32.const 1)))"),
            (
                "(memory $m 1)",
                "(memory.fill $m (i32.const 0) (i32.const 0) (i32.const 1))",
            ),
            (
                "(memory $m 1)",
                "(memory.copy $m $m (i32.const 0) (i32.const 0) (i32.const 1))",
            ),
            (
                "(memory $m 1) (data $d \"x\")",
                "(memory.init $m $d (i32.const 0) (i32.const 0) (i32.const 1))",
            ),
            ("(data $d \"x\")", "(data.drop $d)"),
            (
                "(memory $m 1 1 shared)",
                "(drop (i32.atomic.load (i32.const 0)))",
            ),
            (
                "(type $s (struct (field (mut i32))))",
                "(drop (struct.new $s (i32.const 1)))",
            ),
            (
                "(type $s (struct (field (mut i32))))",
                "(drop (struct.new_default $s))",
            ),
            (
                "(type $s (struct (field (mut i32))))",
                "(drop (struct.get $s 0 (ref.null $s)))",
            ),
            (
                "(type $s (struct (field (mut i32))))",
                "(struct.set $s 0 (ref.null $s) (i32.const 1))",
            ),
            (
                "(type $s (struct (field i8)))",
                "(drop (struct.get_s $s 0 (ref.null $s)))",
            ),
            (
                "(type $a (array (mut i32)))",
                "(drop (array.new $a (i32.const 1) (i32.const 1)))",
            ),
            (
                "(type $a (array (mut i32)))",
                "(drop (array.new_fixed $a 1 (i32.const 1)))",
            ),
            (
                "(type $a (array (mut i32))) (data $d \"x\")",
                "(drop (array.new_data $a $d (i32.const 0) (i32.const 1)))",
            ),
            (
                "(type $a (array (mut i32)))",
                "(drop (array.get $a (ref.null $a) (i32.const 0)))",
            ),
            (
                "(type $a (array (mut i32)))",
                "(array.set $a (ref.null $a) (i32.const 0) (i32.const 1))",
            ),
            (
                "(type $a (array (mut i32)))",
                "(array.copy $a $a (ref.null $a) (i32.const 0) (ref.null $a) (i32.const 0) (i32.const 1))",
            ),
            (
                "(type $a (array (mut i32)))",
                "(array.fill $a (ref.null $a) (i32.const 0) (i32.const 1) (i32.const 1))",
            ),
            (
                "(type $a (array (mut i32))) (data $d \"x\")",
                "(array.init_data $a $d (ref.null $a) (i32.const 0) (i32.const 0) (i32.const 1))",
            ),
        ];

        for (declarations, body) in cases {
            let ordinary =
                parse_transaction_text(&format!("(module {declarations} (func {body}))"));
            wasmparser::Validator::new()
                .validate_all(&ordinary)
                .unwrap_or_else(|error| {
                    panic!("ordinary control case was invalid: {body}: {error}")
                });

            let transactional = parse_transaction_text(&format!(
                "(module {declarations} (func (tblock ({body}))))"
            ));
            wasmparser::Validator::new()
                .validate_all(&transactional)
                .unwrap_or_else(|error| {
                    panic!(
                        "ordinary operation variant was rejected in a tblock main arm: {body}: {error}"
                    )
                });
        }
    }

    #[test]
    fn nested_transaction_controls_preserve_dynamic_context_only_where_defined() {
        let nested_ttry_main = parse_transaction_text(
            r#"(module
                  (tmemory 1)
                  (func
                    (tblock
                      ((ttry ((drop (tmemory.size))) (else (drop)))))))"#,
        );
        wasmparser::Validator::new()
            .validate_all(&nested_ttry_main)
            .unwrap();

        let nested_tblock_main = parse_transaction_text(
            r#"(module
                  (func
                    (ttry
                      ((tblock ((tfail (i32.const 1)))))
                      (else (drop)))))"#,
        );
        wasmparser::Validator::new()
            .validate_all(&nested_tblock_main)
            .unwrap();

        for module in [
            r#"(module
                  (func
                    (tblock ((nop)) (else (tfail)))))"#,
            r#"(module
                  (func
                    (ttry ((tfail (i32.const 1))) (else (drop)))))"#,
        ] {
            let wasm = parse_transaction_text(module);
            assert!(wasmparser::Validator::new().validate_all(&wasm).is_err());
        }
    }

    global_kind_test! {
    fn transaction_entity_context_rules_distinguish_reads_and_mutation(parse_transaction_text, persistent) {
        let immutable_read = parse_transaction_text(
            "(module (tglobal i32 (i32.const 0)) (func (drop (tglobal.get 0))))",
        );
        wasmparser::Validator::new()
            .validate_all(&immutable_read)
            .unwrap();

        let mutable_read = parse_transaction_text(
            "(module (tglobal (mut i32) (i32.const 0)) (func (drop (tglobal.get 0))))",
        );
        assert!(wasmparser::Validator::new()
            .validate_all(&mutable_read)
            .is_err());

        let table_read = parse_transaction_text(
            "(module (ttable 1 tfuncref) (func (i32.const 0) (ttable.get 0) drop))",
        );
        assert!(wasmparser::Validator::new().validate_all(&table_read).is_err());

        let table_read_tblock = parse_transaction_text(
            "(module (ttable 1 tfuncref) (func (tblock ((i32.const 0) (ttable.get 0) drop))))",
        );
        wasmparser::Validator::new()
            .validate_all(&table_read_tblock)
            .unwrap();

        let table_read_ttry = parse_transaction_text(
            "(module (ttable 1 tfuncref) (func (ttry ((i32.const 0) (ttable.get 0) drop) (else (drop)))))",
        );
        assert!(wasmparser::Validator::new()
            .validate_all(&table_read_ttry)
            .is_err());

        let immutable_new_elem = parse_transaction_text(
            "(module
                (type $a (tarray funcref))
                (func $f)
                (telem declare funcref (ref.func $f))
                (func (drop (tarray.new_elem $a 0 (i32.const 0) (i32.const 1)))))",
        );
        wasmparser::Validator::new()
            .validate_all(&immutable_new_elem)
            .unwrap();

        let mutable_new_elem = parse_transaction_text(
            "(module
                (type $a (tarray (mut funcref)))
                (func $f)
                (telem declare funcref (ref.func $f))
                (func (drop (tarray.new_elem $a 0 (i32.const 0) (i32.const 1)))))",
        );
        assert!(wasmparser::Validator::new()
            .validate_all(&mutable_new_elem)
            .is_err());
    }
    }

    #[test]
    fn transaction_text_tarray_data_uses_only_tdata_segments() {
        let bytes = parse_transaction_text(
            "(module
                (type $a (tarray (mut i8)))
                (data \"ordinary\")
                (tdata \"transactional\")
                (tfunc (drop (tarray.new_data $a 0 (i32.const 0) (i32.const 1)))))",
        );
        wasmparser::Validator::new().validate_all(&bytes).unwrap();

        let mut wrong_category = bytes;
        let op = wrong_category
            .windows(3)
            .position(|bytes| bytes == [0xfa, 0xfb, 0x12])
            .unwrap();
        // `tarray.new_data` has array type then data-segment operands.
        wrong_category[op + 4] = 1;
        let error = match wasmparser::Validator::new().validate_all(&wrong_category) {
            Ok(_) => panic!("tarray.new_data unexpectedly selected ordinary data"),
            Err(error) => error,
        };
        assert!(error.message().contains("wrong entity category"));
    }

    #[test]
    fn transaction_text_tarray_elem_uses_only_telem_segments() {
        let bytes = parse_transaction_text(
            "(module
                (type $a (tarray funcref))
                (func $f)
                (elem declare funcref (ref.func $f))
                (elem declare funcref (ref.func $f))
                (telem declare funcref (ref.func $f))
                (tfunc (drop (tarray.new_elem $a 0 (i32.const 0) (i32.const 1)))))",
        );
        wasmparser::Validator::new().validate_all(&bytes).unwrap();

        let mut wrong_category = bytes;
        let op = wrong_category
            .windows(3)
            .position(|bytes| bytes == [0xfa, 0xfb, 0x14])
            .unwrap();
        // `tarray.new_elem` has array type then element-segment operands.
        // There is ordinary element segment 1 but no transactional segment 1.
        wrong_category[op + 4] = 1;
        let error = match wasmparser::Validator::new().validate_all(&wrong_category) {
            Ok(_) => panic!("tarray.new_elem unexpectedly selected ordinary element"),
            Err(error) => error,
        };
        assert!(error.message().contains("unknown telem segment 1"));
    }

    #[test]
    fn transaction_text_call_aliases_encode() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type (tfunc (result i32)))
              (table 1 tfuncref)
              (func (type 0) (i32.const 0))
              (func $g (result i32) (tcall 0))
              (func $h (result i32) (tcall_indirect (type 0) (i32.const 0)))
              (func $i (result i32) (return_tcall 0))
              (func $j (result i32) (return_tcall_indirect (type 0) (i32.const 0))))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x10, 0x00]));
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xfa, 0x11, 0x00, 0x00])
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x12, 0x00]));
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xfa, 0x13, 0x00, 0x00])
        );
    }

    #[test]
    fn transaction_text_reference_call_aliases_encode() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $t (tfunc))
              (func (tcall_ref $t))
              (func (return_tcall_ref $t)))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x14, 0x00]));
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x15, 0x00]));
    }

    #[test]
    fn transaction_text_reference_casts_use_packed_transaction_gc_codes() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (func
                (tref.test (tref tfunc))
                (tref.test (tref null tfunc))
                (tref.cast (tref tfunc))
                (tref.cast (tref null tfunc))))
            "#,
        );
        for bytes in [
            [0xfa, 0xfb, 0x28, 0xf0, 0x7d],
            [0xfa, 0xfb, 0x2a, 0xf0, 0x7d],
            [0xfa, 0xfb, 0x2c, 0xf0, 0x7d],
            [0xfa, 0xfb, 0x2e, 0xf0, 0x7d],
        ] {
            assert!(wasm.windows(bytes.len()).any(|window| window == bytes));
        }
    }

    #[test]
    fn transaction_text_tref_tfunc_encodes_and_validates_reference_calls() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $t (tfunc))
              (func $f (type $t))
              (telem declare tfuncref (tref.tfunc $f))
              (func (tref.tfunc $f) (tcall_ref $t))
              (tfunc (tref.tfunc $f) (return_tcall_ref $t)))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x52, 0x00]));
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x14, 0x00]));
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x15, 0x00]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_text_tcall_ref_requires_matching_concrete_tfunc_type() {
        let valid = parse_transaction_text(
            r#"
            (module
              (type $a (tfunc (result i32)))
              (func $fa (type $a) (i32.const 0))
              (telem declare tfuncref (tref.tfunc $fa))
              (func (drop (tcall_ref $a (tref.tfunc $fa))))
              (tfunc (result i32) (return_tcall_ref $a (tref.tfunc $fa)))
            )
            "#,
        );
        wasmparser::Validator::new().validate_all(&valid).unwrap();

        let tcall_mismatch = parse_transaction_text(
            r#"
            (module
              (type $a (tfunc (result i32)))
              (type $b (tfunc (result i64)))
              (func $fa (type $a) (i32.const 0))
              (telem declare tfuncref (tref.tfunc $fa))
              (func (drop (tcall_ref $b (tref.tfunc $fa))))
            )
            "#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&tcall_mismatch)
                .is_err()
        );

        let abstract_tfuncref = parse_transaction_text(
            r#"
            (module
              (type $a (tfunc (result i32)))
              (func (drop (tcall_ref $a (tref.null tfunc))))
            )
            "#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&abstract_tfuncref)
                .is_err()
        );

        let return_tcall_mismatch = parse_transaction_text(
            r#"
            (module
              (type $a (tfunc (result i32)))
              (type $b (tfunc (result i64)))
              (func $fa (type $a) (i32.const 0))
              (telem declare tfuncref (tref.tfunc $fa))
              (tfunc (result i64) (return_tcall_ref $b (tref.tfunc $fa)))
            )
            "#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&return_tcall_mismatch)
                .is_err()
        );
    }

    #[test]
    fn transaction_text_tcall_ref_requires_canonical_stack_layout() {
        let canonical = parse_transaction_text(
            r#"
            (module
              (type $a (tfunc (param i32) (result i32)))
              (func $fa (type $a) (local.get 0))
              (telem declare tfuncref (tref.tfunc $fa))
              (func (drop (tcall_ref $a (i32.const 0) (tref.tfunc $fa))))
              (tfunc (param i32) (result i32)
                (return_tcall_ref $a (local.get 0) (tref.tfunc $fa)))
            )
            "#,
        );
        wasmparser::Validator::new()
            .validate_all(&canonical)
            .unwrap();

        let legacy_tcall = parse_transaction_text(
            r#"
            (module
              (type $a (tfunc (param i32) (result i32)))
              (func (drop (tcall_ref $a (ref.null func) (i32.const 0))))
            )
            "#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&legacy_tcall)
                .is_err()
        );

        let legacy_return_tcall = parse_transaction_text(
            r#"
            (module
              (type $a (tfunc (param i32) (result i32)))
              (tfunc (param i32) (result i32)
                (return_tcall_ref $a (ref.null func) (local.get 0)))
            )
            "#,
        );
        assert!(
            wasmparser::Validator::new()
                .validate_all(&legacy_return_tcall)
                .is_err()
        );
    }

    #[test]
    fn transaction_text_indirect_call_accepts_table_before_type_use() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $sig (func))
              (table $table 1 funcref)
              (func (i32.const 0) (call_indirect $table (type $sig))))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0x11, 0x00, 0x00]));
    }

    #[test]
    fn ordinary_none_heap_type_is_not_parsed_as_a_transaction_permission() {
        let wasm = parse_transaction_text("(module (table 1 (ref null none)))");
        wasmparser::Validator::new().validate_all(&wasm).unwrap();

        let wasm = parse_transaction_text("(module (ttable 1 (tref null none tfunc)))");
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn indirect_calls_accept_concrete_function_reference_tables() {
        let ordinary = parse_transaction_text(
            r#"
            (module
              (type $sig (func))
              (table 1 (ref null $sig))
              (func (i32.const 0) (call_indirect (type $sig))))
            "#,
        );
        wasmparser::Validator::new()
            .validate_all(&ordinary)
            .unwrap();

        let transactional = parse_transaction_text(
            r#"
            (module
              (type $sig (tfunc))
              (ttable 1 (tref null $sig))
              (tfunc (i32.const 0) (tcall_indirect (type $sig))))
            "#,
        );
        wasmparser::Validator::new()
            .validate_all(&transactional)
            .unwrap();
    }

    #[test]
    fn transaction_text_indirect_call_rejects_type_before_table() {
        for instruction in [
            "call_indirect",
            "return_call_indirect",
            "tcall_indirect",
            "return_tcall_indirect",
        ] {
            assert!(wat::parse_str(&format!(
                "(module (type $sig (func)) (table $table 1 funcref) (func (i32.const 0) ({instruction} (type $sig) $table)))"
            ))
            .is_err());
        }
    }

    #[test]
    fn transaction_text_tcall_indirect_inline_type_synthesizes_tfunc() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (ttable $table 1 tfuncref)
              (func (i32.const 0) (tcall_indirect $table (param i32) (result i32))))
            "#,
        );
        assert!(wasm.windows(2).any(|window| window == [0xe0, 0x7d]));
    }

    #[test]
    fn transaction_text_tcall_indirect_omitted_type_synthesizes_tfunc() {
        for instruction in ["tcall_indirect", "return_tcall_indirect"] {
            let wasm = parse_transaction_text(&format!(
                r#"
                (module
                  (ttable 1 tfuncref)
                  (tfunc (i32.const 0) ({instruction})))
                "#,
            ));
            wasmparser::Validator::new().validate_all(&wasm).unwrap();
        }
    }

    #[test]
    fn transaction_text_preserves_invalid_ordinary_call_indirect_flags() {
        for instruction in ["call_indirect", "return_call_indirect"] {
            for (flags, expected) in [(1, "must not index a ttable"), (2, "extra flag bits")] {
                let wasm = parse_transaction_text(&format!(
                    r#"
                    (module
                      (type $sig (func))
                      (table 1 funcref)
                      (func (i32.const 0) ({instruction} flags={flags} (type $sig))))
                    "#,
                ));
                let error = match wasmparser::Validator::new().validate_all(&wasm) {
                    Ok(_) => panic!("invalid ordinary indirect-call flags unexpectedly validated"),
                    Err(error) => error,
                };
                assert!(error.message().contains(expected), "{error}");
            }
        }
    }

    #[test]
    fn transaction_text_preserves_invalid_transaction_call_indirect_flags() {
        for instruction in ["tcall_indirect", "return_tcall_indirect"] {
            for (flags, expected) in [(0, "must be a ttable, not a table"), (2, "extra flag bits")]
            {
                let wasm = parse_transaction_text(&format!(
                    r#"
                    (module
                      (type $sig (tfunc))
                      (table 1 tfuncref)
                      (tfunc (i32.const 0) ({instruction} flags={flags} (type $sig))))
                    "#,
                ));
                let error = match wasmparser::Validator::new().validate_all(&wasm) {
                    Ok(_) => {
                        panic!("invalid transaction indirect-call flags unexpectedly validated")
                    }
                    Err(error) => error,
                };
                assert!(error.message().contains(expected), "{error}");
            }
        }
    }

    #[test]
    fn transaction_text_indirect_calls_can_start_a_transaction_from_ordinary_code() {
        for instruction in ["tcall_indirect", "return_tcall_indirect"] {
            let wasm = parse_transaction_text(&format!(
                r#"
                (module
                  (type $sig (tfunc))
                  (tfunc $callee (type $sig))
                  (ttable 1 tfuncref)
                  (telem (i32.const 0) tfunc $callee)
                  (func (i32.const 0) ({instruction} (type $sig))))
                "#,
            ));
            wasmparser::Validator::new().validate_all(&wasm).unwrap();
        }
    }

    #[test]
    fn transaction_tcall_indirect_requires_tfuncref_ttable() {
        let valid = parse_transaction_text(
            r#"
            (module
              (type $sig (tfunc))
              (ttable $table 1 tfuncref)
              (tfunc (i32.const 0) (tcall_indirect $table (type $sig))))
            "#,
        );
        wasmparser::Validator::new().validate_all(&valid).unwrap();

        let invalid = parse_transaction_text(
            r#"
            (module
              (type $sig (tfunc))
              (ttable $table 1 funcref)
              (tfunc (i32.const 0) (tcall_indirect $table (type $sig))))
            "#,
        );
        assert!(wasmparser::Validator::new().validate_all(&invalid).is_err());
    }

    #[test]
    fn transaction_text_indirect_calls_preserve_flags_and_table_namespace() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $sig (func))
              (table $table 1 funcref)
              (ttable $ttable 1 funcref)
              (func (i32.const 0) (call_indirect flags=0 $table (type $sig)))
              (func (i32.const 0) (tcall_indirect flags=0 $table (type $sig)))
              (func (i32.const 0) (return_call_indirect flags=0 $table (type $sig)))
              (func (i32.const 0) (return_tcall_indirect flags=1 $ttable (type $sig))))
            "#,
        );
        assert!(
            wasm.windows(7)
                .any(|window| window == [0x11, 0x00, 0x80, 0x80, 0x80, 0x80, 0x10])
        );
        assert!(
            wasm.windows(8)
                .any(|window| window == [0xfa, 0x11, 0x00, 0x80, 0x80, 0x80, 0x80, 0x10])
        );
        assert!(
            wasm.windows(7)
                .any(|window| window == [0x13, 0x00, 0x80, 0x80, 0x80, 0x80, 0x10])
        );
        assert!(
            wasm.windows(8)
                .any(|window| window == [0xfa, 0x13, 0x00, 0x80, 0x80, 0x80, 0x80, 0x30])
        );
    }

    #[test]
    fn transaction_text_indirect_calls_encode_omitted_and_explicit_flags() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $sig (func))
              (table $table 1 funcref)
              (ttable $ttable 1 funcref)
              (func (i32.const 0) (call_indirect $table (type $sig)))
              (func (i32.const 0) (call_indirect flags=0 $table (type $sig)))
              (func (i32.const 0) (tcall_indirect $ttable (type $sig)))
              (func (i32.const 0) (tcall_indirect flags=0 $table (type $sig)))
              (func (i32.const 0) (tcall_indirect flags=1 $ttable (type $sig)))
              (func (i32.const 0) (return_call_indirect $table (type $sig)))
              (func (i32.const 0) (return_call_indirect flags=0 $table (type $sig)))
              (func (i32.const 0) (return_tcall_indirect $ttable (type $sig)))
              (func (i32.const 0) (return_tcall_indirect flags=0 $table (type $sig)))
              (func (i32.const 0) (return_tcall_indirect flags=1 $ttable (type $sig))))
            "#,
        );
        let explicit_zero = [0x80, 0x80, 0x80, 0x80, 0x10];
        let explicit_one = [0x80, 0x80, 0x80, 0x80, 0x30];
        for opcode in [0x11, 0x13] {
            assert!(wasm.windows(3).any(|window| window == [opcode, 0x00, 0x00]));
            assert!(wasm.windows(7).any(|window| {
                window
                    == [
                        opcode,
                        0x00,
                        explicit_zero[0],
                        explicit_zero[1],
                        explicit_zero[2],
                        explicit_zero[3],
                        explicit_zero[4],
                    ]
            }));
        }
        for opcode in [0x11, 0x13] {
            assert!(
                wasm.windows(4)
                    .any(|window| window == [0xfa, opcode, 0x00, 0x00])
            );
            assert!(wasm.windows(8).any(|window| {
                window
                    == [
                        0xfa,
                        opcode,
                        0x00,
                        explicit_zero[0],
                        explicit_zero[1],
                        explicit_zero[2],
                        explicit_zero[3],
                        explicit_zero[4],
                    ]
            }));
            assert!(wasm.windows(8).any(|window| {
                window
                    == [
                        0xfa,
                        opcode,
                        0x00,
                        explicit_one[0],
                        explicit_one[1],
                        explicit_one[2],
                        explicit_one[3],
                        explicit_one[4],
                    ]
            }));
        }
    }

    #[test]
    fn transaction_text_indirect_call_rejects_invalid_flags_syntax() {
        for flags in ["flags=-1", "flags=no", "flags=0x80000000"] {
            assert!(wat::parse_str(&format!(
                "(module (type $sig (func)) (table 1 funcref) (func (i32.const 0) (call_indirect {flags} (type $sig))))"
            ))
            .is_err());
        }
    }

    #[test]
    fn transaction_text_rejects_transactional_normal_indirect_calls() {
        for instruction in ["call_indirect", "return_call_indirect"] {
            assert!(wat::parse_str(&format!(
                "(module (type $sig (func)) (ttable $table 1 funcref) (func (i32.const 0) ({instruction} flags=1 (type $sig) $table)))"
            ))
            .is_err());
        }
    }

    global_kind_test! {
    fn transaction_text_resolves_same_names_in_distinct_entity_namespaces(parse_transaction_text, persistent) {
        parse_transaction_text(
            r#"
            (module
              (func $f)
              (table $table 1 funcref)
              (ttable $table 1 funcref)
              (memory $memory 1)
              (tmemory $memory 1)
              (global $global i32 (i32.const 0))
              (tglobal $global i32 (i32.const 0))
              (elem $elem funcref (ref.func $f))
              (elem funcref (tref.tfunc $f))
              (telem $elem funcref (ref.func $f))
              (telem funcref (tref.tfunc $f))
              (data $data "x")
              (tdata $data "x")
              (func
                (i32.const 0) (ref.null func) (i32.const 1) (table.fill $table)
                (i32.const 0) (ref.null func) (i32.const 1) (ttable.fill $table)
                (drop (memory.size $memory))
                (drop (tmemory.size $memory))
                (drop (global.get $global))
                (drop (tglobal.get $global))
                (data.drop $data)
                (tdata.drop $data)
                (i32.const 0) (i32.const 0) (i32.const 0) (table.init $table $elem)
                (i32.const 0) (i32.const 0) (i32.const 0) (ttable.init $table $elem)))
            "#,
        );
    }
    }

    #[test]
    fn transaction_text_rejects_an_ordinary_table_for_an_in_transaction_tcall_indirect() {
        assert!(
            wat::parse_str(
                r#"
            (module
              (type $sig (func))
              (table $table 1 funcref)
              (tfunc (i32.const 0) (tcall_indirect flags=0 $table (type $sig)))
            "#,
            )
            .is_err()
        );
    }

    #[test]
    fn transaction_text_rejects_ordinary_indirect_call_to_ttable() {
        assert!(
            wat::parse_str(
                r#"
            (module
              (type $sig (func))
              (ttable $table 1 funcref)
              (func (i32.const 0) (call_indirect flags=1 $table (type $sig)))
            "#,
            )
            .is_err()
        );
    }

    #[test]
    fn transaction_text_active_segments_require_matching_target_namespace() {
        for source in [
            "(module (ttable $t 1 funcref) (telem (table $t) (i32.const 0) func))",
            "(module (table $t 1 funcref) (elem (ttable $t) (i32.const 0) func))",
            "(module (tmemory $m 1) (tdata (memory $m) (i32.const 0) \"x\"))",
            "(module (memory $m 1) (data (tmemory $m) (i32.const 0) \"x\"))",
        ] {
            assert!(wat::parse_str(source).is_err());
        }

        let ordinary = parse_transaction_text(
            "(module (func $f) (table $t 1 funcref) (elem (table $t) (i32.const 0) func $f) (memory $m 1) (data (memory $m) (i32.const 0) \"x\"))",
        );
        wasmparser::Validator::new()
            .validate_all(&ordinary)
            .unwrap();
        let transactional = parse_transaction_text(
            "(module (type $f_type (tfunc)) (func $f (type $f_type)) (ttable $t 1 tfuncref) (telem (ttable $t) (i32.const 0) tfuncref (tref.tfunc $f)) (tmemory $m 1) (tdata (tmemory $m) (i32.const 0) \"x\"))",
        );
        wasmparser::Validator::new()
            .validate_all(&transactional)
            .unwrap();
    }

    #[test]
    fn transaction_text_inline_ttable_indices_use_transactional_refs() {
        let wasm = parse_transaction_text(
            r#"(module
                  (tfunc $f)
                  (ttable tfuncref (telem $f)))"#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x52, 0x00]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_text_active_telem_indices_use_transactional_refs() {
        let wasm = parse_transaction_text(
            r#"(module
                  (tfunc $f)
                  (ttable 1 tfuncref)
                  (telem (i32.const 0) $f))"#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x52, 0x00]));
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transaction_text_global_operators_encode() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (global (mut i32) (i32.const 0))
              (func (result i32) (tglobal.get 0))
              (func (param i32) (local.get 0) (tglobal.set 0)))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x23, 0x00]));
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x24, 0x00]));
    }

    #[test]
    fn transaction_text_memory_operators_encode() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (memory 1)
              (func (result i32) (i32.const 0) (i32.tload))
              (func (i32.const 0) (i32.const 1) (i32.tstore))
              (func (result i32) (tmemory.size))
              (func (result i32) (i32.const 1) (tmemory.grow)))
            "#,
        );
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xfa, 0x28, 0x02, 0x00])
        );
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xfa, 0x36, 0x02, 0x00])
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x3f, 0x00]));
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x40, 0x00]));
    }

    #[test]
    fn transaction_text_simd_memory_operators_encode() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (memory 1)
              (func (result v128) (i32.const 0) (v128.tload))
              (func (result v128) (i32.const 0) (v128.tload8x8_s))
              (func (result v128) (i32.const 0) (v128.tload8x8_u))
              (func (result v128) (i32.const 0) (v128.tload16x4_s))
              (func (result v128) (i32.const 0) (v128.tload16x4_u))
              (func (result v128) (i32.const 0) (v128.tload32x2_s))
              (func (result v128) (i32.const 0) (v128.tload32x2_u))
              (func (result v128) (i32.const 0) (v128.tload8_splat))
              (func (result v128) (i32.const 0) (v128.tload16_splat))
              (func (result v128) (i32.const 0) (v128.tload32_splat))
              (func (result v128) (i32.const 0) (v128.tload64_splat))
              (func (i32.const 0) (v128.const i32x4 0 0 0 0) (v128.tstore))
              (func (result v128)
                (v128.tload8_lane 0 (i32.const 0) (v128.const i32x4 0 0 0 0)))
              (func (result v128)
                (v128.tload16_lane 0 (i32.const 0) (v128.const i32x4 0 0 0 0)))
              (func (result v128)
                (v128.tload32_lane 0 (i32.const 0) (v128.const i32x4 0 0 0 0)))
              (func (result v128)
                (v128.tload64_lane 0 (i32.const 0) (v128.const i32x4 0 0 0 0)))
              (func
                (v128.tstore8_lane 0 (i32.const 0) (v128.const i32x4 0 0 0 0)))
              (func
                (v128.tstore16_lane 0 (i32.const 0) (v128.const i32x4 0 0 0 0)))
              (func
                (v128.tstore32_lane 0 (i32.const 0) (v128.const i32x4 0 0 0 0)))
              (func
                (v128.tstore64_lane 0 (i32.const 0) (v128.const i32x4 0 0 0 0)))
              (func (result v128) (i32.const 0) (v128.tload32_zero))
              (func (result v128) (i32.const 0) (v128.tload64_zero)))
            "#,
        );

        for opcode in [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x54, 0x55,
            0x56, 0x57, 0x58, 0x59, 0x5a, 0x5b, 0x5c, 0x5d,
        ] {
            let mut bytes = vec![0xfa];
            <u32 as Encode>::encode(&(0x7d | (opcode << 8)), &mut bytes);
            assert!(
                wasm.windows(bytes.len()).any(|window| window == bytes),
                "missing packed v128 transaction SIMD opcode 0x{bytes:02x?}"
            );
        }
    }

    #[test]
    fn transaction_text_table_operators_encode() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (ttable $t 1 funcref)
              (func (result funcref) (i32.const 0) (ttable.get $t))
              (func (i32.const 0) (ref.null func) (ttable.set $t))
              (func (result i32) (ttable.size $t))
              (func (result i32) (ref.null func) (i32.const 1) (ttable.grow $t))
              (telem $e func $target)
              (func $target)
              (func (i32.const 0) (ref.null func) (i32.const 1) (ttable.fill $t))
              (func (i32.const 0) (i32.const 0) (i32.const 1) (ttable.copy $t $t))
              (func (i32.const 0) (i32.const 0) (i32.const 1) (ttable.init $t $e)))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x25, 0x00]));
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x26, 0x00]));
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xfa, 0xfc, 0x20, 0x00])
        );
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xfa, 0xfc, 0x1e, 0x00])
        );
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xfa, 0xfc, 0x22, 0x00])
        );
        assert!(
            wasm.windows(5)
                .any(|window| window == [0xfa, 0xfc, 0x1c, 0x00, 0x00])
        );
        assert!(
            wasm.windows(5)
                .any(|window| window == [0xfa, 0xfc, 0x18, 0x00, 0x00])
        );
    }

    global_kind_test! {
    fn transaction_text_module_aliases_encode(parse_transaction_text, persistent) {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $sig (tfunc (result i32)))
              (tmemory 1)
              (tglobal $g (mut i32) (i32.const 0))
              (tfunc (type $sig) (result i32)
                (tglobal.get $g)))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xfa, 0x23, 0x00]));
    }
    }

    global_kind_test! {
    fn transaction_text_module_aliases_emit_native_namespace_bits(parse_transaction_text, persistent) {
        let wasm = parse_transaction_text(
            r#"
            (module
              (tmemory 1)
              (tglobal (mut i32) (i32.const 0)))
            "#,
        );
        assert!(wasm.windows(5).any(|window| window == [5, 3, 1, 0x40, 1]));
        assert!(wasm.windows(8).any(|window| window == [6, 6, 1, 0x7f, if persistent { 0x51 } else { 0x41 }, 0x41, 0, 0x0b]));
        assert!(!has_transaction_objects_custom_section(&wasm));
    }
    }

    #[test]
    fn transaction_text_ttable_aliases_emit_native_namespace_bit() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (ttable 1 tfuncref))
            "#,
        );
        assert!(
            wasm.windows(8)
                .any(|window| window == [4, 6, 1, 0xf0, 0x7d, 0, 0x40, 1])
        );
        assert!(!has_transaction_objects_custom_section(&wasm));
    }

    #[test]
    fn transaction_text_tfuncref_is_distinct_from_funcref() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (table 1 tfuncref))
            "#,
        );
        assert!(
            wasm.windows(8)
                .any(|window| window == [4, 6, 1, 0xf0, 0x7d, 0, 0, 1])
        );
        assert!(!has_transaction_objects_custom_section(&wasm));
    }

    #[test]
    fn transaction_text_indexed_tref_uses_native_concrete_encoding() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $t (tfunc))
              (table 1 (tref null $t)))
            "#,
        );
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xe3, 0x7d, 0x00, 0x00])
        );
        assert!(!has_transaction_objects_custom_section(&wasm));
    }

    #[test]
    fn transaction_text_rejects_exact_transactional_heap_during_parse() {
        let text = r#"(module
            (type $t (tfunc))
            (table 1 (tref null (exact $t))))"#;
        let buf = crate::parser::ParseBuffer::new(text).unwrap();
        let error = crate::parser::parse::<crate::Wat<'_>>(&buf).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`tref` cannot use an exact heap type"),
            "unexpected diagnostic: {error}",
        );
        let error = wat::parse_str(text).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`tref` cannot use an exact heap type"),
            "unexpected public parse diagnostic: {error}",
        );
    }

    #[test]
    fn transaction_text_abstract_tref_uses_native_heap_type_and_permission() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (global (tref null tany) (tref.null tany))
              (global (tref null read tany) (tref.null tany)))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0xee, 0x7d, 0x00]));
        assert!(wasm.windows(3).any(|window| window == [0xee, 0x7d, 0x01]));
        assert!(!wasm.windows(1).any(|window| window == [0x6e]));
    }

    #[test]
    fn transaction_text_rejects_ordinary_ref_heaps_and_permissions() {
        for text in [
            "(module (global (tref null any) (tref.null tany)))",
            "(module (global (ref null tany) (ref.null any)))",
            "(module (global (ref null read any) (ref.null any)))",
        ] {
            assert!(wat::parse_str(text).is_err(), "{text}");
        }
    }

    #[test]
    fn transaction_text_data_alias_encodes_active_data() {
        let wasm = parse_transaction_text(
            r#"
              (module
                (tmemory 1)
                (tdata (i32.const 0) "abcdefgh"))
            "#,
        );
        assert!(wasm.windows(8).any(|window| window == b"abcdefgh"));
    }

    #[test]
    fn transaction_text_data_alias_accepts_explicit_tmemory_index() {
        let wasm = parse_transaction_text(
            r#"
              (module
                (tmemory 1)
                (tdata (tmemory 0) (i32.const 0) "abcdefgh"))
            "#,
        );
        assert!(wasm.windows(8).any(|window| window == b"abcdefgh"));
    }

    #[test]
    fn transaction_text_tdata_drop_resolves_named_data_segment() {
        let wasm = parse_transaction_text(
            r#"
              (module
                (tdata $p "x")
                (tfunc (tdata.drop $p)))
            "#,
        );
        assert!(
            wasm.windows(4)
                .any(|window| window == [0xfa, 0xfc, 0x12, 0x00])
        );
    }

    #[test]
    fn transaction_text_tmemory_init_resolves_named_data_segment() {
        let wasm = parse_transaction_text(
            r#"
              (module
                (tmemory 1)
                (tdata $p "x")
                (tfunc
                  (tmemory.init $p (i32.const 0) (i32.const 0) (i32.const 0))))
            "#,
        );
        assert!(
            wasm.windows(5)
                .any(|window| window == [0xfa, 0xfc, 0x10, 0x00, 0x00])
        );
    }

    #[test]
    fn transaction_text_inline_tmemory_data_alias_uses_native_memory_bit() {
        let wasm = parse_transaction_text(
            r#"
              (module
                (tmemory (tdata "abcdefgh")))
            "#,
        );
        assert!(!has_transaction_objects_custom_section(&wasm));
        assert!(wasm.windows(8).any(|window| window == b"abcdefgh"));
    }

    #[test]
    fn transaction_text_inline_segments_require_matching_namespace() {
        for source in [
            "(module (memory (tdata \"x\")))",
            "(module (tmemory (data \"x\")))",
            "(module (table funcref (telem)))",
            "(module (ttable funcref (elem)))",
        ] {
            assert!(wat::parse_str(source).is_err());
        }
    }

    global_kind_test! {
    fn transaction_text_import_aliases_emit_native_kinds(parse_transaction_text, persistent) {
        let wasm = parse_transaction_text(
            r#"
            (module
              (import "env" "memory" (tmemory 1))
              (import "env" "global" (tglobal (mut i32)))
              (tmemory 1)
              (tglobal (mut i32) (i32.const 0)))
            "#,
        );
        assert!(wasm.windows(3).any(|window| window == [0x42, 0x40, 1]));
        assert!(wasm.windows(3).any(|window| window == [if persistent { 0x53 } else { 0x43 }, 0x7f, if persistent { 0x51 } else { 0x41 }]));
        assert!(!has_transaction_objects_custom_section(&wasm));
    }
    }

    global_kind_test! {
    fn transaction_text_export_kind_aliases_emit_native_kinds(parse_transaction_text, persistent) {
        let wasm = parse_transaction_text(
            r#"
            (module
              (tmemory $m 1)
              (tglobal $g (mut i32) (i32.const 0))
              (tfunc $f)
              (export "f" (tfunc $f))
              (export "m" (tmemory $m))
              (export "g" (tglobal $g)))
            "#,
        );
        assert!(wasm.windows(2).any(|window| window == [0x42, 0]));
        assert!(wasm.windows(2).any(|window| window == [if persistent { 0x53 } else { 0x43 }, 0]));
        assert!(!has_transaction_objects_custom_section(&wasm));
    }
    }

    #[test]
    fn transaction_text_tfunc_aliases_do_not_emit_metadata() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (tmemory 1)
              (tfunc (export "size") (result i32)
                (tmemory.size)))
            "#,
        );
        assert!(!has_transaction_objects_custom_section(&wasm));
    }

    #[test]
    fn transaction_text_wast_invoke_alias_parses() {
        let buf = crate::parser::ParseBuffer::new(
            r#"
            (module
              (tmemory 1)
              (tfunc (export "size") (result i32) (tmemory.size)))
            (assert_return (tinvoke "size") (i32.const 1))
            "#,
        )
        .unwrap();
        let wast = crate::parser::parse::<crate::Wast<'_>>(&buf).unwrap();
        assert_eq!(wast.directives.len(), 2);
    }

    #[test]
    fn transaction_text_reference_type_aliases_parse() {
        parse_transaction_text(
            r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (type $a (tarray (mut (tref null $s))))
              (type $f (tfunc (param (tref tfunc)) (result tanyref)))
              (table 1 (tref null tfunc))
              (global tanyref (tref.null tany))
              (global tnullref (tref.null tnone))
              (global texterntref (tref.null textern))
              (global tstructref (tref.null tstruct))
              (global tarrayref (tref.null tarray))
              (func (param (tref null textern)) (result (tref null tfunc))
                (drop (local.get 0))
                (tref.null tnofunc)))
            "#,
        );
    }

    #[test]
    fn transactional_references_cover_type_positions_and_permissions() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $t (tfunc))
              (type $s (tstruct
                (field (tref null none tany))
                (field (tref null read tfunc))
                (field (tref null write $t))))
              (table 1 (tref null none tany))
              (table 1 (tref null read tfunc))
              (table 1 (tref null write $t))
              (global (tref null none tany) (tref.null tany))
              (global (tref null read tfunc) (tref.null tfunc))
              (global (tref null write $t) (tref.null $t))
              (tfunc
                (param (tref null none tany))
                (param (tref null read tfunc))
                (param (tref null write $t))
                (result (tref null none tany))
                (block (result (tref null none tany))
                  (tref.null tany))
                (drop (tref.null tfunc))
                (drop (tref.null textern))
                (drop (tref.null teq))
                (drop (tref.null tstruct))
                (drop (tref.null tarray))
                (drop (tref.null ti31))
                (drop (tref.null tnone))
                (drop (tref.null tnofunc))
                (drop (tref.null tnoextern))
                (drop (tref.null $t))))
            "#,
        );
        for heap_tag in [0xf0, 0xef, 0xee, 0xed, 0xec, 0xeb, 0xea, 0xf1, 0xf3, 0xf2] {
            assert!(
                wasm.windows(2).any(|bytes| bytes == [heap_tag, 0x7d]),
                "missing native transactional heap tag 0x{heap_tag:x}",
            );
        }
        assert!(
            wasm.windows(2).any(|bytes| bytes == [0xe3, 0x7d]),
            "missing concrete transactional reference encoding",
        );
    }

    #[test]
    fn transactional_composite_types_emit_native_type_bytes() {
        let wasm = parse_transaction_text(
            r#"(module
                  (type $s (tstruct))
                  (type $a (tarray i32)))"#,
        );
        assert!(
            wasm.windows(3).any(|bytes| bytes == [0xdf, 0x7d, 0x00]),
            "missing native DefTStructT encoding",
        );
        assert!(
            wasm.windows(4)
                .any(|bytes| bytes == [0xde, 0x7d, 0x7f, 0x00]),
            "missing native DefTArrayT encoding",
        );
        assert!(!wasm.windows(2).any(|bytes| bytes == [0x5f, 0x00]));
        assert!(!wasm.windows(3).any(|bytes| bytes == [0x5e, 0x7f, 0x00]));
    }

    #[test]
    fn transactional_gc_uses_only_transactional_composite_types() {
        for module in [
            r#"(module
                  (type $s (tstruct))
                  (func (drop (struct.new_default $s))))"#,
            r#"(module
                  (type $s (struct))
                  (func (tblock ((drop (tstruct.new_default $s))))))"#,
            r#"(module
                  (type $a (tarray i32))
                  (func (drop (array.new_default $a (i32.const 1)))))"#,
            r#"(module
                  (type $a (array i32))
                  (func (drop (tarray.new_default $a (i32.const 1)))))"#,
        ] {
            let wasm = parse_transaction_text(module);
            assert!(
                wasmparser::Validator::new().validate_all(&wasm).is_err(),
                "cross-domain GC type was accepted: {module}",
            );
        }
    }

    #[test]
    fn transactional_gc_results_preserve_concrete_identity_and_permissions() {
        let wasm = parse_transaction_text(
            r#"(module
                  (type $s (tstruct (field i32)))
                  (type $immutable (tarray i32))
                  (type $mutable (tarray (mut i32)))
                  (tfunc (result (tref write $s))
                    (tstruct.new $s (i32.const 1)))
                  (func (result (tref read $immutable))
                    (tarray.new $immutable (i32.const 1) (i32.const 2)))
                  (tfunc (result (tref write $mutable))
                    (tarray.new $mutable (i32.const 1) (i32.const 2)))
                  (func (result (tref read tarray))
                    (tarray.new $immutable (i32.const 1) (i32.const 2)))
                  (func (result (tref read teq))
                    (tarray.new $immutable (i32.const 1) (i32.const 2)))
                  (tfunc (result (tref read tstruct))
                    (tstruct.new $s (i32.const 1)))
                  (tfunc (result (tref none tany))
                    (tstruct.new $s (i32.const 1))))"#,
        );
        wasmparser::Validator::new().validate_all(&wasm).unwrap();
    }

    #[test]
    fn transactional_reference_text_rejects_cross_domain_and_shared_heaps() {
        for text in [
            "(module (global (ref null tany) (ref.null any)))",
            "(module (global (tref null func) (tref.null tfunc)))",
            "(module (global (tref null (shared tany)) (tref.null tany)))",
        ] {
            assert!(
                wat::parse_str(text).is_err(),
                "accepted invalid text: {text}"
            );
        }
    }

    #[test]
    fn transaction_wast_reference_assert_aliases_parse() {
        let text = r#"
            (module
              (tfunc (export "get") (result texterntref) (tref.null textern))
              (tfunc (export "set") (param texterntref)))
            (assert_return (tinvoke "get") (tref.null textern))
            (assert_return (tinvoke "set" (tref.textern 1)))
            (assert_return (tinvoke "get") (tref.textern 1))
        "#;
        let buf = crate::parser::ParseBuffer::new(text).unwrap();
        crate::parser::parse::<crate::Wast<'_>>(&buf).unwrap();
    }

    #[test]
    fn transaction_text_reference_object_operator_aliases_parse() {
        let text = r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (type $a (tarray (mut i32)))
              (func
                (local $r tanyref)
                (local $sref (tref read $s))
                (local $wref (tref write $s))
                (drop (tref.ti31 (i32.const 7)))
                (drop (ti31.get_s (tref.ti31 (i32.const 7))))
                (drop (ti31.get_u (tref.ti31 (i32.const 7))))
                (drop (tany.convert_textern (tref.null textern)))
                (drop (textern.convert_tany (local.get $r)))
                (drop (tref.as_non_null (local.get $r)))
                (drop (tref.cast tanyref (local.get $r)))
                (drop (tref.cast_read (local.get $r)))
                (drop (tref.cast_write (local.get $r)))
                (drop (tref.test tanyref (local.get $r)))
                (drop (block $l (result tanyref)
                  (br_on_tnull $l (local.get $r))
                  (tref.null tany)))
                (drop (block $l2 (result tanyref)
                  (br_on_tnon_null $l2 (local.get $r))
                  (tref.null tany)))
                (drop (tblock (result i32) ((i32.const 1)) (else (i32.const 2))))
                (drop (tstruct.new_default $s))
                (drop (tstruct.new $s (i32.const 1)))
                (drop (tstruct.get $s 0 (tref.cast_read (local.get $r))))
                (tstruct.set $s 0 (tref.cast_write (local.get $r)) (i32.const 2))
                (drop (tarray.new_default $a (i32.const 0)))
                (drop (tarray.new $a (i32.const 0) (i32.const 1)))
                (drop (tarray.len (tref.cast_read (local.get $r))))
                (drop (tarray.get $a (tref.cast_read (local.get $r)) (i32.const 0)))
                (tarray.set $a (tref.cast_write (local.get $r)) (i32.const 0) (i32.const 1))
                (tarray.fill $a (tref.cast_write (local.get $r)) (i32.const 0) (i32.const 1) (i32.const 1))
                (tarray.copy $a $a (tref.cast_write (local.get $r)) (i32.const 0)
                                (tref.cast_read (local.get $r)) (i32.const 0) (i32.const 1))
                (tarray.init_data $a 0 (tref.cast_write (local.get $r)) (i32.const 0) (i32.const 0) (i32.const 0))
                (tarray.init_elem $a 0 (tref.cast_write (local.get $r)) (i32.const 0) (i32.const 0) (i32.const 0))))
        "#;
        let buf = crate::parser::ParseBuffer::new(text).unwrap();
        crate::parser::parse::<crate::Wast<'_>>(&buf).unwrap();
    }

    #[test]
    fn transaction_text_reference_object_operator_aliases_use_transaction_prefix() {
        let wasm = parse_transaction_text(
            r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (type $ps (tstruct (field (mut i8))))
              (type $a (tarray (mut i32)))
              (type $b (tarray (mut i8)))
              (type $ra (tarray (mut funcref)))
              (tdata $d "\00\01")
              (func $f)
              (telem $e func $f $f)
              (tfunc (local $r tanyref)
                (drop (tstruct.new_default $s))
                (drop (tstruct.new $s (i32.const 1)))
                (drop (tstruct.get $s 0 (tref.cast_read (local.get $r))))
                (drop (tstruct.get_s $ps 0 (tref.cast_read (local.get $r))))
                (drop (tstruct.get_u $ps 0 (tref.cast_read (local.get $r))))
                (tstruct.set $s 0 (tref.cast_write (local.get $r)) (i32.const 2))
                (drop (tarray.new_default $a (i32.const 0)))
                (drop (tarray.new $a (i32.const 0) (i32.const 1)))
                (drop (tarray.new_fixed $a 2 (i32.const 0) (i32.const 1)))
                (drop (tarray.new_data $b $d (i32.const 0) (i32.const 1)))
                (drop (tarray.new_elem $ra $e (i32.const 0) (i32.const 1)))
                (drop (tarray.len (tref.cast_read (local.get $r))))
                (drop (tarray.get $a (tref.cast_read (local.get $r)) (i32.const 0)))
                (drop (tarray.get_s $b (tref.cast_read (local.get $r)) (i32.const 0)))
                (drop (tarray.get_u $b (tref.cast_read (local.get $r)) (i32.const 0)))
                (tarray.set $a (tref.cast_write (local.get $r)) (i32.const 0) (i32.const 1))
                (tarray.fill $a (tref.cast_write (local.get $r)) (i32.const 0) (i32.const 1) (i32.const 1))
                (tarray.copy $a $a (tref.cast_write (local.get $r)) (i32.const 0)
                                (tref.cast_read (local.get $r)) (i32.const 0) (i32.const 1))
                (tarray.init_data $b $d (tref.cast_write (local.get $r)) (i32.const 0) (i32.const 0) (i32.const 0))
                (tarray.init_elem $ra $e (tref.cast_write (local.get $r)) (i32.const 0) (i32.const 0) (i32.const 0))
                (drop (tref.ti31 (i32.const 7)))
                (drop (ti31.get_s (tref.ti31 (i32.const 7))))
                (drop (ti31.get_u (tref.ti31 (i32.const 7))))
                (drop (tany.convert_textern (tref.null textern)))
                (drop (textern.convert_tany (local.get $r)))))
            "#,
        );

        for opcode in [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x20,
        ] {
            let bytes = if opcode == 0 {
                vec![0xfa, 0x7b]
            } else {
                vec![0xfa, 0xfb, opcode << 1]
            };
            assert!(
                wasm.windows(bytes.len()).any(|window| window == bytes),
                "missing packed transactional object opcode {bytes:02x?}"
            );
        }
    }
}
