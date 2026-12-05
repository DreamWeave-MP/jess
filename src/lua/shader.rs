//! `@jess/shader` (`jess.shader`): typed shader construction, a thin Luau handle on
//! [`jess::shader`](crate::shader)'s [`ProgramBuilder`].
//!
//! A shader module is an ordinary Luau module that runs once and returns a [`LuaShaderProgram`]
//! from `shader.program { attributes, instance, pass, material, draw, vertex, fragment }`. Its
//! vertex and fragment functions don't run on the GPU or per frame: each is called once, during
//! `shader.program`, with an input handle whose names are the declarations: `input.attributes` and
//! `input.instance` in the vertex function, `input.pass`, `input.material`, and `input.draw` in
//! both, and in the fragment function the varyings the vertex function returned. Every read and
//! every operation appends one typed expression to the program and hands back a symbolic value
//! ([`LuaShaderExpr`]); operators and swizzles on those values do the same. A bare Luau number in a
//! shader position is a `Float`.
//!
//! Every expression records where the Luau source wrote it (`file:line`, plus the module that
//! called `shader.program`), so a mistake fails at the call that made it, in Jess terms:
//! `shaders/lit.jsl:12 (shaders/lit.jsl): dot(Vec3f, Vec4f) is invalid: expected two vectors of
//! the same type`. Nothing here takes WGSL or exposes a GPU API.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use crate::shader::layout::{GroupLayout, MemberLayout, StructLayout, VertexBufferLayout};
use crate::shader::{
    Access, AtomicOp, AttributeId, BinaryOperator, Builtin, DataType, Element, Field, Frequency, Function as ShaderFunction,
    LocalId, MAX_STRUCTS, MOST_SHARED, MatrixMemory, Place, PlaceRoot, Program, ProgramBuilder, Rate, ResourceId,
    ResourceKind, Scalar, SharedId, Side, Site, SourceOrigin, Stage, Step, StorageId, StructId, Sums, Swizzle, Type,
    UnaryOperator, ValidationError, Value,
};
use l3i::Runtime;
use l3i::bind::{ArgView, Call, StackResults};
use l3i::debug::DebugScope;
use l3i::extension::{ExtensionDescriptor, TagPolicy, UserdataBuilder};
use l3i::stack::{Frame, Scope, ValueView};
use l3i::userdata::{Owned, Userdata};
use l3i::value::{Function, Table};

use crate::lua::plan::Functions;
use crate::lua::{Jess, error, kind, push_table};

/// What `shader.program` takes.
const PROGRAM_KEYS: &[&str] = &[
    "attributes",
    "draw",
    "fragment",
    "instance",
    "material",
    "pass",
    "streams",
    "vertex",
];

/// What `shader.compute` takes.
const COMPUTE_KEYS: &[&str] = &["compute", "draw", "material", "pass", "workgroupSize"];

/// The names a stage input answers with a namespace of declarations, by the attribute rate they
/// read.
const NAMESPACES: [(&str, Rate); 2] = [("attributes", Rate::Vertex), ("instance", Rate::Instance)];

/// The name of the one fragment output a fragment function returns by itself.
const FRAGMENT_COLOR: &str = "color";

/// The name a stage input answers with the stage's built-in values.
const BUILTINS: &str = "builtin";

/// The names a stage input answers with what a frequency binds, which are also the spec's keys.
const GROUPS: [(&str, Frequency); 3] = [
    ("pass", Frequency::Pass),
    ("material", Frequency::Material),
    ("draw", Frequency::Draw),
];

/// The shader module's state in one runtime: the programs under construction, innermost last,
/// so a call with no shader value among its arguments (`shader.vec4(1, 1, 1, 1)`) knows which
/// program it belongs to.
#[derive(Debug)]
struct Shader {
    current: RefCell<Vec<Rc<RefCell<Build>>>>,
}

impl Shader {
    /// The program a call builds into: the one under construction, else the program of the
    /// first shader value among `operands`, which has finished and says so when used.
    fn build_for(&self, operation: &str, operands: &[ValueView<'_>]) -> l3i::Result<Rc<RefCell<Build>>> {
        if let Some(current) = self.current.borrow().last() {
            return Ok(current.clone());
        }
        operands
            .iter()
            .find_map(|operand| l3i::userdata::receiver::<LuaShaderExpr>(*operand))
            .map(|expression| expression.build.clone())
            .ok_or_else(|| {
                error(format!(
                    "shader.{operation} is only usable inside shader.program's vertex or fragment function"
                ))
            })
    }
}

/// The chunk and current line of the Luau function that called the running binding. A binding
/// called through `pcall`, or as a metamethod another native function triggered, has that
/// function as its caller, so this walks up to the nearest Luau frame.
pub(crate) fn call_site(call: &Call<'_>) -> (String, u32) {
    let mut level = 1;
    while let Some(site) = call.call_site(level) {
        if site.source != "[C]" {
            return (site.source, u32::try_from(site.line).unwrap_or(0));
        }
        level += 1;
    }
    ("?".to_owned(), 0)
}

/// One program under construction: the builder, gone once the program is finished, and what the
/// input handles resolve names to.
#[derive(Debug)]
struct Build {
    builder: Option<ProgramBuilder>,
    info: Info,
}

/// What one name a frequency binds is.
#[derive(Clone, Debug)]
#[allow(variant_size_differences)] // a handful per program, alive while it is built
enum Member {
    /// A uniform member, at its position among the frequency's members.
    Uniform { position: u32, descriptor: Descriptor },
    /// A texture and the sampler declared with it, which an integer texture has none of.
    Texture {
        kind: ResourceKind,
        texture: ResourceId,
        sampler: Option<ResourceId>,
    },
    /// A sampler of its own.
    Sampler { kind: ResourceKind, sampler: ResourceId },
    /// A storage buffer, with its [`Descriptor::Storage`].
    Storage { storage: StorageId, descriptor: Descriptor },
}

/// The names a program declares, each read once and handed out as the same value after that.
#[derive(Debug)]
struct Info {
    /// The module that called `shader.program`, on every origin.
    owner: Arc<str>,
    /// The last chunk an origin named, so a run of calls from one file shares the allocation.
    last_file: Option<Arc<str>>,
    /// The declared attributes of each rate, by name, with the value of the first read, where it
    /// was written.
    attributes: [BTreeMap<String, (AttributeId, Option<Value>)>; 2],
    /// What each frequency binds, by name.
    groups: [BTreeMap<String, Member>; 3],
    /// The structs declared so far, by the descriptor they came from.
    structs: HashMap<*const StructType, StructId>,
    /// Every uniform value read without an index, so reading one twice gives the same value.
    loads: HashMap<Place, Value>,
    /// Each built-in value read so far, by its position in [`Builtin::ALL`].
    builtins: [Option<Value>; Builtin::ALL.len()],
    /// What the vertex function returned, as the fragment stage reads it.
    varyings: BTreeMap<String, Value>,
    /// The fragment outputs' names and types, by color location.
    outputs: Vec<(String, Type)>,
}

impl Info {
    fn new(owner: Arc<str>) -> Self {
        Self {
            owner,
            last_file: None,
            attributes: [BTreeMap::new(), BTreeMap::new()],
            groups: [BTreeMap::new(), BTreeMap::new(), BTreeMap::new()],
            structs: HashMap::new(),
            loads: HashMap::new(),
            builtins: [None; Builtin::ALL.len()],
            varyings: BTreeMap::new(),
            outputs: Vec::new(),
        }
    }

    /// Where the Luau function that called the running binding is: its chunk and current line.
    /// Luau records lines, not columns, so the column is 0 and prints as nothing.
    fn origin(&mut self, call: &Call<'_>) -> SourceOrigin {
        let (file, line) = call_site(call);
        let file = match &self.last_file {
            Some(last) if **last == *file => last.clone(),
            _ => {
                let file: Arc<str> = Arc::from(file);
                self.last_file = Some(file.clone());
                file
            }
        };
        SourceOrigin {
            owner: self.owner.clone(),
            file,
            line,
            column: 0,
        }
    }

    /// Every name an input of `stage` answers to, sorted, for the error naming one it doesn't.
    fn names(&self, stage: Stage) -> Vec<&str> {
        let mut names: Vec<&str> = GROUPS.iter().map(|(name, _)| *name).collect();
        names.push(BUILTINS);
        match stage {
            Stage::Vertex => names.extend(NAMESPACES.iter().map(|(name, _)| *name)),
            Stage::Fragment => names.extend(self.varyings.keys().map(String::as_str)),
            Stage::Compute => {}
        }
        names.sort_unstable();
        names
    }
}

/// Why a vertex output can't be named `name`: the input already answers to it.
fn output_name_taken(name: &str) -> l3i::Result<()> {
    let reserved = NAMESPACES
        .iter()
        .map(|(namespace, _)| *namespace)
        .chain(GROUPS.iter().map(|(group, _)| *group))
        .chain([BUILTINS]);
    if reserved.into_iter().any(|reserved| reserved == name) {
        return Err(error(format!(
            "vertex output \"{name}\" has the name of a namespace of the input, which the input would hide"
        )));
    }
    Ok(())
}

/// What a shader type describes: a value, a texture or sampler, a struct, or an array.
#[derive(Clone, Debug)]
enum Descriptor {
    Value(Type),
    Resource(ResourceKind),
    Struct(Rc<StructType>),
    Array(ArrayElement, u32),
    /// A storage buffer of the elements, as many as the buffer bound holds.
    Storage(ArrayElement, Access),
}

/// What an array of a [`Descriptor::Array`] holds.
#[derive(Clone, Debug)]
#[allow(variant_size_differences)] // a type beside a pointer: a few bytes either way
enum ArrayElement {
    Value(Type),
    Struct(Rc<StructType>),
}

impl ArrayElement {
    fn descriptor(&self) -> Descriptor {
        match self {
            ArrayElement::Value(ty) => Descriptor::Value(*ty),
            ArrayElement::Struct(structure) => Descriptor::Struct(structure.clone()),
        }
    }
}

/// A struct `shader.struct` made: its name and fields, sorted by name. Each program that uses it
/// declares it once.
#[derive(Debug)]
struct StructType {
    name: String,
    fields: Vec<(String, Descriptor)>,
    /// How many structs deep it is, itself among them.
    depth: usize,
}

impl Descriptor {
    /// How many structs deep it is.
    fn depth(&self) -> usize {
        match self {
            Descriptor::Struct(structure) | Descriptor::Array(ArrayElement::Struct(structure), _) => structure.depth,
            _ => 0,
        }
    }

    /// The type's name, as errors and reflection print it: `Vec4f`, `Texture2D`, `Light`,
    /// `Light[8]`.
    fn name(&self) -> String {
        match self {
            Descriptor::Value(ty) => ty.name().to_owned(),
            Descriptor::Resource(kind) => kind.name().to_owned(),
            Descriptor::Struct(structure) => structure.name.clone(),
            Descriptor::Array(element, length) => format!("{}[{length}]", element.descriptor().name()),
            Descriptor::Storage(element, Access::Read) => format!("{}[]", element.descriptor().name()),
            Descriptor::Storage(element, Access::ReadWrite) => format!("{}[] readWrite", element.descriptor().name()),
            Descriptor::Storage(element, Access::Atomic) => format!("{}[] atomic", element.descriptor().name()),
        }
    }
}

/// A shader type: a declaration in a program's attributes and bindings, and, for the vectors and
/// scalars, a constructor.
#[derive(Clone, Debug)]
pub struct LuaShaderType {
    descriptor: Descriptor,
    shader: Rc<Shader>,
}

// SAFETY: `Rc`s to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderType {
    const NAME: &'static str = "jess.shader.Type";
}

/// A symbolic, typed value in one shader program under construction. Operators (`+ - * /`) and
/// swizzles (`.xyz`) append expressions to that program; nothing is computed.
#[derive(Clone, Debug)]
pub struct LuaShaderExpr {
    build: Rc<RefCell<Build>>,
    value: Value,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderExpr {
    const NAME: &'static str = "jess.shader.Expr";
}

/// A stage function's input: the namespaces of declarations and, in the fragment function, the
/// varyings.
#[derive(Clone, Debug)]
pub struct LuaShaderInput {
    build: Rc<RefCell<Build>>,
    stage: Stage,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderInput {
    const NAME: &'static str = "jess.shader.Input";
}

/// `input.attributes` or `input.instance`: the declared attributes of one rate, by name.
#[derive(Clone, Debug)]
pub struct LuaShaderAttributes {
    build: Rc<RefCell<Build>>,
    rate: Rate,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderAttributes {
    const NAME: &'static str = "jess.shader.Attributes";
}

/// `input.builtin`: the values the pipeline gives the stage, by name.
#[derive(Clone, Debug)]
pub struct LuaShaderBuiltins {
    build: Rc<RefCell<Build>>,
    stage: Stage,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderBuiltins {
    const NAME: &'static str = "jess.shader.Builtins";
}

/// `shader.var(initial)`: a value the stage function keeps, read with `.value` as of then and stored
/// into with `:set`.
#[derive(Clone, Debug)]
pub struct LuaShaderVar {
    build: Rc<RefCell<Build>>,
    local: LocalId,
    ty: Type,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderVar {
    const NAME: &'static str = "jess.shader.Var";
}

/// `shader.halves(length)`: halves a workgroup shares.
#[derive(Clone, Debug)]
pub struct LuaShaderHalves {
    build: Rc<RefCell<Build>>,
    shared: SharedId,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderHalves {
    const NAME: &'static str = "jess.shader.Halves";
}

/// `shader.matrix()`: a 16×16 matrix a workgroup adds products to.
#[derive(Clone, Debug)]
pub struct LuaShaderMatrix {
    build: Rc<RefCell<Build>>,
    local: LocalId,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderMatrix {
    const NAME: &'static str = "jess.shader.Matrix";
}

/// `shader.factor(side)`: 16×16 halves a workgroup loads once and takes products of.
#[derive(Clone, Debug)]
pub struct LuaShaderFactor {
    build: Rc<RefCell<Build>>,
    local: LocalId,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderFactor {
    const NAME: &'static str = "jess.shader.Factor";
}

/// Somewhere in what a frequency binds that isn't a value yet: `input.material`, a struct member,
/// an array. Indexing it goes one step further in; a step that reaches a value reads it.
#[derive(Clone, Debug)]
pub struct LuaShaderPlace {
    build: Rc<RefCell<Build>>,
    frequency: Frequency,
    place: Place,
    /// The values of the place's index steps, in order.
    indices: Vec<Value>,
    /// What the place is: `None` for the frequency's bindings themselves.
    at: Option<Descriptor>,
}

// SAFETY: `Rc`s to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderPlace {
    const NAME: &'static str = "jess.shader.Place";
}

/// A declared texture, with the sampler declared with it (an integer texture has none): what
/// `shader.sample` and the other texture functions read.
#[derive(Clone, Debug)]
pub struct LuaShaderTexture {
    build: Rc<RefCell<Build>>,
    kind: ResourceKind,
    texture: ResourceId,
    sampler: Option<ResourceId>,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderTexture {
    const NAME: &'static str = "jess.shader.Texture";
}

/// A sampler declared on its own, filtering or comparing, for the texture functions that take one
/// after the texture.
#[derive(Clone, Debug)]
pub struct LuaShaderSampler {
    build: Rc<RefCell<Build>>,
    kind: ResourceKind,
    sampler: ResourceId,
}

// SAFETY: an `Rc` to plain Rust state; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderSampler {
    const NAME: &'static str = "jess.shader.Sampler";
}

/// A finished, validated shader program: what a shader module returns.
#[derive(Clone, Debug)]
pub struct LuaShaderProgram(Rc<Finished>);

// SAFETY: an `Rc` to plain Rust data; the destructor never touches the Lua API.
unsafe impl Userdata for LuaShaderProgram {
    const NAME: &'static str = "jess.shader.Program";
}

#[derive(Debug)]
struct Finished {
    program: Program,
    owner: Arc<str>,
    /// What each frequency binds, sorted by name, with its type's name: a sampler declared with a
    /// texture is part of the texture.
    groups: [Vec<(String, String)>; 3],
    /// The fragment outputs' names and types, by color location.
    outputs: Vec<(String, Type)>,
}

impl LuaShaderProgram {
    /// The validated program, ready to fold and lower. `shader.program` validates but doesn't fold
    /// constants: folding is the consumer's decision.
    #[must_use]
    pub fn program(&self) -> &Program {
        &self.0.program
    }

