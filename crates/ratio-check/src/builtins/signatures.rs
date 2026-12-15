//! The declaration sources: shared types and frame built-ins (the module table is in `modules`).

/// The shared types, in scope in every file behind the file's own names.
pub(crate) const PRELUDE: &str = include_str!("../std/prelude.ratio");

// ---- frames (stage 10) ----
//
// The frame built-ins and the shared types `meta` reports with. Entries here are merged into the
// module of the same name above (and these types into the prelude), so this block can grow
// without touching the tables other stages extend.

/// The shared types of the frame built-ins (chapter 06, `meta`). Their shapes are provisional:
/// chapter 06 names them without spelling out every field.
pub(crate) const FRAME_PRELUDE: &str = r"
type FrameInfo = {
  name: Untrusted<Str>, title: Untrusted<Str>, depth: Int, path: Untrusted<Str>, model: ModelRef, effort?: Effort,
  mode: PermissionMode, location: Location, attended: Bool, context: ContextMode, tools: Int,
}
type CallerInfo = { name: Untrusted<Str>, site: Site }
type FrameLimits = { budget: Budget, depth: Int, width: Int, heap: Int }
type PermissionView = { mode: PermissionMode, location: Location, paths?: [Str], extra_rules: [Rule], tools: [Str] }
type Rule = { action: RuleAction, rule: Str }
enum RuleAction { deny, ask }
";

/// The frame built-ins, by module. `meta`'s readers answer from the frame alone (`@local`: they
/// send nothing anywhere); they are not `@pure`, since what they return depends on the frame.
pub(crate) const FRAME_MODULES: &[(&str, &str)] = &[
    (
        "control",
        r"
@pure fn question(text: Untrusted<Str>, options: [Untrusted<Str>] = []) -> Error {}
",
    ),
    // The scheduler's constructs (stage 11a). They run their functions concurrently and send
    // nothing anywhere themselves (`@local`); the effects are their functions'. They are effects
    // the host's scheduler runs, so constants and configuration may not use them.
    (
        "control",
        r"
@local fn par<T>(fs: [fn() -> T], limit: Int? = none) -> [T] {}
@local fn race<T>(fs: [fn() -> T]) -> T {}
@local fn par_map<T, U>(xs: [T], f: fn(T) -> U, limit: Int = 4) -> [U] {}
@local fn par_map_settled<T, U>(xs: [T], f: fn(T) -> U, limit: Int = 4) -> [Result<U>] {}
@local fn timeout<T>(d: Duration, f: fn() -> T) -> T {}
",
    ),
    (
        "meta",
        r"
@local fn frame() -> FrameInfo {}
@local fn caller() -> CallerInfo? {}
@local fn depth() -> Int {}
@local fn limits() -> FrameLimits {}
@local fn permissions() -> PermissionView {}
",
    ),
];
