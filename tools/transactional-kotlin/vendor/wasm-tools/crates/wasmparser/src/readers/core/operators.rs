/* Copyright 2018 Mozilla Foundation
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

use crate::limits::{MAX_WASM_CATCHES, MAX_WASM_HANDLERS};
use crate::prelude::*;
use crate::{BinaryReader, Error, FromReader, Result, ValType};
use core::{fmt, mem};

/// Represents a block type.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BlockType {
    /// The block produces consumes nor produces any values.
    Empty,
    /// The block produces a singular value of the given type ([] -> \[t]).
    Type(ValType),
    /// The block is described by a function type.
    ///
    /// The index is to a function type in the types section.
    FuncType(u32),
}

/// The kind of a control flow `Frame`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// A Wasm `block` control block.
    Block,
    /// A Wasm `if` control block.
    If,
    /// A Wasm `else` control block.
    Else,
    /// A transaction `tblock` control block.
    TransactionBlock,
    /// A transaction `ttry` control block.
    TransactionTry,
    /// The handler arm of a transaction control block.
    TransactionHandler,
    /// A Wasm `loop` control block.
    Loop,
    /// A Wasm `try` control block.
    ///
    /// # Note
    ///
    /// This belongs to the Wasm exception handling proposal.
    TryTable,
    /// A Wasm legacy `try` control block.
    ///
    /// # Note
    ///
    /// See: `WasmFeatures::legacy_exceptions` Note in `crates/wasmparser/src/features.rs`
    LegacyTry,
    /// A Wasm legacy `catch` control block.
    ///
    /// # Note
    ///
    /// See: `WasmFeatures::legacy_exceptions` Note in `crates/wasmparser/src/features.rs`
    LegacyCatch,
    /// A Wasm legacy `catch_all` control block.
    ///
    /// # Note
    ///
    /// See: `WasmFeatures::legacy_exceptions` Note in `crates/wasmparser/src/features.rs`
    LegacyCatchAll,
}

/// Represents a memory immediate in a WebAssembly memory instruction.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct MemArg {
    /// Alignment, stored as `n` where the actual alignment is `2^n`
    pub align: u8,
    /// Maximum alignment, stored as `n` where the actual alignment is `2^n`.
    ///
    /// Note that this field is not actually read from the binary format, it
    /// will be a constant depending on which instruction this `MemArg` is a
    /// payload for.
    pub max_align: u8,
    /// A fixed byte-offset that this memory immediate specifies.
    ///
    /// Note that the memory64 proposal can specify a full 64-bit byte offset
    /// while otherwise only 32-bit offsets are allowed. Once validated
    /// memory immediates for 32-bit memories are guaranteed to be at most
    /// `u32::MAX` whereas 64-bit memories can use the full 64-bits.
    pub offset: u64,
    /// The index of the memory this immediate points to.
    ///
    /// Note that this points within the module's own memory index space, and
    /// is always zero unless the multi-memory proposal of WebAssembly is
    /// enabled.
    pub memory: u32,
}

/// A br_table entries representation.
#[derive(Clone)]
pub struct BrTable<'a> {
    pub(crate) reader: crate::BinaryReader<'a>,
    pub(crate) cnt: u32,
    pub(crate) default: u32,
}

impl PartialEq<Self> for BrTable<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cnt == other.cnt
            && self.default == other.default
            && self.reader.remaining_buffer() == other.reader.remaining_buffer()
    }
}

impl Eq for BrTable<'_> {}

impl<'a> BrTable<'a> {
    /// Returns the number of `br_table` entries, not including the default
    /// label
    pub fn len(&self) -> u32 {
        self.cnt
    }

    /// Returns whether `BrTable` doesn't have any labels apart from the default one.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the default target of this `br_table` instruction.
    pub fn default(&self) -> u32 {
        self.default
    }

    /// Returns the list of targets that this `br_table` instruction will be
    /// jumping to.
    ///
    /// This method will return an iterator which parses each target of this
    /// `br_table` except the default target. The returned iterator will
    /// yield `self.len()` elements.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wasmparser::{BinaryReader, OperatorsReader, Operator};
    ///
    /// let buf = [0x0e, 0x02, 0x01, 0x02, 0x00];
    /// let mut reader = OperatorsReader::new(BinaryReader::new(&buf, 0));
    /// let op = reader.read().unwrap();
    /// if let Operator::BrTable { targets } = op {
    ///     let targets = targets.targets().collect::<Result<Vec<_>, _>>().unwrap();
    ///     assert_eq!(targets, [1, 2]);
    /// }
    /// ```
    pub fn targets(&self) -> BrTableTargets<'_> {
        BrTableTargets {
            reader: self.reader.clone(),
            remaining: self.cnt,
        }
    }
}

/// An iterator over the targets of a [`BrTable`].
///
/// # Note
///
/// This iterator parses each target of the underlying `br_table`
/// except for the default target.
/// The iterator will yield exactly as many targets as the `br_table` has.
pub struct BrTableTargets<'a> {
    reader: crate::BinaryReader<'a>,
    remaining: u32,
}

impl<'a> Iterator for BrTableTargets<'a> {
    type Item = Result<u32>;

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = usize::try_from(self.remaining).unwrap_or_else(|error| {
            panic!("could not convert remaining `u32` into `usize`: {error}")
        });
        (remaining, Some(remaining))
    }

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            if !self.reader.eof() {
                return Some(Err(Error::new(
                    "trailing data in br_table",
                    self.reader.original_position(),
                )));
            }
            return None;
        }
        self.remaining -= 1;
        Some(self.reader.read_var_u32())
    }
}

impl fmt::Debug for BrTable<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut f = f.debug_struct("BrTable");
        f.field("count", &self.cnt);
        f.field("default", &self.default);
        match self.targets().collect::<Result<Vec<_>>>() {
            Ok(targets) => {
                f.field("targets", &targets);
            }
            Err(_) => {
                f.field("reader", &self.reader);
            }
        }
        f.finish()
    }
}

/// An IEEE binary32 immediate floating point value, represented as a u32
/// containing the bit pattern.
///
/// All bit patterns are allowed.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Ieee32(pub(crate) u32);

impl Ieee32 {
    /// Gets the underlying bits of the 32-bit float.
    pub fn bits(self) -> u32 {
        self.0
    }
}

impl From<f32> for Ieee32 {
    fn from(value: f32) -> Self {
        Ieee32 {
            0: u32::from_le_bytes(value.to_le_bytes()),
        }
    }
}

impl From<Ieee32> for f32 {
    fn from(bits: Ieee32) -> f32 {
        f32::from_bits(bits.bits())
    }
}

/// An IEEE binary64 immediate floating point value, represented as a u64
/// containing the bit pattern.
///
/// All bit patterns are allowed.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Ieee64(pub(crate) u64);

impl Ieee64 {
    /// Gets the underlying bits of the 64-bit float.
    pub fn bits(self) -> u64 {
        self.0
    }
}

impl From<f64> for Ieee64 {
    fn from(value: f64) -> Self {
        Ieee64 {
            0: u64::from_le_bytes(value.to_le_bytes()),
        }
    }
}

impl From<Ieee64> for f64 {
    fn from(bits: Ieee64) -> f64 {
        f64::from_bits(bits.bits())
    }
}

/// Represents a 128-bit vector value.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct V128(pub(crate) [u8; 16]);

impl V128 {
    /// Gets the bytes of the vector value.
    pub fn bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Gets a signed 128-bit integer value from the vector's bytes.
    pub fn i128(&self) -> i128 {
        i128::from_le_bytes(self.0)
    }
}

impl From<V128> for i128 {
    fn from(bits: V128) -> i128 {
        bits.i128()
    }
}

impl From<V128> for u128 {
    fn from(bits: V128) -> u128 {
        u128::from_le_bytes(bits.0)
    }
}

impl From<i128> for V128 {
    fn from(value: i128) -> Self {
        V128(i128::to_le_bytes(value))
    }
}

impl From<u128> for V128 {
    fn from(value: u128) -> Self {
        V128(u128::to_le_bytes(value))
    }
}

/// Represents the memory ordering for atomic instructions.
///
/// For an in-depth explanation of memory orderings, see the C++ documentation
/// for [`memory_order`] or the Rust documentation for [`atomic::Ordering`].
///
/// [`memory_order`]: https://en.cppreference.com/w/cpp/atomic/memory_order
/// [`atomic::Ordering`]: https://doc.rust-lang.org/std/sync/atomic/enum.Ordering.html
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Ordering {
    /// For a load, it acquires; this orders all operations before the last
    /// "releasing" store. For a store, it releases; this orders all operations
    /// before it at the next "acquiring" load.
    AcqRel,
    /// Like `AcqRel` but all threads see all sequentially consistent operations
    /// in the same order.
    SeqCst,
}

macro_rules! define_operator {
    ($(@$proposal:ident $op:ident $({ $($payload:tt)* })? => $visit:ident ($($ann:tt)*))*) => {
        /// Instructions as defined [here].
        ///
        /// [here]: https://webassembly.github.io/spec/core/binary/instructions.html
        #[derive(Debug, Clone, Eq, PartialEq)]
        #[allow(missing_docs)]
        #[non_exhaustive]
        pub enum Operator<'a> {
            $(
                $op $({ $($payload)* })?,
            )*
        }
    }
}
crate::for_each_operator!(define_operator);

/// A trait representing the stack of frames within a function.
///
/// The [`BinaryReader::visit_operator`] and
/// [`OperatorsReaders`](crate::OperatorsReader) type use
/// information about the current frame kind to enforce the syntactic
/// requirements of the binary format.
pub trait FrameStack {
    /// The current frame kind.
    fn current_frame(&self) -> Option<FrameKind>;
}

/// The Wasm control stack for the [`OperatorsReader`].
#[derive(Debug, Default, Clone)]
pub struct ControlStack {
    /// All frames on the control stack excluding the top-most frame.
    frames: Vec<FrameKind>,
    /// The top-most frame on the control stack if any.
    top: Option<FrameKind>,
}

impl ControlStack {
    /// Resets `self` but keeps heap allocations.
    pub fn clear(&mut self) {
        self.frames.clear();
        self.top = None;
    }

    /// Returns `true` if `self` is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.top.is_none()
    }

    /// Pushes the `frame` to `self`.
    #[inline]
    pub fn push(&mut self, frame: FrameKind) {
        if let Some(old_top) = self.top.replace(frame) {
            self.frames.push(old_top);
        }
    }

    /// Pops the top-most [`FrameKind`] from `self`.
    pub fn pop(&mut self) -> Option<FrameKind> {
        mem::replace(&mut self.top, self.frames.pop())
    }

    /// Returns the top-mot [`FrameKind`].
    #[inline]
    pub fn last(&self) -> Option<FrameKind> {
        self.top
    }
}

/// Adapters from VisitOperators to FrameStacks
struct FrameStackAdapter<'a, T> {
    stack: &'a mut ControlStack,
    visitor: &'a mut T,
}

impl<T> FrameStack for FrameStackAdapter<'_, T> {
    fn current_frame(&self) -> Option<FrameKind> {
        self.stack.last()
    }
}

struct SingleFrameAdapter<'a, T> {
    current_frame: FrameKind,
    visitor: &'a mut T,
}

impl<T> FrameStack for SingleFrameAdapter<'_, T> {
    fn current_frame(&self) -> Option<FrameKind> {
        Some(self.current_frame)
    }
}

/// A reader for a core WebAssembly function's operators. The [`OperatorsReader`] internally
/// maintains a stack of the kinds of frames within an expression or function body.
/// This is necessary to enforce the syntactic requirements of the binary format.
/// The BinaryReader can also be used to read the operators by providing an external [`FrameStack`] instance.
#[derive(Clone)]
pub struct OperatorsReader<'a> {
    reader: BinaryReader<'a>,
    stack: ControlStack,
}

/// External handle to the internal allocations used by the OperatorsReader
///
/// This is created with either the `Default` implementation or with
/// [`OperatorsReader::into_allocations`]. It is then passed as an argument to
/// [`OperatorsReader::new`] to provide a means of reusing allocations
/// between each expression or function body.
#[derive(Default)]
pub struct OperatorsReaderAllocations(ControlStack);

impl<'a> OperatorsReader<'a> {
    /// Creates a new reader for an expression (instruction sequence).
    ///
    /// This method, in conjunction with [`OperatorsReader::into_allocations`],
    /// provides a means to reuse allocations across reading each
    /// individual expression or function body. Note that it is also sufficient
    /// to call this method with `Default::default()` if no prior allocations are
    /// available.
    pub fn new(reader: BinaryReader<'a>) -> Self {
        Self::new_with_allocs(reader, Default::default())
    }

    /// Same as [`OperatorsReader::new`] except that the
    /// [`OperatorsReaderAllocations`] can be specified here to amortize the
    /// cost of them over multiple readers.
    pub fn new_with_allocs(
        reader: BinaryReader<'a>,
        mut allocs: OperatorsReaderAllocations,
    ) -> Self {
        allocs.0.clear();
        allocs.0.push(FrameKind::Block);
        Self {
            reader,
            stack: allocs.0,
        }
    }

    /// Get binary reader
    pub fn get_binary_reader(&self) -> BinaryReader<'a> {
        self.reader.clone()
    }

    /// Determines if the reader is at the end of the operators.
    pub fn eof(&self) -> bool {
        self.reader.eof()
    }

    /// Gets the original position of the reader.
    pub fn original_position(&self) -> u64 {
        self.reader.original_position()
    }

    /// Returns whether there is an `end` opcode followed by eof remaining in
    /// this reader.
    pub fn is_end_then_eof(&self) -> bool {
        self.reader.is_end_then_eof()
    }

    /// Consumes this reader and returns the underlying allocations that
    /// were used to store the frame stack.
    ///
    /// The returned value here can be paired with
    /// [`OperatorsReader::new`] to reuse the allocations already
    /// created by this reader.
    pub fn into_allocations(self) -> OperatorsReaderAllocations {
        OperatorsReaderAllocations(self.stack)
    }

    /// Reads the next available `Operator`.
    ///
    /// # Errors
    ///
    /// If `OperatorsReader` has less bytes remaining than required to parse
    /// the `Operator`, or if the input is malformed.
    pub fn read(&mut self) -> Result<Operator<'a>> {
        self.visit_operator(&mut OperatorFactory)
    }

    /// Visit the next available operator with the specified [`VisitOperator`] instance.
    ///
    /// Note that this does not implicitly propagate any additional information such as instruction
    /// offsets. In order to do so, consider storing such data within the visitor before visiting.
    ///
    /// # Errors
    ///
    /// If `OperatorsReader` has less bytes remaining than required to parse the `Operator`,
    /// or if the input is malformed.
    ///
    /// # Examples
    ///
    /// Store an offset for use in diagnostics or any other purposes:
    ///
    /// ```
    /// # use wasmparser::{OperatorsReader, VisitOperator, Result, for_each_visit_operator};
    ///
    /// pub fn dump(mut reader: OperatorsReader) -> Result<()> {
    ///     let mut visitor = Dumper { offset: 0 };
    ///     while !reader.eof() {
    ///         visitor.offset = reader.original_position();
    ///         reader.visit_operator(&mut visitor)?;
    ///     }
    ///     Ok(())
    /// }
    ///
    /// struct Dumper {
    ///     offset: u64
    /// }
    ///
    /// macro_rules! define_visit_operator {
    ///     ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
    ///         $(
    ///             fn $visit(&mut self $($(,$arg: $argty)*)?) -> Self::Output {
    ///                 println!("{}: {}", self.offset, stringify!($visit));
    ///             }
    ///         )*
    ///     }
    /// }
    ///
    /// impl<'a> VisitOperator<'a> for Dumper {
    ///     type Output = ();
    ///     for_each_visit_operator!(define_visit_operator);
    /// }
    ///
    /// ```
    pub fn visit_operator<T>(&mut self, visitor: &mut T) -> Result<<T as VisitOperator<'a>>::Output>
    where
        T: VisitOperator<'a>,
    {
        self.reader.visit_operator(&mut FrameStackAdapter {
            stack: &mut self.stack,
            visitor,
        })
    }

    /// Reads an operator with its offset.
    pub fn read_with_offset(&mut self) -> Result<(Operator<'a>, u64)> {
        let pos = self.reader.original_position();
        Ok((self.read()?, pos))
    }

    /// Converts to an iterator of operators paired with offsets.
    pub fn into_iter_with_offsets(self) -> OperatorsIteratorWithOffsets<'a> {
        OperatorsIteratorWithOffsets {
            reader: self,
            err: false,
        }
    }

    pub(crate) fn skip_const_expr(&mut self) -> Result<()> {
        // TODO add skip_operator() method and/or validate ConstExpr operators.
        loop {
            if let Operator::End = self.read()? {
                if self.current_frame().is_some() {
                    bail!(
                        self.original_position(),
                        "control frames remain at end of expression"
                    );
                }
                return Ok(());
            }
        }
    }

    /// Function that must be called after the last opcode has been processed.
    ///
    /// This function returns an error if there is extra data after the operators.
    /// It does *not* check the binary format requirement that if the data count
    /// section is absent, a data index may not occur in the code section.
    pub fn finish(&self) -> Result<()> {
        self.reader.finish_expression(self)
    }
}

impl<'a> FrameStack for OperatorsReader<'a> {
    fn current_frame(&self) -> Option<FrameKind> {
        self.stack.last()
    }
}

impl<'a> IntoIterator for OperatorsReader<'a> {
    type Item = Result<Operator<'a>>;
    type IntoIter = OperatorsIterator<'a>;

    /// Reads content of the code section.
    ///
    /// # Examples
    /// ```
    /// # use wasmparser::{Operator, CodeSectionReader, Result, BinaryReader};
    /// # let data: &[u8] = &[
    /// #     0x01, 0x03, 0x00, 0x01, 0x0b];
    /// let reader = BinaryReader::new(data, 0);
    /// let code_reader = CodeSectionReader::new(reader).unwrap();
    /// for body in code_reader {
    ///     let body = body.expect("function body");
    ///     let mut op_reader = body.get_operators_reader().expect("op reader");
    ///     let ops = op_reader.into_iter().collect::<Result<Vec<Operator>>>().expect("ops");
    ///     assert!(
    ///         if let [Operator::Nop, Operator::End] = ops.as_slice() { true } else { false },
    ///         "found {:?}",
    ///         ops
    ///     );
    /// }
    /// ```
    fn into_iter(self) -> Self::IntoIter {
        OperatorsIterator {
            reader: self,
            err: false,
        }
    }
}

/// An iterator over a function's operators.
pub struct OperatorsIterator<'a> {
    reader: OperatorsReader<'a>,
    err: bool,
}

impl<'a> OperatorsIterator<'a> {
    /// Consumes this iterator and returns the underlying allocations.
    /// See [`OperatorsReader::into_allocations`].
    pub fn into_allocations(self) -> OperatorsReaderAllocations {
        self.reader.into_allocations()
    }
}

impl<'a> Iterator for OperatorsIterator<'a> {
    type Item = Result<Operator<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.err || self.reader.eof() {
            return None;
        }
        let result = self.reader.read();
        self.err = result.is_err();
        Some(result)
    }
}

/// An iterator over a function's operators with offsets.
pub struct OperatorsIteratorWithOffsets<'a> {
    reader: OperatorsReader<'a>,
    err: bool,
}

impl<'a> OperatorsIteratorWithOffsets<'a> {
    /// Consumes this iterator and returns the underlying allocations.
    /// See [`OperatorsReader::into_allocations`].
    pub fn into_allocations(self) -> OperatorsReaderAllocations {
        self.reader.into_allocations()
    }
}

impl<'a> Iterator for OperatorsIteratorWithOffsets<'a> {
    type Item = Result<(Operator<'a>, u64)>;

    /// Reads content of the code section with offsets.
    ///
    /// # Examples
    /// ```
    /// use wasmparser::{Operator, CodeSectionReader, Result, BinaryReader};
    /// # let data: &[u8] = &[
    /// #     0x01, 0x03, 0x00, /* offset = 23 */ 0x01, 0x0b];
    /// let reader = BinaryReader::new(data, 20);
    /// let code_reader = CodeSectionReader::new(reader).unwrap();
    /// for body in code_reader {
    ///     let body = body.expect("function body");
    ///     let mut op_reader = body.get_operators_reader().expect("op reader");
    ///     let ops = op_reader.into_iter_with_offsets().collect::<Result<Vec<(Operator, u64)>>>().expect("ops");
    ///     assert!(
    ///         if let [(Operator::Nop, 23), (Operator::End, 24)] = ops.as_slice() { true } else { false },
    ///         "found {:?}",
    ///         ops
    ///     );
    /// }
    /// ```
    fn next(&mut self) -> Option<Self::Item> {
        if self.err || self.reader.eof() {
            return None;
        }
        let result = self.reader.read_with_offset();
        self.err = result.is_err();
        Some(result)
    }
}

