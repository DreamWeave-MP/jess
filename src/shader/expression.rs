//! Expression nodes, the ids that name them, and where they came from.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use crate::shader::flow::{LocalId, SharedId, Stage};
use crate::shader::interface::{AttributeId, Frequency, ResourceId, StorageId};
use crate::shader::types::Type;

arena_id!(
    /// An expression in a [`Program`](crate::shader::Program)'s arena.
    ///
    /// Ids only point backwards: an expression's operands always come before it, so the arena is
    /// already in dependency order. Validation rejects an operand that does not.
    ExpressionId,
    "expression's position in the arena"
);
arena_id!(
    /// A varying declared with [`Program::varying`](crate::shader::Program::varying).
    VaryingId,
    "varying's position in declaration order"
);

/// Where an expression or declaration was written, for errors that point back at the author.
///
/// The owner is whoever built the program (a package, a script); file, line, and column are the
/// author's source, not anything Jess generated.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceOrigin {
    /// Who built the program, such as a package name.
    pub owner: Arc<str>,
    /// The source file.
    pub file: Arc<str>,
    /// The 1-based line.
    pub line: u32,
    /// The 1-based column, or 0 when the source only records lines (Luau does), which prints as
    /// `file:line`.
    pub column: u32,
}

impl fmt::Display for SourceOrigin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.column == 0 {
            return write!(formatter, "{}:{} ({})", self.file, self.line, self.owner);
        }
        write!(formatter, "{}:{}:{} ({})", self.file, self.line, self.column, self.owner)
    }
}

/// A constant value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Literal {
    /// A `Bool`.
    Bool(bool),
    /// An `Int`.
    Int(i32),
    /// A `UInt`.
    UInt(u32),
    /// A `Float`.
    Float(f32),
    /// A `Vec2f`.
    Vec2f([f32; 2]),
    /// A `Vec3f`.
    Vec3f([f32; 3]),
    /// A `Vec4f`.
    Vec4f([f32; 4]),
}

impl Literal {
    /// The literal's type.
    #[must_use]
    pub fn ty(&self) -> Type {
        match self {
            Literal::Bool(_) => Type::Bool,
            Literal::Int(_) => Type::Int,
            Literal::UInt(_) => Type::UInt,
            Literal::Float(_) => Type::Float,
            Literal::Vec2f(_) => Type::Vec2f,
            Literal::Vec3f(_) => Type::Vec3f,
            Literal::Vec4f(_) => Type::Vec4f,
        }
    }

    /// The float components of a `Float` or float vector literal; empty for every other literal.
    #[must_use]
    pub fn floats(&self) -> &[f32] {
        match self {
            Literal::Float(value) => std::slice::from_ref(value),
            Literal::Vec2f(values) => values,
            Literal::Vec3f(values) => values,
            Literal::Vec4f(values) => values,
            _ => &[],
        }
    }
}

/// One vector component, for a [`Swizzle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Component {
    /// The first component.
    X,
    /// The second component.
    Y,
    /// The third component.
    Z,
    /// The fourth component.
    W,
}

impl Component {
    /// The component's position in the vector.
    #[must_use]
    pub fn index(self) -> u8 {
        self as u8
    }

    /// The component's letter.
    #[must_use]
    pub fn letter(self) -> char {
        match self {
            Component::X => 'x',
            Component::Y => 'y',
            Component::Z => 'z',
            Component::W => 'w',
        }
    }
}

/// One to four components read from a vector: `.w`, `.xyz`, `.zyx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Swizzle {
    components: [Component; 4],
    count: u8,
}

impl Swizzle {
    /// A swizzle of `components`; `None` unless there are one to four.
    #[must_use]
    pub fn new(components: &[Component]) -> Option<Swizzle> {
        if components.is_empty() || components.len() > 4 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)] // at most four
        let mut swizzle = Swizzle {
            components: [Component::X; 4],
            count: components.len() as u8,
        };
        swizzle.components[..components.len()].copy_from_slice(components);
        Some(swizzle)
    }

    /// A swizzle from its letters, such as `"xyz"`; `None` unless it is one to four of `xyzw`.
    #[must_use]
    pub fn parse(letters: &str) -> Option<Swizzle> {
        let mut components = [Component::X; 4];
        let mut count = 0;
        for letter in letters.bytes() {
            if count == 4 {
                return None;
            }
            components[count] = match letter {
                b'x' => Component::X,
                b'y' => Component::Y,
                b'z' => Component::Z,
                b'w' => Component::W,
                _ => return None,
            };
            count += 1;
        }
        Swizzle::new(&components[..count])
    }

    /// The components, in order.
    #[must_use]
    pub fn components(&self) -> &[Component] {
        &self.components[..self.count as usize]
    }
}

impl fmt::Display for Swizzle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for component in self.components() {
            fmt::Write::write_char(formatter, component.letter())?;
        }
        Ok(())
    }
}

/// Up to four expression ids: a vector constructor's components, or any expression's operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Operands {
    ids: [ExpressionId; 4],
    count: u8,
}