    /// The module that built the program: the chunk that called `shader.program`.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.0.owner
    }
}

/// Runs `body` on the program's builder, positioned where the calling Luau function is.
fn at_site<R>(
    call: &Call<'_>,
    build: &Rc<RefCell<Build>>,
    body: impl FnOnce(&mut Site<'_>, &mut Info) -> l3i::Result<R>,
) -> l3i::Result<R> {
    let Build { builder, info } = &mut *build.borrow_mut();
    let builder = builder.as_mut().ok_or_else(|| {
        error("this shader program is finished: its values belong to a shader.program call that has returned")
    })?;
    let origin = info.origin(call);
    body(&mut builder.at(origin), info)
}

/// Builds `stage`'s body from here on.
fn enter(build: &Rc<RefCell<Build>>, stage: Stage) -> l3i::Result<()> {
    let mut build = build.borrow_mut();
    let builder = build.builder.as_mut().expect("a program under construction has its builder");
    builder.site().enter(stage).map_err(invalid)
}

/// A shader value that raised `problem`.
fn invalid(problem: ValidationError) -> l3i::Error {
    error(problem)
}

/// An operand of `operation`: a shader value's expression (a value from another program is
/// refused by the site), a number, which is a `Float` literal at the operation's origin, or a
/// boolean, which is a `Bool` literal.
fn operand(site: &mut Site<'_>, operation: &str, view: ValueView<'_>) -> l3i::Result<Value> {
    operand_of(site, operation, view, Scalar::Float)
}

/// [`operand`], with a number as a literal of `scalar`: an integer constructor's numbers are its
/// integers, and must be whole numbers in its range.
fn operand_of(site: &mut Site<'_>, operation: &str, view: ValueView<'_>, scalar: Scalar) -> l3i::Result<Value> {
    if let Some(expression) = l3i::userdata::receiver::<LuaShaderExpr>(view) {
        return Ok(expression.value);
    }
    if view.is_boolean() {
        return Ok(site.bool(view.read::<bool>()?));
    }
    if !view.is_number() {
        return Err(error(format!(
            "{operation}: expected a shader value or a number, not {}",
            shader_kind(view)
        )));
    }
    let number = view.read::<f64>()?;
    let whole = |low: f64, high: f64, name: &str| {
        if number.fract() == 0.0 && (low..=high).contains(&number) {
            return Ok(number);
        }
        Err(error(format!(
            "{operation}: {number} is not {name}: expected a whole number from {low} to {high}"
        )))
    };
    match scalar {
        // In range and whole, checked above.
        #[allow(clippy::cast_possible_truncation)]
        Scalar::Int => Ok(site.int(whole(f64::from(i32::MIN), f64::from(i32::MAX), "an Int")? as i32)),
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Scalar::UInt => Ok(site.uint(whole(0.0, f64::from(u32::MAX), "a UInt")? as u32)),
        #[allow(clippy::cast_possible_truncation)] // Shader floats are f32.
        Scalar::Float | Scalar::Bool => site.float(number as f32).map_err(invalid),
    }
}

fn expression(build: &Rc<RefCell<Build>>, value: Value) -> Owned<LuaShaderExpr> {
    Owned(LuaShaderExpr {
        build: build.clone(),
        value,
    })
}

/// The two-operand operations: an operator, or a function of two arguments.
#[derive(Clone, Copy, Debug)]
enum Binary {
    Operator(BinaryOperator),
    Function(ShaderFunction),
}

impl Binary {
    fn name(self) -> &'static str {
        match self {
            Self::Operator(operator) => operator.name(),
            Self::Function(function) => function.name(),
        }
    }

    fn apply(self, site: &mut Site<'_>, left: Value, right: Value) -> Result<Value, ValidationError> {
        match self {
            Self::Operator(operator) => site.binary(operator, left, right),
            Self::Function(function) => site.call(function, &[left, right]),
        }
    }
}

/// The one-operand operations: an operator, or a function of one argument.
#[derive(Clone, Copy, Debug)]
enum Unary {
    Operator(UnaryOperator),
    Function(ShaderFunction),
}

impl Unary {
    fn name(self) -> &'static str {
        match self {
            Self::Operator(operator) => operator.name(),
            Self::Function(function) => function.name(),
        }
    }

    fn apply(self, site: &mut Site<'_>, value: Value) -> Result<Value, ValidationError> {
        match self {
            Self::Operator(operator) => site.unary(operator, value),
            Self::Function(function) => site.call(function, &[value]),
        }
    }
}

/// The three-operand operations: `select`, or a function of three arguments.
#[derive(Clone, Copy, Debug)]
enum Ternary {
    Select,
    Function(ShaderFunction),
}

impl Ternary {
    fn name(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Function(function) => function.name(),
        }
    }

    fn apply(self, site: &mut Site<'_>, first: Value, second: Value, third: Value) -> Result<Value, ValidationError> {
        match self {
            Self::Select => site.select(first, second, third),
            Self::Function(function) => site.call(function, &[first, second, third]),
        }
    }
}

/// The `jess.shader` operators of two operands that are functions, by the name the module gives
/// them; the built-in functions come from [`ShaderFunction::ALL`].
const BINARY_OPERATORS: [Binary; 13] = [
    Binary::Operator(BinaryOperator::Equal),
    Binary::Operator(BinaryOperator::NotEqual),
    Binary::Operator(BinaryOperator::Less),
    Binary::Operator(BinaryOperator::LessEqual),
    Binary::Operator(BinaryOperator::Greater),
    Binary::Operator(BinaryOperator::GreaterEqual),
    Binary::Operator(BinaryOperator::And),
    Binary::Operator(BinaryOperator::Or),
    Binary::Operator(BinaryOperator::BitAnd),
    Binary::Operator(BinaryOperator::BitOr),
    Binary::Operator(BinaryOperator::BitXor),
    Binary::Operator(BinaryOperator::ShiftLeft),
    Binary::Operator(BinaryOperator::ShiftRight),
];

/// The `jess.shader` operators of one operand that are functions.
const UNARY_OPERATORS: [Unary; 2] = [Unary::Operator(UnaryOperator::Not), Unary::Operator(UnaryOperator::BitNot)];

/// The `jess.shader` choice of three operands.
const TERNARY_OPERATORS: [Ternary; 1] = [Ternary::Select];

fn binary(
    call: &Call<'_>,
    build: &Rc<RefCell<Build>>,
    operation: Binary,
    left: ValueView<'_>,
    right: ValueView<'_>,
) -> l3i::Result<Owned<LuaShaderExpr>> {
    let value = at_site(call, build, |site, _| {
        let left = operand(site, operation.name(), left)?;
        let right = operand(site, operation.name(), right)?;
        operation.apply(site, left, right).map_err(invalid)
    })?;
    Ok(expression(build, value))
}

fn ternary(
    call: &Call<'_>,
    build: &Rc<RefCell<Build>>,
    operation: Ternary,
    first: ValueView<'_>,
    second: ValueView<'_>,
    third: ValueView<'_>,
) -> l3i::Result<Owned<LuaShaderExpr>> {
    let value = at_site(call, build, |site, _| {
        let first = operand(site, operation.name(), first)?;
        let second = operand(site, operation.name(), second)?;
        let third = operand(site, operation.name(), third)?;
        operation.apply(site, first, second, third).map_err(invalid)
    })?;
    Ok(expression(build, value))
}

/// A built-in function of four arguments.
fn quaternary(
    call: &Call<'_>,
    shader: &Rc<Shader>,
    function: ShaderFunction,
    given: [ValueView<'_>; 4],
) -> l3i::Result<Owned<LuaShaderExpr>> {
    let build = shader.build_for(function.name(), &given)?;
    let value = at_site(call, &build, |site, _| {
        let mut operands = Vec::with_capacity(given.len());
        for view in given {
            operands.push(operand(site, function.name(), view)?);
        }
        site.call(function, &operands).map_err(invalid)
    })?;
    Ok(expression(&build, value))
}

fn unary(
    call: &Call<'_>,
    build: &Rc<RefCell<Build>>,
    operation: Unary,
    value: ValueView<'_>,
) -> l3i::Result<Owned<LuaShaderExpr>> {
    let value = at_site(call, build, |site, _| {
        let value = operand(site, operation.name(), value)?;
        operation.apply(site, value).map_err(invalid)
    })?;
    Ok(expression(build, value))
}

/// An arithmetic metamethod: the program is the first shader value's, whichever side it's on.
fn arithmetic(
    call: &Call<'_>,
    operation: Binary,
    left: ValueView<'_>,
    right: ValueView<'_>,
) -> l3i::Result<Owned<LuaShaderExpr>> {
    let build = [left, right]
        .into_iter()
        .find_map(|side| l3i::userdata::receiver::<LuaShaderExpr>(side))
        .map(|expression| expression.build.clone())
        .ok_or_else(|| {
            let other = [left, right].into_iter().find(|side| !side.is_number());
            let found = other.map_or_else(|| "two numbers".to_owned(), shader_kind);
            error(format!("{}: expected a shader value, not {found}", operation.name()))
        })?;
    binary(call, &build, operation, left, right)
}

/// `-value`.
fn negate(call: &Call<'_>, value: ValueView<'_>) -> l3i::Result<Owned<LuaShaderExpr>> {
    let Some(expression) = l3i::userdata::receiver::<LuaShaderExpr>(value) else {
        return Err(error(format!("-: expected a shader value, not {}", shader_kind(value))));
    };
    let build = expression.build.clone();
    unary(call, &build, Unary::Operator(UnaryOperator::Negate), value)
}

/// What a Luau value is, as an error names it: a shader handle by what it is and what to do with
/// it instead, anything else by its Luau kind.
fn shader_kind(view: ValueView<'_>) -> String {
    if let Some(expression) = l3i::userdata::receiver::<LuaShaderExpr>(view) {
        return format!("a {} value", expression.value.ty());
    }
    if l3i::userdata::receiver::<LuaShaderTexture>(view).is_some() {
        return "a texture, which is sampled with shader.sample".to_owned();
    }
    if l3i::userdata::receiver::<LuaShaderSampler>(view).is_some() {
        return "a sampler, which shader.sample takes".to_owned();
    }
    if l3i::userdata::receiver::<LuaShaderVar>(view).is_some() {
        return "a shader.var: read its value with .value".to_owned();
    }
    if l3i::userdata::receiver::<LuaShaderMatrix>(view).is_some() {
        return "a shader.matrix".to_owned();
    }
    if l3i::userdata::receiver::<LuaShaderFactor>(view).is_some() {
        return "a shader.factor".to_owned();
    }
    if l3i::userdata::receiver::<LuaShaderHalves>(view).is_some() {
        return "shader.halves".to_owned();
    }
    if let Some(place) = l3i::userdata::receiver::<LuaShaderPlace>(view) {
        return match &place.at {
            None => format!("the {}: read one of its members", place.frequency),
            Some(Descriptor::Array(..)) => format!("{}, an array: read one of its elements", place_name(place)),
            Some(Descriptor::Storage(..)) => format!("{}, a storage buffer: read one of its elements", place_name(place)),
            Some(_) => format!("{}, a struct: read one of its fields", place_name(place)),
        };
    }
    kind(view).to_owned()
}

/// `shader.var`, `shader.when`, `shader.loop`, and `shader.discard`: the statements of a stage
/// function, built where it calls them.
fn statements(module: &Functions<'_>, shader: &Rc<Shader>) -> l3i::Result<()> {
    let state = shader.clone();
    module.function(
        "var",
        move |call: &Call<'_>, initial: ValueView<'_>| -> l3i::Result<Owned<LuaShaderVar>> {
            let build = state.build_for("var", &[initial])?;
            let (local, ty) = at_site(call, &build, |site, _| {
                let initial = operand(site, "shader.var", initial)?;
                Ok((site.var(initial).map_err(invalid)?, initial.ty()))
            })?;
            Ok(Owned(LuaShaderVar { build, local, ty }))
        },
    )?;
    let state = shader.clone();
    module.function(
        "when",
        move |call: &Call<'_>,
              condition: ValueView<'_>,
              accept: ValueView<'_>,
              reject: Option<ValueView<'_>>|
              -> l3i::Result<()> {
            let build = state.build_for("when", &[condition])?;
            let accept = branch(accept, "shader.when", "what runs where the condition holds")?;
            let reject = reject
                .filter(|reject| !reject.is_nil())
                .map(|reject| branch(reject, "shader.when", "what runs where it doesn't"))
                .transpose()?;
            at_site(call, &build, |site, _| {
                let condition = operand(site, "shader.when", condition)?;
                site.begin_if(condition).map_err(invalid)
            })?;
            run(call, &accept, ())?;
            if let Some(reject) = reject {
                at_site(call, &build, |site, _| site.begin_else().map_err(invalid))?;
                run(call, &reject, ())?;
            }
            at_site(call, &build, |site, _| site.end_if().map_err(invalid))
        },
    )?;
    let state = shader.clone();
    module.function(
        "loop",
        move |call: &Call<'_>, count: ValueView<'_>, body: ValueView<'_>| -> l3i::Result<()> {
            let build = state.build_for("loop", &[count])?;
            let body = branch(body, "shader.loop", "what runs each time, given the index")?;
            // A number count is a UInt: `shader.loop(4, ...)`.
            let index = at_site(call, &build, |site, _| {
                let count = operand_of(site, "shader.loop", count, Scalar::UInt)?;
                site.begin_loop(count).map_err(invalid)
            })?;
            run(call, &body, (expression(&build, index),))?;
            at_site(call, &build, |site, _| site.end_loop().map_err(invalid))
        },
    )?;
    let state = shader.clone();
    module.function("discard", move |call: &Call<'_>| -> l3i::Result<()> {
        let build = state.build_for("discard", &[])?;
        at_site(call, &build, |site, _| site.discard().map_err(invalid))
    })?;
    Ok(())
}

/// A function `operation` runs as `what`.
fn branch(function: ValueView<'_>, operation: &str, what: &str) -> l3i::Result<Function> {
    if !function.is_function() {
        return Err(error(format!(
            "{operation} takes a function for {what}, not {}",
            kind(function)
        )));
    }
    Function::from_value(l3i::value::Value::store(function)?)
}

/// Runs a statement's Luau function, ignoring what it returns.
fn run(call: &Call<'_>, function: &Function, args: impl l3i::call::PushArgs) -> l3i::Result<()> {
    function
        .invoke_with(call, args, |_, _| Ok(()))
        .map_err(crate::lua::callback_error)
}

/// The texture functions of `jess.shader`, by what each reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextureFunction {
    Sample,
    SampleBias,
    SampleLevel,
    SampleCompare,
    SampleCompareLevel,
    Load,
    Dimensions,
    Levels,
    Layers,
}

impl TextureFunction {
    const ALL: [TextureFunction; 9] = [
        TextureFunction::Sample,
        TextureFunction::SampleBias,
        TextureFunction::SampleLevel,
        TextureFunction::SampleCompare,
        TextureFunction::SampleCompareLevel,
        TextureFunction::Load,
        TextureFunction::Dimensions,
        TextureFunction::Levels,
        TextureFunction::Layers,
    ];