macro_rules! define_visit_operator {
    ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
        $(
            fn $visit(&mut self $($(,$arg: $argty)*)?) -> Self::Output;
        )*
    }
}

/// Trait implemented by types that can visit all [`Operator`] variants.
#[allow(missing_docs)]
pub trait VisitOperator<'a> {
    /// The result type of the visitor.
    type Output: 'a;

    /// Visits the [`Operator`] `op` using the given `offset`.
    ///
    /// # Note
    ///
    /// This is a convenience method that is intended for non-performance
    /// critical use cases. For performance critical implementations users
    /// are recommended to directly use the respective `visit` methods or
    /// implement [`VisitOperator`] on their own.
    fn visit_operator(&mut self, op: &Operator<'a>) -> Self::Output {
        macro_rules! visit_operator {
            ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {{
                match op {
                    $( Operator::$op $({ $($arg),* })? => self.$visit($($($arg.clone()),*)?), )*
                    #[cfg(feature = "simd")]
                    other => visit_simd_operator(self, other),
                }
            }};
        }
        crate::for_each_visit_operator!(visit_operator)
    }

    /// Returns a mutable reference to a [`VisitSimdOperator`] visitor.
    ///
    /// - If an implementer does _not_ want to support Wasm `simd` proposal
    ///   nothing has to be done since the default implementation already suffices.
    /// - If an implementer _does_ want to support Wasm `simd` proposal this
    ///   method usually is implemented as `Some(self)` where the implementing
    ///   type (`Self`) typically also implements `VisitSimdOperator`.
    ///
    /// # Example
    ///
    /// ```
    /// # macro_rules! define_visit_operator {
    /// #     ($( @$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
    /// #         $( fn $visit(&mut self $($(,$arg: $argty)*)?) {} )*
    /// #     }
    /// # }
    /// # use wasmparser::{VisitOperator, VisitSimdOperator};
    /// pub struct MyVisitor;
    ///
    /// impl<'a> VisitOperator<'a> for MyVisitor {
    ///     type Output = ();
    ///
    ///     fn simd_visitor(&mut self) -> Option<&mut dyn VisitSimdOperator<'a, Output = Self::Output>> {
    ///         Some(self)
    ///     }
    ///
    ///     // implement remaining visitation methods here ...
    ///     # wasmparser::for_each_visit_operator!(define_visit_operator);
    /// }
    ///
    /// impl VisitSimdOperator<'_> for MyVisitor {
    ///     // implement SIMD visitation methods here ...
    ///     # wasmparser::for_each_visit_simd_operator!(define_visit_operator);
    /// }
    /// ```
    #[cfg(feature = "simd")]
    fn simd_visitor(&mut self) -> Option<&mut dyn VisitSimdOperator<'a, Output = Self::Output>> {
        None
    }

    crate::for_each_visit_operator!(define_visit_operator);
}

