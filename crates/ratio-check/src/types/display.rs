//! The text of a type, as the messages show it.

use std::fmt::Write as _;

use super::{Field, Ty, TypeId, Types};

impl Types {
    /// `t` as written in messages, cut to about 120 characters.
    #[must_use]
    pub fn display(&self, t: TypeId) -> String {
        let mut out = String::new();
        self.write(t, &mut out);
        if out.len() > 120 {
            let mut cut = 117;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push('…');
        }
        out
    }

    /// Writes `t` to `out`, giving up once `out` is long enough to be cut.
    fn write(&self, t: TypeId, out: &mut String) {
        if out.len() > 120 {
            return;
        }
        let list = |types: &Types, ts: &[TypeId], out: &mut String| {
            for (i, t) in ts.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                types.write(*t, out);
            }
        };
        match self.get(t) {
            Ty::Error => out.push_str("{error}"),
            Ty::Never => out.push_str("Never"),
            Ty::Unit => out.push_str("()"),
            Ty::Bool => out.push_str("Bool"),
            Ty::Int => out.push_str("Int"),
            Ty::Float => out.push_str("Float"),
            Ty::Duration => out.push_str("Duration"),
            Ty::Money => out.push_str("Money"),
            Ty::Str => out.push_str("Str"),
            Ty::UserText => out.push_str("UserText"),
            Ty::Brief => out.push_str("Brief"),
            Ty::UntrustedStr => out.push_str("Untrusted<Str>"),
            Ty::Json => out.push_str("Json"),
            Ty::Image => out.push_str("Image"),
            Ty::Quote => out.push_str("Quote"),
            Ty::Verified => out.push_str("Verified"),
            Ty::Prompt => out.push_str("Prompt"),
            Ty::TrustedPrompt => out.push_str("TrustedPrompt"),
            Ty::Transcript => out.push_str("Transcript"),
            Ty::Range => out.push_str("Range"),
            Ty::ToolName => out.push_str("ToolName"),
            Ty::ToolSet => out.push_str("ToolSet"),
            Ty::Handle(h) => out.push_str(h.name()),
            Ty::Task(a) => self.write_wrapped("Task<", *a, out),
            Ty::Computed(a) => self.write_wrapped("Computed<", *a, out),
            Ty::Option(a) => self.write_option(*a, out),
            Ty::List(a) => {
                out.push('[');
                self.write(*a, out);
                out.push(']');
            }
            Ty::Map(k, v) => {
                out.push_str("Map<");
                self.write(*k, out);
                out.push_str(", ");
                self.write(*v, out);
                out.push('>');
            }
            Ty::Tuple(ts) => {
                out.push('(');
                list(self, ts, out);
                out.push(')');
            }
            Ty::Record(fields) => self.write_record(fields, out),
            Ty::Enum(id, args) => {
                out.push_str(&self.enum_def(*id).name);
                if !args.is_empty() {
                    out.push('<');
                    list(self, args, out);
                    out.push('>');
                }
            }
            Ty::Untrusted(a) => self.write_wrapped("Untrusted<", *a, out),
            Ty::Secret(a) => self.write_wrapped("Secret<", *a, out),
            Ty::Fn(ps, r) | Ty::Harness(ps, r) => {
                out.push_str(if matches!(self.get(t), Ty::Fn(..)) {
                    "fn("
                } else {
                    "harness("
                });
                list(self, ps, out);
                out.push_str(") -> ");
                self.write(*r, out);
            }
            Ty::Param(p) => out.push_str(&self.param_def(*p).name),
            Ty::Var(v) => match self.vars[v.0 as usize].binding {
                Some(b) => self.write(b, out),
                None => out.push_str(&self.param_def(self.vars[v.0 as usize].param).name),
            },
        }
    }

    /// `open` (such as `Task<`), the type `a`, and `>`.
    fn write_wrapped(&self, open: &str, a: TypeId, out: &mut String) {
        out.push_str(open);
        self.write(a, out);
        out.push('>');
    }

    /// An option, with a function type in parentheses: `(fn() -> Int)?`.
    fn write_option(&self, a: TypeId, out: &mut String) {
        let fn_like = matches!(self.get(a), Ty::Fn(..) | Ty::Harness(..));
        if fn_like {
            out.push('(');
        }
        self.write(a, out);
        out.push_str(if fn_like { ")?" } else { "?" });
    }

    /// A record's fields in order: `{ a: Int, b?: Str }`.
    fn write_record(&self, fields: &[Field], out: &mut String) {
        out.push_str("{ ");
        for (i, f) in fields.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{}{}: ", f.name, if f.optional { "?" } else { "" });
            self.write(f.ty, out);
        }
        out.push_str(" }");
    }
}