impl Operands {
    /// `ids` as operands; `None` if there are more than four.
    #[must_use]
    pub fn new(ids: &[ExpressionId]) -> Option<Operands> {
        if ids.len() > 4 {
            return None;
        }
        Some(Operands::from_short_slice(ids))
    }

    /// `ids`, which the caller guarantees are at most four.
    fn from_short_slice(ids: &[ExpressionId]) -> Operands {
        #[allow(clippy::cast_possible_truncation)] // at most four
        let mut operands = Operands {
            ids: [ExpressionId(0); 4],
            count: ids.len() as u8,
        };
        operands.ids[..ids.len()].copy_from_slice(ids);
        operands
    }

    fn as_mut_slice(&mut self) -> &mut [ExpressionId] {
        &mut self.ids[..self.count as usize]
    }
}

impl Deref for Operands {
    type Target = [ExpressionId];

    fn deref(&self) -> &[ExpressionId] {
        &self.ids[..self.count as usize]
    }
}

/// The most steps a [`Place`] can take.
pub const MAX_PLACE_STEPS: usize = 8;
/// The most of a [`Place`]'s steps that can be indices.
pub const MAX_PLACE_INDICES: usize = 4;

/// Where a place starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(variant_size_differences)] // an id beside a one-byte frequency: a few bytes either way
pub enum PlaceRoot {
    /// A frequency's uniform block; the first step names one of its members.
    Uniform(Frequency),
    /// A storage buffer; the first step is an index, of an element.
    Storage(StorageId),
    /// An array a workgroup shares, in the compute stage; the first step is an index.
    Shared(SharedId),
}

/// One step into a struct or an array.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// A uniform block's member, by its position among the frequency's members, or a struct's
    /// field, by its position among the struct's fields.
    Field(u32),
    /// An array's element at an `Int` or `UInt` index, counted from 0.
    Index(ExpressionId),
}

/// A value in a buffer: a root, then fields and indices down to one value. `pass.lights[i].color`
/// is the pass's uniform block, member `lights`, element `i`, field `color`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    /// Where the place starts.
    pub root: PlaceRoot,
    steps: [Step; MAX_PLACE_STEPS],
    count: u8,
}

impl Place {
    /// A place of `steps` from `root`; `None` with more than [`MAX_PLACE_STEPS`] steps, or more
    /// than [`MAX_PLACE_INDICES`] indices among them.
    #[must_use]
    pub fn new(root: PlaceRoot, steps: &[Step]) -> Option<Place> {
        let indices = steps.iter().filter(|step| matches!(step, Step::Index(_))).count();
        if steps.len() > MAX_PLACE_STEPS || indices > MAX_PLACE_INDICES {
            return None;
        }
        let mut place = Place {
            root,
            steps: [Step::Field(0); MAX_PLACE_STEPS],
            #[allow(clippy::cast_possible_truncation)] // at most MAX_PLACE_STEPS
            count: steps.len() as u8,
        };
        place.steps[..steps.len()].copy_from_slice(steps);
        Some(place)
    }

    /// The place one step further in; `None` past the limits of [`Place::new`].
    #[must_use]
    pub fn then(&self, step: Step) -> Option<Place> {
        let mut steps = self.steps().to_vec();
        steps.push(step);
        Place::new(self.root, &steps)
    }

    /// The steps, in order.
    #[must_use]
    pub fn steps(&self) -> &[Step] {
        &self.steps[..self.count as usize]
    }

    /// The index expressions, in order.
    #[must_use]
    pub fn indices(&self) -> Operands {
        let mut operands = Operands::from_short_slice(&[]);
        for step in self.steps() {
            if let Step::Index(index) = step {
                operands.ids[operands.count as usize] = *index;
                operands.count += 1;
            }
        }
        operands
    }

    pub(crate) fn rewrite_indices(&mut self, mut rewrite: impl FnMut(&mut ExpressionId)) {
        for step in &mut self.steps[..self.count as usize] {
            if let Step::Index(index) = step {
                rewrite(index);
            }
        }
    }
}

/// An operator between two values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOperator {
    /// `left + right`.
    Add,
    /// `left - right`.
    Subtract,
    /// `left * right`, including matrix × vector and matrix × matrix.
    Multiply,
    /// `left / right`.
    Divide,
    /// Whether two scalars are equal.
    Equal,
    /// Whether two scalars differ.
    NotEqual,
    /// `left < right`, between two numeric scalars.
    Less,
    /// `left <= right`.
    LessEqual,
    /// `left > right`.
    Greater,
    /// `left >= right`.
    GreaterEqual,
    /// Whether two `Bool`s both hold.
    And,
    /// Whether either of two `Bool`s holds.
    Or,
    /// `left % right`: what's left of truncated division, with the sign of `left`.
    Remainder,
    /// Bitwise and, of two integer values of one type.
    BitAnd,
    /// Bitwise or.
    BitOr,
    /// Bitwise exclusive or.
    BitXor,
    /// `left` shifted left by a `UInt` amount, or a `UInt` vector of its size.
    ShiftLeft,
    /// `left` shifted right: arithmetically for `Int`, logically for `UInt`.
    ShiftRight,
}