/// Special handler for visiting `simd` and `relaxed-simd` [`Operator`] variants.
#[cfg(feature = "simd")]
fn visit_simd_operator<'a, V>(visitor: &mut V, op: &Operator<'a>) -> V::Output
where
    V: VisitOperator<'a> + ?Sized,
{
    let Some(simd_visitor) = visitor.simd_visitor() else {
        panic!("missing SIMD visitor to visit operator: {op:?}")
    };
    macro_rules! visit_simd_operator {
        ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {{
            match op {
                $( Operator::$op $({ $($arg),* })? => simd_visitor.$visit($($($arg.clone()),*)?), )*
                unexpected => unreachable!("unexpected non-SIMD operator: {unexpected:?}"),
            }
        }};
    }
    crate::for_each_visit_simd_operator!(visit_simd_operator)
}

/// Trait implemented by types that can visit all Wasm `simd` and `relaxed-simd` [`Operator`]s.
#[cfg(feature = "simd")]
#[allow(missing_docs)]
pub trait VisitSimdOperator<'a>: VisitOperator<'a> {
    crate::for_each_visit_simd_operator!(define_visit_operator);
}

macro_rules! define_visit_operator_delegate {
    ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
        $(
            fn $visit(&mut self $($(,$arg: $argty)*)?) -> Self::Output {
                V::$visit(&mut *self, $($($arg),*)?)
            }
        )*
    }
}

