//! Items: attributes, imports and the declarations (`type`, `enum`, `const`, `fn`, `harness`,
//! `prompt`, `state`, `test`), with their signatures.

use super::{ITEM_WORDS, Parser, point};
use crate::ast::{
    Attribute, Block, ConstDecl, EnumDecl, Expr, FnDecl, HarnessDecl, Ident, Import, ImportPath,
    Item, ItemKind, ObligationDecl, Param, PromptDecl, RecordLit, SourceName, StateDecl, StmtKind,
    StringLit, TestDecl, TuneDecl, Type, TypeDecl, Variant,
};
use crate::diag::Code;
use crate::policy;
use crate::token::{BraceKind, Contextual, Keyword, TokenKind};

impl Parser {
    pub(super) fn end_item(&mut self) {
        if self.eat_semi() {
            return;
        }
        self.expected("`;` or a line end after the item");
        self.recover_item();
    }

    pub(super) fn item(&mut self) -> Option<Item> {
        self.holes.clear();
        let start = self.span();
        let mut docs = self.take_docs();
        let mut attrs = Vec::new();
        while self.at(&TokenKind::At) {
            attrs.push(self.attribute());
            docs.extend(self.take_docs());
        }
        let public = self.eat_kw(Keyword::Pub);
        if public {
            docs.extend(self.take_docs());
        }
        let kind = match self.kind() {
            TokenKind::Ident(name) if name == "protocol" => {
                ItemKind::Protocol(self.protocol_decl()?)
            }
            TokenKind::Ident(name) if name == "slot" => ItemKind::Slot(self.slot_decl()?),
            TokenKind::Keyword(Keyword::Import) => ItemKind::Import(self.import()),
            TokenKind::Keyword(Keyword::Type) => ItemKind::Type(self.type_decl()),
            TokenKind::Keyword(Keyword::Enum) => ItemKind::Enum(self.enum_decl()),
            TokenKind::Keyword(Keyword::Const) => ItemKind::Const(self.const_decl()),
            TokenKind::Ident(word) if word == "tune" => ItemKind::Const(self.tune_decl()),
            TokenKind::Keyword(Keyword::Fn) => ItemKind::Fn(self.fn_decl()),
            TokenKind::Keyword(Keyword::Harness) => ItemKind::Harness(self.harness_decl(false)),
            TokenKind::Contextual(Contextual::Tool) => ItemKind::Harness(self.harness_decl(true)),
            TokenKind::Keyword(Keyword::Prompt) => ItemKind::Prompt(self.prompt_decl()),
            TokenKind::Contextual(Contextual::State) => ItemKind::State(self.state_decl()),
            TokenKind::Contextual(Contextual::Obligation) => {
                ItemKind::Obligation(self.obligation_decl())
            }
            TokenKind::Keyword(Keyword::Test) => {
                if public || !attrs.is_empty() {
                    self.report(
                        Code::MisplacedModifier,
                        "a test takes no attributes and no `pub`",
                        start,
                    );
                }
                ItemKind::Test(self.test_decl())
            }
            _ => {
                self.expected(ITEM_WORDS);
                return None;
            }
        };
        if let Some(&hole) = self.holes.first() {
            self.report(
                Code::BarePlaceholder,
                "a `_` with nothing around it to make a closure of: write a closure (`|a| …`)",
                hole,
            );
            self.holes.clear();
        }
        Some(Item {
            docs,
            attrs,
            public,
            kind,
            span: self.finish(start),
        })
    }

    pub(super) fn attribute(&mut self) -> Attribute {
        let start = self.span();
        self.bump();
        let name = self.ident("an attribute name");
        let args = if self.at(&TokenKind::LParen) {
            Some(self.call_args())
        } else {
            None
        };
        Attribute {
            name,
            args,
            span: self.finish(start),
        }
    }