impl BinaryOperator {
    /// The operator's Jess name, as errors print it: `+` for the arithmetic, which is written between
    /// its operands, and the function's name (`less`, `bitAnd`) for the rest.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            BinaryOperator::Add => "+",
            BinaryOperator::Subtract => "-",
            BinaryOperator::Multiply => "*",
            BinaryOperator::Divide => "/",
            BinaryOperator::Equal => "equal",
            BinaryOperator::NotEqual => "notEqual",
            BinaryOperator::Less => "less",
            BinaryOperator::LessEqual => "lessEqual",
            BinaryOperator::Greater => "greater",
            BinaryOperator::GreaterEqual => "greaterEqual",
            BinaryOperator::And => "logicalAnd",
            BinaryOperator::Or => "logicalOr",
            BinaryOperator::Remainder => "%",
            BinaryOperator::BitAnd => "bitAnd",
            BinaryOperator::BitOr => "bitOr",
            BinaryOperator::BitXor => "bitXor",
            BinaryOperator::ShiftLeft => "shiftLeft",
            BinaryOperator::ShiftRight => "shiftRight",
        }
    }

    /// The operator as WGSL writes it. `And` and `Or` are `&` and `|`, which don't short-circuit:
    /// nothing an expression does has an effect, and naga takes `&&` and `||` for a branch through a
    /// local, which it holds to vary wherever a matrix is.
    #[must_use]
    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOperator::Add => "+",
            BinaryOperator::Subtract => "-",
            BinaryOperator::Multiply => "*",
            BinaryOperator::Divide => "/",
            BinaryOperator::Equal => "==",
            BinaryOperator::NotEqual => "!=",
            BinaryOperator::Less => "<",
            BinaryOperator::LessEqual => "<=",
            BinaryOperator::Greater => ">",
            BinaryOperator::GreaterEqual => ">=",
            BinaryOperator::Remainder => "%",
            BinaryOperator::And | BinaryOperator::BitAnd => "&",
            BinaryOperator::Or | BinaryOperator::BitOr => "|",
            BinaryOperator::BitXor => "^",
            BinaryOperator::ShiftLeft => "<<",
            BinaryOperator::ShiftRight => ">>",
        }
    }
}

/// An operator on one value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOperator {
    /// Whether a `Bool` doesn't hold.
    Not,
    /// `-value`, of a signed or float scalar or vector.
    Negate,
    /// Every bit of an integer value flipped.
    BitNot,
}

impl UnaryOperator {
    /// The operator's Jess name, as errors print it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            UnaryOperator::Not => "logicalNot",
            UnaryOperator::Negate => "-",
            UnaryOperator::BitNot => "bitNot",
        }
    }

    /// The operator as WGSL writes it.
    #[must_use]
    pub fn symbol(self) -> &'static str {
        match self {
            UnaryOperator::Not => "!",
            UnaryOperator::Negate => "-",
            UnaryOperator::BitNot => "~",
        }
    }
}