    fn name(self) -> &'static str {
        match self {
            TextureFunction::Sample => "sample",
            TextureFunction::SampleBias => "sampleBias",
            TextureFunction::SampleLevel => "sampleLevel",
            TextureFunction::SampleCompare => "sampleCompare",
            TextureFunction::SampleCompareLevel => "sampleCompareLevel",
            TextureFunction::Load => "load",
            TextureFunction::Dimensions => "dimensions",
            TextureFunction::Levels => "levels",
            TextureFunction::Layers => "layers",
        }
    }

    fn samples(self) -> bool {
        matches!(
            self,
            TextureFunction::Sample
                | TextureFunction::SampleBias
                | TextureFunction::SampleLevel
                | TextureFunction::SampleCompare
                | TextureFunction::SampleCompareLevel
        )
    }

    /// What a texture of `kind` takes after itself and any sampler, in order, as errors name
    /// them; `None` where the count isn't fixed (a size takes a level or not).
    fn values(self, kind: ResourceKind) -> Option<Vec<&'static str>> {
        let mut values = Vec::new();
        match self {
            TextureFunction::Dimensions => return None,
            TextureFunction::Levels | TextureFunction::Layers => return Some(values),
            _ => values.push("coordinates"),
        }
        if kind.is_array() {
            values.push("a layer");
        }
        match self {
            TextureFunction::SampleBias => values.push("a bias"),
            TextureFunction::SampleLevel | TextureFunction::Load => values.push("a level"),
            TextureFunction::SampleCompare | TextureFunction::SampleCompareLevel => values.push("a depth"),
            _ => {}
        }
        Some(values)
    }
}

/// `shader.sample(texture, [sampler,] coordinates, [layer])` and the other texture functions: a
/// sampling function uses the sampler declared with the texture unless it is given one second,
/// and an array texture takes its layer after the coordinates.
fn texture_function(call: &Call<'_>, function: TextureFunction, args: ArgView<'_>) -> l3i::Result<Owned<LuaShaderExpr>> {
    let name = function.name();
    let views: Vec<ValueView<'_>> = (0..args.len()).map(|index| args.get(index)).collect();
    let texture = views.first().copied().and_then(l3i::userdata::receiver::<LuaShaderTexture>);
    let Some(texture) = texture else {
        let found = views.first().map_or_else(|| "nothing".to_owned(), |view| shader_kind(*view));
        return Err(error(format!(
            "shader.{name}: expected a texture, such as input.material.diffuse, not {found}"
        )));
    };
    let mut rest = &views[1..];
    let mut sampler = None;
    if function.samples()
        && let Some(given) = rest.first().copied().and_then(l3i::userdata::receiver::<LuaShaderSampler>)
    {
        if !Rc::ptr_eq(&given.build, &texture.build) {
            return Err(error(format!("shader.{name}: the sampler belongs to another shader program")));
        }
        sampler = Some(given.sampler);
        rest = &rest[1..];
    }
    if let Some(values) = function.values(texture.kind) {
        // One value too many, where a sampler could go, is a sampler that isn't one.
        if function.samples() && sampler.is_none() && rest.len() == values.len() + 1 {
            return Err(error(format!(
                "shader.{name}: expected a sampler, not {}",
                shader_kind(rest[0])
            )));
        }
        if rest.len() != values.len() {
            return Err(error(format!(
                "shader.{name}: a {} takes {}, not {}",
                texture.kind.name(),
                phrase_list(&values),
                plural(rest.len(), "value")
            )));
        }
    }
    if function == TextureFunction::Dimensions && rest.len() > 1 {
        return Err(error(format!(
            "shader.{name}: a {} takes a level or nothing, not {}",
            texture.kind.name(),
            plural(rest.len(), "value")
        )));
    }
    let sampler = match sampler.or(texture.sampler) {
        Some(sampler) => sampler,
        None if function.samples() => {
            return Err(error(format!(
                "shader.{name}: a {} isn't sampled: read its texels with shader.load",
                texture.kind.name()
            )));
        }
        None => texture.texture,
    };
    let build = texture.build.clone();
    let layered = texture.kind.is_array();
    let value = at_site(call, &build, |site, _| {
        // A number layer or load level is a UInt; a number bias or sample level is a Float.
        let value = |site: &mut Site<'_>, position: usize, scalar: Scalar| operand_of(site, name, rest[position], scalar);
        let coordinates = |site: &mut Site<'_>| value(site, 0, Scalar::Float);
        let layer = |site: &mut Site<'_>| layered.then(|| value(site, 1, Scalar::UInt)).transpose();
        let last = rest.len().saturating_sub(1);
        let texel = texture.texture;
        let result = match function {
            TextureFunction::Sample => {
                let (coordinates, layer) = (coordinates(site)?, layer(site)?);
                site.sample(texel, sampler, coordinates, layer)
            }
            TextureFunction::SampleBias => {
                let (coordinates, layer, bias) = (coordinates(site)?, layer(site)?, value(site, last, Scalar::Float)?);
                site.sample_bias(texel, sampler, coordinates, layer, bias)
            }
            TextureFunction::SampleLevel => {
                let (coordinates, layer, level) = (coordinates(site)?, layer(site)?, value(site, last, Scalar::Float)?);
                site.sample_level(texel, sampler, coordinates, layer, level)
            }
            TextureFunction::SampleCompare => {
                let (coordinates, layer, depth) = (coordinates(site)?, layer(site)?, value(site, last, Scalar::Float)?);
                site.sample_compare(texel, sampler, coordinates, layer, depth)
            }
            TextureFunction::SampleCompareLevel => {
                let (coordinates, layer, depth) = (coordinates(site)?, layer(site)?, value(site, last, Scalar::Float)?);
                site.sample_compare_level(texel, sampler, coordinates, layer, depth)
            }
            TextureFunction::Load => {
                let (coordinates, layer, level) = (coordinates(site)?, layer(site)?, value(site, last, Scalar::UInt)?);
                site.load_texel(texel, coordinates, layer, level)
            }
            TextureFunction::Dimensions => {
                let level = rest.first().map(|_| value(site, 0, Scalar::UInt)).transpose()?;
                site.dimensions(texel, level)
            }
            TextureFunction::Levels => site.levels(texel),
            TextureFunction::Layers => site.layers(texel),
        };
        result.map_err(invalid)
    })?;
    Ok(expression(&build, value))
}

/// `a`, `a and b`, `a, b, and c`.
fn phrase_list(items: &[&str]) -> String {
    match items {
        [] => "nothing".to_owned(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [init @ .., last] => format!("{}, and {last}", init.join(", ")),
    }
}

/// The `jess.shader` members that are types, as `shader.<name>`.
const TYPE_DESCRIPTORS: [(&str, Type); 14] = [
    ("float", Type::Float),
    ("int", Type::Int),
    ("uint", Type::UInt),
    ("vec2", Type::Vec2f),
    ("vec3", Type::Vec3f),
    ("vec4", Type::Vec4f),
    ("vec2i", Type::Vec2i),
    ("vec3i", Type::Vec3i),
    ("vec4i", Type::Vec4i),
    ("vec2u", Type::Vec2u),
    ("vec3u", Type::Vec3u),
    ("vec4u", Type::Vec4u),
    ("mat3", Type::Mat3f),
    ("mat4", Type::Mat4f),
];

/// The `jess.shader` members that declare textures and samplers.
const RESOURCE_DESCRIPTORS: [(&str, ResourceKind); 11] = [
    ("texture2d", ResourceKind::Texture2D),
    ("texture2di", ResourceKind::Texture2Di),
    ("texture2du", ResourceKind::Texture2Du),
    ("texture2dArray", ResourceKind::Texture2DArray),
    ("textureCube", ResourceKind::TextureCube),
    ("texture3d", ResourceKind::Texture3D),
    ("depthTexture2d", ResourceKind::DepthTexture2D),
    ("depthTexture2dArray", ResourceKind::DepthTexture2DArray),
    ("depthTextureCube", ResourceKind::DepthTextureCube),
    ("sampler", ResourceKind::Sampler),
    ("comparisonSampler", ResourceKind::ComparisonSampler),
];

fn descriptor_name(ty: Type) -> &'static str {
    TYPE_DESCRIPTORS
        .iter()
        .find(|(_, descriptor)| *descriptor == ty)
        .map_or("type", |(name, _)| name)
}

/// `shader.vec4(...)` and the other value types called: a vector from values and numbers, a matrix
/// from its columns, `shader.float(number)`, a `Float` literal, or one value of another scalar,
/// converted. The other types say they can't be constructed.
fn construct(this: &LuaShaderType, call: &Call<'_>, args: ArgView<'_>) -> l3i::Result<Owned<LuaShaderExpr>> {
    let Descriptor::Value(ty) = this.descriptor else {
        return Err(error(format!(
            "{} can't be constructed: it is declared, and read from the input",
            this.descriptor.name()
        )));
    };
    let views: Vec<ValueView<'_>> = (0..args.len()).map(|index| args.get(index)).collect();
    let build = this.shader.build_for(descriptor_name(ty), &views)?;
    let operation = format!("shader.{}", descriptor_name(ty));
    let scalar = ty.scalar();
    let value = at_site(call, &build, |site, _| {
        if ty.is_numeric_scalar()
            && let [only] = views.as_slice()
            && only.is_number()
        {
            return operand_of(site, &operation, *only, scalar);
        }
        let components = views
            .iter()
            .map(|view| operand_of(site, &operation, *view, scalar))
            .collect::<l3i::Result<Vec<Value>>>()?;
        // One value of another scalar converts: `shader.float(index)`, `shader.vec3(cell)`.
        if let [only] = components.as_slice() {
            let other = only.ty();
            let converts = other != ty && other.components() == ty.components() && other.scalar() != ty.scalar();
            if ty.is_scalar() || converts {
                return site.convert(ty, *only).map_err(invalid);
            }
        }
        site.construct(ty, &components).map_err(invalid)
    })?;
    Ok(expression(&build, value))
}

/// A field's, member's, or element's type: a value, a struct, or (`arrays`) an array, not a
/// texture or sampler.
fn data_descriptor(value: ValueView<'_>, what: &str, arrays: bool) -> l3i::Result<Descriptor> {
    let Some(ty) = l3i::userdata::receiver::<LuaShaderType>(value) else {
        return Err(error(format!(
            "{what} must be a shader type such as shader.vec4, not {}",
            kind(value)
        )));
    };
    match &ty.descriptor {
        Descriptor::Resource(resource) => Err(error(format!(
            "{what} is a {}: textures and samplers are bound, not held in a struct or array",
            resource.name()
        ))),
        Descriptor::Array(..) if !arrays => Err(error(format!(
            "{what} is an array: an array holds values or structs, not arrays"
        ))),
        Descriptor::Storage(..) => Err(error(format!(
            "{what} is a storage buffer: storage buffers are bound, not held in a struct or array"
        ))),
        descriptor => Ok(descriptor.clone()),
    }
}

/// `shader.struct(name, fields)`: a struct type, which a program declares where it uses it.
fn structure(shader: &Rc<Shader>, call: &Call<'_>, name: &str, fields: ValueView<'_>) -> l3i::Result<Owned<LuaShaderType>> {
    if !fields.is_table() {
        return Err(error(format!(
            "shader.struct takes a name and a table of fields, not {}",
            kind(fields)
        )));
    }
    let mut declared = Vec::new();
    call.with_frame(|frame| {
        fields.as_table()?.for_each(frame, |_, key, value| {
            if !key.is_string() {
                return Err(error(format!("{name}'s fields are named by strings, not {}", kind(key))));
            }
            let field = key.read::<&str>()?;
            let descriptor = data_descriptor(value, &format!("{name}.{field}"), true)?;
            declared.push((field.to_owned(), descriptor));
            Ok(())
        })
    })?;
    declared.sort_by(|left, right| left.0.cmp(&right.0));
    let depth = 1 + declared.iter().map(|(_, field)| field.depth()).max().unwrap_or(0);
    if depth > MAX_STRUCTS {
        return Err(error(format!(
            "struct {name:?} is more than {MAX_STRUCTS} structs deep, itself among them"
        )));
    }
    Ok(Owned(LuaShaderType {
        descriptor: Descriptor::Struct(Rc::new(StructType {
            name: name.to_owned(),
            fields: declared,
            depth,
        })),
        shader: shader.clone(),
    }))
}