    fn import(&mut self) -> Import {
        self.bump();
        let path = if matches!(self.kind(), TokenKind::StringStart { .. }) {
            ImportPath::File(self.string_lit())
        } else {
            ImportPath::Source(self.source_name())
        };
        let alias = if self.eat_kw(Keyword::As) {
            Some(self.ident("a name after `as`"))
        } else {
            None
        };
        let names = if matches!(self.kind(), TokenKind::LBrace(_)) {
            self.open_brace(BraceKind::Record, "the imported names");
            let names = self.comma_list(&TokenKind::RBrace, false, "import lists", |p| {
                if let Some(name) = p.ident_opt() {
                    Some(name)
                } else {
                    p.expected("a name to import");
                    None
                }
            });
            if names.is_empty() {
                self.expected("a name to import");
            }
            self.close(&TokenKind::RBrace, "`}`");
            Some(names)
        } else {
            None
        };
        Import { path, alias, names }
    }

    fn source_name(&mut self) -> SourceName {
        let start = self.span();
        let first = self.ident("an import path");
        let (source, first) = if self.eat(&TokenKind::Colon) {
            (Some(first), None)
        } else {
            (None, Some(first))
        };
        let mut parts = vec![self.name_path(first, "a package name")];
        while self.eat(&TokenKind::Slash) {
            parts.push(self.name_path(None, "a package name"));
        }
        let version = if self.eat(&TokenKind::At) {
            if matches!(self.kind(), TokenKind::StringStart { .. }) {
                Some(self.string_lit())
            } else {
                self.expected("a version string (`@\"^1\"`)");
                None
            }
        } else {
            None
        };
        SourceName {
            source,
            parts,
            version,
            span: self.finish(start),
        }
    }

    /// `obligation before(k | …) requires check(args)` or `obligation dominates(effects: [k, …])
    /// requires check(args)` (R-HL/R6). The words `before`, `dominates`, `effects` and
    /// `requires` are names the parser reads by their text, so none is reserved.
    fn obligation_decl(&mut self) -> ObligationDecl {
        self.bump();
        let head = self.ident("`before` or `dominates`");
        let dominates = head.name == "dominates";
        let mut kinds = Vec::new();
        let mut roles: Vec<Option<Vec<crate::ast::Arg>>> = Vec::new();
        if self.expect(&TokenKind::LParen, "`(`") {
            if dominates {
                self.dominated_kinds(&mut kinds, &mut roles);
            } else {
                self.before_kinds(&mut kinds, &mut roles);
            }
            self.close(&TokenKind::RParen, "`|` or `)`");
        }
        if kinds.is_empty() {
            self.report(
                Code::UnexpectedToken,
                "an obligation names at least one effect kind",
                head.span,
            );
        }
        let word = self.ident("`requires`");
        if word.name != "requires" {
            self.report(
                Code::UnexpectedToken,
                "expected `requires` and the check after the effect kinds",
                word.span,
            );
        }
        let check = self.ident("the check's name");
        let args = if self.at(&TokenKind::LParen) {
            self.call_args()
        } else {
            self.expected("`(` and the check's arguments");
            Vec::new()
        };
        ObligationDecl {
            dominates,
            kinds,
            roles,
            check,
            args,
        }
    }

    /// `effects: [kind, …]` inside `dominates(…)`.
    fn dominated_kinds(
        &mut self,
        kinds: &mut Vec<Vec<Ident>>,
        roles: &mut Vec<Option<Vec<crate::ast::Arg>>>,
    ) {
        let label = self.ident("`effects`");
        if label.name != "effects" {
            self.report(
                Code::UnexpectedToken,
                "expected `effects: [...]` in `dominates(...)`",
                label.span,
            );
        }
        self.expect(&TokenKind::Colon, "`:`");
        if self.expect(&TokenKind::LBracket, "`[`") {
            let read = self.comma_list(&TokenKind::RBracket, true, "effect lists", |p| {
                let path = p.name_path(None, "an effect kind");
                let role = p.at(&TokenKind::LParen).then(|| p.call_args());
                Some((path, role))
            });
            for (path, role) in read {
                kinds.push(path);
                roles.push(role);
            }
            self.close(&TokenKind::RBracket, "`,` or `]`");
        }
    }