/// A built-in function. Its name is the one Luau gives it, and WGSL too, but for the bitcasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Function {
    /// The smaller of two values, per component.
    Min,
    /// The larger of two values, per component.
    Max,
    /// `value` clamped to `low..=high`, per component.
    Clamp,
    /// The absolute value, per component.
    Abs,
    /// -1, 0, or 1, per component, as the value is negative, zero, or positive.
    Sign,
    /// The greatest integer no larger than a float, per component.
    Floor,
    /// The least integer no smaller than a float, per component.
    Ceil,
    /// The nearest integer, per component; halves round to even.
    Round,
    /// A float with its fraction dropped, per component: toward zero.
    Trunc,
    /// `x - floor(x)`, per component.
    Fract,
    /// The square root, per component.
    Sqrt,
    /// One over the square root, per component.
    InverseSqrt,
    /// `e` to the power, per component.
    Exp,
    /// 2 to the power, per component.
    Exp2,
    /// The natural logarithm, per component.
    Log,
    /// The base-2 logarithm, per component.
    Log2,
    /// `base` to the power `exponent`, per component.
    Pow,
    /// The sine of radians, per component.
    Sin,
    /// The cosine of radians, per component.
    Cos,
    /// The tangent of radians, per component.
    Tan,
    /// The arcsine, in radians, per component.
    Asin,
    /// The arccosine, in radians, per component.
    Acos,
    /// The arctangent, in radians, per component.
    Atan,
    /// The angle of the point `(x, y)`, `atan2(y, x)`, in radians from -π to π, per component.
    Atan2,
    /// Degrees in radians, per component.
    Radians,
    /// Radians in degrees, per component.
    Degrees,
    /// A float clamped to `0..=1`, per component.
    Saturate,
    /// 0 where `x < edge`, else 1, per component.
    Step,
    /// 0 at `low`, 1 at `high`, a Hermite curve between, per component.
    Smoothstep,
    /// `start + (end - start) * amount`, per component.
    Mix,
    /// The dot product of two vectors of one type.
    Dot,
    /// The cross product of two `Vec3f`.
    Cross,
    /// A vector's length, or a float's absolute value.
    Length,
    /// The length of the difference of two floats or float vectors.
    Distance,
    /// A vector scaled to length 1.
    Normalize,
    /// `incident` reflected about the plane of `normal`, a unit vector.
    Reflect,
    /// `incident` refracted through the plane of `normal` at the ratio of indices `eta`.
    Refract,
    /// A matrix's rows as its columns.
    Transpose,
    /// A matrix's determinant.
    Determinant,
    /// How fast a value changes across the screen horizontally. Fragment stage only.
    Dpdx,
    /// How fast a value changes across the screen vertically. Fragment stage only.
    Dpdy,
    /// `abs(dpdx(value)) + abs(dpdy(value))`. Fragment stage only.
    Fwidth,
    /// The hyperbolic sine, per component.
    Sinh,
    /// The hyperbolic cosine, per component.
    Cosh,
    /// The hyperbolic tangent, per component.
    Tanh,
    /// `a * b + c`, per component, rounded once or twice as the device likes.
    Fma,
    /// An integer's bits read as floats, per component.
    BitcastFloat,
    /// A value's bits read as signed integers, per component.
    BitcastInt,
    /// A value's bits read as unsigned integers, per component.
    BitcastUInt,
    /// Two floats as halves in a `UInt`, the first in the low bits.
    Pack2x16Float,
    /// The two halves in a `UInt`, the low bits first, as a `Vec2f`.
    Unpack2x16Float,
    /// The four signed bytes in a `UInt`, the low bits first, as a `Vec4i`.
    Unpack4xI8,
    /// The four unsigned bytes in a `UInt`, the low bits first, as a `Vec4u`.
    Unpack4xU8,
    /// The dot product of the four signed bytes in each of two `UInt`s, an `Int`.
    Dot4I8Packed,
    /// The dot product of the four unsigned bytes in each of two `UInt`s, a `UInt`.
    Dot4U8Packed,
    /// `count` bits of an integer from `offset`, per component; an `Int`'s keep their sign.
    ExtractBits,
    /// An integer with `count` bits from `offset` taken from another's low bits, per component.
    InsertBits,
    /// How many bits of an integer are set, per component.
    CountOneBits,
    /// Where an integer's highest bit that isn't its sign is, per component.
    FirstLeadingBit,
    /// The sum of a value over every invocation of the subgroup, per component. Compute stage only,
    /// where the whole workgroup is.
    SubgroupAdd,
    /// The largest of a value over every invocation of the subgroup, per component. Compute stage
    /// only, where the whole workgroup is.
    SubgroupMax,
    /// A value as the invocation of the subgroup whose index there is this one's, exclusive-or a
    /// `UInt` mask, holds it. Compute stage only, where the whole workgroup is.
    SubgroupShuffleXor,
}

impl Function {
    /// Every function, in the order the docs list them.
    pub const ALL: [Function; 62] = [
        Function::Min,
        Function::Max,
        Function::Clamp,
        Function::Abs,
        Function::Sign,
        Function::Floor,
        Function::Ceil,
        Function::Round,
        Function::Trunc,
        Function::Fract,
        Function::Sqrt,
        Function::InverseSqrt,
        Function::Exp,
        Function::Exp2,
        Function::Log,
        Function::Log2,
        Function::Pow,
        Function::Sin,
        Function::Cos,
        Function::Tan,
        Function::Asin,
        Function::Acos,
        Function::Atan,
        Function::Atan2,
        Function::Radians,
        Function::Degrees,
        Function::Saturate,
        Function::Step,
        Function::Smoothstep,
        Function::Mix,
        Function::Dot,
        Function::Cross,
        Function::Length,
        Function::Distance,
        Function::Normalize,
        Function::Reflect,
        Function::Refract,
        Function::Transpose,
        Function::Determinant,
        Function::Dpdx,
        Function::Dpdy,
        Function::Fwidth,
        Function::Sinh,
        Function::Cosh,
        Function::Tanh,
        Function::Fma,
        Function::BitcastFloat,
        Function::BitcastInt,
        Function::BitcastUInt,
        Function::Pack2x16Float,
        Function::Unpack2x16Float,
        Function::Unpack4xI8,
        Function::Unpack4xU8,
        Function::Dot4I8Packed,
        Function::Dot4U8Packed,
        Function::ExtractBits,
        Function::InsertBits,
        Function::CountOneBits,
        Function::FirstLeadingBit,
        Function::SubgroupAdd,
        Function::SubgroupMax,
        Function::SubgroupShuffleXor,
    ];