/// `shader.array(element, length)`: an array type of `length` values or structs.
fn array(shader: &Rc<Shader>, element: ValueView<'_>, length: ValueView<'_>) -> l3i::Result<Owned<LuaShaderType>> {
    let element = match data_descriptor(element, "shader.array's element", false)? {
        Descriptor::Value(ty) => ArrayElement::Value(ty),
        Descriptor::Struct(structure) => ArrayElement::Struct(structure),
        Descriptor::Resource(_) | Descriptor::Array(..) | Descriptor::Storage(..) => {
            unreachable!("data_descriptor refused it")
        }
    };
    let count = if length.is_number() { length.read::<f64>()? } else { -1.0 };
    if count.fract() != 0.0 || !(1.0..=f64::from(u32::MAX)).contains(&count) {
        return Err(error(format!(
            "shader.array's length must be a whole number of at least 1, not {}",
            if length.is_number() {
                count.to_string()
            } else {
                kind(length).to_owned()
            }
        )));
    }
    // Whole and in range, checked above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let length = count as u32;
    Ok(Owned(LuaShaderType {
        descriptor: Descriptor::Array(element, length),
        shader: shader.clone(),
    }))
}

/// `shader.storage(element, access)`: a storage buffer type of value or struct elements, read
/// (`'read'`, the default) or read and written (`'readWrite'`).
fn storage(shader: &Rc<Shader>, element: ValueView<'_>, access: Option<ValueView<'_>>) -> l3i::Result<Owned<LuaShaderType>> {
    let element = match data_descriptor(element, "shader.storage's element", false)? {
        Descriptor::Value(ty) => ArrayElement::Value(ty),
        Descriptor::Struct(structure) => ArrayElement::Struct(structure),
        _ => unreachable!("data_descriptor refused it"),
    };
    let access = match access.filter(|access| !access.is_nil()) {
        None => Access::Read,
        Some(access) if access.is_string() && access.read::<&str>()? == "read" => Access::Read,
        Some(access) if access.is_string() && access.read::<&str>()? == "readWrite" => Access::ReadWrite,
        Some(access) if access.is_string() && access.read::<&str>()? == "atomic" => Access::Atomic,
        Some(access) => {
            let found = if access.is_string() {
                format!("{:?}", access.read::<&str>()?)
            } else {
                kind(access).to_owned()
            };
            return Err(error(format!(
                "shader.storage's access is 'read', 'readWrite', or 'atomic', not {found}"
            )));
        }
    };
    Ok(Owned(LuaShaderType {
        descriptor: Descriptor::Storage(element, access),
        shader: shader.clone(),
    }))
}

/// `shader.write(place, key, value)`: writes `value` at `place[key]`, which must reach a value, in
/// a `readWrite` storage buffer.
fn write(call: &Call<'_>, place: ValueView<'_>, key: ValueView<'_>, value: ValueView<'_>) -> l3i::Result<()> {
    let Some(this) = l3i::userdata::receiver::<LuaShaderPlace>(place) else {
        return Err(error(format!(
            "shader.write takes a storage buffer, a struct in one, or what shader.shared shares, such as \
             input.material.particles[i], not {}",
            shader_kind(place)
        )));
    };
    let (step, index, descriptor) = match &this.at {
        Some(Descriptor::Struct(structure)) => {
            let name = place_key(this, key)?;
            let position = field_position(structure, name)?;
            (Step::Field(position), None, structure.fields[position as usize].1.clone())
        }
        Some(Descriptor::Array(element, length)) => {
            let index = at_site(call, &this.build, |site, _| element_index(site, this, key, Some(*length)))?;
            (Step::Index(index.expression()), Some(index), element.descriptor())
        }
        Some(Descriptor::Storage(element, _)) => {
            let index = at_site(call, &this.build, |site, _| element_index(site, this, key, None))?;
            (Step::Index(index.expression()), Some(index), element.descriptor())
        }
        _ => {
            return Err(error(format!(
                "shader.write writes into a storage buffer or what shader.shared shares, not {}",
                place_name(this)
            )));
        }
    };
    let Descriptor::Value(ty) = descriptor else {
        return Err(error(format!(
            "shader.write writes a value, and {} is not one: write one of its fields or elements",
            descriptor.name()
        )));
    };
    let place = this.place.then(step).ok_or_else(too_deep)?;
    let mut indices = this.indices.clone();
    indices.extend(index);
    at_site(call, &this.build, |site, _| {
        let value = operand_of(site, "shader.write", value, ty.scalar())?;
        site.write(place, value, &indices).map_err(invalid)
    })
}

/// The name Luau calls each atomic update by.
fn atomic_name(op: AtomicOp) -> &'static str {
    match op {
        AtomicOp::Add => "atomicAdd",
        AtomicOp::Subtract => "atomicSubtract",
        AtomicOp::Min => "atomicMin",
        AtomicOp::Max => "atomicMax",
        AtomicOp::And => "atomicAnd",
        AtomicOp::Or => "atomicOr",
        AtomicOp::Xor => "atomicXor",
        AtomicOp::Exchange => "atomicExchange",
    }
}

/// `shader.atomicAdd(buffer, index, value)` and the rest: updates `buffer[index]`, in an atomic
/// storage buffer, and gives what it held before.
fn atomic(
    call: &Call<'_>,
    op: AtomicOp,
    place: ValueView<'_>,
    key: ValueView<'_>,
    value: ValueView<'_>,
) -> l3i::Result<Owned<LuaShaderExpr>> {
    let function = format!("shader.{}", atomic_name(op));
    let Some(this) = l3i::userdata::receiver::<LuaShaderPlace>(place) else {
        return Err(error(format!(
            "{function} takes an atomic storage buffer, such as input.pass.counts, not {}",
            shader_kind(place)
        )));
    };
    let Some(Descriptor::Storage(element, _)) = &this.at else {
        return Err(error(format!(
            "{function} updates an atomic storage buffer, not {}",
            place_name(this)
        )));
    };
    let Descriptor::Value(ty) = element.descriptor() else {
        return Err(error(format!(
            "{function} updates Ints or UInts, not {}",
            element.descriptor().name()
        )));
    };
    let index = at_site(call, &this.build, |site, _| element_index(site, this, key, None))?;
    let place = this.place.then(Step::Index(index.expression())).ok_or_else(too_deep)?;
    let mut indices = this.indices.clone();
    indices.push(index);
    let old = at_site(call, &this.build, |site, _| {
        let value = operand_of(site, &function, value, ty.scalar())?;
        site.atomic(op, place, value, &indices).map_err(invalid)
    })?;
    Ok(expression(&this.build, old))
}

/// A struct field's position, or the error naming the fields it has.
fn field_position(structure: &StructType, name: &str) -> l3i::Result<u32> {
    let Some(position) = structure.fields.iter().position(|(field, _)| field == name) else {
        let names: Vec<&str> = structure.fields.iter().map(|(field, _)| field.as_str()).collect();
        return Err(error(format!(
            "{} has no field \"{name}\": it has {}",
            structure.name,
            names.join(", ")
        )));
    };
    // At most `u32::MAX` fields: they are a Luau table's.
    #[allow(clippy::cast_possible_truncation)]
    Ok(position as u32)
}

fn too_deep() -> l3i::Error {
    error(
        "this place is too deep to read: a value is at most 8 fields and indices from its binding, and at \
         most 4 of them indices",
    )
}

/// `value.xyz`: a swizzle, the only names a shader value has.
fn swizzle(this: &LuaShaderExpr, call: &Call<'_>, key: ValueView<'_>) -> l3i::Result<Owned<LuaShaderExpr>> {
    if !key.is_string() {
        return Err(error(format!(
            "a shader value is indexed by a swizzle such as .xyz, not {}",
            kind(key)
        )));
    }
    let name = key.read::<&str>()?;
    let swizzle = Swizzle::parse(name).ok_or_else(|| {
        error(format!(
            "a shader value has no field '{name}': its components are read by a swizzle of one to four of x, y, z, \
             and w, such as .xyz"
        ))
    })?;
    let value = at_site(call, &this.build, |site, _| {
        site.swizzle(this.value, swizzle).map_err(invalid)
    })?;
    Ok(expression(&this.build, value))
}

/// `input.<name>` in a stage function: `input.attributes` and `input.instance`, `input.pass`,
/// `input.material`, and `input.draw`, or a varying.
fn input(this: &LuaShaderInput, call: &Call<'_>, key: ValueView<'_>) -> l3i::Result<StackResults> {
    if !key.is_string() {
        return Err(error(format!(
            "the {} input is indexed by name, not {}",
            this.stage.name(),
            kind(key)
        )));
    }
    let name = key.read::<&str>()?;
    let stage = this.stage;
    if let Some((_, rate)) = NAMESPACES.iter().find(|(namespace, _)| *namespace == name) {
        if stage == Stage::Fragment {
            return Err(error(format!(
                "the {} are only readable in the vertex function; return what the fragment function \
                 needs from them, to pass it as a varying",
                rate_phrase(*rate)
            )));
        }
        if stage == Stage::Compute {
            return Err(error(format!(
                "a compute program has no {}: it reads storage buffers",
                rate_phrase(*rate)
            )));
        }
        call.push(&Owned(LuaShaderAttributes {
            build: this.build.clone(),
            rate: *rate,
        }))?;
        return Ok(StackResults);
    }
    if name == BUILTINS {
        call.push(&Owned(LuaShaderBuiltins {
            build: this.build.clone(),
            stage,
        }))?;
        return Ok(StackResults);
    }
    if let Some((_, frequency)) = GROUPS.iter().find(|(group, _)| *group == name) {
        let place = Place::new(PlaceRoot::Uniform(*frequency), &[]).expect("a root has no steps");
        call.push(&Owned(LuaShaderPlace {
            build: this.build.clone(),
            frequency: *frequency,
            place,
            indices: Vec::new(),
            at: None,
        }))?;
        return Ok(StackResults);
    }
    let value = at_site(call, &this.build, |_, info| {
        if stage == Stage::Fragment
            && let Some(value) = info.varyings.get(name)
        {
            return Ok(*value);
        }
        Err(error(format!(
            "the {} input has no \"{name}\": it has {}",
            stage.name(),
            info.names(stage).join(", ")
        )))
    })?;
    call.push(&expression(&this.build, value))?;
    Ok(StackResults)
}

/// What a place is, as errors name it: `the material`, `Light`, `Light[8]`.
fn place_name(this: &LuaShaderPlace) -> String {
    this.at
        .as_ref()
        .map_or_else(|| format!("the {}", this.frequency), Descriptor::name)
}

/// `place.<name>` or `place[index]`: one step further in. A step that reaches a value reads it; a
/// texture or sampler is its handle.
fn place_index(this: &LuaShaderPlace, call: &Call<'_>, key: ValueView<'_>) -> l3i::Result<StackResults> {
    let (step, index, descriptor) = match &this.at {
        None => {
            let name = place_key(this, key)?;
            let member = at_site(call, &this.build, |_, info| {
                let members = &info.groups[this.frequency as usize];
                members.get(name).cloned().ok_or_else(|| {
                    let names: Vec<&str> = members.keys().map(String::as_str).collect();
                    if names.is_empty() {
                        return error(format!(
                            "the {} has no \"{name}\": the program binds nothing there",
                            this.frequency
                        ));
                    }
                    error(format!(
                        "the {} has no \"{name}\": it has {}",
                        this.frequency,
                        names.join(", ")
                    ))
                })
            })?;
            match member {
                Member::Uniform { position, descriptor } => (Step::Field(position), None, descriptor),
                Member::Texture { kind, texture, sampler } => {
                    call.push(&Owned(LuaShaderTexture {
                        build: this.build.clone(),
                        kind,
                        texture,
                        sampler,
                    }))?;
                    return Ok(StackResults);
                }
                Member::Sampler { kind, sampler } => {
                    call.push(&Owned(LuaShaderSampler {
                        build: this.build.clone(),
                        kind,
                        sampler,
                    }))?;
                    return Ok(StackResults);
                }
                Member::Storage { storage, descriptor } => {
                    call.push(&Owned(LuaShaderPlace {
                        build: this.build.clone(),
                        frequency: this.frequency,
                        place: Place::new(PlaceRoot::Storage(storage), &[]).expect("a root has no steps"),
                        indices: Vec::new(),
                        at: Some(descriptor),
                    }))?;
                    return Ok(StackResults);
                }
            }
        }
        Some(Descriptor::Struct(structure)) => {
            let position = field_position(structure, place_key(this, key)?)?;
            (Step::Field(position), None, structure.fields[position as usize].1.clone())
        }
        Some(Descriptor::Array(element, length)) => {
            let index = at_site(call, &this.build, |site, _| element_index(site, this, key, Some(*length)))?;
            (Step::Index(index.expression()), Some(index), element.descriptor())
        }
        Some(Descriptor::Storage(element, _)) => {
            let index = at_site(call, &this.build, |site, _| element_index(site, this, key, None))?;
            (Step::Index(index.expression()), Some(index), element.descriptor())
        }
        Some(Descriptor::Value(_) | Descriptor::Resource(_)) => unreachable!("a place is never a value or resource"),
    };
    let Some(place) = this.place.then(step) else {
        return Err(error(
            "this place is too deep to read: a value is at most 8 fields and indices from its binding, \
             and at most 4 of them indices",
        ));
    };
    let mut indices = this.indices.clone();
    indices.extend(index);
    let Descriptor::Value(_) = descriptor else {
        call.push(&Owned(LuaShaderPlace {
            build: this.build.clone(),
            frequency: this.frequency,
            place,
            indices,
            at: Some(descriptor),
        }))?;
        return Ok(StackResults);
    };
    let value = at_site(call, &this.build, |site, info| {
        if indices.is_empty()
            && let Some(value) = info.loads.get(&place)
        {
            return Ok(*value);
        }
        let value = site.load(place, &indices).map_err(invalid)?;
        if indices.is_empty() {
            info.loads.insert(place, value);
        }
        Ok(value)
    })?;
    call.push(&expression(&this.build, value))?;
    Ok(StackResults)
}

/// The name a struct or a frequency's bindings are indexed by.
fn place_key<'a>(this: &LuaShaderPlace, key: ValueView<'a>) -> l3i::Result<&'a str> {
    if !key.is_string() {
        return Err(error(format!("{} is indexed by name, not {}", place_name(this), kind(key))));
    }
    key.read::<&str>()
}

/// An array's index: a shader value, or a number, a `UInt` that must be one of its elements; a
/// storage buffer's (`length` `None`) as long as the buffer bound, so any `UInt`.
fn element_index(site: &mut Site<'_>, this: &LuaShaderPlace, key: ValueView<'_>, length: Option<u32>) -> l3i::Result<Value> {
    if let Some(expression) = l3i::userdata::receiver::<LuaShaderExpr>(key) {
        return Ok(expression.value);
    }
    let name = place_name(this);
    if !key.is_number() {
        return Err(error(format!(
            "{name} is indexed by a number or a shader value, not {}",
            kind(key)
        )));
    }
    let number = key.read::<f64>()?;
    let end = length.map_or_else(|| f64::from(u32::MAX) + 1.0, f64::from);
    if number.fract() != 0.0 || !(0.0..end).contains(&number) {
        let elements = length.map_or_else(|| "counted by UInts".to_owned(), |length| format!("0 to {}", length - 1));
        return Err(error(format!("{name} has no element {number}: its elements are {elements}")));
    }
    // Whole and in range, checked above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(site.uint(number as u32))
}