    /// `kind | kind | …` inside `before(…)`.
    fn before_kinds(
        &mut self,
        kinds: &mut Vec<Vec<Ident>>,
        roles: &mut Vec<Option<Vec<crate::ast::Arg>>>,
    ) {
        kinds.push(self.name_path(None, "an effect kind"));
        roles.push(self.at(&TokenKind::LParen).then(|| self.call_args()));
        while self.eat(&TokenKind::Pipe) {
            kinds.push(self.name_path(None, "an effect kind"));
            roles.push(self.at(&TokenKind::LParen).then(|| self.call_args()));
        }
    }

    fn type_params(&mut self) -> Vec<Ident> {
        if !self.at(&TokenKind::Lt) {
            return Vec::new();
        }
        self.bump();
        let params = self.comma_list(&TokenKind::Gt, false, "type parameters", |p| {
            if let Some(name) = p.ident_opt() {
                Some(name)
            } else {
                p.expected("a type parameter");
                None
            }
        });
        if params.is_empty() {
            self.expected("a type parameter");
        }
        self.close(&TokenKind::Gt, "`>`");
        params
    }

    fn type_decl(&mut self) -> TypeDecl {
        self.bump();
        let name = self.ident("a type name");
        let params = self.type_params();
        self.expect(&TokenKind::Eq, "`=`");
        let ty = self.ty();
        TypeDecl { name, params, ty }
    }

    fn enum_decl(&mut self) -> EnumDecl {
        self.bump();
        let name = self.ident("an enum name");
        let params = self.type_params();
        let mut variants = Vec::new();
        if self.open_brace(BraceKind::EnumBody, "the variants of an enum") {
            variants = self.comma_list(&TokenKind::RBrace, true, "enum bodies", |p| {
                let start = p.span();
                let Some(name) = p.ident_opt() else {
                    p.expected("a variant name");
                    return None;
                };
                let fields = if matches!(p.kind(), TokenKind::LBrace(_)) {
                    Some(p.record_type_fields())
                } else {
                    None
                };
                Some(Variant {
                    name,
                    fields,
                    span: p.finish(start),
                })
            });
            if variants.is_empty() {
                self.expected("a variant (an enum has at least one)");
            }
            self.close(&TokenKind::RBrace, "`}`");
        }
        EnumDecl {
            name,
            params,
            variants,
        }
    }

    fn const_decl(&mut self) -> ConstDecl {
        self.bump();
        let name = self.ident("a constant name");
        let ty = if self.eat(&TokenKind::Colon) {
            Some(self.ty())
        } else {
            None
        };
        self.expect(&TokenKind::Eq, "`=`");
        let before = self.holes.len();
        let value = self.expr();
        let value = self.capture(before, value);
        ConstDecl {
            name,
            ty,
            value,
            tune: None,
        }
    }

    fn tune_decl(&mut self) -> ConstDecl {
        self.bump();
        let evolvable = self.eat(&TokenKind::LParen);
        if evolvable {
            let marker = self.ident("the evolvable marker");
            if marker.name != "evolvable" {
                self.expected("the evolvable marker");
            }
            self.close(&TokenKind::RParen, "the closing parenthesis");
        }
        let name = self.ident("a tunable name");
        self.expect(&TokenKind::Colon, "a colon before the tunable type");
        let ty = Some(self.ty());
        self.expect(&TokenKind::Keyword(Keyword::In), "in before the range");
        let range = self.expr();
        self.expect(&TokenKind::Eq, "an equals sign before the default");
        let value = self.expr();
        ConstDecl {
            name,
            ty,
            value,
            tune: Some(TuneDecl {
                evolvable,
                range: Box::new(range),
            }),
        }
    }

    fn fn_decl(&mut self) -> FnDecl {
        self.bump();
        let name = self.ident("a function name");
        let type_params = self.type_params();
        let params = self.params();
        let ret = self.ret_type();
        let effects = self.effects_clause();
        let body = self.block();
        let where_ = self.where_block();
        FnDecl {
            name,
            type_params,
            params,
            ret,
            effects,
            body,
            where_,
        }
    }

