//! The bodies of simple functions, compiled for direct evaluation.

use ratio_ir::BinOp;

use crate::builtins;

use super::nodes::{FuncKind, NodeId, PCallee, PFunc, PKind, PPat, PStmt, PatId};
use super::program::Prepared;

/// The body of a **simple** function, compiled for the machine to evaluate directly when a
/// built-in calls it back: its parameters are plain
/// bindings or `_` without defaults, and its body is a tree of `Const`, `Local`, `Field`,
/// `Unary`, `Binary` (arithmetic, comparison, membership), `Index`, `and`, `or`, `??`, calls
/// of `const`-class pure built-ins and blocks of one expression (a function item's body).
/// Nothing in it calls a function value, makes an effect, loops, raises, makes a closure or
/// allocates beyond what those nodes make.
///
/// The ops are the general walk's transitions in its order, one each: what each charges,
/// gathers, gives back and computes is what the walk does at that point, through the same
/// functions, so the steps (and where they run out), the heap charges, the values, labels and
/// errors are the walk's, and so are the points at which it may yield.
#[derive(Debug)]
pub(crate) struct FastBody {
    /// The transitions, in evaluation order.
    pub ops: Box<[FastOp]>,
    /// The most values the evaluation holds at once.
    pub depth: u32,
    /// Whether it calls a built-in that may run on the pool (then it is evaluated directly only
    /// when the machine has no pool).
    pub offloadable: bool,
}

/// One transition of the walk over a simple body ([`FastBody`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum FastOp {
    /// A `Const` or `Local` node: its step, then its value.
    Leaf(NodeId),
    /// A node with operands, or an `and`, `or` or `??`: its step.
    Open(NodeId),
    /// An operand of the node that more operands follow: held by the node.
    Hold(NodeId),
    /// The last of the node's `n` operands: held, then all given back and the node's value
    /// made from them.
    Finish(NodeId, u32),
    /// A built-in call without arguments: its step and its value.
    Call0(NodeId),
    /// A block of one expression: its step and its statement's (its value is the
    /// expression's).
    Block(NodeId),
    /// The left side of the `and`, `or` or `??` at the node: the value when it decides
    /// alone (the evaluation goes on at op `end`), else its labels kept for the right side.
    Test(NodeId, u32),
    /// The right side of an `and`, `or` or `??`: it gets the left side's labels.
    Join,
}

/// The deepest body tree compiled for direct evaluation, and the most ops.
const FAST_DEPTH: u32 = 64;
const FAST_OPS: usize = 1024;

/// The body of function `func`, compiled, if the function is simple ([`FastBody`]).
pub(super) fn fast_body(p: &Prepared, func: &PFunc) -> Option<FastBody> {
    if !matches!(func.kind, FuncKind::Fn | FuncKind::Closure) || func.config.is_some() {
        return None;
    }
    let plain = |(pat, default): &(PatId, Option<NodeId>)| {
        default.is_none()
            && matches!(
                p.pats.get(*pat as usize),
                Some(PPat::Wild | PPat::Bind(_, None))
            )
    };
    if !func.params.iter().all(plain) {
        return None;
    }
    let mut c = FastCompiler {
        p,
        ops: Vec::new(),
        offloadable: false,
    };
    c.node(func.body, 0)?;
    // The value stack's depth along the path that evaluates every right side (a side that
    // decides alone holds no more).
    let (mut now, mut most) = (0i64, 0i64);
    for op in &c.ops {
        now += match op {
            FastOp::Leaf(_) | FastOp::Call0(_) => 1,
            FastOp::Finish(_, n) => 1 - i64::from(*n),
            FastOp::Test(..) => -1,
            FastOp::Open(_) | FastOp::Hold(_) | FastOp::Join | FastOp::Block(_) => 0,
        };
        most = most.max(now);
    }
    (now == 1).then(|| FastBody {
        ops: c.ops.into_boxed_slice(),
        depth: u32::try_from(most).unwrap_or(u32::MAX),
        offloadable: c.offloadable,
    })
}

struct FastCompiler<'a> {
    p: &'a Prepared,
    ops: Vec<FastOp>,
    offloadable: bool,
}

impl FastCompiler<'_> {
    fn push(&mut self, op: FastOp) -> Option<()> {
        (self.ops.len() < FAST_OPS).then(|| self.ops.push(op))
    }

    /// A node and its operands in order: each held, the last one finishing the node.
    fn operands(&mut self, node: NodeId, kids: &[NodeId], depth: u32) -> Option<()> {
        self.push(FastOp::Open(node))?;
        let n = u32::try_from(kids.len()).ok()?;
        for (i, kid) in kids.iter().enumerate() {
            self.node(*kid, depth + 1)?;
            if i + 1 < kids.len() {
                self.push(FastOp::Hold(node))?;
            } else {
                self.push(FastOp::Finish(node, n))?;
            }
        }
        Some(())
    }

    fn node(&mut self, node: NodeId, depth: u32) -> Option<()> {
        if depth > FAST_DEPTH {
            return None;
        }
        match &self.p.nodes.get(node as usize)?.kind {
            PKind::Const(_) | PKind::Local(_) => self.push(FastOp::Leaf(node)),
            PKind::Block(stmts) => match &**stmts {
                [PStmt::Expr(x)] => {
                    self.push(FastOp::Block(node))?;
                    self.node(*x, depth + 1)
                }
                _ => None,
            },
            PKind::Unary(_, x) | PKind::Field(x, _) => self.operands(node, &[*x], depth),
            PKind::Binary(op, a, b) if fast_binary(*op) => self.operands(node, &[*a, *b], depth),
            PKind::Index(a, b) => self.operands(node, &[*a, *b], depth),
            PKind::Call {
                callee: PCallee::Builtin(b),
                args,
                config: None,
                ..
            } => {
                let builtin = builtins::BUILTINS.get(*b as usize)?;
                if builtin.class != builtins::Class::Const
                    || !matches!(builtin.imp, builtins::Imp::Pure(_))
                {
                    return None;
                }
                self.offloadable |= builtin.offloadable();
                if args.is_empty() {
                    self.push(FastOp::Call0(node))
                } else {
                    self.operands(node, args, depth)
                }
            }
            PKind::And(a, b) | PKind::Or(a, b) | PKind::Coalesce(a, b) => {
                self.push(FastOp::Open(node))?;
                self.node(*a, depth + 1)?;
                let test = self.ops.len();
                self.push(FastOp::Test(node, 0))?;
                self.node(*b, depth + 1)?;
                self.push(FastOp::Join)?;
                let end = u32::try_from(self.ops.len()).ok()?;
                self.ops[test] = FastOp::Test(node, end);
                Some(())
            }
            _ => None,
        }
    }
}

/// The binary operators a simple body may use: arithmetic, comparison and membership (a range
/// allocates one).
fn fast_binary(op: BinOp) -> bool {
    !matches!(op, BinOp::Range | BinOp::RangeInclusive)
}
