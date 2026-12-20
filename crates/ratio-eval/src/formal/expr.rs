//! The `expr` evaluator (chapter 06, `formal.eval`): the grammar of a formal arithmetic object,
//! its checks, and its exact evaluation over `i128` rationals.
//!
//! The three steps of the evaluation seam (chapter 06, "Formal objects"): [`parse`] turns the
//! object's text into a checked tree (names, functions, types, the literal policy and the
//! triviality check), [`charge_parse`] and [`charge_eval`] say what the work costs before it is
//! done, and [`eval`] runs the tree and converts the result to the type asked for. Everything is
//! a pure function of the object text, the operand values and the options.

use std::cmp::Ordering;

use super::operands::{Operand, OperandSet};
use super::rational::{Rat, Refused};
use super::{Code, FormalError};

/// The most nodes an object may have.
pub(crate) const MAX_NODES: usize = 512;
/// The deepest nesting an object may have (the object itself is level 1).
pub(crate) const MAX_DEPTH: usize = 64;
/// The longest object, in characters, when no option says otherwise.
pub(crate) const DEFAULT_MAX_CHARS: usize = 4_000;
/// The largest magnitude of an exponent.
const MAX_EXPONENT: i128 = 64;
/// The most errors one check reports.
const MAX_ERRORS: usize = 16;

/// Which numbers a model may write in its own object (`FormalOpts.literals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "`think.formalise` builds the policy of a model's object"
    )
)]
pub(crate) enum Literals {
    Small,
    Listed,
    Nothing,
}

/// The literal policy of a model's object: its numbers are limited, `true` and `false` refused.
#[derive(Clone, Debug)]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "`think.formalise` builds the policy of a model's object"
    )
)]
pub(crate) struct Stated {
    pub literals: Literals,
    pub consts: Vec<f64>,
}

/// How an object is checked.
#[derive(Clone, Debug)]
pub(crate) struct Policy {
    /// `Some` for a model's object; `None` for the program's own (no literal policy).
    pub stated: Option<Stated>,
    pub max_chars: usize,
}

impl Policy {
    /// The program's own object: no literal policy, the default bound.
    pub(crate) fn program() -> Policy {
        Policy {
            stated: None,
            max_chars: DEFAULT_MAX_CHARS,
        }
    }
}

/// What an object's value is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ty {
    Num,
    Bool,
    List,
}

impl Ty {
    fn name(self) -> &'static str {
        match self {
            Ty::Num => "a number",
            Ty::Bool => "a boolean",
            Ty::List => "a list",
        }
    }
}

/// The type a call asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Want {
    Int,
    Float,
    Bool,
}

/// The converted result, and the exact rational it came from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Evaluated {
    pub value: Out,
    pub exact: Option<Rat>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Out {
    Int(i64),
    Float(f64),
    Bool(bool),
}

// ---- the tree ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Pow,
}

impl Op {
    fn text(self) -> &'static str {
        match self {
            Op::Or => "or",
            Op::And => "and",
            Op::Eq => "==",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::Add => "+",
            Op::Sub => "-",
            Op::Mul => "*",
            Op::Div => "/",
            Op::Pow => "^",
        }
    }
}

#[derive(Debug)]
enum Kind {
    Num(Rat),
    Bool(bool),
    Name(String),
    Neg(Box<Node>),
    Not(Box<Node>),
    Bin(Op, Box<Node>, Box<Node>),
    Call(String, Vec<Node>),
    If(Box<Node>, Box<Node>, Box<Node>),
}

#[derive(Debug)]
struct Node {
    kind: Kind,
    start: usize,
    end: usize,
}

/// A checked object: its tree, its size, and the operand names it uses.
#[derive(Debug)]
pub(crate) struct Parsed {
    root: Node,
    nodes: usize,
    used: Vec<String>,
    /// The list elements the object's list calls read, each call counting its whole list.
    reads: u64,
}

impl Parsed {
    pub(crate) fn nodes(&self) -> usize {
        self.nodes
    }

    /// The operand names the object refers to, in first-use order.
    pub(crate) fn used(&self) -> &[String] {
        &self.used
    }
}

// ---- charges (chapter 06, "Budgets and step charges") ----

/// The steps the parse costs, before it runs: `1 + ⌈L / 16⌉` over the object's `L` bytes.
pub(crate) fn charge_parse(bytes: usize) -> u64 {
    1 + (bytes as u64).div_ceil(16)
}

/// The steps the evaluation costs, before it runs: `4 × nodes + E` over the list elements read.
pub(crate) fn charge_eval(parsed: &Parsed) -> u64 {
    (4 * parsed.nodes as u64).saturating_add(parsed.reads)
}