    fn protocol_decl(&mut self) -> Option<crate::ast::ProtocolDecl> {
        self.bump();
        let name = self.ident("a protocol name");
        if !matches!(self.kind(), TokenKind::LBrace(_)) {
            self.expected("`{` before the protocol method");
            return None;
        }
        self.bump();
        if !self.eat_kw(Keyword::Harness) {
            self.expected("one harness declaration in the protocol");
            return None;
        }
        let method = self.ident("a protocol method name");
        let params = self.params();
        let Some(ret) = self.ret_type() else {
            self.expected("a protocol return type");
            return None;
        };
        self.eat_semi();
        if !self.expect(&TokenKind::RBrace, "`}` after the single protocol method") {
            return None;
        }
        Some(crate::ast::ProtocolDecl {
            name,
            method,
            params,
            ret,
        })
    }

    fn slot_decl(&mut self) -> Option<crate::ast::SlotDecl> {
        self.bump();
        let name = self.ident("a slot name");
        self.expect(&TokenKind::Colon, "`:`");
        if !matches!(self.kind(), TokenKind::Ident(word) if word == "protocol") {
            self.expected("`protocol`");
            return None;
        }
        self.bump();
        let protocol = self.ident("a protocol name");
        self.expect(&TokenKind::Eq, "`=`");
        let default = self.name_path(None, "a default harness");
        Some(crate::ast::SlotDecl {
            name,
            protocol,
            default,
        })
    }

    /// `harness name(…) …`, or `tool name(…) …` (`tool`: a Ratio tool, R-HL/S1).
    fn harness_decl(&mut self, tool: bool) -> HarnessDecl {
        self.bump();
        let name = self.ident(if tool {
            "a tool name"
        } else {
            "a harness name"
        });
        let params = self.params();
        let ret = self.ret_type();
        let effects = self.effects_clause();
        let config = if self.eat_kw(Keyword::With) {
            Some(self.record_lit())
        } else {
            None
        };
        let config = self.section_policy(config);
        let body = self.block();
        let where_ = self.where_block();
        HarnessDecl {
            name,
            params,
            ret,
            effects,
            config,
            body,
            where_,
            tool,
        }
    }

    /// `context { manifest; memories <= 2k; … }` after a harness's configuration: the section
    /// policy, kept as the configuration's last field (`crate::policy`). `context` is a name the
    /// parser reads by its text when a `{` follows it there, so it is not reserved.
    fn section_policy(&mut self, config: Option<RecordLit>) -> Option<RecordLit> {
        let at_clause = matches!(self.kind(), TokenKind::Ident(word) if word == policy::CLAUSE)
            && matches!(self.nth(1), TokenKind::LBrace(_));
        if !at_clause {
            return config;
        }
        let keyword = self.span();
        self.bump();
        let start = self.span();
        self.bump();
        let mut parts: Vec<Ident> = Vec::new();
        let (mut order, mut memories, mut commitments) = (None, None, None);
        loop {
            while self.eat_semi() {}
            if self.at(&TokenKind::RBrace) || self.at_hard_stop() {
                break;
            }
            let known = matches!(self.kind(), TokenKind::Ident(word)
                if word == "order" || policy::PARTS.contains(&word.as_str()));
            if !known {
                self.expected(
                    "a section of the policy (`manifest`, `memories`, `commitments`, `pins`, \
                     `turn`) or `order`",
                );
                self.recover_stmt();
                continue;
            }
            let word = self.ident("a section");
            match word.name.as_str() {
                "order" => {
                    order = Some(self.policy_value());
                }
                "memories" => {
                    if self.eat(&TokenKind::Le) {
                        memories = Some(self.policy_value());
                    }
                    parts.push(word);
                }
                "commitments" => {
                    if self.expect(&TokenKind::LParen, "`(` and the commitment keys") {
                        commitments = Some(self.policy_value());
                        self.close(&TokenKind::RParen, "`)`");
                    }
                    parts.push(word);
                }
                _ => parts.push(word),
            }
            if !(self.at_semi() || self.at(&TokenKind::RBrace)) {
                self.expected("`;` or a line end after the section");
                self.recover_stmt();
            }
        }
        self.close(&TokenKind::RBrace, "`}` after the section policy");
        let body = self.finish(start);
        let clause = policy::Clause {
            parts: parts.iter().collect(),
            order,
            memories,
            commitments,
        };
        let field = policy::field(clause, keyword, body);
        let mut config = config.unwrap_or_else(|| RecordLit {
            fields: Vec::new(),
            span: self.finish(keyword),
        });
        config.fields.push(field);
        Some(config)
    }