impl<'a, 'b, V: VisitOperator<'a> + ?Sized> VisitOperator<'a> for &'b mut V {
    type Output = V::Output;
    fn visit_operator(&mut self, op: &Operator<'a>) -> Self::Output {
        V::visit_operator(*self, op)
    }
    #[cfg(feature = "simd")]
    fn simd_visitor(&mut self) -> Option<&mut dyn VisitSimdOperator<'a, Output = V::Output>> {
        V::simd_visitor(*self)
    }
    crate::for_each_visit_operator!(define_visit_operator_delegate);
}

#[cfg(feature = "simd")]
impl<'a, 'b, V: VisitSimdOperator<'a> + ?Sized> VisitSimdOperator<'a> for &'b mut V {
    crate::for_each_visit_simd_operator!(define_visit_operator_delegate);
}

impl<'a, V: VisitOperator<'a> + ?Sized> VisitOperator<'a> for Box<V> {
    type Output = V::Output;
    fn visit_operator(&mut self, op: &Operator<'a>) -> Self::Output {
        V::visit_operator(&mut *self, op)
    }
    #[cfg(feature = "simd")]
    fn simd_visitor(&mut self) -> Option<&mut dyn VisitSimdOperator<'a, Output = V::Output>> {
        V::simd_visitor(&mut *self)
    }
    crate::for_each_visit_operator!(define_visit_operator_delegate);
}

#[cfg(feature = "simd")]
impl<'a, V: VisitSimdOperator<'a> + ?Sized> VisitSimdOperator<'a> for Box<V> {
    crate::for_each_visit_simd_operator!(define_visit_operator_delegate);
}

/// A `try_table` entries representation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TryTable {
    /// The block type describing the try block itself.
    pub ty: BlockType,
    /// Outer blocks which will receive exceptions.
    pub catches: Vec<Catch>,
}

/// Catch clauses that can be specified in [`TryTable`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[allow(missing_docs)]
pub enum Catch {
    /// Equivalent of `catch`
    One { tag: u32, label: u32 },
    /// Equivalent of `catch_ref`
    OneRef { tag: u32, label: u32 },
    /// Equivalent of `catch_all`
    All { label: u32 },
    /// Equivalent of `catch_all_ref`
    AllRef { label: u32 },
}

impl<'a> FromReader<'a> for TryTable {
    fn from_reader(reader: &mut BinaryReader<'a>) -> Result<Self> {
        let ty = reader.read_block_type()?;
        let catches = reader
            .read_iter(MAX_WASM_CATCHES, "catches")?
            .collect::<Result<_>>()?;
        Ok(TryTable { ty, catches })
    }
}

impl<'a> FromReader<'a> for Catch {
    fn from_reader(reader: &mut BinaryReader<'a>) -> Result<Self> {
        Ok(match reader.read_u8()? {
            0x00 => Catch::One {
                tag: reader.read_var_u32()?,
                label: reader.read_var_u32()?,
            },
            0x01 => Catch::OneRef {
                tag: reader.read_var_u32()?,
                label: reader.read_var_u32()?,
            },
            0x02 => Catch::All {
                label: reader.read_var_u32()?,
            },
            0x03 => Catch::AllRef {
                label: reader.read_var_u32()?,
            },

            x => return reader.invalid_leading_byte(x, "catch"),
        })
    }
}

/// A representation of dispatch tables on `resume` and `resume_throw`
/// instructions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResumeTable {
    /// Either the outer blocks which will handle suspensions or
    /// "switch-to" handlers.
    pub handlers: Vec<Handle>,
}

/// Handle clauses that can be specified in [`ResumeTable`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[allow(missing_docs)]
pub enum Handle {
    /// Equivalent of `(on $tag $lbl)`.
    OnLabel { tag: u32, label: u32 },
    /// Equivalent of `(on $tag switch)`.
    OnSwitch { tag: u32 },
}

impl ResumeTable {
    /// Returns the number of entries in the table.
    pub fn len(&self) -> usize {
        self.handlers.len()
    }
}

impl<'a> FromReader<'a> for ResumeTable {
    fn from_reader(reader: &mut BinaryReader<'a>) -> Result<Self> {
        let handlers = reader
            .read_iter(MAX_WASM_HANDLERS, "resume table")?
            .collect::<Result<_>>()?;
        let table = ResumeTable { handlers };
        Ok(table)
    }
}

impl<'a> FromReader<'a> for Handle {
    fn from_reader(reader: &mut BinaryReader<'a>) -> Result<Self> {
        Ok(match reader.read_u8()? {
            0x00 => Handle::OnLabel {
                tag: reader.read_var_u32()?,
                label: reader.read_var_u32()?,
            },
            0x01 => Handle::OnSwitch {
                tag: reader.read_var_u32()?,
            },
            x => return reader.invalid_leading_byte(x, "on clause"),
        })
    }
}

/// A factory to construct [`Operator`] instances via the [`VisitOperator`] trait.
struct OperatorFactory;

