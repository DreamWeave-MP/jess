//! Control flow: the stages' bodies of statements, the locals they keep, and where each expression
//! is computed, so a value is read only where it exists and derivatives only where every fragment
//! agrees on the path.

use std::collections::HashMap;
use std::fmt;

use crate::shader::expression::{Builtin, Expression, ExpressionId, Place, PlaceRoot, SourceOrigin};
use crate::shader::interface::{AtomicOp, StorageId};
use crate::shader::program::Program;
use crate::shader::types::Type;

arena_id!(
    /// A local a stage body declares: a [`Var`](LocalKind::Var) or a loop's index.
    LocalId,
    "local's position in declaration order"
);

arena_id!(
    /// What a workgroup shares, by its position among a program's.
    SharedId,
    "shared memory's position in declaration order"
);

/// What every invocation of a workgroup reads and writes, zero at first: an array of values
/// (`shader.shared`), or halves that only matrices read (`shader.halves`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    /// What each element is: `None` for halves.
    pub element: Option<Type>,
    /// How many.
    pub length: u32,
    /// Where the author declared them, if known.
    pub origin: Option<SourceOrigin>,
}

impl Shared {
    /// How many bytes it takes: two a half, and a value's stride in an array.
    #[must_use]
    pub fn bytes(&self) -> u32 {
        let each = self.element.map_or(2, |ty| {
            crate::shader::layout::value_extent(ty).map_or(4, |extent| extent.size.next_multiple_of(extent.align))
        });
        self.length.saturating_mul(each)
    }
}

/// A shader stage: the function a program runs per vertex or per fragment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Once per vertex.
    Vertex,
    /// Once per fragment.
    Fragment,
    /// Once per invocation of a dispatch: a compute program's only stage.
    Compute,
}

impl Stage {
    /// Every stage, in the order their bodies are kept.
    pub const ALL: [Stage; 3] = [Stage::Vertex, Stage::Fragment, Stage::Compute];

    /// The stage's name, as errors print it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Stage::Vertex => "vertex",
            Stage::Fragment => "fragment",
            Stage::Compute => "compute",
        }
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// What a local is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LocalKind {
    /// A value a stage keeps and stores into: `shader.var`.
    Var,
    /// The index of one [`Statement::Loop`], counting from 0; it is never stored into.
    LoopIndex,
    /// A 16×16 matrix of sums a subgroup keeps: `shader.matrix`. It is never read as a value.
    Matrix(Sums),
    /// A 16×16 matrix of halves loaded to be one side of products: `shader.factor`. It is never read
    /// as a value.
    Factor(Side),
}

/// Which side of a product a [`LocalKind::Factor`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// Its rows are a stride apart where it is loaded.
    Left,
    /// Its columns are a stride apart where it is loaded.
    Right,
}

/// What a [`LocalKind::Matrix`] keeps its sums as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sums {
    /// Floats, written to a `ReadWrite` buffer of them or to `Float`s a workgroup shares.
    Float,
    /// Halves, written to halves a workgroup shares: on many devices twice as fast to add to, and as
    /// rounded and as short of range as halves are.
    Half,
}

/// What a [`Statement::FactorLoad`] reads, or a [`Statement::MatrixWrite`] writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MatrixMemory {
    /// Memory a workgroup shares: halves, from which a factor is loaded and to which a matrix of
    /// half sums is written, or `Float`s, to which a matrix of float sums is.
    Shared(SharedId),
    /// A buffer: `Read` and of `UInt`s, read as halves and nothing else, for a factor; `ReadWrite` and
    /// of `Float`s for a matrix.
    Storage(StorageId),
}

/// A local of one stage: function-scoped, zero until something stores into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    /// What it holds: a scalar or vector, or a matrix.
    pub ty: Type,
    /// The stage whose body declares it.
    pub stage: Stage,
    /// A var or a loop's index.
    pub kind: LocalKind,
    /// Where the author declared it, if known.
    pub origin: Option<SourceOrigin>,
}