/// `#place`: an array's length.
fn place_length(this: &LuaShaderPlace) -> l3i::Result<u32> {
    match &this.at {
        Some(Descriptor::Array(_, length)) => Ok(*length),
        // Luau's `#` gives a number, and this is known only on the GPU.
        Some(Descriptor::Storage(..)) => Err(error(format!(
            "{} is as long as the buffer bound, which only the GPU knows: shader.arrayLength reads it",
            place_name(this)
        ))),
        _ => Err(error(format!("{} has no length: only an array does", place_name(this)))),
    }
}

/// The storage buffer `buffer` is, if it is one.
fn storage_of(buffer: ValueView<'_>) -> Option<(&LuaShaderPlace, StorageId)> {
    let place = l3i::userdata::receiver::<LuaShaderPlace>(buffer)?;
    match (&place.at, place.place.root) {
        (Some(Descriptor::Storage(..)), PlaceRoot::Storage(storage)) => Some((place, storage)),
        _ => None,
    }
}

/// A whole array a workgroup shares, as `shader.shared` gives it.
fn shared_of(place: ValueView<'_>) -> Option<(&LuaShaderPlace, SharedId)> {
    let place = l3i::userdata::receiver::<LuaShaderPlace>(place)?;
    match (&place.at, place.place.root) {
        (Some(Descriptor::Array(..)), PlaceRoot::Shared(shared)) if place.indices.is_empty() => Some((place, shared)),
        _ => None,
    }
}

fn not_storage(operation: &str, found: ValueView<'_>) -> l3i::Error {
    error(format!(
        "{operation} takes a storage buffer, such as input.pass.particles, not {}",
        shader_kind(found)
    ))
}

/// `shader.shared`, `shader.halves`, `shader.barrier`, and `shader.matrix`: what a workgroup does
/// together.
fn together(module: &Functions<'_>, shader: &Rc<Shader>) -> l3i::Result<()> {
    let state = shader.clone();
    module.function(
        "shared",
        move |call: &Call<'_>, element: ValueView<'_>, length: f64| -> l3i::Result<Owned<LuaShaderPlace>> {
            let Descriptor::Value(ty) = data_descriptor(element, "shader.shared's element", false)? else {
                return Err(error("shader.shared shares numbers or vectors of them, not a struct"));
            };
            if length.fract() != 0.0 || !(1.0..=f64::from(MOST_SHARED)).contains(&length) {
                return Err(error(format!(
                    "shader.shared takes a whole number of elements from 1 to {MOST_SHARED}, not {length}"
                )));
            }
            // It was just held to what a u32 holds.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let length = length as u32;
            let build = state.build_for("shared", &[])?;
            let shared = at_site(call, &build, |site, _| site.shared(ty, length).map_err(invalid))?;
            Ok(Owned(LuaShaderPlace {
                build,
                // A shared place is an array from the start, so it is never a frequency's.
                frequency: Frequency::Pass,
                place: Place::new(PlaceRoot::Shared(shared), &[]).expect("a root has no steps"),
                indices: Vec::new(),
                at: Some(Descriptor::Array(ArrayElement::Value(ty), length)),
            }))
        },
    )?;
    let state = shader.clone();
    module.function(
        "halves",
        move |call: &Call<'_>, length: f64| -> l3i::Result<Owned<LuaShaderHalves>> {
            let most = MOST_SHARED / 2;
            if length.fract() != 0.0 || !(1.0..=f64::from(most)).contains(&length) {
                return Err(error(format!(
                    "shader.halves takes a whole number from 1 to {most}, not {length}"
                )));
            }
            // It was just held to what a u32 holds.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let length = length as u32;
            let build = state.build_for("halves", &[])?;
            let shared = at_site(call, &build, |site, _| site.halves(length).map_err(invalid))?;
            Ok(Owned(LuaShaderHalves { build, shared }))
        },
    )?;
    let state = shader.clone();
    module.function("barrier", move |call: &Call<'_>| -> l3i::Result<()> {
        let build = state.build_for("barrier", &[])?;
        at_site(call, &build, |site, _| site.barrier().map_err(invalid))
    })?;
    let state = shader.clone();
    module.function(
        "matrix",
        move |call: &Call<'_>, sums: Option<String>| -> l3i::Result<Owned<LuaShaderMatrix>> {
            let sums = match sums.as_deref() {
                None | Some("float") => Sums::Float,
                Some("half") => Sums::Half,
                Some(other) => return Err(error(format!("shader.matrix takes 'float' or 'half', not '{other}'"))),
            };
            let build = state.build_for("matrix", &[])?;
            let local = at_site(call, &build, |site, _| site.matrix(sums).map_err(invalid))?;
            Ok(Owned(LuaShaderMatrix { build, local }))
        },
    )?;
    let state = shader.clone();
    module.function(
        "factor",
        move |call: &Call<'_>, side: String| -> l3i::Result<Owned<LuaShaderFactor>> {
            let side = match side.as_str() {
                "left" => Side::Left,
                "right" => Side::Right,
                _ => return Err(error(format!("shader.factor takes 'left' or 'right', not '{side}'"))),
            };
            let build = state.build_for("factor", &[])?;
            let local = at_site(call, &build, |site, _| site.factor(side).map_err(invalid))?;
            Ok(Owned(LuaShaderFactor { build, local }))
        },
    )?;
    Ok(())
}

/// Whether `other` is being built into by what belongs to `build`.
fn one_program(build: &Rc<RefCell<Build>>, other: &Rc<RefCell<Build>>) -> l3i::Result<()> {
    if Rc::ptr_eq(build, other) {
        return Ok(());
    }
    Err(error("a matrix and what it is made with belong to one program"))
}

/// Declares what a workgroup shares.
fn describe_together(d: &mut ExtensionDescriptor) {
    let mut halves = d.userdata::<LuaShaderHalves>(LuaShaderHalves::NAME);
    halves.tag(TagPolicy::Never).doc(
        "Halves a workgroup shares: `:write` stores into them, `:read` reads one as a Float, and a \
             matrix reads and writes them.",
    );
    halves
        .method(
            "read",
            |this: &LuaShaderHalves, call: &Call<'_>, index: ValueView<'_>| -> l3i::Result<Owned<LuaShaderExpr>> {
                let value = at_site(call, &this.build, |site, _| {
                    let index = operand_of(site, "ShaderHalves:read", index, Scalar::UInt)?;
                    let place = Place::new(PlaceRoot::Shared(this.shared), &[Step::Index(index.expression())])
                        .expect("a root takes an index");
                    site.load(place, &[index]).map_err(invalid)
                })?;
                Ok(expression(&this.build, value))
            },
        )
        .untyped();
    halves
        .method(
            "write",
            |this: &LuaShaderHalves, call: &Call<'_>, index: ValueView<'_>, value: ValueView<'_>| -> l3i::Result<()> {
                at_site(call, &this.build, |site, _| {
                    let index = operand_of(site, "ShaderHalves:write", index, Scalar::UInt)?;
                    let value = operand(site, "ShaderHalves:write", value)?;
                    site.write_halves(this.shared, index, value).map_err(invalid)
                })
            },
        )
        .untyped();
    crate::lua::plan::metamethod(&mut halves, "__tostring", |_: &LuaShaderHalves| "ShaderHalves".to_owned());
}

/// Declares a matrix of sums.
fn describe_matrix(d: &mut ExtensionDescriptor) {
    let mut matrix = d.userdata::<LuaShaderMatrix>(LuaShaderMatrix::NAME);
    matrix.tag(TagPolicy::Never).doc(
        "A 16×16 matrix: `:add` adds a product to it, and `:write` writes it to a storage buffer, or one of \
             half sums to shader.halves.",
    );
    matrix
        .method(
            "add",
            |this: &LuaShaderMatrix,
             call: &Call<'_>,
             left: ValueView<'_>,
             left_first: ValueView<'_>,
             left_stride: ValueView<'_>,
             right: ValueView<'_>,
             right_first: ValueView<'_>,
             right_stride: ValueView<'_>|
             -> l3i::Result<()> {
                const NAME: &str = "ShaderMatrix:add";
                let Some(halves) = l3i::userdata::receiver::<LuaShaderHalves>(left) else {
                    return Err(error(format!("{NAME} takes shader.halves first, not {}", shader_kind(left))));
                };
                let Some((place, storage)) = storage_of(right) else {
                    return Err(not_storage(NAME, right));
                };
                one_program(&this.build, &halves.build)?;
                one_program(&this.build, &place.build)?;
                at_site(call, &this.build, |site, _| {
                    let mut place = |view| operand_of(site, NAME, view, Scalar::UInt);
                    let left_at = [place(left_first)?, place(left_stride)?];
                    let right_at = [place(right_first)?, place(right_stride)?];
                    site.add_matrix(this.local, (halves.shared, left_at), (storage, right_at))
                        .map_err(invalid)
                })
            },
        )
        .untyped();
    matrix
        .method(
            "write",
            |this: &LuaShaderMatrix,
             call: &Call<'_>,
             to: ValueView<'_>,
             first: ValueView<'_>,
             stride: ValueView<'_>|
             -> l3i::Result<()> {
                const NAME: &str = "ShaderMatrix:write";
                let memory = if let Some(halves) = l3i::userdata::receiver::<LuaShaderHalves>(to) {
                    one_program(&this.build, &halves.build)?;
                    MatrixMemory::Shared(halves.shared)
                } else if let Some((place, storage)) = storage_of(to) {
                    one_program(&this.build, &place.build)?;
                    MatrixMemory::Storage(storage)
                } else if let Some((place, shared)) = shared_of(to) {
                    one_program(&this.build, &place.build)?;
                    MatrixMemory::Shared(shared)
                } else {
                    return Err(error(format!(
                        "{NAME} takes a storage buffer, shader.shared, or shader.halves, not {}",
                        shader_kind(to)
                    )));
                };
                at_site(call, &this.build, |site, _| {
                    let first = operand_of(site, NAME, first, Scalar::UInt)?;
                    let stride = operand_of(site, NAME, stride, Scalar::UInt)?;
                    site.write_matrix(this.local, memory, [first, stride]).map_err(invalid)
                })
            },
        )
        .untyped();
    matrix
        .method(
            "addProduct",
            |this: &LuaShaderMatrix, call: &Call<'_>, left: ValueView<'_>, right: ValueView<'_>| -> l3i::Result<()> {
                const NAME: &str = "ShaderMatrix:addProduct";
                let wrong =
                    |view: ValueView<'_>| error(format!("{NAME} takes two shader.factors, not {}", shader_kind(view)));
                let Some(left) = l3i::userdata::receiver::<LuaShaderFactor>(left) else {
                    return Err(wrong(left));
                };
                let Some(right) = l3i::userdata::receiver::<LuaShaderFactor>(right) else {
                    return Err(wrong(right));
                };
                one_program(&this.build, &left.build)?;
                one_program(&this.build, &right.build)?;
                at_site(call, &this.build, |site, _| {
                    site.add_product(this.local, left.local, right.local).map_err(invalid)
                })
            },
        )
        .untyped();
    crate::lua::plan::metamethod(&mut matrix, "__tostring", |_: &LuaShaderMatrix| "ShaderMatrix".to_owned());
}

/// Declares what a matrix is multiplied by.
fn describe_factors(d: &mut ExtensionDescriptor) {
    let mut factor = d.userdata::<LuaShaderFactor>(LuaShaderFactor::NAME);
    factor
        .tag(TagPolicy::Never)
        .doc("A 16×16 matrix of halves: `:load` reads it, and a matrix's `:addProduct` multiplies by it.");
    factor
        .method(
            "load",
            |this: &LuaShaderFactor,
             call: &Call<'_>,
             from: ValueView<'_>,
             first: ValueView<'_>,
             stride: ValueView<'_>|
             -> l3i::Result<()> {
                const NAME: &str = "ShaderFactor:load";
                let source = if let Some(halves) = l3i::userdata::receiver::<LuaShaderHalves>(from) {
                    one_program(&this.build, &halves.build)?;
                    MatrixMemory::Shared(halves.shared)
                } else if let Some((place, storage)) = storage_of(from) {
                    one_program(&this.build, &place.build)?;
                    MatrixMemory::Storage(storage)
                } else {
                    return Err(error(format!(
                        "{NAME} takes shader.halves or a storage buffer, not {}",
                        shader_kind(from)
                    )));
                };
                at_site(call, &this.build, |site, _| {
                    let first = operand_of(site, NAME, first, Scalar::UInt)?;
                    let stride = operand_of(site, NAME, stride, Scalar::UInt)?;
                    site.load_factor(this.local, source, [first, stride]).map_err(invalid)
                })
            },
        )
        .untyped();
    crate::lua::plan::metamethod(&mut factor, "__tostring", |_: &LuaShaderFactor| "ShaderFactor".to_owned());
}

/// `shader.arrayLength(buffer)`: how many elements the storage buffer bound holds, a `UInt`.
fn array_length(call: &Call<'_>, buffer: ValueView<'_>) -> l3i::Result<Owned<LuaShaderExpr>> {
    let storage = storage_of(buffer);
    let Some((place, storage)) = storage else {
        return Err(not_storage("shader.arrayLength", buffer));
    };
    let value = at_site(call, &place.build, |site, _| site.storage_length(storage).map_err(invalid))?;
    Ok(expression(&place.build, value))
}

/// `input.attributes.<name>` and `input.instance.<name>`: a declared attribute.
fn attribute(this: &LuaShaderAttributes, call: &Call<'_>, key: ValueView<'_>) -> l3i::Result<Owned<LuaShaderExpr>> {
    let namespace = rate_phrase(this.rate);
    if !key.is_string() {
        return Err(error(format!("the {namespace} are indexed by name, not {}", kind(key))));
    }
    let name = key.read::<&str>()?;
    let value = at_site(call, &this.build, |site, info| {
        let declared = &mut info.attributes[this.rate as usize];
        let Some((attribute, read)) = declared.get_mut(name) else {
            let names: Vec<&str> = declared.keys().map(String::as_str).collect();
            if names.is_empty() {
                return Err(error(format!(
                    "the {namespace} have no \"{name}\": the program declares none"
                )));
            }
            return Err(error(format!(
                "the {namespace} have no \"{name}\": they have {}",
                names.join(", ")
            )));
        };
        Ok(*read.get_or_insert_with(|| site.read_attribute(*attribute)))
    })?;
    Ok(expression(&this.build, value))
}