macro_rules! define_visit_operator {
    ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
        $(
            fn $visit(&mut self $($(,$arg: $argty)*)?) -> Operator<'a> {
                Operator::$op $({ $($arg),* })?
            }
        )*
    }
}

impl<'a> VisitOperator<'a> for OperatorFactory {
    type Output = Operator<'a>;

    #[cfg(feature = "simd")]
    fn simd_visitor(&mut self) -> Option<&mut dyn VisitSimdOperator<'a, Output = Self::Output>> {
        Some(self)
    }

    crate::for_each_visit_operator!(define_visit_operator);
}

#[cfg(feature = "simd")]
impl<'a> VisitSimdOperator<'a> for OperatorFactory {
    crate::for_each_visit_simd_operator!(define_visit_operator);
}

macro_rules! define_visit_operator_stack_adapter {
    ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
        $(
            fn $visit(&mut self $($(,$arg: $argty)*)?) -> T::Output {
                define_visit_operator_stack_adapter!(@visit self $visit $($($arg,)*)?)
            }
        )*
    };

    (@visit $self:ident visit_block $($rest:tt)*) => {{
	    $self.stack.push(FrameKind::Block);
	    $self.visitor.visit_block( $($rest)* )
    }};

    (@visit $self:ident visit_tblock $($rest:tt)*) => {{
	    $self.stack.push(FrameKind::TransactionBlock);
	    $self.visitor.visit_tblock( $($rest)* )
    }};

    (@visit $self:ident visit_ttry $($rest:tt)*) => {{
	    $self.stack.push(FrameKind::TransactionTry);
	    $self.visitor.visit_ttry( $($rest)* )
    }};

    (@visit $self:ident visit_loop $($rest:tt)*) => {{
	    $self.stack.push(FrameKind::Loop);
	    $self.visitor.visit_loop( $($rest)* )
    }};

    (@visit $self:ident visit_if $($rest:tt)*) => {{
	    $self.stack.push(FrameKind::If);
	    $self.visitor.visit_if( $($rest)* )
    }};

    (@visit $self:ident visit_else $($rest:tt)*) => {{
	    let frame = $self.stack.pop();
	    $self.stack.push(match frame {
	        Some(FrameKind::TransactionBlock | FrameKind::TransactionTry) => FrameKind::TransactionHandler,
	        _ => FrameKind::Else,
	    });
	    $self.visitor.visit_else( $($rest)* )
    }};

    (@visit $self:ident visit_try $($rest:tt)*) => {{
	    $self.stack.push(FrameKind::LegacyTry);
	    $self.visitor.visit_try( $($rest)* )
    }};

    (@visit $self:ident visit_catch $($rest:tt)*) => {{
	    $self.stack.pop();
	    $self.stack.push(FrameKind::LegacyCatch);
	    $self.visitor.visit_catch( $($rest)* )
    }};

    (@visit $self:ident visit_catch_all $($rest:tt)*) => {{
	    $self.stack.pop();
	    $self.stack.push(FrameKind::LegacyCatchAll);
	    $self.visitor.visit_catch_all( $($rest)* )
    }};

    (@visit $self:ident visit_try_table $($rest:tt)*) => {{
	    $self.stack.push(FrameKind::TryTable);
	    $self.visitor.visit_try_table( $($rest)* )
    }};

    (@visit $self:ident visit_delegate $($rest:tt)*) => {{
	    $self.stack.pop();
	    $self.visitor.visit_delegate( $($rest)* )
    }};

    (@visit $self:ident visit_end $($rest:tt)*) => {{
	    $self.stack.pop();
	    $self.visitor.visit_end( $($rest)* )
    }};

    (@visit $self:ident $visit:ident $($rest:tt)*) => {
	$self.visitor.$visit( $($rest)* )
    };
}

impl<'a, T: VisitOperator<'a>> VisitOperator<'a> for FrameStackAdapter<'_, T> {
    type Output = T::Output;

    #[cfg(feature = "simd")]
    fn simd_visitor(&mut self) -> Option<&mut dyn VisitSimdOperator<'a, Output = Self::Output>> {
        self.visitor.simd_visitor()
    }

    crate::for_each_visit_operator!(define_visit_operator_stack_adapter);
}

macro_rules! define_passthrough_visit_operator {
    ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
        $(
            fn $visit(&mut self $($(,$arg: $argty)*)?) -> T::Output {
		self.visitor.$visit( $($($arg,)*)? )
            }
        )*
    };
}

impl<'a, T: VisitOperator<'a>> VisitOperator<'a> for SingleFrameAdapter<'_, T> {
    type Output = T::Output;

    #[cfg(feature = "simd")]
    fn simd_visitor(&mut self) -> Option<&mut dyn VisitSimdOperator<'a, Output = Self::Output>> {
        self.visitor.simd_visitor()
    }

    crate::for_each_visit_operator!(define_passthrough_visit_operator);
}