/// One step of a stage body.
#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    /// Computes an expression here, if the stage reads it: its value exists from here to the end
    /// of this block. An expression no statement places is computed at the top of whichever stage
    /// reads it, and may read only what is placed nowhere.
    Emit(ExpressionId),
    /// Stores `value` into a [`LocalKind::Var`] of its type.
    Store {
        /// The var.
        local: LocalId,
        /// What it now holds.
        value: ExpressionId,
        /// Where the author stored it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Writes `value` to a place in a [`ReadWrite`](crate::shader::Access::ReadWrite) storage
    /// buffer that reaches a value of its type.
    Write {
        /// Where.
        place: Place,
        /// What.
        value: ExpressionId,
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Updates an element of an [`Atomic`](crate::shader::Access::Atomic) storage buffer with
    /// `value` as `op` says, in one atomic operation, and stores what it held before into `result`,
    /// a [`LocalKind::Var`] of the element's type.
    Atomic {
        /// How the element and the value combine.
        op: AtomicOp,
        /// The element.
        place: Place,
        /// What it combines with.
        value: ExpressionId,
        /// The var that takes what the element held.
        result: LocalId,
        /// Where the author updated it, if known.
        origin: Option<SourceOrigin>,
    },
    /// `accept` where the `Bool` `condition` holds, else `reject`.
    If {
        /// A `Bool`.
        condition: ExpressionId,
        /// What runs where it holds.
        accept: Vec<Statement>,
        /// What runs where it doesn't.
        reject: Vec<Statement>,
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// `body` once for each `index` from 0 to one less than `count`, an `Int` or `UInt` computed
    /// before the first time. Nothing stores into the index, so the loop always ends.
    Loop {
        /// A [`LocalKind::LoopIndex`] of the count's type.
        index: LocalId,
        /// How many times.
        count: ExpressionId,
        /// What runs each time.
        body: Vec<Statement>,
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Waits here for the whole workgroup, so each invocation sees what the others wrote to shared
    /// halves. Compute stage only.
    Barrier {
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Writes a `Float`, or a `Vec4f` as four, to shared halves.
    SharedWrite {
        /// The halves.
        shared: SharedId,
        /// The first one written, a `UInt`.
        index: ExpressionId,
        /// What.
        value: ExpressionId,
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Sets a matrix to zeros.
    MatrixClear {
        /// A [`LocalKind::Matrix`].
        matrix: LocalId,
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Adds to a matrix the product of two 16×16 matrices of halves: `left`'s rows are `stride`
    /// apart in shared halves, and `right`'s columns in a `Read` buffer of `UInt`s, which is read as
    /// halves and nothing else. Every invocation of the subgroup gives the same numbers.
    MatrixAdd {
        /// A [`LocalKind::Matrix`].
        matrix: LocalId,
        /// The left matrix's halves.
        left: SharedId,
        /// Its first half and the halves between its rows, `UInt`s.
        left_at: [ExpressionId; 2],
        /// The right matrix's buffer.
        right: StorageId,
        /// Its first half and the halves between its columns, `UInt`s.
        right_at: [ExpressionId; 2],
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Loads a factor: 16×16 halves, its rows `stride` apart for a left one and its columns for a
    /// right one. Every invocation of the subgroup gives the same numbers.
    FactorLoad {
        /// A [`LocalKind::Factor`].
        factor: LocalId,
        /// What holds it.
        from: MatrixMemory,
        /// Its first half and the halves between its rows or columns, `UInt`s.
        at: [ExpressionId; 2],
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Adds to a matrix the product of two loaded factors, a left and a right.
    MatrixProduct {
        /// A [`LocalKind::Matrix`].
        matrix: LocalId,
        /// A left [`LocalKind::Factor`].
        left: LocalId,
        /// A right [`LocalKind::Factor`].
        right: LocalId,
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Writes a matrix's columns, `stride` apart: one of [`Sums::Float`] to a `ReadWrite` buffer of
    /// `Float`s or to shared `Float`s, and one of [`Sums::Half`] to shared halves. A matrix placed past the end of what
    /// holds it is moved back inside.
    MatrixWrite {
        /// A [`LocalKind::Matrix`].
        matrix: LocalId,
        /// What it is written to.
        to: MatrixMemory,
        /// The first float or half and those between columns, `UInt`s.
        at: [ExpressionId; 2],
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
    /// Throws the fragment away: it writes no output. Fragment stage only.
    Discard {
        /// Where the author wrote it, if known.
        origin: Option<SourceOrigin>,
    },
}

/// A use of a value by a statement or a stage's output, in a block.
#[derive(Clone, Debug)]
pub struct Use {
    pub(crate) expression: ExpressionId,
    pub(crate) stage: Stage,
    pub(crate) block: u32,
    pub(crate) origin: Option<SourceOrigin>,
}

/// Where everything in the stage bodies is: each expression's stage and block, each block's
/// parent, and every value the statements read.
#[derive(Debug, Default)]
pub struct Placements {
    /// Per expression: the stage and block that compute it, or `None` for one placed nowhere.
    pub(crate) placed: Vec<Option<(Stage, u32)>>,
    /// Per block: the block it is in. The first are the stage bodies, in [`Stage::ALL`] order.
    parents: Vec<Option<u32>>,
    /// What the statements read, where.
    pub(crate) uses: Vec<Use>,
    /// Expressions placed twice, or placed while out of the arena.
    pub(crate) misplaced: Vec<ExpressionId>,
}

impl Placements {
    /// Where each stage body's top level is.
    pub fn top(stage: Stage) -> u32 {
        stage as u32
    }

    /// Whether code in `inner` sees a value computed in `outer`: `outer` is `inner` or encloses
    /// it.
    pub fn sees(&self, outer: u32, inner: u32) -> bool {
        let mut block = Some(inner);
        while let Some(current) = block {
            if current == outer {
                return true;
            }
            block = self.parents[current as usize];
        }
        false
    }
}

/// Walks the stage bodies, numbering their blocks.
pub fn place(program: &Program) -> Placements {
    let mut placements = Placements {
        placed: vec![None; program.expressions.len()],
        parents: vec![None; Stage::ALL.len()],
        ..Placements::default()
    };
    for stage in Stage::ALL {
        place_block(
            &program.bodies[stage as usize],
            stage,
            Placements::top(stage),
            &mut placements,
        );
    }
    placements
}

fn place_block(block: &[Statement], stage: Stage, id: u32, placements: &mut Placements) {
    let use_here = |expression: ExpressionId, origin: &Option<SourceOrigin>, placements: &mut Placements| {
        placements.uses.push(Use {
            expression,
            stage,
            block: id,
            origin: origin.clone(),
        });
    };
    for statement in block {
        match statement {
            Statement::Emit(expression) => match placements.placed.get_mut(expression.index()) {
                Some(slot @ None) => *slot = Some((stage, id)),
                _ => placements.misplaced.push(*expression),
            },
            Statement::Store { value, origin, .. } => use_here(*value, origin, placements),
            Statement::Write { place, value, origin }
            | Statement::Atomic {
                place, value, origin, ..
            } => {
                for index in place.indices().iter() {
                    use_here(*index, origin, placements);
                }
                use_here(*value, origin, placements);
            }
            Statement::If {
                condition,
                accept,
                reject,
                origin,
            } => {
                use_here(*condition, origin, placements);
                for branch in [accept, reject] {
                    let child = new_block(placements, id);
                    place_block(branch, stage, child, placements);
                }
            }
            Statement::Loop { count, body, origin, .. } => {
                use_here(*count, origin, placements);
                let child = new_block(placements, id);
                place_block(body, stage, child, placements);
            }
            Statement::SharedWrite {
                index, value, origin, ..
            } => {
                use_here(*index, origin, placements);
                use_here(*value, origin, placements);
            }
            Statement::MatrixAdd {
                left_at,
                right_at,
                origin,
                ..
            } => {
                for value in left_at.iter().chain(right_at) {
                    use_here(*value, origin, placements);
                }
            }
            Statement::MatrixWrite { at, origin, .. } | Statement::FactorLoad { at, origin, .. } => {
                for value in at {
                    use_here(*value, origin, placements);
                }
            }
            Statement::Barrier { .. }
            | Statement::MatrixClear { .. }
            | Statement::MatrixProduct { .. }
            | Statement::Discard { .. } => {}
        }
    }
}

fn new_block(placements: &mut Placements, parent: u32) -> u32 {
    #[allow(clippy::cast_possible_truncation)] // a block per statement, far below u32::MAX
    let id = placements.parents.len() as u32;
    placements.parents.push(Some(parent));
    id
}

/// Every statement of `body`, nested ones after the one that holds them, with whether every
/// invocation that reaches it agrees on the path there.
pub fn walk(body: &[Statement], uniform: &dyn Fn(ExpressionId) -> bool, visit: &mut dyn FnMut(&Statement, bool)) {
    walk_block(body, true, uniform, visit);
}

fn walk_block(
    block: &[Statement],
    agreed: bool,
    uniform: &dyn Fn(ExpressionId) -> bool,
    visit: &mut dyn FnMut(&Statement, bool),
) {
    for statement in block {
        visit(statement, agreed);
        match statement {
            Statement::If {
                condition,
                accept,
                reject,
                ..
            } => {
                let agreed = agreed && uniform(*condition);
                walk_block(accept, agreed, uniform, visit);
                walk_block(reject, agreed, uniform, visit);
            }
            Statement::Loop { count, body, .. } => walk_block(body, agreed && uniform(*count), uniform, visit),
            Statement::Emit(_)
            | Statement::Store { .. }
            | Statement::Write { .. }
            | Statement::Atomic { .. }
            | Statement::Barrier { .. }
            | Statement::SharedWrite { .. }
            | Statement::MatrixClear { .. }
            | Statement::MatrixAdd { .. }
            | Statement::MatrixWrite { .. }
            | Statement::FactorLoad { .. }
            | Statement::MatrixProduct { .. }
            | Statement::Discard { .. } => {}
        }
    }
}

/// Which invocations a value must agree among.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Among {
    /// Every fragment of a draw, or every invocation of a workgroup.
    All,
    /// Every invocation of one subgroup: its subgroup's index in the workgroup agrees too.
    Subgroup,
}

/// Which expressions every fragment of a draw, or every invocation of a workgroup or of a subgroup,
/// agrees on, given which locals they do: constants, uniform values, and what is computed only from
/// them. A varying, the fragment's position or facing, the invocation's own place, and a local some
/// of them may store differently are not.
pub fn uniformity(program: &Program, reachable: &[bool], locals: &[bool], among: Among) -> Vec<bool> {
    let mut uniform = vec![true; program.expressions.len()];
    for (index, expression) in program.expressions.iter().enumerate() {
        if !reachable[index] {
            continue;
        }
        uniform[index] = match expression {
            // Another invocation may write what a workgroup shares between any two reads.
            Expression::Varying(_)
            | Expression::Attribute(_)
            | Expression::Load(Place {
                root: PlaceRoot::Shared(_),
                ..
            }) => false,
            Expression::Builtin(Builtin::SubgroupId) => among == Among::Subgroup,
            Expression::Builtin(builtin) => matches!(
                builtin,
                Builtin::WorkgroupId | Builtin::NumWorkgroups | Builtin::SubgroupSize | Builtin::NumSubgroups
            ),
            Expression::Local(local) => locals.get(local.index()).copied().unwrap_or(false),
            // Another invocation may write a readWrite or atomic buffer between any two reads.
            Expression::Load(Place {
                root: PlaceRoot::Storage(storage),
                ..
            }) if program
                .storage
                .get(storage.index())
                .is_none_or(|buffer| buffer.access.writes()) =>
            {
                false
            }
            _ => expression
                .operands()
                .iter()
                .all(|operand| uniform.get(operand.index()).copied().unwrap_or(false)),
        };
    }
    uniform
}

/// What the search for non-uniform locals goes through: each local and each block of a body.
#[derive(Clone, Copy)]
enum Reached {
    Expression(usize),
    Local(usize),
    Block(usize),
}

/// What turns non-uniform with each expression, local and block.
#[derive(Default)]
struct Spread {
    /// The locals a value is stored into, and the blocks it decides the path to.
    stored: HashMap<usize, Vec<usize>>,
    decided: HashMap<usize, Vec<usize>>,
    /// The locals stored into in a block, and the blocks in it.
    blocks: Vec<(Vec<usize>, Vec<usize>)>,
    /// Locals that differ whatever is stored.
    varying: Vec<usize>,
}

impl Spread {
    fn block(&mut self, body: &[Statement]) -> usize {
        let block = self.blocks.len();
        self.blocks.push((Vec::new(), Vec::new()));
        for statement in body {
            match statement {
                Statement::Store { local, value, .. } => self.store(block, *local, *value),
                Statement::Atomic { result, value, .. } => {
                    // What it gives back differs between invocations, whatever its value.
                    self.store(block, *result, *value);
                    self.varying.push(result.index());
                }
                Statement::If {
                    condition,
                    accept,
                    reject,
                    ..
                } => {
                    self.inner(block, *condition, accept);
                    self.inner(block, *condition, reject);
                }
                Statement::Loop { index, count, body, .. } => {
                    self.store(block, *index, *count);
                    self.inner(block, *count, body);
                }
                Statement::Emit(_)
                | Statement::Write { .. }
                | Statement::Barrier { .. }
                | Statement::SharedWrite { .. }
                | Statement::MatrixClear { .. }
                | Statement::MatrixAdd { .. }
                | Statement::MatrixWrite { .. }
                | Statement::FactorLoad { .. }
                | Statement::MatrixProduct { .. }
                | Statement::Discard { .. } => {}
            }
        }
        block
    }

    fn store(&mut self, block: usize, local: LocalId, value: ExpressionId) {
        self.stored.entry(value.index()).or_default().push(local.index());
        self.blocks[block].0.push(local.index());
    }

    fn inner(&mut self, block: usize, decides: ExpressionId, body: &[Statement]) {
        let inner = self.block(body);
        self.decided.entry(decides.index()).or_default().push(inner);
        self.blocks[block].1.push(inner);
    }
}

/// Which expressions and locals every invocation of `stage` agrees on: no local that one stores a
/// differing value into, or stores into on a path they disagree about, and no loop index whose count
/// differs. What differs is followed to what it makes differ, each thing once: a program's size is
/// its author's to choose.
pub fn uniform_locals(program: &Program, stage: Stage, reachable: &[bool], among: Among) -> (Vec<bool>, Vec<bool>) {
    let mut locals = vec![true; program.locals.len()];
    let mut uniform = uniformity(program, reachable, &locals, among);
    let mut spread = Spread::default();
    spread.block(&program.bodies[stage as usize]);

    // What each expression is computed into, and where each local is read.
    let mut computed: Vec<Vec<usize>> = vec![Vec::new(); uniform.len()];
    let mut read: Vec<Vec<usize>> = vec![Vec::new(); locals.len()];
    for (index, expression) in program.expressions.iter().enumerate() {
        if !reachable[index] {
            continue;
        }
        if let Expression::Local(local) = expression
            && let Some(reads) = read.get_mut(local.index())
        {
            reads.push(index);
        }
        for operand in expression.operands().iter() {
            if let Some(into) = computed.get_mut(operand.index()) {
                into.push(index);
            }
        }
    }

    let mut waiting: Vec<Reached> = (0..uniform.len())
        .filter(|index| !uniform[*index])
        .map(Reached::Expression)
        .chain(spread.varying.iter().copied().map(Reached::Local))
        .collect();
    let mut apart = vec![false; spread.blocks.len()];
    while let Some(reached) = waiting.pop() {
        match reached {
            Reached::Expression(index) => {
                let stored = spread.stored.get(&index).into_iter().flatten();
                let decided = spread.decided.get(&index).into_iter().flatten();
                waiting.extend(stored.copied().map(Reached::Local));
                waiting.extend(decided.copied().map(Reached::Block));
                for into in std::mem::take(&mut computed[index]) {
                    if std::mem::replace(&mut uniform[into], false) {
                        waiting.push(Reached::Expression(into));
                    }
                }
            }
            Reached::Local(index) => {
                let Some(agreed) = locals.get_mut(index) else {
                    continue;
                };
                if !std::mem::replace(agreed, false) {
                    continue;
                }
                for into in &read[index] {
                    if std::mem::replace(&mut uniform[*into], false) {
                        waiting.push(Reached::Expression(*into));
                    }
                }
            }
            Reached::Block(index) => {
                if std::mem::replace(&mut apart[index], true) {
                    continue;
                }
                let (stored, inner) = &spread.blocks[index];
                waiting.extend(stored.iter().copied().map(Reached::Local));
                waiting.extend(inner.iter().copied().map(Reached::Block));
            }
        }
    }
    (uniform, locals)
}

/// What a derivative-taking expression is called, and what to do instead where fragments may
/// disagree on the path to it; `None` for every other expression.
pub fn derivative(expression: &Expression) -> Option<(&'static str, &'static str)> {
    let sample = "sample before the shader.when or shader.loop, or sample at a level with sampleLevel";
    match expression {
        Expression::Sample { level, .. } if level.needs_derivatives() => Some((level.operation(), sample)),
        Expression::SampleCompare { level_zero: false, .. } => Some((
            "sampleCompare",
            "compare before the shader.when or shader.loop, or compare in level 0 with sampleCompareLevel",
        )),
        Expression::Call { function, .. } if function.needs_derivatives() => {
            Some((function.name(), "take it before the shader.when or shader.loop"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::build::{Site, Value};
    use crate::shader::{BinaryOperator, ProgramBuilder};

    /// What [`uniform_locals`] finds, by going over the whole program until nothing changes.
    fn slowly(program: &Program, stage: Stage, reachable: &[bool]) -> (Vec<bool>, Vec<bool>) {
        let mut locals = vec![true; program.locals.len()];
        loop {
            let uniform = uniformity(program, reachable, &locals, Among::All);
            let before = locals.clone();
            let known = |expression: ExpressionId| uniform[expression.index()];
            walk(
                &program.bodies[stage as usize],
                &known,
                &mut |statement, agreed| match statement {
                    Statement::Store { local, value, .. } => locals[local.index()] &= agreed && known(*value),
                    Statement::Loop { index, count, .. } => locals[index.index()] &= agreed && known(*count),
                    Statement::Atomic { result, .. } => locals[result.index()] = false,
                    _ => {}
                },
            );
            if locals == before {
                return (uniform, locals);
            }
        }
    }

    struct Numbers(u32);

    impl Numbers {
        fn below(&mut self, limit: usize) -> usize {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) as usize % limit
        }
    }

    /// A few statements over `vars`, some in blocks of their own.
    fn body(site: &mut Site<'_>, numbers: &mut Numbers, vars: &[LocalId], seeds: [Value; 2], depth: usize) {
        for _ in 0..=numbers.below(4) {
            let from = match numbers.below(4) {
                0 => seeds[numbers.below(2)],
                _ => site.read_local(vars[numbers.below(vars.len())]).expect("a read"),
            };
            match numbers.below(if depth == 0 { 2 } else { 4 }) {
                0 => site.store(vars[numbers.below(vars.len())], from).expect("a store"),
                1 => {
                    let other = site.read_local(vars[numbers.below(vars.len())]).expect("a read");
                    let sum = site.add(from, other).expect("a sum");
                    site.store(vars[numbers.below(vars.len())], sum).expect("a store");
                }
                2 => {
                    let limit = site.uint(3);
                    let less = site.binary(BinaryOperator::Less, from, limit).expect("a condition");
                    site.begin_if(less).expect("an if");
                    body(site, numbers, vars, seeds, depth - 1);
                    if numbers.below(2) == 0 {
                        site.begin_else().expect("an else");
                        body(site, numbers, vars, seeds, depth - 1);
                    }
                    site.end_if().expect("its end");
                }
                _ => {
                    site.begin_loop(from).expect("a loop");
                    body(site, numbers, vars, seeds, depth - 1);
                    site.end_loop().expect("its end");
                }
            }
        }
    }

    #[test]
    fn locals_are_uniform_exactly_where_a_whole_search_says() {
        let mut mixed = 0;
        for seed in 0..3000 {
            let mut numbers = Numbers(seed);
            let mut builder = ProgramBuilder::compute([4, 1, 1]);
            let mut site = builder.site();
            site.enter(Stage::Compute).expect("the stage");
            let seeds = [site.uint(2), site.builtin(Builtin::LocalInvocationIndex)];
            let vars: Vec<LocalId> = (0..6).map(|_| site.var(seeds[0]).expect("a var")).collect();
            body(&mut site, &mut numbers, &vars, seeds, 4);
            let program = builder.program();
            let reachable = vec![true; program.expressions.len()];
            let found = uniform_locals(program, Stage::Compute, &reachable, Among::All);
            assert_eq!(found, slowly(program, Stage::Compute, &reachable), "program {seed}");
            mixed += usize::from(found.1.contains(&true) && found.1.contains(&false));
        }
        assert!(mixed > 500, "{mixed} programs had locals of both kinds");
    }
}