    /// The function's name, as Luau and errors write it, and WGSL, but for the bitcasts.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Function::Min => "min",
            Function::Max => "max",
            Function::Clamp => "clamp",
            Function::Abs => "abs",
            Function::Sign => "sign",
            Function::Floor => "floor",
            Function::Ceil => "ceil",
            Function::Round => "round",
            Function::Trunc => "trunc",
            Function::Fract => "fract",
            Function::Sqrt => "sqrt",
            Function::InverseSqrt => "inverseSqrt",
            Function::Exp => "exp",
            Function::Exp2 => "exp2",
            Function::Log => "log",
            Function::Log2 => "log2",
            Function::Pow => "pow",
            Function::Sin => "sin",
            Function::Cos => "cos",
            Function::Tan => "tan",
            Function::Asin => "asin",
            Function::Acos => "acos",
            Function::Atan => "atan",
            Function::Atan2 => "atan2",
            Function::Radians => "radians",
            Function::Degrees => "degrees",
            Function::Saturate => "saturate",
            Function::Step => "step",
            Function::Smoothstep => "smoothstep",
            Function::Mix => "mix",
            Function::Dot => "dot",
            Function::Cross => "cross",
            Function::Length => "length",
            Function::Distance => "distance",
            Function::Normalize => "normalize",
            Function::Reflect => "reflect",
            Function::Refract => "refract",
            Function::Transpose => "transpose",
            Function::Determinant => "determinant",
            Function::Dpdx => "dpdx",
            Function::Dpdy => "dpdy",
            Function::Fwidth => "fwidth",
            Function::Sinh => "sinh",
            Function::Cosh => "cosh",
            Function::Tanh => "tanh",
            Function::Fma => "fma",
            Function::BitcastFloat => "bitcastFloat",
            Function::BitcastInt => "bitcastInt",
            Function::BitcastUInt => "bitcastUint",
            Function::Pack2x16Float => "pack2x16float",
            Function::Unpack2x16Float => "unpack2x16float",
            Function::Unpack4xI8 => "unpack4xI8",
            Function::Unpack4xU8 => "unpack4xU8",
            Function::Dot4I8Packed => "dot4I8Packed",
            Function::Dot4U8Packed => "dot4U8Packed",
            Function::ExtractBits => "extractBits",
            Function::InsertBits => "insertBits",
            Function::CountOneBits => "countOneBits",
            Function::FirstLeadingBit => "firstLeadingBit",
            Function::SubgroupAdd => "subgroupAdd",
            Function::SubgroupMax => "subgroupMax",
            Function::SubgroupShuffleXor => "subgroupShuffleXor",
        }
    }

    /// How many arguments it takes.
    #[must_use]
    pub fn arity(self) -> usize {
        match self {
            Function::Min
            | Function::Max
            | Function::Pow
            | Function::Atan2
            | Function::Step
            | Function::Dot
            | Function::Cross
            | Function::Distance
            | Function::Reflect
            | Function::Dot4I8Packed
            | Function::Dot4U8Packed
            | Function::SubgroupShuffleXor => 2,
            Function::Clamp
            | Function::Smoothstep
            | Function::Mix
            | Function::Refract
            | Function::Fma
            | Function::ExtractBits => 3,
            Function::InsertBits => 4,
            _ => 1,
        }
    }

    /// Whether it reads the fragment stage's derivatives, which the vertex stage has none of.
    #[must_use]
    pub fn needs_derivatives(self) -> bool {
        matches!(self, Function::Dpdx | Function::Dpdy | Function::Fwidth)
    }

    /// Whether it works over the invocations of a subgroup together, which not every device can.
    #[must_use]
    pub fn is_subgroup(self) -> bool {
        matches!(
            self,
            Function::SubgroupAdd | Function::SubgroupMax | Function::SubgroupShuffleXor
        )
    }
}

/// How a sample picks its mip level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SampleLevel {
    /// From the fragment stage's derivatives. Fragment stage only.
    Implicit,
    /// From the derivatives, offset by a `Float` bias. Fragment stage only.
    Bias(ExpressionId),
    /// The `Float` level given, 0 the largest. Any stage.
    Explicit(ExpressionId),
}

impl SampleLevel {
    /// The Jess name of a sample that picks its level this way: `sample`, `sampleBias`, or
    /// `sampleLevel`.
    #[must_use]
    pub fn operation(self) -> &'static str {
        match self {
            SampleLevel::Implicit => "sample",
            SampleLevel::Bias(_) => "sampleBias",
            SampleLevel::Explicit(_) => "sampleLevel",
        }
    }

    /// The bias or level, if there is one.
    #[must_use]
    pub fn expression(self) -> Option<ExpressionId> {
        match self {
            SampleLevel::Implicit => None,
            SampleLevel::Bias(level) | SampleLevel::Explicit(level) => Some(level),
        }
    }

    /// Whether it needs the fragment stage's derivatives.
    #[must_use]
    pub fn needs_derivatives(self) -> bool {
        !matches!(self, SampleLevel::Explicit(_))
    }
}

/// What a texture query asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureQuery {
    /// The size in texels, a `Vec2u` (a `Vec3u` for a 3D texture), of the `Int` or `UInt` mip
    /// level given, or of the largest.
    Dimensions(Option<ExpressionId>),
    /// How many mip levels it has, a `UInt`.
    Levels,
    /// How many layers an array texture has, a `UInt`.
    Layers,
}