// ---- errors ----

fn err(code: Code, message: impl Into<String>, start: usize, end: usize) -> FormalError {
    FormalError {
        code,
        message: message.into(),
        start: Some(start),
        end: Some(end),
        name: None,
    }
}

fn named(code: Code, message: impl Into<String>, node: &Node, name: &str) -> FormalError {
    FormalError {
        name: Some(name.to_owned()),
        ..err(code, message, node.start, node.end)
    }
}

// ---- the lexer ----

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Num(String, String),
    Name(String),
    Sym(&'static str),
    End,
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    start: usize,
    end: usize,
}

/// The number that starts at `start`, with its decimal point and fraction.
fn lex_number(chars: &[char], start: usize) -> Result<Token, FormalError> {
    let mut i = start;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    let int: String = chars[start..i].iter().collect();
    let mut frac = String::new();
    if i < chars.len() && chars[i] == '.' {
        let from = i + 1;
        let mut j = from;
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
        }
        if j == from {
            return Err(err(
                Code::Syntax,
                "a number needs digits after its decimal point",
                start,
                i + 1,
            ));
        }
        frac = chars[from..j].iter().collect();
        i = j;
    }
    Ok(Token {
        tok: Tok::Num(int, frac),
        start,
        end: i,
    })
}

/// The symbol that starts at `start`, whose first character is `c`.
fn lex_symbol(chars: &[char], start: usize, c: char) -> Result<Token, FormalError> {
    let next = chars.get(start + 1).copied();
    let (sym, len): (&'static str, usize) = match (c, next) {
        ('=', Some('=')) => ("==", 2),
        ('!', Some('=')) => ("!=", 2),
        ('<', Some('=')) => ("<=", 2),
        ('>', Some('=')) => (">=", 2),
        ('<', _) => ("<", 1),
        ('>', _) => (">", 1),
        ('+', _) => ("+", 1),
        ('-', _) => ("-", 1),
        ('*', _) => ("*", 1),
        ('/', _) => ("/", 1),
        ('^', _) => ("^", 1),
        ('(', _) => ("(", 1),
        (')', _) => (")", 1),
        (',', _) => (",", 1),
        _ => {
            return Err(err(
                Code::Syntax,
                format!("unexpected character `{c}`"),
                start,
                start + 1,
            ));
        }
    };
    Ok(Token {
        tok: Tok::Sym(sym),
        start,
        end: start + len,
    })
}

fn lex(chars: &[char]) -> Result<Vec<Token>, FormalError> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let token = if c.is_ascii_digit() {
            lex_number(chars, i)?
        } else if c.is_ascii_alphabetic() || c == '_' {
            let len = chars[i..]
                .iter()
                .take_while(|x| x.is_ascii_alphanumeric() || **x == '_')
                .count();
            Token {
                tok: Tok::Name(chars[i..i + len].iter().collect()),
                start: i,
                end: i + len,
            }
        } else {
            lex_symbol(chars, i, c)?
        };
        i = token.end;
        out.push(token);
    }
    out.push(Token {
        tok: Tok::End,
        start: chars.len(),
        end: chars.len(),
    });
    Ok(out)
}

// ---- the parser ----

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    nodes: usize,
    depth: usize,
}