/// `input.builtin.<name>`: a value the pipeline gives the stage.
fn builtin(this: &LuaShaderBuiltins, call: &Call<'_>, key: ValueView<'_>) -> l3i::Result<Owned<LuaShaderExpr>> {
    let stage = this.stage.name();
    if !key.is_string() {
        return Err(error(format!("the {stage} builtins are indexed by name, not {}", kind(key))));
    }
    let name = key.read::<&str>()?;
    let Some(position) = Builtin::ALL.iter().position(|builtin| builtin.name() == name) else {
        let names: Vec<&str> = Builtin::ALL
            .iter()
            .filter(|builtin| builtin.stage() == this.stage)
            .map(|builtin| builtin.name())
            .collect();
        return Err(error(format!(
            "the {stage} builtins have no \"{name}\": they have {}",
            names.join(", ")
        )));
    };
    let builtin = Builtin::ALL[position];
    if builtin.stage() != this.stage {
        return Err(error(format!(
            "builtin {name} is only readable in the {} function",
            builtin.stage()
        )));
    }
    let value = at_site(call, &this.build, |site, info| {
        Ok(*info.builtins[position].get_or_insert_with(|| site.builtin(builtin)))
    })?;
    Ok(expression(&this.build, value))
}

/// What errors call the attributes of `rate`.
fn rate_phrase(rate: Rate) -> &'static str {
    match rate {
        Rate::Vertex => "attributes",
        Rate::Instance => "instance attributes",
    }
}

/// The namespace that reads attributes of `rate`.
fn namespace_name(rate: Rate) -> &'static str {
    NAMESPACES
        .iter()
        .find(|(_, of)| *of == rate)
        .map_or("attributes", |(name, _)| name)
}

/// A program spec's `attributes` or `instance` table: names to value types, sorted by name.
fn declarations(frame: &Frame<'_>, table: ValueView<'_>, what: &str) -> l3i::Result<Vec<(String, Type)>> {
    let declared = bindings(frame, table, what)?;
    declared
        .into_iter()
        .map(|(name, descriptor)| match descriptor {
            Descriptor::Value(ty) => Ok((name, ty)),
            other => Err(error(format!(
                "{what}.{name} must be a value type such as shader.vec3, not {}",
                other.name()
            ))),
        })
        .collect()
}

/// A program spec's `streams`: a list of tables like `attributes`, one per stream.
fn streams(frame: &Frame<'_>, listed: ValueView<'_>) -> l3i::Result<Vec<Vec<(String, Type)>>> {
    if listed.is_nil() {
        return Ok(Vec::new());
    }
    if !listed.is_table() {
        return Err(error(format!(
            "streams must be a list of tables of shader types, not {}",
            kind(listed)
        )));
    }
    let mut streams = Vec::new();
    let mut entries = 0;
    listed.as_table()?.for_each(frame, |_, _, _| {
        entries += 1;
        Ok(())
    })?;
    listed.as_table()?.for_each_array(frame, |frame, index, stream| {
        let what = format!("streams[{index}]");
        if !stream.is_table() {
            return Err(error(format!("{what} must be a table of shader types, not {}", kind(stream))));
        }
        let declared = declarations(frame, stream, &what)?;
        if declared.is_empty() {
            return Err(error(format!(
                "{what} declares nothing: a stream holds at least one attribute"
            )));
        }
        streams.push(declared);
        Ok(())
    })?;
    if streams.len() != entries {
        return Err(error(
            "streams must be a list: a draw binds them in its order, so they are numbered, not named",
        ));
    }
    if streams.len() > crate::shader::layout::MAX_STREAMS {
        return Err(error(format!(
            "a program reads at most {} streams, not {}",
            crate::shader::layout::MAX_STREAMS,
            streams.len()
        )));
    }
    Ok(streams)
}

/// A program spec's `pass`, `material`, or `draw` table, or its attributes: names to types,
/// sorted by name.
fn bindings(frame: &Frame<'_>, table: ValueView<'_>, what: &str) -> l3i::Result<Vec<(String, Descriptor)>> {
    if table.is_nil() {
        return Ok(Vec::new());
    }
    if !table.is_table() {
        return Err(error(format!("{what} must be a table of shader types, not {}", kind(table))));
    }
    let mut declared = Vec::new();
    table.as_table()?.for_each(frame, |_, key, value| {
        if !key.is_string() {
            return Err(error(format!("the names in {what} must be strings, not {}", kind(key))));
        }
        let name = key.read::<&str>()?;
        let Some(ty) = l3i::userdata::receiver::<LuaShaderType>(value) else {
            return Err(error(format!(
                "{what}.{name} must be a shader type such as shader.vec4, not {}",
                kind(value)
            )));
        };
        declared.push((name.to_owned(), ty.descriptor.clone()));
        Ok(())
    })?;
    declared.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(declared)
}

/// A program spec's `vertex`, `fragment`, or `compute` function.
fn stage_function(function: ValueView<'_>, operation: &str, what: &str) -> l3i::Result<Function> {
    if !function.is_function() {
        return Err(error(format!("{operation} needs a {what} function, not {}", kind(function))));
    }
    Function::from_value(l3i::value::Value::store(function)?)
}

/// What the vertex function returned: its `position`, and the values to pass to the fragment
/// stage, sorted by name so the varying interface doesn't depend on the table's order.
fn vertex_outputs(frame: &Frame<'_>, outputs: ValueView<'_>) -> l3i::Result<(Value, Vec<(String, Value)>)> {
    if !outputs.is_table() {
        return Err(error(format!(
            "the vertex function returned {}: expected a table with position and the values to pass to the \
             fragment function",
            kind(outputs)
        )));
    }
    let mut position = None;
    let mut varyings = Vec::new();
    outputs.as_table()?.for_each(frame, |_, key, value| {
        if !key.is_string() {
            return Err(error(format!("vertex outputs are named by strings, not {}", kind(key))));
        }
        let name = key.read::<&str>()?;
        let Some(expression) = l3i::userdata::receiver::<LuaShaderExpr>(value) else {
            return Err(error(format!(
                "vertex output \"{name}\" is {}: expected a shader value",
                kind(value)
            )));
        };
        if name == "position" {
            position = Some(expression.value);
        } else {
            varyings.push((name.to_owned(), expression.value));
        }
        Ok(())
    })?;
    let position = position.ok_or_else(|| error("the vertex function's table has no position"))?;
    varyings.sort_by(|left, right| left.0.cmp(&right.0));
    Ok((position, varyings))
}

/// What the fragment function returned: one value, the output `color`, or a table of named
/// outputs, sorted by name, each at the next color location.
fn fragment_outputs(frame: &Frame<'_>, returned: ValueView<'_>) -> l3i::Result<Vec<(String, Value)>> {
    if let Some(expression) = l3i::userdata::receiver::<LuaShaderExpr>(returned) {
        return Ok(vec![(FRAGMENT_COLOR.to_owned(), expression.value)]);
    }
    if !returned.is_table() {
        return Err(error(format!(
            "the fragment function returned {}: expected a shader value, the color, or a table of named \
             outputs",
            kind(returned)
        )));
    }
    let mut outputs = Vec::new();
    returned.as_table()?.for_each(frame, |_, key, value| {
        if !key.is_string() {
            return Err(error(format!("fragment outputs are named by strings, not {}", kind(key))));
        }
        let name = key.read::<&str>()?;
        let Some(expression) = l3i::userdata::receiver::<LuaShaderExpr>(value) else {
            return Err(error(format!(
                "fragment output \"{name}\" is {}: expected a shader value",
                kind(value)
            )));
        };
        outputs.push((name.to_owned(), expression.value));
        Ok(())
    })?;
    if outputs.is_empty() {
        return Err(error("the fragment function's table has no outputs"));
    }
    outputs.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(outputs)
}

/// Where `value` was written, for the declarations and outputs made from it, else `fallback`.
fn origin_of(builder: &ProgramBuilder, value: Value, fallback: &SourceOrigin) -> SourceOrigin {
    builder
        .program()
        .origin(value.expression())
        .cloned()
        .unwrap_or_else(|| fallback.clone())
}

/// What `shader.program` was given, read before anything is built.
struct Spec {
    /// The `attributes` and `instance` declarations, by rate.
    attributes: [Vec<(String, Type)>; 2],
    /// The `streams` declarations: each stream's per-vertex attributes, in the order given.
    streams: Vec<Vec<(String, Type)>>,
    /// The `pass`, `material`, and `draw` declarations, by frequency.
    groups: [Vec<(String, Descriptor)>; 3],
    stages: Stages,
}

/// What a program runs: a vertex and a fragment function, or a compute function.
enum Stages {
    Render { vertex: Function, fragment: Function },
    Compute { workgroup_size: [u32; 3], compute: Function },
}

/// The struct a descriptor came from, declared in the program if it isn't already, with every
/// struct it holds declared before it.
fn declare_struct(
    site: &mut Site<'_>,
    structs: &mut HashMap<*const StructType, StructId>,
    structure: &Rc<StructType>,
) -> l3i::Result<StructId> {
    if let Some(id) = structs.get(&Rc::as_ptr(structure)) {
        return Ok(*id);
    }
    let mut fields = Vec::with_capacity(structure.fields.len());
    for (name, descriptor) in &structure.fields {
        fields.push(Field::new(name, declare_type(site, structs, descriptor)?));
    }
    let id = site.structure(&structure.name, fields).map_err(invalid)?;
    structs.insert(Rc::as_ptr(structure), id);
    Ok(id)
}

/// The type a value, struct, or array descriptor is in the program, declaring its structs.
fn declare_type(
    site: &mut Site<'_>,
    structs: &mut HashMap<*const StructType, StructId>,
    descriptor: &Descriptor,
) -> l3i::Result<DataType> {
    let ty = match descriptor {
        Descriptor::Value(ty) => DataType::Value(*ty),
        Descriptor::Struct(structure) => DataType::Struct(declare_struct(site, structs, structure)?),
        Descriptor::Array(element, length) => {
            let element = match element {
                ArrayElement::Value(ty) => Element::Value(*ty),
                ArrayElement::Struct(structure) => Element::Struct(declare_struct(site, structs, structure)?),
            };
            DataType::Array {
                element,
                length: *length,
            }
        }
        Descriptor::Resource(_) | Descriptor::Storage(..) => {
            unreachable!("a resource or storage buffer is bound, not a type")
        }
    };
    Ok(ty)
}

/// Declares what each frequency binds, sorted by name: a value, struct, or array is a uniform
/// member, a texture is a texture and the sampler of the same name, and a sampler is itself.
fn declare_groups(site: &mut Site<'_>, info: &mut Info, groups: [Vec<(String, Descriptor)>; 3]) -> l3i::Result<()> {
    for (frequency, declared) in Frequency::ALL.into_iter().zip(groups) {
        let mut position = 0;
        for (name, descriptor) in declared {
            let member = match descriptor {
                Descriptor::Resource(kind) if kind.is_texture() => {
                    let texture = site.resource(frequency, &name, kind).map_err(invalid)?;
                    // An integer texture has no sampler; a depth texture's compares.
                    let sampler = kind
                        .sampler()
                        .map(|sampler| site.resource(frequency, &name, sampler).map_err(invalid))
                        .transpose()?;
                    Member::Texture { kind, texture, sampler }
                }
                Descriptor::Resource(kind) => Member::Sampler {
                    kind,
                    sampler: site.resource(frequency, &name, kind).map_err(invalid)?,
                },
                Descriptor::Storage(ref element, access) => {
                    let element = match element {
                        ArrayElement::Value(ty) => Element::Value(*ty),
                        ArrayElement::Struct(structure) => {
                            Element::Struct(declare_struct(site, &mut info.structs, structure)?)
                        }
                    };
                    let storage = site.storage(frequency, &name, element, access).map_err(invalid)?;
                    Member::Storage {
                        storage,
                        descriptor: descriptor.clone(),
                    }
                }
                descriptor => {
                    let ty = declare_type(site, &mut info.structs, &descriptor)?;
                    site.uniform(frequency, &name, ty).map_err(invalid)?;
                    position += 1;
                    Member::Uniform {
                        position: position - 1,
                        descriptor,
                    }
                }
            };
            info.groups[frequency as usize].insert(name, member);
        }
    }
    Ok(())
}

/// Builds the program: declares, runs the vertex function and passes what it returned, runs the
/// fragment function and outputs what it returned, then validates.
/// Runs the vertex function, passes what it returned, then runs the fragment function and takes
/// its color.
fn render_stages(
    call: &Call<'_>,
    build: &Rc<RefCell<Build>>,
    vertex: &Function,
    fragment: &Function,
    declared_at: &SourceOrigin,
) -> l3i::Result<()> {
    enter(build, Stage::Vertex)?;
    let input = LuaShaderInput {
        build: build.clone(),
        stage: Stage::Vertex,
    };
    let (position, outputs) = vertex
        .invoke_with(call, (Owned(input),), vertex_outputs)
        .map_err(crate::lua::callback_error)?;
    {
        let Build { builder, info } = &mut *build.borrow_mut();
        let builder = builder.as_mut().expect("a program under construction has its builder");
        let at = origin_of(builder, position, declared_at);
        builder.at(at).set_position(position).map_err(invalid)?;
        for (name, value) in outputs {
            output_name_taken(&name)?;
            let at = origin_of(builder, value, declared_at);
            let read = builder.at(at).pass(&name, value).map_err(invalid)?;
            info.varyings.insert(name, read);
        }
    }

    enter(build, Stage::Fragment)?;
    let input = LuaShaderInput {
        build: build.clone(),
        stage: Stage::Fragment,
    };
    let outputs = fragment
        .invoke_with(call, (Owned(input),), fragment_outputs)
        .map_err(crate::lua::callback_error)?;
    let Build { builder, info } = &mut *build.borrow_mut();
    let builder = builder.as_mut().expect("a program under construction has its builder");
    for (name, output) in outputs {
        let at = origin_of(builder, output, declared_at);
        builder.at(at).output(output).map_err(invalid)?;
        info.outputs.push((name, output.ty()));
    }
    Ok(())
}

/// Runs the compute function, which returns nothing: it writes what it computes to storage
/// buffers.
fn compute_stage(call: &Call<'_>, build: &Rc<RefCell<Build>>, compute: &Function) -> l3i::Result<()> {
    enter(build, Stage::Compute)?;
    let input = LuaShaderInput {
        build: build.clone(),
        stage: Stage::Compute,
    };
    compute
        .invoke_with(call, (Owned(input),), |_, returned| {
            if returned.is_nil() {
                return Ok(());
            }
            Err(error(format!(
                "the compute function returned {}: it returns nothing, and writes what it computes to \
                 storage buffers",
                kind(returned)
            )))
        })
        .map_err(crate::lua::callback_error)
}