    fn policy_value(&mut self) -> Expr {
        let before = self.holes.len();
        let value = self.expr();
        self.capture(before, value)
    }

    /// `effects: class` after a `fn`'s or a harness's return type (R-RT/EFFECT, chapter 03
    /// "Effect classes"). `effects` is a name the parser reads by its text when a `:` follows
    /// it there, so it is not reserved; any class name parses and the checker refuses every
    /// name but `model` (`C0066`).
    fn effects_clause(&mut self) -> Option<Ident> {
        let at_clause = matches!(self.kind(), TokenKind::Ident(word) if word == "effects")
            && matches!(self.nth(1), TokenKind::Colon);
        if !at_clause {
            return None;
        }
        self.bump();
        self.bump();
        Some(self.ident("an effect class (`model`)"))
    }

    /// `where { let …; … }` after an item's body. The token reader makes `where` a
    /// keyword only directly after the `}` of a `fn` or `harness` item's body.
    fn where_block(&mut self) -> Option<Block> {
        if !matches!(self.kind(), TokenKind::Contextual(Contextual::Where)) {
            return None;
        }
        self.bump();
        let block = self.block();
        for stmt in &block.stmts {
            if !matches!(stmt.kind, StmtKind::Let { .. }) {
                self.report(
                    Code::WhereNotLet,
                    "a `where` block holds `let` statements only",
                    stmt.span,
                );
            }
        }
        Some(block)
    }

    fn prompt_decl(&mut self) -> PromptDecl {
        self.bump();
        let name = self.ident("a prompt name");
        let params = self.params();
        let body = self.prompt_body();
        PromptDecl { name, params, body }
    }

    fn state_decl(&mut self) -> StateDecl {
        self.bump();
        self.expect(&TokenKind::Colon, "`:`");
        let ty = self.ty();
        self.expect(&TokenKind::Eq, "`=`");
        let before = self.holes.len();
        let value = self.expr();
        let value = self.capture(before, value);
        StateDecl { ty, value }
    }

    fn test_decl(&mut self) -> TestDecl {
        self.bump();
        let name = if matches!(self.kind(), TokenKind::StringStart { .. }) {
            self.string_lit()
        } else {
            self.expected("the test's name, a string");
            StringLit {
                long: false,
                raw: false,
                parts: Vec::new(),
                span: point(self.span()),
            }
        };
        let body = self.block();
        TestDecl { name, body }
    }

    pub(super) fn ret_type(&mut self) -> Option<Type> {
        if self.eat(&TokenKind::Arrow) {
            Some(self.ty())
        } else {
            None
        }
    }

    pub(super) fn params(&mut self) -> Vec<Param> {
        if !self.expect(&TokenKind::LParen, "`(`") {
            return Vec::new();
        }
        let params = self.comma_list(&TokenKind::RParen, true, "parameter lists", |p| {
            let start = p.span();
            let Some(name) = p.ident_opt() else {
                p.expected("a parameter name");
                return None;
            };
            p.expect(&TokenKind::Colon, "`:` and the parameter's type");
            let ty = p.ty();
            let default = if p.eat(&TokenKind::Eq) {
                let before = p.holes.len();
                let value = p.expr();
                Some(p.capture(before, value))
            } else {
                None
            };
            Some(Param {
                name,
                ty,
                default,
                span: p.finish(start),
            })
        });
        self.close(&TokenKind::RParen, "`,` or `)`");
        params
    }
}