type PResult = Result<Node, FormalError>;

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.pos]
    }

    fn is_sym(&self, s: &str) -> bool {
        matches!(&self.peek().tok, Tok::Sym(x) if *x == s)
    }

    fn is_word(&self, w: &str) -> bool {
        matches!(&self.peek().tok, Tok::Name(x) if x == w)
    }

    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn unexpected(&self, want: &str) -> FormalError {
        let t = self.peek();
        let found = match &t.tok {
            Tok::End => "the end of the object".to_owned(),
            Tok::Num(i, f) if f.is_empty() => format!("`{i}`"),
            Tok::Num(i, f) => format!("`{i}.{f}`"),
            Tok::Name(n) => format!("`{n}`"),
            Tok::Sym(s) => format!("`{s}`"),
        };
        err(
            Code::Syntax,
            format!("expected {want}, found {found}"),
            t.start,
            t.end.max(t.start),
        )
    }

    fn expect_sym(&mut self, s: &str) -> Result<Token, FormalError> {
        if self.is_sym(s) {
            Ok(self.bump())
        } else {
            Err(self.unexpected(&format!("`{s}`")))
        }
    }

    fn expect_word(&mut self, w: &str) -> Result<Token, FormalError> {
        if self.is_word(w) {
            Ok(self.bump())
        } else {
            Err(self.unexpected(&format!("`{w}`")))
        }
    }

    fn node(&mut self, kind: Kind, start: usize, end: usize) -> PResult {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err(err(
                Code::TooLarge,
                format!("the object has more than {MAX_NODES} nodes"),
                start,
                end,
            ));
        }
        Ok(Node { kind, start, end })
    }

    fn enter(&mut self) -> Result<(), FormalError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            let t = self.peek();
            return Err(err(
                Code::TooLarge,
                format!("the object is nested more than {MAX_DEPTH} deep"),
                t.start,
                t.end.max(t.start),
            ));
        }
        Ok(())
    }

    // expr = "if" expr "then" expr "else" expr | or
    fn expr(&mut self) -> PResult {
        self.enter()?;
        let out = if self.is_word("if") {
            let kw = self.bump();
            let c = self.expr()?;
            self.expect_word("then")?;
            let a = self.expr()?;
            self.expect_word("else")?;
            let b = self.expr()?;
            let end = b.end;
            self.node(
                Kind::If(Box::new(c), Box::new(a), Box::new(b)),
                kw.start,
                end,
            )?
        } else {
            self.or()?
        };
        self.depth -= 1;
        Ok(out)
    }

    fn binary_chain(
        &mut self,
        first: fn(&mut Parser) -> PResult,
        ops: &[(&str, Op)],
        word_ops: bool,
    ) -> PResult {
        let mut left = first(self)?;
        loop {
            let found = ops.iter().find(|(s, _)| {
                if word_ops {
                    self.is_word(s)
                } else {
                    self.is_sym(s)
                }
            });
            let Some(&(_, op)) = found else {
                return Ok(left);
            };
            self.bump();
            let right = first(self)?;
            let (start, end) = (left.start, right.end);
            left = self.node(Kind::Bin(op, Box::new(left), Box::new(right)), start, end)?;
        }
    }

    fn or(&mut self) -> PResult {
        self.binary_chain(Parser::and, &[("or", Op::Or)], true)
    }

    fn and(&mut self) -> PResult {
        self.binary_chain(Parser::not, &[("and", Op::And)], true)
    }

    // not = [ "not" ] cmp
    fn not(&mut self) -> PResult {
        if self.is_word("not") {
            let kw = self.bump();
            let c = self.cmp()?;
            let end = c.end;
            return self.node(Kind::Not(Box::new(c)), kw.start, end);
        }
        self.cmp()
    }

    // cmp = sum [ ( "==" | "!=" | "<" | "<=" | ">" | ">=" ) sum ]
    fn cmp(&mut self) -> PResult {
        let left = self.sum()?;
        let ops = [
            ("==", Op::Eq),
            ("!=", Op::Ne),
            ("<=", Op::Le),
            (">=", Op::Ge),
            ("<", Op::Lt),
            (">", Op::Gt),
        ];
        let Some(&(_, op)) = ops.iter().find(|(s, _)| self.is_sym(s)) else {
            return Ok(left);
        };
        self.bump();
        let right = self.sum()?;
        let (start, end) = (left.start, right.end);
        self.node(Kind::Bin(op, Box::new(left), Box::new(right)), start, end)
    }

    fn sum(&mut self) -> PResult {
        self.binary_chain(Parser::prod, &[("+", Op::Add), ("-", Op::Sub)], false)
    }

    fn prod(&mut self) -> PResult {
        self.binary_chain(Parser::unary, &[("*", Op::Mul), ("/", Op::Div)], false)
    }

    // unary = [ "-" ] pow
    fn unary(&mut self) -> PResult {
        if self.is_sym("-") {
            let m = self.bump();
            let p = self.pow()?;
            let end = p.end;
            return self.node(Kind::Neg(Box::new(p)), m.start, end);
        }
        self.pow()
    }

    // pow = atom [ "^" unary ]
    fn pow(&mut self) -> PResult {
        let base = self.atom()?;
        if self.is_sym("^") {
            self.bump();
            self.enter()?;
            let e = self.unary()?;
            self.depth -= 1;
            let (start, end) = (base.start, e.end);
            return self.node(Kind::Bin(Op::Pow, Box::new(base), Box::new(e)), start, end);
        }
        Ok(base)
    }

    // atom = number | "true" | "false" | name | name "(" [ expr { "," expr } ] ")" | "(" expr ")"
    fn atom(&mut self) -> PResult {
        let t = self.peek().clone();
        match t.tok {
            Tok::Num(int, frac) => {
                self.bump();
                let Some(v) = Rat::from_decimal(&int, &frac) else {
                    return Err(err(
                        Code::TooLarge,
                        "a number written here does not fit the exact rational range",
                        t.start,
                        t.end,
                    ));
                };
                self.node(Kind::Num(v), t.start, t.end)
            }
            Tok::Name(n) if matches!(n.as_str(), "true" | "false") => {
                self.bump();
                self.node(Kind::Bool(n == "true"), t.start, t.end)
            }
            Tok::Name(n) if is_keyword(&n) => Err(self.unexpected("an expression")),
            Tok::Name(n) => {
                self.bump();
                if self.is_sym("(") {
                    self.bump();
                    let mut args = Vec::new();
                    if !self.is_sym(")") {
                        args.push(self.expr()?);
                        while self.is_sym(",") {
                            self.bump();
                            args.push(self.expr()?);
                        }
                    }
                    let close = self.expect_sym(")")?;
                    return self.node(Kind::Call(n, args), t.start, close.end);
                }
                self.node(Kind::Name(n), t.start, t.end)
            }
            Tok::Sym("(") => {
                self.bump();
                let inner = self.expr()?;
                let close = self.expect_sym(")")?;
                // The parentheses are part of the node's span, not a node of their own.
                Ok(Node {
                    start: t.start,
                    end: close.end,
                    ..inner
                })
            }
            _ => Err(self.unexpected("an expression")),
        }
    }
}