impl TextureQuery {
    /// The Jess name of the query: `dimensions`, `levels`, or `layers`.
    #[must_use]
    pub fn operation(self) -> &'static str {
        match self {
            TextureQuery::Dimensions(_) => "dimensions",
            TextureQuery::Levels => "levels",
            TextureQuery::Layers => "layers",
        }
    }
}

/// A texture read's operands in order: its coordinates, its layer, and its level.
fn texture_operands(coordinates: ExpressionId, layer: Option<ExpressionId>, level: Option<ExpressionId>) -> Operands {
    let mut operands = Operands::from_short_slice(&[coordinates]);
    for id in [layer, level].into_iter().flatten() {
        operands.ids[operands.count as usize] = id;
        operands.count += 1;
    }
    operands
}

/// A value the pipeline gives a stage rather than a buffer: which vertex, instance, or
/// invocation this is, and where the fragment is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Builtin {
    /// The vertex's index in the draw, a `UInt`: with an index buffer, the index it read.
    /// Vertex stage only.
    VertexIndex,
    /// The instance's index in the draw, a `UInt`. Vertex stage only.
    InstanceIndex,
    /// The fragment's position, a `Vec4f`: `x` and `y` in pixels from the target's top left, at
    /// the pixel's centre, `z` its depth, and `w` one over the clip position's `w`. Fragment
    /// stage only.
    Position,
    /// Whether the fragment belongs to a front-facing triangle, a `Bool`. Fragment stage only.
    FrontFacing,
    /// The invocation's position among every invocation of the dispatch, a `Vec3u`: its
    /// workgroup's times the workgroup size, plus its own within it. Compute stage only.
    GlobalInvocationId,
    /// The invocation's position within its workgroup, a `Vec3u`. Compute stage only.
    LocalInvocationId,
    /// The invocation's position within its workgroup as one `UInt`, `x` fastest. Compute stage
    /// only.
    LocalInvocationIndex,
    /// The workgroup's position among the dispatch's, a `Vec3u`. Compute stage only.
    WorkgroupId,
    /// How many workgroups the dispatch has, a `Vec3u`. Compute stage only.
    NumWorkgroups,
    /// How many invocations a subgroup has, a `UInt`, the same for all of them. Compute stage only.
    SubgroupSize,
    /// The invocation's index within its subgroup, a `UInt`. Compute stage only.
    SubgroupInvocationId,
    /// Which of its workgroup's subgroups the invocation is in, a `UInt`, counting from 0: the same
    /// for every invocation of a subgroup. Compute stage only.
    SubgroupId,
    /// How many subgroups the workgroup has, a `UInt`. Compute stage only.
    NumSubgroups,
}

impl Builtin {
    /// Every built-in value.
    pub const ALL: [Builtin; 13] = [
        Builtin::VertexIndex,
        Builtin::InstanceIndex,
        Builtin::Position,
        Builtin::FrontFacing,
        Builtin::GlobalInvocationId,
        Builtin::LocalInvocationId,
        Builtin::LocalInvocationIndex,
        Builtin::WorkgroupId,
        Builtin::NumWorkgroups,
        Builtin::SubgroupSize,
        Builtin::SubgroupInvocationId,
        Builtin::SubgroupId,
        Builtin::NumSubgroups,
    ];

    /// Its name, as Luau and errors write it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Builtin::VertexIndex => "vertexIndex",
            Builtin::InstanceIndex => "instanceIndex",
            Builtin::Position => "position",
            Builtin::FrontFacing => "frontFacing",
            Builtin::GlobalInvocationId => "globalInvocationId",
            Builtin::LocalInvocationId => "localInvocationId",
            Builtin::LocalInvocationIndex => "localInvocationIndex",
            Builtin::WorkgroupId => "workgroupId",
            Builtin::NumWorkgroups => "numWorkgroups",
            Builtin::SubgroupSize => "subgroupSize",
            Builtin::SubgroupInvocationId => "subgroupInvocationId",
            Builtin::SubgroupId => "subgroupId",
            Builtin::NumSubgroups => "numSubgroups",
        }
    }

    /// Its type.
    #[must_use]
    pub fn ty(self) -> Type {
        match self {
            Builtin::VertexIndex
            | Builtin::InstanceIndex
            | Builtin::LocalInvocationIndex
            | Builtin::SubgroupSize
            | Builtin::SubgroupInvocationId
            | Builtin::SubgroupId
            | Builtin::NumSubgroups => Type::UInt,
            Builtin::Position => Type::Vec4f,
            Builtin::FrontFacing => Type::Bool,
            Builtin::GlobalInvocationId | Builtin::LocalInvocationId | Builtin::WorkgroupId | Builtin::NumWorkgroups => {
                Type::Vec3u
            }
        }
    }

    /// The only stage that has it.
    #[must_use]
    pub fn stage(self) -> Stage {
        match self {
            Builtin::VertexIndex | Builtin::InstanceIndex => Stage::Vertex,
            Builtin::Position | Builtin::FrontFacing => Stage::Fragment,
            _ => Stage::Compute,
        }
    }
}