fn construct_program(call: &Call<'_>, build: &Rc<RefCell<Build>>, spec: Spec) -> l3i::Result<Finished> {
    let Spec {
        attributes,
        streams,
        groups,
        stages,
    } = spec;
    let declared_at = {
        let Build { builder, info } = &mut *build.borrow_mut();
        let origin = info.origin(call);
        let builder = builder.as_mut().expect("a program under construction has its builder");
        let mut site = builder.at(origin.clone());
        for (rate, declared) in Rate::ALL.into_iter().zip(attributes) {
            for (name, ty) in declared {
                let attribute = site.attribute(rate, &name, ty).map_err(invalid)?;
                info.attributes[rate as usize].insert(name, (attribute, None));
            }
        }
        // A stream's attributes are per-vertex attributes like the rest, read by the same names:
        // only the buffer that holds them differs.
        for (stream, declared) in (1..).zip(streams) {
            for (name, ty) in declared {
                let attribute = site.stream_attribute(stream, &name, ty).map_err(invalid)?;
                info.attributes[Rate::Vertex as usize].insert(name, (attribute, None));
            }
        }
        declare_groups(&mut site, info, groups)?;
        origin
    };

    match &stages {
        Stages::Render { vertex, fragment } => render_stages(call, build, vertex, fragment, &declared_at)?,
        Stages::Compute { compute, .. } => compute_stage(call, build, compute)?,
    }

    let (builder, owner, groups, outputs) = {
        let Build { builder, info } = &mut *build.borrow_mut();
        let taken = builder.take().expect("a program under construction has its builder");
        let groups = info.groups.clone().map(|members| {
            let reflect = |(name, member): (String, Member)| {
                let ty = match member {
                    Member::Uniform { descriptor, .. } | Member::Storage { descriptor, .. } => descriptor.name(),
                    Member::Texture { kind, .. } | Member::Sampler { kind, .. } => kind.name().to_owned(),
                };
                (name, ty)
            };
            members.into_iter().map(reflect).collect()
        });
        (taken, info.owner.clone(), groups, std::mem::take(&mut info.outputs))
    };
    let program = builder.finish().map_err(|problems| {
        let mut message = format!("{owner}: the shader program is invalid");
        for problem in problems {
            message.push('\n');
            message.push_str(&problem.to_string());
        }
        error(message)
    })?;
    Ok(Finished {
        program,
        owner,
        groups,
        outputs,
    })
}

/// `shader.program { attributes, instance, pass, material, draw, vertex, fragment }`.
fn program(shader: &Rc<Shader>, call: &Call<'_>, spec: ValueView<'_>) -> l3i::Result<Owned<LuaShaderProgram>> {
    if !spec.is_table() {
        return Err(error(format!("shader.program takes a table, not {}", kind(spec))));
    }
    let owner: Arc<str> = Arc::from(call_site(call).0);
    let spec = call.with_frame(|frame| {
        crate::lua::check_options(frame, spec, "jess.shader.program", PROGRAM_KEYS)?;
        let table = spec.as_table()?;
        let attributes = [
            declarations(frame, table.raw_get(frame, "attributes")?, "attributes")?,
            declarations(frame, table.raw_get(frame, "instance")?, "instance")?,
        ];
        let [pass, material, draw] = GROUPS.map(|(name, _)| name);
        let groups = [
            bindings(frame, table.raw_get(frame, pass)?, pass)?,
            bindings(frame, table.raw_get(frame, material)?, material)?,
            bindings(frame, table.raw_get(frame, draw)?, draw)?,
        ];
        let streams = streams(frame, table.raw_get(frame, "streams")?)?;
        if !streams.is_empty() && attributes[0].is_empty() {
            return Err(error(
                "streams sit beside attributes: a program with streams declares at least one attribute, which the \
                 first of a draw's vertices holds",
            ));
        }
        Ok(Spec {
            attributes,
            streams,
            groups,
            stages: Stages::Render {
                vertex: stage_function(table.raw_get(frame, "vertex")?, "shader.program", "vertex")?,
                fragment: stage_function(table.raw_get(frame, "fragment")?, "shader.program", "fragment")?,
            },
        })
    })?;
    run_program(shader, call, owner, spec)
}

/// `shader.compute { workgroupSize, pass, material, draw, compute }`.
fn compute(shader: &Rc<Shader>, call: &Call<'_>, spec: ValueView<'_>) -> l3i::Result<Owned<LuaShaderProgram>> {
    if !spec.is_table() {
        return Err(error(format!("shader.compute takes a table, not {}", kind(spec))));
    }
    let owner: Arc<str> = Arc::from(call_site(call).0);
    let spec = call.with_frame(|frame| {
        crate::lua::check_options(frame, spec, "jess.shader.compute", COMPUTE_KEYS)?;
        let table = spec.as_table()?;
        let [pass, material, draw] = GROUPS.map(|(name, _)| name);
        let groups = [
            bindings(frame, table.raw_get(frame, pass)?, pass)?,
            bindings(frame, table.raw_get(frame, material)?, material)?,
            bindings(frame, table.raw_get(frame, draw)?, draw)?,
        ];
        Ok(Spec {
            attributes: [Vec::new(), Vec::new()],
            streams: Vec::new(),
            groups,
            stages: Stages::Compute {
                workgroup_size: workgroup_size(frame, table.raw_get(frame, "workgroupSize")?)?,
                compute: stage_function(table.raw_get(frame, "compute")?, "shader.compute", "compute")?,
            },
        })
    })?;
    run_program(shader, call, owner, spec)
}

/// A compute spec's `workgroupSize`: a number, or a table of one to three, the rest 1.
fn workgroup_size(frame: &Frame<'_>, size: ValueView<'_>) -> l3i::Result<[u32; 3]> {
    let refuse = || {
        error(format!(
            "shader.compute needs a workgroupSize of one to three whole numbers, such as {{ 64 }} or {{ 8, 8 }}, \
             not {}",
            kind(size)
        ))
    };
    let whole = |value: ValueView<'_>| -> l3i::Result<u32> {
        let number = value
            .read::<f64>()
            .ok()
            .filter(|number| number.fract() == 0.0 && *number >= 0.0);
        // Whole and not negative; WebGPU's limits are validation's to report.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        number.map(|number| number.min(f64::from(u32::MAX)) as u32).ok_or_else(refuse)
    };
    if size.is_number() {
        return Ok([whole(size)?, 1, 1]);
    }
    if !size.is_table() {
        return Err(refuse());
    }
    let table = size.as_table()?;
    let mut dimensions = [1; 3];
    let mut count = 0;
    for (key, dimension) in (1..).zip(dimensions.iter_mut()) {
        let value = table.raw_get_index(frame, key)?;
        if value.is_nil() {
            break;
        }
        *dimension = whole(value)?;
        count += 1;
    }
    if count == 0 || !table.raw_get_index(frame, 4)?.is_nil() {
        return Err(refuse());
    }
    Ok(dimensions)
}

/// Builds the program a spec describes, as the current program while its functions run.
fn run_program(shader: &Rc<Shader>, call: &Call<'_>, owner: Arc<str>, spec: Spec) -> l3i::Result<Owned<LuaShaderProgram>> {
    let builder = match &spec.stages {
        Stages::Render { .. } => ProgramBuilder::new(),
        Stages::Compute { workgroup_size, .. } => ProgramBuilder::compute(*workgroup_size),
    };
    let build = Rc::new(RefCell::new(Build {
        builder: Some(builder),
        info: Info::new(owner),
    }));
    shader.current.borrow_mut().push(build.clone());
    let finished = construct_program(call, &build, spec);
    shader.current.borrow_mut().pop();
    // Whatever happened, the values handed out during construction belong to no program now.
    build.borrow_mut().builder = None;
    Ok(Owned(LuaShaderProgram(Rc::new(finished?))))
}

/// A data type's name, as reflection prints it: `Vec4f`, `Light`, `Light[4]`.
fn data_type_name(program: &Program, ty: DataType) -> String {
    let struct_name = |id: StructId| {
        program
            .structs()
            .get(id.index())
            .map_or("?", |declared| declared.name.as_str())
    };
    match ty {
        DataType::Value(ty) => ty.name().to_owned(),
        DataType::Struct(id) => struct_name(id).to_owned(),
        DataType::Array { element, length } => match element {
            Element::Value(ty) => format!("{}[{length}]", ty.name()),
            Element::Struct(id) => format!("{}[{length}]", struct_name(id)),
        },
    }
}

/// Pushes `{ name, offset, size, type, stride }` for each named member of a struct or block, in
/// declaration order: `stride` only for an array.
#[allow(single_use_lifetimes)] // Rust 1.92 needs the name: it can't elide one in `impl Trait` here
fn push_members<'a>(
    frame: &Frame<'_>,
    program: &Program,
    members: impl Iterator<Item = (&'a str, DataType)>,
    layout: &StructLayout,
) -> l3i::Result<()> {
    let rows: Vec<(&str, DataType, MemberLayout)> = members
        .zip(&layout.members)
        .map(|((name, ty), member)| (name, ty, *member))
        .collect();
    l3i::stack::push_list(frame, rows.iter(), |frame, (name, ty, member)| {
        push_table(frame, 0, 5, |frame, row| {
            row.raw_set_value(frame, "name", *name)?;
            row.raw_set_value(frame, "offset", &f64::from(member.offset))?;
            row.raw_set_value(frame, "size", &f64::from(member.size))?;
            row.raw_set_value(frame, "type", data_type_name(program, *ty).as_str())?;
            if let Some(stride) = member.stride {
                row.raw_set_value(frame, "stride", &f64::from(stride))?;
            }
            Ok(())
        })
    })
}

/// `program.layout`: where everything the program declares lives, so whatever fills its buffers
/// writes them from this and never works out an offset.
fn push_layout(call: &Call<'_>, program: &Program) -> l3i::Result<StackResults> {
    let layout = program.layout();
    push_table(call, 0, 6, |frame, table| {
        l3i::stack::push_list(
            frame,
            program.structs().iter().zip(&layout.structs),
            |frame, (declared, struct_layout)| {
                push_table(frame, 0, 4, |frame, row| {
                    row.raw_set_value(frame, "name", declared.name.as_str())?;
                    row.raw_set_value(frame, "size", &f64::from(struct_layout.size))?;
                    row.raw_set_value(frame, "align", &f64::from(struct_layout.align))?;
                    let fields = declared.fields.iter().map(|field| (field.name.as_str(), field.ty));
                    push_members(frame, program, fields, struct_layout)?;
                    row.raw_set(frame, "fields")
                })
            },
        )?;
        table.raw_set(frame, "structs")?;
        for group in &layout.groups {
            push_group(frame, program, group)?;
            table.raw_set(frame, group.frequency.name())?;
        }
        for (rate, buffer) in Rate::ALL.into_iter().zip(&layout.vertex_buffers) {
            push_vertex_buffer(frame, program, buffer)?;
            table.raw_set(frame, namespace_name(rate))?;
        }
        l3i::stack::push_list(frame, layout.streams.iter(), |frame, buffer| {
            push_vertex_buffer(frame, program, buffer)
        })?;
        table.raw_set(frame, "streams")?;
        Ok(())
    })?;
    Ok(StackResults)
}

/// One vertex buffer's layout: its stride, and each attribute's place in it.
fn push_vertex_buffer(frame: &Frame<'_>, program: &Program, buffer: &VertexBufferLayout) -> l3i::Result<()> {
    push_table(frame, 0, 2, |frame, row| {
        row.raw_set_value(frame, "stride", &f64::from(buffer.stride))?;
        l3i::stack::push_list(frame, buffer.attributes.iter(), |frame, attribute| {
            push_table(frame, 0, 5, |frame, row| {
                let name = program.attributes()[attribute.attribute.index()].name.as_str();
                row.raw_set_value(frame, "name", name)?;
                row.raw_set_value(frame, "offset", &f64::from(attribute.offset))?;
                row.raw_set_value(frame, "location", &f64::from(attribute.location))?;
                row.raw_set_value(frame, "locations", &f64::from(attribute.locations))?;
                row.raw_set_value(frame, "type", attribute.ty.name())
            })
        })?;
        row.raw_set(frame, "attributes")
    })
}

/// One frequency's bind group: its uniform block, if it has one, and its other bindings.
fn push_group(frame: &Frame<'_>, program: &Program, group: &GroupLayout) -> l3i::Result<()> {
    push_table(frame, 0, 4, |frame, row| {
        row.raw_set_value(frame, "group", &f64::from(group.frequency.group()))?;
        if let Some(block) = &group.uniform {
            row.raw_set_value(frame, "size", &f64::from(block.size))?;
            let members = program
                .uniforms_of(group.frequency)
                .map(|(_, uniform)| (uniform.name.as_str(), uniform.ty));
            push_members(frame, program, members, block)?;
            row.raw_set(frame, "members")?;
        }
        let resources = group.resources.iter().map(|binding| {
            let resource = &program.resources()[binding.resource.index()];
            (resource.name.as_str(), resource.kind.name().to_owned(), binding.binding, None)
        });
        let storage = group.storage.iter().map(|binding| {
            let buffer = &program.storage_buffers()[binding.storage.index()];
            let element = match buffer.element {
                Element::Value(ty) => DataType::Value(ty),
                Element::Struct(id) => DataType::Struct(id),
            };
            let detail = (data_type_name(program, element), buffer.access.name(), binding.stride);
            (buffer.name.as_str(), "Storage".to_owned(), binding.binding, Some(detail))
        });
        let bindings: Vec<_> = resources.chain(storage).collect();
        l3i::stack::push_list(frame, bindings.iter(), |frame, (name, kind, binding, storage)| {
            push_table(frame, 0, 6, |frame, row| {
                row.raw_set_value(frame, "name", *name)?;
                row.raw_set_value(frame, "kind", kind.as_str())?;
                row.raw_set_value(frame, "binding", &f64::from(*binding))?;
                if let Some((element, access, stride)) = storage {
                    row.raw_set_value(frame, "element", element.as_str())?;
                    row.raw_set_value(frame, "access", *access)?;
                    row.raw_set_value(frame, "stride", &f64::from(*stride))?;
                }
                Ok(())
            })
        })?;
        row.raw_set(frame, "bindings")
    })
}

/// Pushes `{ name, type }` for each declaration.
fn push_declarations(call: &Call<'_>, declarations: &[crate::shader::Declaration]) -> l3i::Result<StackResults> {
    l3i::stack::push_list(call, declarations.iter(), |frame, declaration| {
        push_table(frame, 0, 2, |frame, table| {
            table.raw_set_value(frame, "name", &declaration.name)?;
            table.raw_set_value(frame, "type", declaration.ty.name())
        })
    })?;
    Ok(StackResults)
}