fn is_keyword(n: &str) -> bool {
    matches!(
        n,
        "if" | "then" | "else" | "or" | "and" | "not" | "true" | "false"
    )
}

// ---- checks ----

const FUNCTIONS: [&str; 9] = [
    "abs", "min", "max", "floor", "ceil", "round", "clamp", "sum", "mean",
];

fn is_function(n: &str) -> bool {
    FUNCTIONS.contains(&n) || n == "count"
}

struct Checker<'a> {
    operands: &'a OperandSet,
    policy: &'a Policy,
    errors: Vec<FormalError>,
    used: Vec<String>,
    reads: u64,
}

impl Checker<'_> {
    fn report(&mut self, e: FormalError) {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(e);
        }
    }

    /// The node's type, or `None` when an error was reported for it.
    fn ty(&mut self, n: &Node) -> Option<Ty> {
        match &n.kind {
            Kind::Num(v) => {
                self.check_number(*v, n);
                Some(Ty::Num)
            }
            Kind::Bool(_) => {
                if self.policy.stated.is_some() {
                    self.report(err(
                        Code::StatedLiteral,
                        "`true` and `false` cannot be written here: compare the operands instead",
                        n.start,
                        n.end,
                    ));
                }
                Some(Ty::Bool)
            }
            Kind::Name(name) => self.name_ty(n, name),
            Kind::Neg(x) => {
                let t = self.ty(x)?;
                self.want(t, Ty::Num, x, "`-`").map(|()| Ty::Num)
            }
            Kind::Not(x) => {
                let t = self.ty(x)?;
                self.want(t, Ty::Bool, x, "`not`").map(|()| Ty::Bool)
            }
            Kind::Bin(op, a, b) => self.binary(*op, a, b),
            Kind::If(c, a, b) => self.if_ty(n, (c, a, b)),
            Kind::Call(name, args) => self.call(n, name, args),
        }
    }

    /// The type of the operand `name`, which is recorded as used; `None` when there is none.
    fn name_ty(&mut self, n: &Node, name: &str) -> Option<Ty> {
        let Some(op) = self.operands.get(name) else {
            self.report(named(
                Code::UnknownName,
                format!("`{name}` is not an operand"),
                n,
                name,
            ));
            return None;
        };
        if !self.used.iter().any(|u| u == name) {
            self.used.push(name.to_owned());
        }
        Some(match op {
            Operand::Num(_) => Ty::Num,
            Operand::Bool(_) => Ty::Bool,
            Operand::List(_) => Ty::List,
        })
    }

    /// The type of `if c then a else b`: both branches the same scalar type.
    fn if_ty(&mut self, n: &Node, (c, a, b): (&Node, &Node, &Node)) -> Option<Ty> {
        let (tc, ta, tb) = (self.ty(c), self.ty(a), self.ty(b));
        if let Some(tc) = tc {
            let _ = self.want(tc, Ty::Bool, c, "`if`");
        }
        let (ta, tb) = (ta?, tb?);
        if ta == Ty::List {
            self.list_misuse(a);
            return None;
        }
        if ta != tb {
            self.report(err(
                Code::OperandType,
                format!(
                    "the branches of `if` differ: {} and {}",
                    ta.name(),
                    tb.name()
                ),
                n.start,
                n.end,
            ));
            return None;
        }
        Some(ta)
    }

    fn check_number(&mut self, v: Rat, n: &Node) {
        let Some(stated) = &self.policy.stated else {
            return;
        };
        let small = [0i128, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 100, 1000]
            .iter()
            .any(|k| v.numer() == *k && v.is_integer());
        let listed = v
            .to_f64()
            .is_some_and(|f| stated.consts.iter().any(|c| c.to_bits() == f.to_bits()));
        let allowed = match stated.literals {
            Literals::Small => small || listed,
            Literals::Listed => listed,
            Literals::Nothing => false,
        };
        if !allowed {
            self.report(err(
                Code::StatedLiteral,
                "this number is not allowed here: bind it as an operand from the evidence",
                n.start,
                n.end,
            ));
        }
    }

    fn want(&mut self, got: Ty, want: Ty, at: &Node, what: &str) -> Option<()> {
        if got == want {
            return Some(());
        }
        if got == Ty::List {
            self.list_misuse(at);
            return None;
        }
        self.report(err(
            Code::OperandType,
            format!("{what} needs {}, found {}", want.name(), got.name()),
            at.start,
            at.end,
        ));
        None
    }

    fn list_misuse(&mut self, at: &Node) {
        self.report(err(
            Code::OperandType,
            "a list can only be the argument of `sum`, `mean`, `count`, `min` or `max`",
            at.start,
            at.end,
        ));
    }

    fn binary(&mut self, op: Op, a: &Node, b: &Node) -> Option<Ty> {
        let (ta, tb) = (self.ty(a), self.ty(b));
        let (ta, tb) = (ta?, tb?);
        let what = format!("`{}`", op.text());
        match op {
            Op::Or | Op::And => {
                let x = self.want(ta, Ty::Bool, a, &what);
                let y = self.want(tb, Ty::Bool, b, &what);
                x.and(y).map(|()| Ty::Bool)
            }
            Op::Eq | Op::Ne if ta == Ty::Bool && tb == Ty::Bool => Some(Ty::Bool),
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                let x = self.want(ta, Ty::Num, a, &what);
                let y = self.want(tb, Ty::Num, b, &what);
                x.and(y).map(|()| Ty::Bool)
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Pow => {
                let x = self.want(ta, Ty::Num, a, &what);
                let y = self.want(tb, Ty::Num, b, &what);
                x.and(y).map(|()| Ty::Num)
            }
        }
    }

    fn call(&mut self, n: &Node, name: &str, args: &[Node]) -> Option<Ty> {
        if !is_function(name) {
            for a in args {
                let _ = self.ty(a);
            }
            self.report(named(
                Code::UnknownFunction,
                format!("`{name}` is not a function"),
                n,
                name,
            ));
            return None;
        }
        let tys: Vec<Option<Ty>> = args.iter().map(|a| self.ty(a)).collect();
        let arity = |this: &mut Self, ok: bool, text: &str| -> bool {
            if !ok {
                this.report(err(
                    Code::OperandType,
                    format!("`{name}` takes {text}, found {}", args.len()),
                    n.start,
                    n.end,
                ));
            }
            ok
        };
        let nums = |this: &mut Self| -> Option<()> {
            let mut ok = Some(());
            for (a, t) in args.iter().zip(&tys) {
                match t {
                    Some(t) => {
                        if this.want(*t, Ty::Num, a, &format!("`{name}`")).is_none() {
                            ok = None;
                        }
                    }
                    None => ok = None,
                }
            }
            ok
        };
        match name {
            "abs" | "floor" | "ceil" => (arity(self, args.len() == 1, "one argument")
                && nums(self).is_some())
            .then_some(Ty::Num),
            "round" => (arity(
                self,
                args.len() == 2,
                "two arguments (a number and its digits)",
            ) && nums(self).is_some())
            .then_some(Ty::Num),
            "clamp" => (arity(self, args.len() == 3, "three arguments") && nums(self).is_some())
                .then_some(Ty::Num),
            "min" | "max" => {
                if args.len() == 1 {
                    return self.list_arg(n, name, args, &tys);
                }
                (arity(self, args.len() >= 2, "a list or two or more numbers")
                    && nums(self).is_some())
                .then_some(Ty::Num)
            }
            _ => {
                // sum, mean, count
                if !arity(self, args.len() == 1, "one list") {
                    return None;
                }
                self.list_arg(n, name, args, &tys)
            }
        }
    }

    fn list_arg(&mut self, n: &Node, name: &str, args: &[Node], tys: &[Option<Ty>]) -> Option<Ty> {
        match tys[0]? {
            Ty::List => {
                if let Kind::Name(nm) = &args[0].kind
                    && let Some(Operand::List(xs)) = self.operands.get(nm)
                {
                    self.reads += xs.len() as u64;
                }
                Some(Ty::Num)
            }
            // `min(x)` and `max(x)` of one number are the number's own.
            Ty::Num if matches!(name, "min" | "max") => {
                self.report(err(
                    Code::OperandType,
                    format!("`{name}` of one argument needs a list"),
                    n.start,
                    n.end,
                ));
                None
            }
            t => {
                self.report(err(
                    Code::OperandType,
                    format!("`{name}` needs a list, found {}", t.name()),
                    args[0].start,
                    args[0].end,
                ));
                None
            }
        }
    }
}