/// A node in a [`Program`](crate::shader::Program)'s expression arena.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Expression {
    /// A constant.
    Literal(Literal),
    /// A value in a uniform block.
    Load(Place),
    /// A declared vertex attribute, per vertex or per instance. Vertex stage only.
    Attribute(AttributeId),
    /// A value the pipeline gives the stage that has it.
    Builtin(Builtin),
    /// A local's value as of here. It is computed where it is placed, so it must be placed.
    Local(LocalId),
    /// How many elements the bound storage buffer holds, a `UInt`.
    StorageLength(StorageId),
    /// A declared varying, as the vertex stage wrote it and the rasterizer interpolated it.
    /// Fragment stage only.
    Varying(VaryingId),
    /// A float texture read through a sampler, to `Vec4f`.
    Sample {
        /// A float texture.
        texture: ResourceId,
        /// A `Sampler`.
        sampler: ResourceId,
        /// The coordinates, of the type [`ResourceKind::coordinates`](crate::shader::ResourceKind::coordinates) gives.
        coordinates: ExpressionId,
        /// The layer of an array texture, an `Int` or `UInt`; `None` for any other.
        layer: Option<ExpressionId>,
        /// How it picks a mip level.
        level: SampleLevel,
    },
    /// A depth texture's depths compared with a `Float` reference depth through a comparison
    /// sampler and filtered, to a `Float` from 0, where every texel read fails, to 1, where every
    /// one passes.
    SampleCompare {
        /// A depth texture.
        texture: ResourceId,
        /// A `ComparisonSampler`.
        sampler: ResourceId,
        /// The coordinates, of the type [`ResourceKind::coordinates`](crate::shader::ResourceKind::coordinates) gives.
        coordinates: ExpressionId,
        /// The layer of an array texture, an `Int` or `UInt`; `None` for any other.
        layer: Option<ExpressionId>,
        /// The `Float` depth compared with.
        reference: ExpressionId,
        /// Whether it compares in mip level 0, in any stage, rather than at the level the fragment
        /// stage's derivatives pick.
        level_zero: bool,
    },
    /// One texel of a texture that isn't a cube, read without a sampler, to `Vec4f`, `Vec4i`, or
    /// `Vec4u` as the texture holds.
    TextureLoad {
        /// The texture.
        texture: ResourceId,
        /// The texel's integer coordinates, a `Vec2i` or `Vec2u` (a `Vec3i` or `Vec3u` in a 3D
        /// texture).
        coordinates: ExpressionId,
        /// The layer of an array texture, an `Int` or `UInt`; `None` for any other.
        layer: Option<ExpressionId>,
        /// The mip level, an `Int` or `UInt`.
        level: ExpressionId,
    },
    /// What a texture is: its size, its mip levels, or its layers.
    TextureQuery {
        /// The texture.
        texture: ResourceId,
        /// What is asked.
        query: TextureQuery,
    },
    /// An operator on one value.
    Unary(UnaryOperator, ExpressionId),
    /// An operator between two values.
    Binary(BinaryOperator, ExpressionId, ExpressionId),
    /// `accept` where `condition` holds, else `reject`: both are computed.
    Select {
        /// A `Bool`.
        condition: ExpressionId,
        /// The value where it holds.
        accept: ExpressionId,
        /// The value where it doesn't, of the same type.
        reject: ExpressionId,
    },
    /// A built-in function.
    Call {
        /// The function.
        function: Function,
        /// Its arguments, as many as [`Function::arity`].
        arguments: Operands,
    },
    /// A vector from scalars and smaller vectors of its scalar whose sizes add up to its, or from
    /// one scalar repeated; or a matrix from its columns.
    Construct {
        /// A vector or matrix type.
        target: Type,
        /// The components, in order.
        components: Operands,
    },
    /// A scalar or vector as `target`, a type of the same size: `f32(index)`.
    Convert {
        /// The type converted to.
        target: Type,
        /// The value.
        value: ExpressionId,
    },
    /// Components read from a vector.
    Swizzle {
        /// The vector.
        vector: ExpressionId,
        /// The components.
        swizzle: Swizzle,
    },
}

impl Expression {
    /// A vector constructor; `None` if there are more than four components.
    #[must_use]
    pub fn construct(target: Type, components: &[ExpressionId]) -> Option<Expression> {
        Operands::new(components).map(|components| Expression::Construct { target, components })
    }

    /// A call of `function`; `None` if there are more than four arguments.
    #[must_use]
    pub fn call(function: Function, arguments: &[ExpressionId]) -> Option<Expression> {
        Operands::new(arguments).map(|arguments| Expression::Call { function, arguments })
    }