impl<'a> BinaryReader<'a> {
    /// Peeks at the next available `Operator`, given a borrowed `FrameStack`.
    ///
    /// # Errors
    ///
    /// If `BinaryReader` has less bytes remaining than required to parse
    /// the `Operator`, or if the input is malformed.
    pub fn peek_operator<T: FrameStack>(&self, stack: &T) -> Result<Operator<'a>> {
        self.clone().visit_operator(&mut SingleFrameAdapter {
            current_frame: stack.current_frame().ok_or_else(|| {
                format_err!(
                    self.original_position(),
                    "operators remaining after end of function body or expression"
                )
            })?,
            visitor: &mut OperatorFactory,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AbstractHeapType, HeapType};

    #[test]
    fn transactional_reference_operands_are_domain_separated() {
        let mut ordinary = OperatorsReader::new(crate::BinaryReader::new(&[0xd0, 0xf0, 0x7d], 0));
        assert!(ordinary.read().is_err());

        let mut transactional = OperatorsReader::new(crate::BinaryReader::new(
            &[0xfa, 0x50, 0xf0, 0x7d, 0xfa, 0x50, 0x00],
            0,
        ));
        assert!(matches!(
            transactional.read().unwrap(),
            Operator::TRefNull {
                hty: HeapType::Abstract {
                    shared: false,
                    ty: AbstractHeapType::TFunc
                }
            }
        ));
        assert!(matches!(
            transactional.read().unwrap(),
            Operator::TRefNull {
                hty: HeapType::Concrete(_)
            }
        ));

        let mut shared =
            OperatorsReader::new(crate::BinaryReader::new(&[0xfa, 0x50, 0x65, 0xf0, 0x7d], 0));
        assert!(shared.read().is_err());

        let mut exact =
            OperatorsReader::new(crate::BinaryReader::new(&[0xfa, 0x50, 0x62, 0x00], 0));
        assert!(exact.read().is_err());
    }

    #[test]
    fn indirect_call_table_immediate_preserves_flags_and_rejects_malformed_high_words() {
        let mut reader = OperatorsReader::new(crate::BinaryReader::new(
            &[
                0x11, 0x00, 0x00, // omitted flags, ordinary table 0
                0x11, 0x00, 0x80, 0x80, 0x80, 0x80, 0x10, // flags=0, table 0
                0x13, 0x00, 0x80, 0x80, 0x80, 0x80, 0x30, // flags=1, table 0
                0xfa, 0x11, 0x00, 0x00, // tcall_indirect default flags=1
                0xfa, 0x13, 0x00, 0x80, 0x80, 0x80, 0x80,
                0x10, // return_tcall_indirect flags=0
            ],
            0,
        ));

        assert!(matches!(
            reader.read().unwrap(),
            Operator::CallIndirect {
                table_index: 0,
                table_namespace: crate::EntityNamespace::Ordinary,
                flags: None,
                ..
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::CallIndirect {
                table_index: 0,
                table_namespace: crate::EntityNamespace::Ordinary,
                flags: Some(0),
                ..
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::ReturnCallIndirect {
                table_index: 0,
                table_namespace: crate::EntityNamespace::Transactional,
                flags: Some(1),
                ..
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TCallIndirect {
                table_index: 0,
                table_namespace: crate::EntityNamespace::Transactional,
                flags: None,
                ..
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::ReturnTCallIndirect {
                table_index: 0,
                table_namespace: crate::EntityNamespace::Ordinary,
                flags: Some(0),
                ..
            }
        ));

        let mut even_high_word = OperatorsReader::new(crate::BinaryReader::new(
            &[0x11, 0x00, 0x80, 0x80, 0x80, 0x80, 0x20],
            0,
        ));
        assert!(matches!(
            even_high_word.read().unwrap(),
            Operator::CallIndirect {
                table_index: 0,
                table_namespace: crate::EntityNamespace::Transactional,
                flags: Some(1),
                ..
            }
        ));

        let mut max_flags = OperatorsReader::new(crate::BinaryReader::new(
            &[0x11, 0x00, 0x80, 0x80, 0x80, 0x80, 0x70],
            0,
        ));
        assert!(matches!(
            max_flags.read().unwrap(),
            Operator::CallIndirect {
                table_index: 0,
                table_namespace: crate::EntityNamespace::Transactional,
                flags: Some(0xffff_ffff),
                ..
            }
        ));

        let mut sign_bit_high_word = OperatorsReader::new(crate::BinaryReader::new(
            &[
                0x11, 0x00, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x7f,
            ],
            0,
        ));
        assert!(matches!(
            sign_bit_high_word.read().unwrap(),
            Operator::CallIndirect {
                table_index: 0,
                flags: Some(0xc000_0000),
                ..
            }
        ));

        // `u64::MAX + 1` is not a valid packed table immediate.
        let mut overflow = OperatorsReader::new(crate::BinaryReader::new(
            &[
                0x11, 0x00, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02,
            ],
            0,
        ));
        assert!(overflow.read().is_err());
    }

    #[test]
    fn transaction_direct_calls_decode_with_transaction_prefix() {
        let mut reader = OperatorsReader::new(crate::BinaryReader::new(
            &[
                0xfa, 0x10, 0x00, 0xfa, 0x12, 0x01, 0xfa, 0x14, 0x02, 0xfa, 0x15, 0x03,
            ],
            0,
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TCall { function_index: 0 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::ReturnTCall { function_index: 1 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TCallRef { type_index: 2 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::ReturnTCallRef { type_index: 3 }
        ));
    }

    #[test]
    fn transaction_structured_controls_decode_and_reject_lifecycle_opcodes() {
        let mut reader =
            OperatorsReader::new(crate::BinaryReader::new(&[0xfa, 0x02, 0x40, 0x0b, 0x0b], 0));

        assert!(matches!(
            reader.read().unwrap(),
            Operator::TBlock {
                blockty: BlockType::Empty
            }
        ));
        assert!(matches!(reader.read().unwrap(), Operator::End));
        assert!(matches!(reader.read().unwrap(), Operator::End));
        reader.finish().unwrap();

        for legacy in [[0xfa, 0x05], [0xfa, 0x06], [0xfa, 0x07], [0xfa, 0x08]] {
            assert!(
                OperatorsReader::new(crate::BinaryReader::new(&legacy, 0))
                    .read()
                    .is_err()
            );
        }
    }

    #[test]
    fn transaction_reference_const_expr_operators_decode() {
        let mut reader = OperatorsReader::new(crate::BinaryReader::new(
            &[
                0xfa, 0x52, 0x00, // tref.tfunc 0
                0xfa, 0x50, 0xf0, 0x7d, // tref.null tfuncref
                0xfa, 0x50, 0xee, 0x7d, // tref.null tanyref
                0xfa, 0x51, // tref.is_null
                0x0b,
            ],
            0,
        ));

        assert!(matches!(
            reader.read().unwrap(),
            Operator::TRefFunc { function_index: 0 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TRefNull {
                hty: crate::HeapType::Abstract {
                    shared: false,
                    ty: crate::AbstractHeapType::TFunc,
                }
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TRefNull {
                hty: crate::HeapType::Abstract {
                    shared: false,
                    ty: crate::AbstractHeapType::TAny,
                }
            }
        ));
        assert!(matches!(reader.read().unwrap(), Operator::TRefIsNull));
        assert!(matches!(reader.read().unwrap(), Operator::End));
        reader.finish().unwrap();

        for opcode in [0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x52] {
            let bytes = [0xfa, 0x00, opcode, 0x00, 0x00];
            let mut legacy = OperatorsReader::new(crate::BinaryReader::new(&bytes, 0));
            assert!(legacy.read().is_err());
        }

        let mut ordinary_heap =
            OperatorsReader::new(crate::BinaryReader::new(&[0xfa, 0x50, 0x70], 0));
        assert!(ordinary_heap.read().is_err());
    }

    #[test]
    fn transaction_milestone1_data_operators_decode() {
        let mut reader = OperatorsReader::new(crate::BinaryReader::new(
            &[
                0xfa, 0x23, 0x07, // tglobal.get 7
                0xfa, 0x24, 0x08, // tglobal.set 8
                0xfa, 0x25, 0x09, // ttable.get 9
                0xfa, 0x26, 0x0a, // ttable.set 10
                0xfa, 0x28, 0x02, 0x05, // i32.tload align=2 offset=5
                0xfa, 0x29, 0x03, 0x06, // i64.tload
                0xfa, 0x2a, 0x02, 0x07, // f32.tload
                0xfa, 0x2b, 0x03, 0x08, // f64.tload
                0xfa, 0x2c, 0x00, 0x09, // i32.tload8_s
                0xfa, 0x2d, 0x00, 0x0a, // i32.tload8_u
                0xfa, 0x2e, 0x01, 0x0b, // i32.tload16_s
                0xfa, 0x2f, 0x01, 0x0c, // i32.tload16_u
                0xfa, 0x30, 0x00, 0x0d, // i64.tload8_s
                0xfa, 0x31, 0x00, 0x0e, // i64.tload8_u
                0xfa, 0x32, 0x01, 0x0f, // i64.tload16_s
                0xfa, 0x33, 0x01, 0x10, // i64.tload16_u
                0xfa, 0x34, 0x02, 0x11, // i64.tload32_s
                0xfa, 0x35, 0x02, 0x12, // i64.tload32_u
                0xfa, 0x36, 0x02, 0x13, // i32.tstore
                0xfa, 0x37, 0x03, 0x14, // i64.tstore
                0xfa, 0x38, 0x02, 0x15, // f32.tstore
                0xfa, 0x39, 0x03, 0x16, // f64.tstore
                0xfa, 0x3a, 0x00, 0x17, // i32.tstore8
                0xfa, 0x3b, 0x01, 0x18, // i32.tstore16
                0xfa, 0x3c, 0x00, 0x19, // i64.tstore8
                0xfa, 0x3d, 0x01, 0x1a, // i64.tstore16
                0xfa, 0x3e, 0x02, 0x1b, // i64.tstore32
                0xfa, 0x3f, 0x00, // tmemory.size
                0xfa, 0x40, 0x00, // tmemory.grow
                0xfa, 0xfc, 0x10, 0x01, 0x02, // tmemory.init data 1 memory 2
                0xfa, 0xfc, 0x12, 0x03, // tdata.drop 3
                0xfa, 0xfc, 0x14, 0x04, 0x05, // tmemory.copy dst 4 src 5
                0xfa, 0xfc, 0x16, 0x06, // tmemory.fill 6
                0xfa, 0xfc, 0x18, 0x0d, 0x0e, // ttable.init elem 13 table 14
                0xfa, 0xfc, 0x1a, 0x0c, // telem.drop 12
                0xfa, 0xfc, 0x1c, 0x0f, 0x10, // ttable.copy dst 15 src 16
                0xfa, 0xfc, 0x1e, 0x0b, // ttable.grow 11
                0xfa, 0xfc, 0x20, 0x0c, // ttable.size 12
                0xfa, 0xfc, 0x22, 0x11, // ttable.fill 17
                0x0b,
            ],
            0,
        ));

        assert!(matches!(
            reader.read().unwrap(),
            Operator::TGlobalGet { global_index: 7 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TGlobalSet { global_index: 8 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TTableGet { table: 9 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TTableSet { table: 10 }
        ));
        assert_tmemarg(
            reader.read().unwrap(),
            |op| matches!(op, Operator::I32TLoad { memarg } if memarg.max_align == 2),
            2,
            5,
        );
        assert_tmemarg(
            reader.read().unwrap(),
            |op| matches!(op, Operator::I64TLoad { memarg } if memarg.max_align == 3),
            3,
            6,
        );
        assert_tmemarg(
            reader.read().unwrap(),
            |op| matches!(op, Operator::F32TLoad { memarg } if memarg.max_align == 2),
            2,
            7,
        );
        assert_tmemarg(
            reader.read().unwrap(),
            |op| matches!(op, Operator::F64TLoad { memarg } if memarg.max_align == 3),
            3,
            8,
        );

        let expected = [
            "I32TLoad8S",
            "I32TLoad8U",
            "I32TLoad16S",
            "I32TLoad16U",
            "I64TLoad8S",
            "I64TLoad8U",
            "I64TLoad16S",
            "I64TLoad16U",
            "I64TLoad32S",
            "I64TLoad32U",
            "I32TStore",
            "I64TStore",
            "F32TStore",
            "F64TStore",
            "I32TStore8",
            "I32TStore16",
            "I64TStore8",
            "I64TStore16",
            "I64TStore32",
        ];
        for name in expected {
            let op = reader.read().unwrap();
            assert_eq!(transaction_operator_name(&op), name);
        }

        assert!(matches!(
            reader.read().unwrap(),
            Operator::TMemorySize { mem: 0 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TMemoryGrow { mem: 0 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TMemoryInit {
                data_index: 1,
                mem: 2
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TDataDrop { data_index: 3 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TMemoryCopy {
                dst_mem: 4,
                src_mem: 5
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TMemoryFill { mem: 6 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TTableInit {
                elem_index: 13,
                table: 14
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TElemDrop { elem_index: 12 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TTableCopy {
                dst_table: 15,
                src_table: 16
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TTableGrow { table: 11 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TTableSize { table: 12 }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TTableFill { table: 17 }
        ));
        assert!(matches!(reader.read().unwrap(), Operator::End));
        reader.finish().unwrap();
    }

    #[test]
    fn transaction_object_operators_decode() {
        let bytes = [
            0xfa, 0xfb, 0x00, 0x01, // tstruct.new 1
            0xfa, 0xfb, 0x02, 0x02, // tstruct.new_default 2
            0xfa, 0xfb, 0x04, 0x03, 0x04, // tstruct.get 3 4
            0xfa, 0xfb, 0x06, 0x05, 0x06, // tstruct.get_s 5 6
            0xfa, 0xfb, 0x08, 0x07, 0x08, // tstruct.get_u 7 8
            0xfa, 0xfb, 0x0a, 0x09, 0x0a, // tstruct.set 9 10
            0xfa, 0xfb, 0x0c, 0x0b, // tarray.new 11
            0xfa, 0xfb, 0x0e, 0x0c, // tarray.new_default 12
            0xfa, 0xfb, 0x10, 0x0d, 0x0e, // tarray.new_fixed 13 14
            0xfa, 0xfb, 0x12, 0x0f, 0x10, // tarray.new_data 15 16
            0xfa, 0xfb, 0x14, 0x11, 0x12, // tarray.new_elem 17 18
            0xfa, 0xfb, 0x16, 0x13, // tarray.get 19
            0xfa, 0xfb, 0x18, 0x14, // tarray.get_s 20
            0xfa, 0xfb, 0x1a, 0x15, // tarray.get_u 21
            0xfa, 0xfb, 0x1c, 0x16, // tarray.set 22
            0xfa, 0xfb, 0x1e, // tarray.len
            0xfa, 0xfb, 0x20, 0x17, // tarray.fill 23
            0xfa, 0xfb, 0x22, 0x18, 0x19, // tarray.copy 24 25
            0xfa, 0xfb, 0x24, 0x1a, 0x1b, // tarray.init_data 26 27
            0xfa, 0xfb, 0x26, 0x1c, 0x1d, // tarray.init_elem 28 29
            0xfa, 0xfb, 0x34, // tany.convert_textern
            0xfa, 0xfb, 0x36, // textern.convert_tany
            0xfa, 0xfb, 0x38, // tref.ti31
            0xfa, 0xfb, 0x3a, // ti31.get_s
            0xfa, 0xfb, 0x3c, // ti31.get_u
            0xfa, 0xfb, 0x3e, // tref.cast_read
            0xfa, 0xfb, 0x40, // tref.cast_write
            0x0b,
        ];
        let mut reader = OperatorsReader::new(crate::BinaryReader::new(&bytes, 0));

        assert!(matches!(
            reader.read().unwrap(),
            Operator::TStructNew {
                struct_type_index: 1
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TStructNewDefault {
                struct_type_index: 2
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TStructGet {
                struct_type_index: 3,
                field_index: 4,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TStructGetS {
                struct_type_index: 5,
                field_index: 6,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TStructGetU {
                struct_type_index: 7,
                field_index: 8,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TStructSet {
                struct_type_index: 9,
                field_index: 10,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayNew {
                array_type_index: 11
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayNewDefault {
                array_type_index: 12
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayNewFixed {
                array_type_index: 13,
                array_size: 14,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayNewData {
                array_type_index: 15,
                array_data_index: 16,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayNewElem {
                array_type_index: 17,
                array_elem_index: 18,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayGet {
                array_type_index: 19
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayGetS {
                array_type_index: 20
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayGetU {
                array_type_index: 21
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArraySet {
                array_type_index: 22
            }
        ));
        assert!(matches!(reader.read().unwrap(), Operator::TArrayLen));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayFill {
                array_type_index: 23
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayCopy {
                array_type_index_dst: 24,
                array_type_index_src: 25,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayInitData {
                array_type_index: 26,
                array_data_index: 27,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TArrayInitElem {
                array_type_index: 28,
                array_elem_index: 29,
            }
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TAnyConvertTExtern
        ));
        assert!(matches!(
            reader.read().unwrap(),
            Operator::TExternConvertTAny
        ));
        assert!(matches!(reader.read().unwrap(), Operator::TRefI31));
        assert!(matches!(reader.read().unwrap(), Operator::TI31GetS));
        assert!(matches!(reader.read().unwrap(), Operator::TI31GetU));
        assert!(matches!(reader.read().unwrap(), Operator::TRefCastRead));
        assert!(matches!(reader.read().unwrap(), Operator::TRefCastWrite));
        assert!(matches!(reader.read().unwrap(), Operator::End));
        reader.finish().unwrap();
    }

    #[test]
    fn transaction_simd_memory_operators_decode() {
        let bytes = [
            0xfa, 0xfd, 0x00, 0x04, 0x05, // v128.tload align=4 offset=5
            0xfa, 0xfd, 0x02, 0x03, 0x06, // v128.tload8x8_s
            0xfa, 0xfd, 0x04, 0x03, 0x07, // v128.tload8x8_u
            0xfa, 0xfd, 0x06, 0x03, 0x08, // v128.tload16x4_s
            0xfa, 0xfd, 0x08, 0x03, 0x09, // v128.tload16x4_u
            0xfa, 0xfd, 0x0a, 0x03, 0x0a, // v128.tload32x2_s
            0xfa, 0xfd, 0x0c, 0x03, 0x0b, // v128.tload32x2_u
            0xfa, 0xfd, 0x0e, 0x00, 0x0c, // v128.tload8_splat
            0xfa, 0xfd, 0x10, 0x01, 0x0d, // v128.tload16_splat
            0xfa, 0xfd, 0x12, 0x02, 0x0e, // v128.tload32_splat
            0xfa, 0xfd, 0x14, 0x03, 0x0f, // v128.tload64_splat
            0xfa, 0xfd, 0x16, 0x04, 0x10, // v128.tstore
            0xfa, 0xfd, 0xa8, 0x01, 0x00, 0x11, 0x03, // v128.tload8_lane lane 3
            0xfa, 0xfd, 0xaa, 0x01, 0x01, 0x12, 0x04, // v128.tload16_lane lane 4
            0xfa, 0xfd, 0xac, 0x01, 0x02, 0x13, 0x01, // v128.tload32_lane lane 1
            0xfa, 0xfd, 0xae, 0x01, 0x03, 0x14, 0x01, // v128.tload64_lane lane 1
            0xfa, 0xfd, 0xb0, 0x01, 0x00, 0x15, 0x05, // v128.tstore8_lane lane 5
            0xfa, 0xfd, 0xb2, 0x01, 0x01, 0x16, 0x06, // v128.tstore16_lane lane 6
            0xfa, 0xfd, 0xb4, 0x01, 0x02, 0x17, 0x02, // v128.tstore32_lane lane 2
            0xfa, 0xfd, 0xb6, 0x01, 0x03, 0x18, 0x01, // v128.tstore64_lane lane 1
            0xfa, 0xfd, 0xb8, 0x01, 0x02, 0x19, // v128.tload32_zero
            0xfa, 0xfd, 0xba, 0x01, 0x03, 0x1a, // v128.tload64_zero
            0x0b,
        ];
        let mut reader = OperatorsReader::new(crate::BinaryReader::new(&bytes, 0));

        let expected = [
            "V128TLoad",
            "V128TLoad8x8S",
            "V128TLoad8x8U",
            "V128TLoad16x4S",
            "V128TLoad16x4U",
            "V128TLoad32x2S",
            "V128TLoad32x2U",
            "V128TLoad8Splat",
            "V128TLoad16Splat",
            "V128TLoad32Splat",
            "V128TLoad64Splat",
            "V128TStore",
            "V128TLoad8Lane",
            "V128TLoad16Lane",
            "V128TLoad32Lane",
            "V128TLoad64Lane",
            "V128TStore8Lane",
            "V128TStore16Lane",
            "V128TStore32Lane",
            "V128TStore64Lane",
            "V128TLoad32Zero",
            "V128TLoad64Zero",
        ];
        for name in expected {
            let op = reader.read().unwrap();
            assert_eq!(transaction_operator_name(&op), name);
        }

        assert!(matches!(reader.read().unwrap(), Operator::End));
        reader.finish().unwrap();
    }

    fn assert_tmemarg(
        op: Operator<'_>,
        matches_expected: impl FnOnce(&Operator<'_>) -> bool,
        align: u8,
        offset: u64,
    ) {
        assert!(matches_expected(&op), "{op:?}");
        let memarg = match op {
            Operator::I32TLoad { memarg }
            | Operator::I64TLoad { memarg }
            | Operator::F32TLoad { memarg }
            | Operator::F64TLoad { memarg } => memarg,
            _ => unreachable!(),
        };
        assert_eq!(memarg.align, align);
        assert_eq!(memarg.offset, offset);
        assert_eq!(memarg.memory, 0);
    }

    fn transaction_operator_name(op: &Operator<'_>) -> &'static str {
        match op {
            Operator::I32TLoad8S { .. } => "I32TLoad8S",
            Operator::I32TLoad8U { .. } => "I32TLoad8U",
            Operator::I32TLoad16S { .. } => "I32TLoad16S",
            Operator::I32TLoad16U { .. } => "I32TLoad16U",
            Operator::I64TLoad8S { .. } => "I64TLoad8S",
            Operator::I64TLoad8U { .. } => "I64TLoad8U",
            Operator::I64TLoad16S { .. } => "I64TLoad16S",
            Operator::I64TLoad16U { .. } => "I64TLoad16U",
            Operator::I64TLoad32S { .. } => "I64TLoad32S",
            Operator::I64TLoad32U { .. } => "I64TLoad32U",
            Operator::I32TStore { .. } => "I32TStore",
            Operator::I64TStore { .. } => "I64TStore",
            Operator::F32TStore { .. } => "F32TStore",
            Operator::F64TStore { .. } => "F64TStore",
            Operator::I32TStore8 { .. } => "I32TStore8",
            Operator::I32TStore16 { .. } => "I32TStore16",
            Operator::I64TStore8 { .. } => "I64TStore8",
            Operator::I64TStore16 { .. } => "I64TStore16",
            Operator::I64TStore32 { .. } => "I64TStore32",
            Operator::V128TLoad { .. } => "V128TLoad",
            Operator::V128TLoad8x8S { .. } => "V128TLoad8x8S",
            Operator::V128TLoad8x8U { .. } => "V128TLoad8x8U",
            Operator::V128TLoad16x4S { .. } => "V128TLoad16x4S",
            Operator::V128TLoad16x4U { .. } => "V128TLoad16x4U",
            Operator::V128TLoad32x2S { .. } => "V128TLoad32x2S",
            Operator::V128TLoad32x2U { .. } => "V128TLoad32x2U",
            Operator::V128TLoad8Splat { .. } => "V128TLoad8Splat",
            Operator::V128TLoad16Splat { .. } => "V128TLoad16Splat",
            Operator::V128TLoad32Splat { .. } => "V128TLoad32Splat",
            Operator::V128TLoad64Splat { .. } => "V128TLoad64Splat",
            Operator::V128TStore { .. } => "V128TStore",
            Operator::V128TLoad8Lane { .. } => "V128TLoad8Lane",
            Operator::V128TLoad16Lane { .. } => "V128TLoad16Lane",
            Operator::V128TLoad32Lane { .. } => "V128TLoad32Lane",
            Operator::V128TLoad64Lane { .. } => "V128TLoad64Lane",
            Operator::V128TStore8Lane { .. } => "V128TStore8Lane",
            Operator::V128TStore16Lane { .. } => "V128TStore16Lane",
            Operator::V128TStore32Lane { .. } => "V128TStore32Lane",
            Operator::V128TStore64Lane { .. } => "V128TStore64Lane",
            Operator::V128TLoad32Zero { .. } => "V128TLoad32Zero",
            Operator::V128TLoad64Zero { .. } => "V128TLoad64Zero",
            other => panic!("unexpected operator {other:?}"),
        }
    }
}