/// Parses and checks `object` against the operands: the syntax, the bounds, every name and
/// function, the types, the literal policy and the triviality check.
pub(crate) fn parse(
    object: &str,
    operands: &OperandSet,
    policy: &Policy,
) -> Result<Parsed, Vec<FormalError>> {
    let chars: Vec<char> = object.chars().collect();
    if chars.len() > policy.max_chars {
        return Err(vec![err(
            Code::TooLarge,
            format!("the object is longer than {} characters", policy.max_chars),
            policy.max_chars,
            chars.len(),
        )]);
    }
    let toks = lex(&chars).map_err(|e| vec![e])?;
    let mut parser = Parser {
        toks,
        pos: 0,
        nodes: 0,
        depth: 0,
    };
    let root = parser.expr().map_err(|e| vec![e])?;
    if !matches!(parser.peek().tok, Tok::End) {
        return Err(vec![
            parser.unexpected("an operator or the end of the object"),
        ]);
    }
    let mut checker = Checker {
        operands,
        policy,
        errors: Vec::new(),
        used: Vec::new(),
        reads: 0,
    };
    let ty = checker.ty(&root);
    if checker.errors.is_empty() && operands.len() > 0 && checker.used.is_empty() {
        checker.report(err(
            Code::NoOperand,
            "the object names no operand, so it computes nothing from the evidence",
            0,
            chars.len(),
        ));
    }
    match ty {
        Some(ty) if checker.errors.is_empty() => {
            if ty == Ty::List {
                checker.list_misuse(&root);
                return Err(checker.errors);
            }
            Ok(Parsed {
                root,
                nodes: parser.nodes,
                used: checker.used,
                reads: checker.reads,
            })
        }
        _ => Err(checker.errors),
    }
}