    /// The expressions this one reads, in order.
    #[must_use]
    pub fn operands(&self) -> Operands {
        let ids: &[ExpressionId] = match self {
            Expression::Literal(_)
            | Expression::Attribute(_)
            | Expression::Builtin(_)
            | Expression::Local(_)
            | Expression::StorageLength(_)
            | Expression::Varying(_)
            | Expression::TextureQuery {
                query: TextureQuery::Dimensions(None) | TextureQuery::Levels | TextureQuery::Layers,
                ..
            } => &[],
            Expression::Load(place) => return place.indices(),
            Expression::Sample {
                coordinates,
                layer,
                level,
                ..
            } => return texture_operands(*coordinates, *layer, level.expression()),
            Expression::SampleCompare {
                coordinates,
                layer,
                reference,
                ..
            } => return texture_operands(*coordinates, *layer, Some(*reference)),
            Expression::TextureLoad {
                coordinates,
                layer,
                level,
                ..
            } => return texture_operands(*coordinates, *layer, Some(*level)),
            Expression::TextureQuery {
                query: TextureQuery::Dimensions(Some(level)),
                ..
            } => &[*level],
            Expression::Unary(_, value) | Expression::Convert { value, .. } => &[*value],
            Expression::Binary(_, left, right) => &[*left, *right],
            Expression::Select {
                condition,
                accept,
                reject,
            } => &[*condition, *accept, *reject],
            Expression::Call { arguments, .. } => return *arguments,
            Expression::Construct { components, .. } => return *components,
            Expression::Swizzle { vector, .. } => &[*vector],
        };
        Operands::from_short_slice(ids)
    }

    /// Calls `rewrite` on every operand, in order.
    pub(crate) fn rewrite_operands(&mut self, mut rewrite: impl FnMut(&mut ExpressionId)) {
        match self {
            Expression::Literal(_)
            | Expression::Attribute(_)
            | Expression::Builtin(_)
            | Expression::Local(_)
            | Expression::StorageLength(_)
            | Expression::Varying(_) => {}
            Expression::Load(place) => place.rewrite_indices(rewrite),
            Expression::Sample {
                coordinates,
                layer,
                level,
                ..
            } => {
                rewrite(coordinates);
                layer.iter_mut().for_each(&mut rewrite);
                match level {
                    SampleLevel::Implicit => {}
                    SampleLevel::Bias(level) | SampleLevel::Explicit(level) => rewrite(level),
                }
            }
            Expression::SampleCompare {
                coordinates,
                layer,
                reference,
                ..
            } => {
                rewrite(coordinates);
                layer.iter_mut().for_each(&mut rewrite);
                rewrite(reference);
            }
            Expression::TextureLoad {
                coordinates,
                layer,
                level,
                ..
            } => {
                rewrite(coordinates);
                layer.iter_mut().for_each(&mut rewrite);
                rewrite(level);
            }
            Expression::TextureQuery { query, .. } => {
                if let TextureQuery::Dimensions(Some(level)) = query {
                    rewrite(level);
                }
            }
            Expression::Unary(_, value) | Expression::Convert { value, .. } => rewrite(value),
            Expression::Binary(_, left, right) => {
                rewrite(left);
                rewrite(right);
            }
            Expression::Select {
                condition,
                accept,
                reject,
            } => {
                rewrite(condition);
                rewrite(accept);
                rewrite(reject);
            }
            Expression::Call { arguments, .. } => arguments.as_mut_slice().iter_mut().for_each(rewrite),
            Expression::Construct { components, .. } => components.as_mut_slice().iter_mut().for_each(rewrite),
            Expression::Swizzle { vector, .. } => rewrite(vector),
        }
    }

    /// Whether the lowering writes the expression where it is read instead of computing it once:
    /// literals, attributes, varyings, and uniform values reached without an index. Each reads no
    /// other expression.
    #[must_use]
    pub fn is_leaf(&self) -> bool {
        match self {
            Expression::Literal(_) | Expression::Attribute(_) | Expression::Builtin(_) | Expression::Varying(_) => true,
            Expression::Load(place) => place.indices().is_empty(),
            _ => false,
        }
    }

    /// The Jess name of the operation, as errors print it: `+`, `dot`, `sample`.
    #[must_use]
    pub fn operation(&self) -> &'static str {
        match self {
            Expression::Literal(_) => "literal",
            Expression::Load(_) | Expression::TextureLoad { .. } => "load",
            Expression::Attribute(_) => "attribute",
            Expression::Builtin(builtin) => builtin.name(),
            Expression::Local(_) => "local",
            Expression::StorageLength(_) => "#",
            Expression::Varying(_) => "varying",
            Expression::Sample { level, .. } => level.operation(),
            Expression::SampleCompare { level_zero: false, .. } => "sampleCompare",
            Expression::SampleCompare { level_zero: true, .. } => "sampleCompareLevel",
            Expression::TextureQuery { query, .. } => query.operation(),
            Expression::Unary(operator, _) => operator.name(),
            Expression::Binary(operator, ..) => operator.name(),
            Expression::Select { .. } => "select",
            Expression::Call { function, .. } => function.name(),
            Expression::Construct { target, .. } | Expression::Convert { target, .. } => target.name(),
            Expression::Swizzle { .. } => "swizzle",
        }
    }
}