/// Pushes `{ name, type }` for each `(name, type)`.
fn push_named(call: &Call<'_>, named: &[(String, String)]) -> l3i::Result<StackResults> {
    l3i::stack::push_list(call, named.iter(), |frame, (name, ty)| {
        push_table(frame, 0, 2, |frame, table| {
            table.raw_set_value(frame, "name", name)?;
            table.raw_set_value(frame, "type", ty)
        })
    })?;
    Ok(StackResults)
}
fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

pub(crate) fn module(runtime: &Runtime, _jess: &Rc<Jess>) -> l3i::Result<Table> {
    let shader = Rc::new(Shader {
        current: RefCell::new(Vec::new()),
    });
    let module = Functions::module(runtime, "shader")?;
    let values = TYPE_DESCRIPTORS.map(|(name, ty)| (name, Descriptor::Value(ty)));
    let resources = RESOURCE_DESCRIPTORS.map(|(name, kind)| (name, Descriptor::Resource(kind)));
    for (name, descriptor) in values.into_iter().chain(resources) {
        module.set(
            name,
            &Owned(LuaShaderType {
                descriptor,
                shader: shader.clone(),
            }),
        )?;
    }
    let state = shader.clone();
    module.function("program", move |call: &Call<'_>, spec: ValueView<'_>| {
        program(&state, call, spec)
    })?;
    let state = shader.clone();
    module.function("compute", move |call: &Call<'_>, spec: ValueView<'_>| {
        compute(&state, call, spec)
    })?;
    let state = shader.clone();
    module.function("struct", move |call: &Call<'_>, name: &str, fields: ValueView<'_>| {
        structure(&state, call, name, fields)
    })?;
    let state = shader.clone();
    module.function("array", move |element: ValueView<'_>, length: ValueView<'_>| {
        array(&state, element, length)
    })?;
    let state = shader.clone();
    module.function("storage", move |element: ValueView<'_>, access: Option<ValueView<'_>>| {
        storage(&state, element, access)
    })?;
    module.function("arrayLength", |call: &Call<'_>, buffer: ValueView<'_>| {
        array_length(call, buffer)
    })?;
    module.function(
        "write",
        |call: &Call<'_>, place: ValueView<'_>, key: ValueView<'_>, value: ValueView<'_>| write(call, place, key, value),
    )?;
    for op in AtomicOp::ALL {
        module.function(
            atomic_name(op),
            move |call: &Call<'_>, place: ValueView<'_>, key: ValueView<'_>, value: ValueView<'_>| {
                atomic(call, op, place, key, value)
            },
        )?;
    }
    statements(&module, &shader)?;
    together(&module, &shader)?;
    for function in TextureFunction::ALL {
        module.function(function.name(), move |call: &Call<'_>, args: ArgView<'_>| {
            texture_function(call, function, args)
        })?;
    }
    operators(&module, &shader)?;
    module.finish()
}

/// The operators that are functions, and the built-in functions, by how many operands each takes.
fn operators(module: &Functions<'_>, shader: &Rc<Shader>) -> l3i::Result<()> {
    let functions = |arity: usize| {
        ShaderFunction::ALL
            .into_iter()
            .filter(move |function| function.arity() == arity)
    };
    for operation in BINARY_OPERATORS.into_iter().chain(functions(2).map(Binary::Function)) {
        let state = shader.clone();
        module.function(
            operation.name(),
            move |call: &Call<'_>, left: ValueView<'_>, right: ValueView<'_>| {
                let build = state.build_for(operation.name(), &[left, right])?;
                binary(call, &build, operation, left, right)
            },
        )?;
    }
    for operation in UNARY_OPERATORS.into_iter().chain(functions(1).map(Unary::Function)) {
        let state = shader.clone();
        module.function(operation.name(), move |call: &Call<'_>, value: ValueView<'_>| {
            let build = state.build_for(operation.name(), &[value])?;
            unary(call, &build, operation, value)
        })?;
    }
    for operation in TERNARY_OPERATORS.into_iter().chain(functions(3).map(Ternary::Function)) {
        let state = shader.clone();
        module.function(
            operation.name(),
            move |call: &Call<'_>, first: ValueView<'_>, second: ValueView<'_>, third: ValueView<'_>| {
                let build = state.build_for(operation.name(), &[first, second, third])?;
                ternary(call, &build, operation, first, second, third)
            },
        )?;
    }
    for function in functions(4) {
        let state = shader.clone();
        module.function(
            function.name(),
            move |call: &Call<'_>,
                  value: ValueView<'_>,
                  inserted: ValueView<'_>,
                  offset: ValueView<'_>,
                  count: ValueView<'_>| { quaternary(call, &state, function, [value, inserted, offset, count]) },
        )?;
    }
    Ok(())
}

/// Declares the shader types.
pub fn describe(d: &mut ExtensionDescriptor) {
    let mut ty = d.userdata::<LuaShaderType>(LuaShaderType::NAME);
    ty.tag(TagPolicy::Never)
        .doc("A shader type: an attribute, a binding, a struct field, or an array element, and a value constructor.");
    crate::lua::plan::metamethod(&mut ty, "__call", construct);
    crate::lua::plan::metamethod(&mut ty, "__tostring", |this: &LuaShaderType| this.descriptor.name());

    let mut expression = d.userdata::<LuaShaderExpr>(LuaShaderExpr::NAME);
    expression
        .tag(TagPolicy::Required)
        .doc("A symbolic value in the shader program under construction.");
    crate::lua::plan::metamethod(&mut expression, "__index", swizzle);
    arithmetic_metamethods(&mut expression);
    crate::lua::plan::metamethod(&mut expression, "__eq", |this: &LuaShaderExpr, other: ValueView<'_>| {
        l3i::userdata::receiver::<LuaShaderExpr>(other)
            .is_some_and(|other| Rc::ptr_eq(&this.build, &other.build) && this.value == other.value)
    });
    crate::lua::plan::metamethod(&mut expression, "__tostring", |this: &LuaShaderExpr| {
        format!("ShaderExpr({})", this.value.ty())
    });

    let mut input_type = d.userdata::<LuaShaderInput>(LuaShaderInput::NAME);
    input_type
        .tag(TagPolicy::Never)
        .doc("A stage function's input: its namespaces of declarations, and the stage's own values.");
    crate::lua::plan::metamethod(&mut input_type, "__index", input);
    crate::lua::plan::metamethod(&mut input_type, "__tostring", |this: &LuaShaderInput| {
        format!("ShaderInput({})", this.stage.name())
    });

    let mut attributes = d.userdata::<LuaShaderAttributes>(LuaShaderAttributes::NAME);
    attributes
        .tag(TagPolicy::Never)
        .doc("The declared attributes of one rate, by name: `input.attributes` or `input.instance`.");
    crate::lua::plan::metamethod(&mut attributes, "__index", attribute);
    crate::lua::plan::metamethod(&mut attributes, "__tostring", |this: &LuaShaderAttributes| {
        format!("ShaderAttributes({})", namespace_name(this.rate))
    });

    let mut builtins = d.userdata::<LuaShaderBuiltins>(LuaShaderBuiltins::NAME);
    builtins
        .tag(TagPolicy::Never)
        .doc("The values the pipeline gives one stage, by name: `input.builtin`.");
    crate::lua::plan::metamethod(&mut builtins, "__index", builtin);
    crate::lua::plan::metamethod(&mut builtins, "__tostring", |this: &LuaShaderBuiltins| {
        format!("ShaderBuiltins({})", this.stage.name())
    });

    let mut var = d.userdata::<LuaShaderVar>(LuaShaderVar::NAME);
    var.tag(TagPolicy::Never)
        .doc("A value a stage function keeps and changes: `.value` reads it as of then, `:set` stores into it.");
    arithmetic_metamethods(&mut var);
    var.getter(
        "value",
        |this: &LuaShaderVar, call: &Call<'_>| -> l3i::Result<Owned<LuaShaderExpr>> {
            let value = at_site(call, &this.build, |site, _| site.read_local(this.local).map_err(invalid))?;
            Ok(self::expression(&this.build, value))
        },
    )
    .untyped();
    var.method(
        "set",
        |this: &LuaShaderVar, call: &Call<'_>, value: ValueView<'_>| -> l3i::Result<()> {
            at_site(call, &this.build, |site, _| {
                let value = operand_of(site, "ShaderVar:set", value, this.ty.scalar())?;
                site.store(this.local, value).map_err(invalid)
            })
        },
    )
    .untyped();
    crate::lua::plan::metamethod(&mut var, "__tostring", |this: &LuaShaderVar| {
        format!("ShaderVar({})", this.ty)
    });

    describe_together(d);
    describe_matrix(d);
    describe_factors(d);
    describe_bindings(d);
    describe_program(d);
}

/// The arithmetic metamethods: on a value, the operators; on a handle that isn't one, an error
/// naming what the handle is (`texture * 2`), instead of Luau's own.
fn arithmetic_metamethods<T: Userdata>(ty: &mut UserdataBuilder<'_, T>) {
    let operations = [
        ("__add", Binary::Operator(BinaryOperator::Add)),
        ("__sub", Binary::Operator(BinaryOperator::Subtract)),
        ("__mul", Binary::Operator(BinaryOperator::Multiply)),
        ("__div", Binary::Operator(BinaryOperator::Divide)),
        ("__mod", Binary::Operator(BinaryOperator::Remainder)),
    ];
    for (name, operation) in operations {
        crate::lua::plan::metamethod(ty, name, move |call: &Call<'_>, left: ValueView<'_>, right: ValueView<'_>| {
            arithmetic(call, operation, left, right)
        });
    }
    // Luau passes the operand of unary `-` twice.
    crate::lua::plan::metamethod(
        ty,
        "__unm",
        |call: &Call<'_>, value: ValueView<'_>, _: Option<ValueView<'_>>| negate(call, value),
    );
}

/// Declares places, textures, and samplers.
fn describe_bindings(d: &mut ExtensionDescriptor) {
    let mut place = d.userdata::<LuaShaderPlace>(LuaShaderPlace::NAME);
    place
        .tag(TagPolicy::Never)
        .doc("What a frequency binds, a struct, or an array, on the way to a value: `input.material`.");
    crate::lua::plan::metamethod(&mut place, "__index", place_index);
    arithmetic_metamethods(&mut place);
    // Luau passes the operand of `#` twice.
    crate::lua::plan::metamethod(&mut place, "__len", |this: &LuaShaderPlace, _: Option<ValueView<'_>>| {
        place_length(this)
    });
    crate::lua::plan::metamethod(&mut place, "__tostring", |this: &LuaShaderPlace| {
        let at = this
            .at
            .as_ref()
            .map_or_else(|| this.frequency.name().to_owned(), Descriptor::name);
        format!("ShaderPlace({at})")
    });

    let mut texture = d.userdata::<LuaShaderTexture>(LuaShaderTexture::NAME);
    texture.tag(TagPolicy::Never).doc("A declared texture, for `shader.sample`.");
    arithmetic_metamethods(&mut texture);
    crate::lua::plan::metamethod(&mut texture, "__tostring", |this: &LuaShaderTexture| {
        format!("ShaderTexture({})", this.kind.name())
    });

    let mut sampler = d.userdata::<LuaShaderSampler>(LuaShaderSampler::NAME);
    sampler
        .tag(TagPolicy::Never)
        .doc("A sampler declared on its own, for `shader.sample`.");
    arithmetic_metamethods(&mut sampler);
    crate::lua::plan::metamethod(&mut sampler, "__tostring", |this: &LuaShaderSampler| {
        format!("ShaderSampler({})", this.kind.name())
    });
}

/// Declares the finished program and what it reflects.
fn describe_program(d: &mut ExtensionDescriptor) {
    let mut program = d.userdata::<LuaShaderProgram>(LuaShaderProgram::NAME);
    program.tag(TagPolicy::Never).doc("A finished, validated shader program.");
    for rate in Rate::ALL {
        program
            .getter(namespace_name(rate), move |this: &LuaShaderProgram, call: &Call<'_>| {
                let attributes: Vec<(String, String)> = this
                    .0
                    .program
                    .attributes()
                    .iter()
                    .filter(|attribute| attribute.rate == rate)
                    .map(|attribute| (attribute.name.clone(), attribute.ty.name().to_owned()))
                    .collect();
                push_named(call, &attributes)
            })
            .untyped();
    }
    for (name, frequency) in GROUPS {
        program
            .getter(name, move |this: &LuaShaderProgram, call: &Call<'_>| {
                push_named(call, &this.0.groups[frequency as usize])
            })
            .untyped();
    }
    program
        .getter("varyings", |this: &LuaShaderProgram, call: &Call<'_>| {
            push_declarations(call, this.0.program.varyings())
        })
        .untyped();
    program
        .getter("outputs", |this: &LuaShaderProgram, call: &Call<'_>| {
            let named: Vec<(String, String)> = this
                .0
                .outputs
                .iter()
                .map(|(name, ty)| (name.clone(), ty.name().to_owned()))
                .collect();
            push_named(call, &named)
        })
        .untyped();
    program
        .getter("layout", |this: &LuaShaderProgram, call: &Call<'_>| {
            push_layout(call, &this.0.program)
        })
        .untyped();
    program
        .getter(
            "workgroupSize",
            |this: &LuaShaderProgram, call: &Call<'_>| -> l3i::Result<StackResults> {
                let Some(size) = this.0.program.workgroup_size() else {
                    call.push(&())?;
                    return Ok(StackResults);
                };
                l3i::stack::push_list(call, size.iter(), |frame, dimension| {
                    frame.push(&f64::from(*dimension))?;
                    Ok(())
                })?;
                Ok(StackResults)
            },
        )
        .untyped();
    crate::lua::plan::metamethod(&mut program, "__tostring", |this: &LuaShaderProgram| {
        let textures = this
            .0
            .groups
            .iter()
            .flatten()
            .filter(|(_, ty)| {
                RESOURCE_DESCRIPTORS
                    .iter()
                    .any(|(_, kind)| kind.is_texture() && kind.name() == ty)
            })
            .count();
        let program = &this.0.program;
        let (uniforms, textures) = (plural(program.uniforms().len(), "uniform"), plural(textures, "texture"));
        let buffers = plural(program.storage_buffers().len(), "storage buffer");
        if let Some([x, y, z]) = program.workgroup_size() {
            return format!("ShaderProgram(compute {x}×{y}×{z}, {uniforms}, {textures}, {buffers})");
        }
        format!(
            "ShaderProgram({}, {uniforms}, {textures}, {})",
            plural(program.attributes().len(), "attribute"),
            plural(program.varyings().len(), "varying")
        )
    });
}