// ---- evaluation ----

#[derive(Clone, Copy, Debug)]
enum Val {
    Num(Rat),
    Bool(bool),
}

struct Machine<'a> {
    operands: &'a OperandSet,
}

fn refused(r: Refused, what: &str, n: &Node) -> FormalError {
    let message = match r {
        Refused::Overflow => {
            format!("`{what}` leaves the exact range (a numerator or denominator past 127 bits)")
        }
        Refused::DivisionByZero => format!("division by zero in `{what}`"),
    };
    err(Code::Evaluation, message, n.start, n.end)
}

impl Machine<'_> {
    fn num(&self, n: &Node) -> Result<Rat, FormalError> {
        match self.eval(n)? {
            Val::Num(r) => Ok(r),
            Val::Bool(_) => Err(err(
                Code::Evaluation,
                "a boolean where a number was needed",
                n.start,
                n.end,
            )),
        }
    }

    fn boolean(&self, n: &Node) -> Result<bool, FormalError> {
        match self.eval(n)? {
            Val::Bool(b) => Ok(b),
            Val::Num(_) => Err(err(
                Code::Evaluation,
                "a number where a boolean was needed",
                n.start,
                n.end,
            )),
        }
    }

    fn eval(&self, n: &Node) -> Result<Val, FormalError> {
        match &n.kind {
            Kind::Num(v) => Ok(Val::Num(*v)),
            Kind::Bool(b) => Ok(Val::Bool(*b)),
            Kind::Name(name) => match self.operands.get(name) {
                Some(Operand::Num(v)) => Ok(Val::Num(*v)),
                Some(Operand::Bool(b)) => Ok(Val::Bool(*b)),
                _ => Err(err(Code::Evaluation, "not a value", n.start, n.end)),
            },
            Kind::Neg(x) => Ok(Val::Num(self.num(x)?.neg())),
            Kind::Not(x) => Ok(Val::Bool(!self.boolean(x)?)),
            Kind::If(c, a, b) => {
                if self.boolean(c)? {
                    self.eval(a)
                } else {
                    self.eval(b)
                }
            }
            Kind::Bin(op, a, b) => {
                if matches!(op, Op::Add | Op::Sub | Op::Mul | Op::Div | Op::And | Op::Or) {
                    self.chain(n)
                } else {
                    self.binary(*op, a, b, n)
                }
            }
            Kind::Call(name, args) => self.call(name, args, n).map(Val::Num),
        }
    }

    /// A left-leaning run of `+ - * /` or `and`/`or`, read from its leftmost operand outward, so
    /// that a long sum is no deeper in the machine than it is long on the page.
    fn chain(&self, top: &Node) -> Result<Val, FormalError> {
        let chainable =
            |o: Op| matches!(o, Op::Add | Op::Sub | Op::Mul | Op::Div | Op::And | Op::Or);
        let mut spine: Vec<(Op, &Node, &Node)> = Vec::new();
        let mut cur = top;
        while let Kind::Bin(op, l, r) = &cur.kind {
            if !chainable(*op) {
                break;
            }
            spine.push((*op, r, cur));
            cur = l;
        }
        let mut acc = self.eval(cur)?;
        for (op, r, node) in spine.into_iter().rev() {
            acc = match (op, acc) {
                (Op::And, Val::Bool(x)) => Val::Bool(x && self.boolean(r)?),
                (Op::Or, Val::Bool(x)) => Val::Bool(x || self.boolean(r)?),
                (_, Val::Num(x)) => {
                    let y = self.num(r)?;
                    let v = match op {
                        Op::Add => x.add(y),
                        Op::Sub => x.sub(y),
                        Op::Mul => x.mul(y),
                        _ => x.div(y),
                    };
                    Val::Num(v.map_err(|e| refused(e, op.text(), node))?)
                }
                _ => {
                    return Err(err(
                        Code::Evaluation,
                        "operands of different types",
                        node.start,
                        node.end,
                    ));
                }
            };
        }
        Ok(acc)
    }

    fn binary(&self, op: Op, a: &Node, b: &Node, n: &Node) -> Result<Val, FormalError> {
        match op {
            // Short-circuit: the right side is read only when the left leaves it open.
            Op::Or => Ok(Val::Bool(self.boolean(a)? || self.boolean(b)?)),
            Op::And => Ok(Val::Bool(self.boolean(a)? && self.boolean(b)?)),
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                let (x, y) = (self.eval(a)?, self.eval(b)?);
                let ord = match (x, y) {
                    (Val::Num(x), Val::Num(y)) => x.cmp(y),
                    (Val::Bool(x), Val::Bool(y)) => x.cmp(&y),
                    _ => {
                        return Err(err(
                            Code::Evaluation,
                            "operands of different types",
                            n.start,
                            n.end,
                        ));
                    }
                };
                Ok(Val::Bool(match op {
                    Op::Eq => ord == Ordering::Equal,
                    Op::Ne => ord != Ordering::Equal,
                    Op::Lt => ord == Ordering::Less,
                    Op::Le => ord != Ordering::Greater,
                    Op::Gt => ord == Ordering::Greater,
                    _ => ord != Ordering::Less,
                }))
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div => {
                let (x, y) = (self.num(a)?, self.num(b)?);
                let r = match op {
                    Op::Add => x.add(y),
                    Op::Sub => x.sub(y),
                    Op::Mul => x.mul(y),
                    _ => x.div(y),
                };
                r.map(Val::Num).map_err(|e| refused(e, op.text(), n))
            }
            Op::Pow => {
                let (x, e) = (self.num(a)?, self.num(b)?);
                let Some(e) = e.to_i64().filter(|e| i128::from(*e).abs() <= MAX_EXPONENT) else {
                    return Err(err(
                        Code::Evaluation,
                        format!(
                            "an exponent must be an integer of magnitude at most {MAX_EXPONENT}"
                        ),
                        b.start,
                        b.end,
                    ));
                };
                let e = i32::try_from(e).unwrap_or(0);
                x.pow(e).map(Val::Num).map_err(|r| refused(r, "^", n))
            }
        }
    }

    /// The elements a list-taking call reads.
    fn list(&self, a: &Node) -> Vec<Rat> {
        match &a.kind {
            Kind::Name(name) => match self.operands.get(name) {
                Some(Operand::List(xs)) => xs.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    fn call(&self, name: &str, args: &[Node], n: &Node) -> Result<Rat, FormalError> {
        let fold = |r: Result<Rat, Refused>| r.map_err(|e| refused(e, name, n));
        match name {
            "abs" => Ok(self.num(&args[0])?.abs()),
            "floor" => Ok(self.num(&args[0])?.floor()),
            "ceil" => Ok(self.num(&args[0])?.ceil()),
            "round" => {
                let x = self.num(&args[0])?;
                let digits = self.round_digits(&args[1])?;
                fold(x.round_to(digits))
            }
            "clamp" => self.clamp(args, n),
            "min" | "max" => self.extremum(name, args, n),
            "count" => {
                let len = self.list(&args[0]).len();
                Ok(Rat::from_i64(i64::try_from(len).unwrap_or(i64::MAX)))
            }
            // sum, mean
            _ => self.sum_or_mean(name, args, n),
        }
    }

    /// The digits argument of `round`: an integer from -38 to 38.
    fn round_digits(&self, arg: &Node) -> Result<i32, FormalError> {
        let digits = self.num(arg)?;
        digits
            .to_i64()
            .and_then(|d| i32::try_from(d).ok())
            .filter(|d| d.abs() <= 38)
            .ok_or_else(|| {
                err(
                    Code::Evaluation,
                    "the digits of `round` must be an integer from -38 to 38",
                    arg.start,
                    arg.end,
                )
            })
    }

    fn clamp(&self, args: &[Node], n: &Node) -> Result<Rat, FormalError> {
        let (x, lo, hi) = (
            self.num(&args[0])?,
            self.num(&args[1])?,
            self.num(&args[2])?,
        );
        if lo.cmp(hi) == Ordering::Greater {
            return Err(err(
                Code::Evaluation,
                "the lower bound of `clamp` is above its upper bound",
                n.start,
                n.end,
            ));
        }
        Ok(if x.cmp(lo) == Ordering::Less {
            lo
        } else if x.cmp(hi) == Ordering::Greater {
            hi
        } else {
            x
        })
    }

    /// `min` or `max` of a list or of the arguments.
    fn extremum(&self, name: &str, args: &[Node], n: &Node) -> Result<Rat, FormalError> {
        let xs = if args.len() == 1 {
            self.list(&args[0])
        } else {
            args.iter().map(|a| self.num(a)).collect::<Result<_, _>>()?
        };
        let want = if name == "min" {
            Ordering::Less
        } else {
            Ordering::Greater
        };
        let mut it = xs.into_iter();
        let Some(mut best) = it.next() else {
            return Err(err(
                Code::Evaluation,
                format!("`{name}` of an empty list"),
                n.start,
                n.end,
            ));
        };
        for x in it {
            if x.cmp(best) == want {
                best = x;
            }
        }
        Ok(best)
    }

    /// `sum` or `mean` of a list.
    fn sum_or_mean(&self, name: &str, args: &[Node], n: &Node) -> Result<Rat, FormalError> {
        let fold = |r: Result<Rat, Refused>| r.map_err(|e| refused(e, name, n));
        let xs = self.list(&args[0]);
        let mut total = Rat::ZERO;
        for x in &xs {
            total = fold(total.add(*x))?;
        }
        if name == "sum" {
            return Ok(total);
        }
        if xs.is_empty() {
            return Err(err(
                Code::Evaluation,
                "`mean` of an empty list",
                n.start,
                n.end,
            ));
        }
        let len = Rat::from_i64(i64::try_from(xs.len()).unwrap_or(i64::MAX));
        fold(total.div(len))
    }
}

/// Runs a checked object over the operands and converts the result to `want`.
pub(crate) fn eval(
    parsed: &Parsed,
    operands: &OperandSet,
    want: Want,
) -> Result<Evaluated, Vec<FormalError>> {
    let root = &parsed.root;
    let mismatch = |what: &str| {
        vec![err(
            Code::ResultType,
            format!("the object's value is {what}, which cannot be this call's result type"),
            root.start,
            root.end,
        )]
    };
    let val = Machine { operands }.eval(root).map_err(|e| vec![e])?;
    match (val, want) {
        (Val::Bool(b), Want::Bool) => Ok(Evaluated {
            value: Out::Bool(b),
            exact: None,
        }),
        (Val::Bool(_), _) => Err(mismatch(Ty::Bool.name())),
        (Val::Num(_), Want::Bool) => Err(mismatch(Ty::Num.name())),
        (Val::Num(r), Want::Float) => match r.to_f64() {
            Some(f) => Ok(Evaluated {
                value: Out::Float(f),
                exact: Some(r),
            }),
            None => Err(vec![err(
                Code::ResultType,
                "the result is outside the range of a binary64 float",
                root.start,
                root.end,
            )]),
        },
        (Val::Num(r), Want::Int) => {
            if !r.is_integer() {
                return Err(vec![err(
                    Code::ResultType,
                    "the result is not an integer, so it is not an Int",
                    root.start,
                    root.end,
                )]);
            }
            match r.to_i64() {
                Some(i) => Ok(Evaluated {
                    value: Out::Int(i),
                    exact: Some(r),
                }),
                None => Err(vec![err(
                    Code::ResultType,
                    "the result is outside the range of an Int (64-bit signed)",
                    root.start,
                    root.end,
                )]),
            }
        }
    }
}
