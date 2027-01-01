//! The constant texts of a package (a host's `--print-prompt` and its hash of a harness's
//! frozen prompts).
//!
//! [`constant_texts`] lists, for one package of a lowered [`Program`], every piece of text the
//! source fixes before the program runs: a top-level `const` whose value is a string literal
//! (or a concatenation of string literals), and the `system`, `instruct`, `task` and `note`
//! sections of a `prompt` item whose text is likewise fixed. A section that interpolates a
//! parameter or any other run-time value is not listed: it has no one text. The list reads
//! the IR only, so it is the text the package's IR hash covers; it changes no hash.

use crate::{BinOp, Expr, ExprKind, ItemKind, Lit, Program, PromptPart, SectionKind};

/// What a listed text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    /// A top-level `const` holding text.
    Const,
    /// A fixed section of a `prompt` item.
    Section(SectionKind),
}

/// One fixed text of a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConstText {
    /// The module's path in its package (`main.ratio`).
    pub module: String,
    /// The item's name: the constant, or the prompt.
    pub item: String,
    /// Whether the text is a constant or which section of a prompt it is.
    pub kind: TextKind,
    /// For a prompt section, its position among the prompt's fixed texts, in source order
    /// (0 for a constant); with `item` and `kind` it names the text.
    pub index: u32,
    pub text: String,
}

impl ConstText {
    /// A stable name, unique in the package: `module::item` for a constant,
    /// `module::item.kind[index]` for a section (`main.ratio::greet.instruct[0]`).
    #[must_use]
    pub fn name(&self) -> String {
        match self.kind {
            TextKind::Const => format!("{}::{}", self.module, self.item),
            TextKind::Section(k) => format!(
                "{}::{}.{}[{}]",
                self.module,
                self.item,
                k.name(),
                self.index
            ),
        }
    }

    /// `sha256:<hex>` of the text's UTF-8 bytes.
    #[must_use]
    pub fn hash(&self) -> String {
        format!(
            "sha256:{}",
            ratio_check::hex(&ratio_check::sha256(self.text.as_bytes()))
        )
    }
}

/// The text an expression fixes: a string literal, or a concatenation (interpolation or `+`)
/// of such.
fn fixed(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Lit(Lit::Str(s)) => Some(s.clone()),
        ExprKind::Concat(parts) => parts.iter().map(fixed).collect(),
        // `"a" + "b"`: text addition of two fixed texts.
        ExprKind::Binary(BinOp::Add, a, b) => Some(fixed(a)? + &fixed(b)?),
        _ => None,
    }
}

fn is_text_section(k: SectionKind) -> bool {
    matches!(
        k,
        SectionKind::System | SectionKind::Instruct | SectionKind::Task | SectionKind::Note
    )
}

fn walk(parts: &[PromptPart], emit: &mut dyn FnMut(SectionKind, String)) {
    for p in parts {
        match p {
            PromptPart::Section(k, values) if is_text_section(*k) => {
                if let Some(t) = values.first().and_then(fixed) {
                    emit(*k, t);
                }
            }
            PromptPart::If { then, else_, .. } => {
                walk(then, emit);
                walk(else_, emit);
            }
            PromptPart::For { body, .. } => walk(body, emit),
            _ => {}
        }
    }
}

/// The fixed texts of package `package` (an index into [`Program::packages`]), in module
/// then source order. Test blocks are skipped. An index out of range lists nothing.
#[must_use]
pub fn constant_texts(program: &Program, package: usize) -> Vec<ConstText> {
    let Some(pkg) = program.packages.get(package) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for &m in &pkg.modules {
        let Some(module) = program.modules.get(m as usize) else {
            continue;
        };
        for item in module.items.iter().flatten().filter(|i| i.test.is_none()) {
            match &item.kind {
                ItemKind::Const { value, .. } => {
                    if let Some(text) = fixed(value) {
                        out.push(ConstText {
                            module: module.path.clone(),
                            item: item.name.clone(),
                            kind: TextKind::Const,
                            index: 0,
                            text,
                        });
                    }
                }
                ItemKind::Prompt(func) => {
                    if let ExprKind::Prompt { parts, .. } = &func.body.kind {
                        let mut n = 0;
                        walk(parts, &mut |kind, text| {
                            out.push(ConstText {
                                module: module.path.clone(),
                                item: item.name.clone(),
                                kind: TextKind::Section(kind),
                                index: n,
                                text,
                            });
                            n += 1;
                        });
                    }
                }
                _ => {}
            }
        }
    }
    out
}
