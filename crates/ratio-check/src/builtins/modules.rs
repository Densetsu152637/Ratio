//! The standard-module signature table: one Ratio source per module (see the parent module).

/// The standard modules the checker has signatures for: the module's name and its source.
/// `control` holds the functions in scope without a prefix.
pub(crate) const MODULES: &[(&str, &str)] = &[
    #[cfg(feature = "r6-token-pilot")]
    (
        "r6_token",
        r"
// These declarations are checker contracts only; lowering rejects this entire namespace.
@pure fn check_write(path: Untrusted<Str>, content: Untrusted<Str>) -> Checked<(Untrusted<Str>, Untrusted<Str>)>? {}
@pure fn check_edit(path: Untrusted<Str>, old: Untrusted<Str>, new: Untrusted<Str>) -> Checked<(Untrusted<Str>, Untrusted<Str>, Untrusted<Str>)>? {}
@effect(write) fn write(token: Checked<(Untrusted<Str>, Untrusted<Str>)>) -> Written {}
@effect(write) fn edit(token: Checked<(Untrusted<Str>, Untrusted<Str>, Untrusted<Str>)>) -> Written {}
",
    ),
    (
        "control",
        r#"
@pure fn fail(tag: Str, message: Untrusted<Str>, data: Json = null) -> Error {}
@pure fn result<T>(f: fn() -> T) -> Result<T> {}
@pure fn assert(cond: Bool, message: Str = "assertion failed") -> () {}
@pure fn assert_eq<T>(a: T, b: T, message: Str? = none) -> () {}
@audited(trust) @local fn trust<T>(x: Untrusted<T>, because: Str) -> T {}
@audited(as_task) @local fn as_task(x: Untrusted<Str>, because: Str) -> Brief {}
@audited(declassify) @user @local fn declassify<T>(x: Secret<T>, because: Str) -> T {}
@local fn retry<T>(f: fn() -> T, attempts: Int = 3, backoff: Backoff = Backoff.Exponential(1s, 2.0, 30s), on: [ErrorKind] = [ModelFailed, RateLimited, Timeout]) -> T {}
@pure fn fallback<T>(fs: [fn() -> T], on: [ErrorKind] = [ModelFailed, RateLimited, Timeout, SchemaMismatch, Unsupported]) -> T {}
@pure fn par_fold<T, U, A>(xs: [T], f: fn(T) -> U, init: A, step: fn(A, Int, Result<U>) -> Fold<A>, limit: Int = 4, order: FoldOrder = index) -> Folded<A> {}
fn rate_limit(key: Str, n: Int, per: Duration) -> () {}
fn cached<T>(key: Str, f: fn() -> T, scope: CacheScope = turn, ttl: Duration? = none) -> T {}
@pure fn memo<A, R>(f: fn(A) -> R) -> fn(A) -> R {}
fn once<T>(key: Str, f: fn() -> T) -> T {}
@pure fn ensure<T>(v: T?, message: Str) -> T {}
@local fn cancelled() -> Bool {}
@local fn budget_left() -> Budget {}
@local fn spent() -> Spent {}
"#,
    ),
    (
        "list",
        r"
@pure fn len<T>(xs: [T]) -> Int {}
@pure fn get<T>(xs: [T], i: Int) -> T? {}
@pure fn first<T>(xs: [T]) -> T? {}
@pure fn push<T>(xs: [T], x: T) -> [T] {}
@pure fn map<T, U>(xs: [T], f: fn(T) -> U) -> [U] {}
@pure fn filter<T>(xs: [T], f: fn(T) -> Bool) -> [T] {}
@pure fn filter_map<T, U>(xs: [T], f: fn(T) -> U?) -> [U] {}
@pure fn fold<T, A>(xs: [T], init: A, f: fn(A, T) -> A) -> A {}
@pure fn contains<T>(xs: [T], x: T) -> Bool {}
@pure fn sort_by<T, K>(xs: [T], key: fn(T) -> K, descending: Bool = false) -> [T] {}
@pure fn take<T>(xs: [T], n: Int) -> [T] {}
@pure fn sum<Num>(xs: [Num]) -> Num {}
// stage 8: the rest of `list` (chapter 06, data)
@pure fn is_empty<T>(xs: [T]) -> Bool {}
@pure fn last<T>(xs: [T]) -> T? {}
@pure fn insert<T>(xs: [T], i: Int, x: T) -> [T] {}
@pure fn remove_at<T>(xs: [T], i: Int) -> [T] {}
@pure fn concat<T>(xs: [T], ys: [T]) -> [T] {}
@pure fn flatten<T>(xss: [[T]]) -> [T] {}
@pure fn range(start: Int, end: Int, step: Int = 1) -> [Int] {}
@pure fn repeat_<T>(x: T, n: Int) -> [T] {}
@pure fn map_indexed<T, U>(xs: [T], f: fn(Int, T) -> U) -> [U] {}
@pure fn flat_map<T, U>(xs: [T], f: fn(T) -> [U]) -> [U] {}
@pure fn reduce<T>(xs: [T], f: fn(T, T) -> T) -> T? {}
@pure fn find<T>(xs: [T], f: fn(T) -> Bool) -> T? {}
@pure fn find_index<T>(xs: [T], f: fn(T) -> Bool) -> Int? {}
@pure fn index_of<T>(xs: [T], x: T) -> Int? {}
@pure fn any<T>(xs: [T], f: fn(T) -> Bool) -> Bool {}
@pure fn all<T>(xs: [T], f: fn(T) -> Bool) -> Bool {}
@pure fn count<T>(xs: [T], f: fn(T) -> Bool) -> Int {}
@pure fn min<T>(xs: [T]) -> T? {}
@pure fn max<T>(xs: [T]) -> T? {}
@pure fn min_by<T, K>(xs: [T], key: fn(T) -> K) -> T? {}
@pure fn max_by<T, K>(xs: [T], key: fn(T) -> K) -> T? {}
@pure fn sort<T>(xs: [T]) -> [T] {}
@pure fn reverse<T>(xs: [T]) -> [T] {}
@pure fn unique<T>(xs: [T]) -> [T] {}
@pure fn unique_by<T, K>(xs: [T], key: fn(T) -> K) -> [T] {}
@pure fn group_by<T, K>(xs: [T], key: fn(T) -> K) -> Map<K, [T]> {}
@pure fn partition<T>(xs: [T], f: fn(T) -> Bool) -> ([T], [T]) {}
@pure fn chunk<T>(xs: [T], size: Int) -> [[T]] {}
@pure fn window<T>(xs: [T], size: Int) -> [[T]] {}
@pure fn zip<A, B>(xs: [A], ys: [B]) -> [(A, B)] {}
@pure fn unzip<A, B>(ps: [(A, B)]) -> ([A], [B]) {}
@pure fn enumerate<T>(xs: [T]) -> [(Int, T)] {}
@pure fn drop<T>(xs: [T], n: Int) -> [T] {}
@pure fn take_while<T>(xs: [T], f: fn(T) -> Bool) -> [T] {}
@pure fn slice<T>(xs: [T], start: Int, end: Int? = none) -> [T] {}
// slice D4: running accumulators, zipping with a function, and the internal comprehension
@pure fn scan<T, A>(xs: [T], init: A, f: fn(A, T) -> A) -> [A] {}
@pure fn zip_with<A, B, C>(xs: [A], ys: [B], f: fn(A, B) -> C) -> [C] {}
@pure fn comprehend<T, U>(xs: [T], keep: fn(T) -> Bool, f: fn(T) -> U) -> [U] {}
",
    ),
    (
        "text",
        r#"
@pure fn len<S>(s: S) -> Int {}
@pure fn is_empty<S>(s: S) -> Bool {}
@pure fn lower<S>(s: S) -> S {}
@pure fn upper<S>(s: S) -> S {}
@pure fn trim<S>(s: S) -> S {}
@pure fn trim_start<S>(s: S) -> S {}
@pure fn trim_end<S>(s: S) -> S {}
@pure fn contains<S>(s: S, part: S) -> Bool {}
@pure fn starts_with<S>(s: S, prefix: S) -> Bool {}
@pure fn ends_with<S>(s: S, suffix: S) -> Bool {}
@pure fn find<S>(s: S, part: S, from: Int = 0) -> Int? {}
@pure fn rfind<S>(s: S, part: S) -> Int? {}
@pure fn count<S>(s: S, part: S) -> Int {}
@pure fn slice<S>(s: S, start: Int, end: Int? = none) -> S {}
@pure fn truncate<S>(s: S, max: Int, marker: Str = "…") -> S {}
@pure fn split<S>(s: S, sep: S, limit: Int? = none) -> [S] {}
@pure fn split_once<S>(s: S, sep: S) -> (S, S)? {}
@pure fn lines<S>(s: S) -> [S] {}
@pure fn words<S>(s: S) -> [S] {}
@pure fn chars<S>(s: S) -> [S] {}
@pure fn join<S>(parts: [S], sep: S = "") -> S {}
@pure fn replace<S>(s: S, from: S, to: S) -> S {}
@pure fn replace_first<S>(s: S, from: S, to: S) -> S {}
@pure fn repeat_<S>(s: S, n: Int) -> S {}
@pure fn reverse<S>(s: S) -> S {}
@pure fn pad_start<S>(s: S, width: Int, fill: Str = " ") -> S {}
@pure fn pad_end<S>(s: S, width: Int, fill: Str = " ") -> S {}
@pure fn before<S>(s: S, sep: S) -> S {}
@pure fn after<S>(s: S, sep: S) -> S {}
@pure fn before_last<S>(s: S, sep: S) -> S {}
@pure fn after_last<S>(s: S, sep: S) -> S {}
@pure fn strip_prefix<S>(s: S, prefix: S) -> S? {}
@pure fn strip_suffix<S>(s: S, suffix: S) -> S? {}
@pure fn trim_end_matches<S>(s: S, suffix: S) -> S {}
@pure fn dedent<S>(s: S) -> S {}
@pure fn indent<S>(s: S, prefix: Str = "  ") -> S {}
@pure fn wrap<S>(s: S, width: Int = 80) -> S {}
@pure fn number_lines<S>(s: S, start: Int = 1) -> S {}
@pure fn show<T>(v: T) -> Untrusted<Str> {}
@pure fn parse_int<S>(s: S) -> Int? {}
@pure fn parse_float<S>(s: S) -> Float? {}
@pure fn similarity<S>(a: S, b: S) -> Float {}
@pure fn extract_json<S>(s: S) -> Json? {}
@pure fn code_blocks<S>(s: S, lang: Str? = none) -> [CodeBlock<S>] {}
@pure fn quote<S>(s: S, label: Str = "data") -> Untrusted<Str> {}
@pure fn locate<S>(source: S, quote: Untrusted<Str>, exact: Bool = false, label: Str = "source") -> Quote? {}
"#,
    ),
    (
        "re",
        r"
@pure fn is_match<S>(pattern: Str, s: S) -> Bool {}
@pure fn find<S>(pattern: Str, s: S) -> Match<S>? {}
@pure fn find_all<S>(pattern: Str, s: S, limit: Int = 1000) -> [Match<S>] {}
@pure fn captures<S>(pattern: Str, s: S) -> Captures<S>? {}
@pure fn captures_all<S>(pattern: Str, s: S, limit: Int = 1000) -> [Captures<S>] {}
@pure fn replace<S>(pattern: Str, s: S, with_: S) -> S {}
@pure fn replace_all<S>(pattern: Str, s: S, with_: S) -> S {}
@pure fn split<S>(pattern: Str, s: S) -> [S] {}
@pure fn escape(s: Str) -> Str {}
",
    ),
    (
        "map",
        r"
@pure fn get<K, V>(m: Map<K, V>, k: K) -> V? {}
@pure fn set<K, V>(m: Map<K, V>, k: K, v: V) -> Map<K, V> {}
@pure fn keys<K, V>(m: Map<K, V>) -> [K] {}
// stage 8: the rest of `map` (chapter 06, data)
@pure fn from<K, V>(pairs: [(K, V)]) -> Map<K, V> {}
@pure fn len<K, V>(m: Map<K, V>) -> Int {}
@pure fn is_empty<K, V>(m: Map<K, V>) -> Bool {}
@pure fn has<K, V>(m: Map<K, V>, k: K) -> Bool {}
@pure fn remove<K, V>(m: Map<K, V>, k: K) -> Map<K, V> {}
@pure fn update<K, V>(m: Map<K, V>, k: K, f: fn(V) -> V, default: V) -> Map<K, V> {}
@pure fn values<K, V>(m: Map<K, V>) -> [V] {}
@pure fn entries<K, V>(m: Map<K, V>) -> [(K, V)] {}
@pure fn merge<K, V>(a: Map<K, V>, b: Map<K, V>) -> Map<K, V> {}
@pure fn map_values<K, V, W>(m: Map<K, V>, f: fn(V) -> W) -> Map<K, W> {}
@pure fn filter<K, V>(m: Map<K, V>, f: fn(K, V) -> Bool) -> Map<K, V> {}
@pure fn count_by<T, K>(xs: [T], key: fn(T) -> K) -> Map<K, Int> {}
",
    ),
    (
        "json",
        r"
@pure fn parse<S>(s: S) -> Json {}
@pure @schema(T) fn decode<T>(j: Json) -> Untrusted<T> {}
@pure fn get(j: Json, pointer: Str) -> Json? {}
@pure @schema(T) fn encode<T>(v: T) -> Json {}
// stage 8: the rest of `json` (chapter 06, data)
@pure @schema(T) fn stringify<T>(v: T, pretty: Bool = false) -> Untrusted<Str> {}
@pure @schema(T) fn schema<T>() -> Json {}
@pure fn validate(j: Json, schema: Json) -> [Violation] {}
@pure fn set(j: Json, pointer: Str, v: Json) -> Json {}
@pure fn keys(j: Json) -> [Untrusted<Str>] {}
@pure fn type_of(j: Json) -> JsonType {}
@pure fn merge(a: Json, b: Json) -> Json {}
@pure fn patch(j: Json, ops: Json) -> Json {}
@pure fn diff(a: Json, b: Json) -> Json {}
@pure fn equal(a: Json, b: Json) -> Bool {}
",
    ),
    (
        "formal",
        r"
@pure fn eval<T, Operands>(kind: FormalKind, object: Str, operands: Operands, via: Solver? = none) -> Computed<T> {}
",
    ),
    (
        "math",
        r"
@pure fn abs<Num>(x: Num) -> Num {}
@pure fn min<Num>(a: Num, b: Num) -> Num {}
@pure fn max<Num>(a: Num, b: Num) -> Num {}
@pure fn sign<Num>(x: Num) -> Int {}
@pure fn clamp<Num>(x: Num, lo: Num, hi: Num) -> Num {}
@pure fn floor(x: Float) -> Int {}
@pure fn ceil(x: Float) -> Int {}
@pure fn round(x: Float, digits: Int = 0) -> Float {}
@pure fn trunc(x: Float) -> Int {}
@pure fn to_float(x: Int) -> Float {}
@pure fn sqrt(x: Float) -> Float {}
@pure fn pow<Num>(x: Num, y: Num) -> Num {}
@pure fn exp(x: Float) -> Float {}
@pure fn ln(x: Float) -> Float {}
@pure fn log2(x: Float) -> Float {}
@pure fn log10(x: Float) -> Float {}
@pure fn is_nan(x: Float) -> Bool {}
@pure fn mean<Num>(xs: [Num]) -> Float? {}
@pure fn median<Num>(xs: [Num]) -> Float? {}
@pure fn mode<T>(xs: [T]) -> T? {}
@pure fn variance<Num>(xs: [Num], sample: Bool = true) -> Float? {}
@pure fn stdev<Num>(xs: [Num], sample: Bool = true) -> Float? {}
@pure fn percentile<Num>(xs: [Num], p: Float) -> Float? {}
@pure fn softmax(xs: [Float], temperature: Float = 1.0) -> [Float] {}
@pure fn argmax<Num>(xs: [Num]) -> Int? {}
@pure fn argmin<Num>(xs: [Num]) -> Int? {}
@pure fn entropy(ps: [Float]) -> Float {}
",
    ),
    // Stage 9 (data III): hash, diff, template, vec, path, url and codec.
    (
        "hash",
        r"
@pure fn sha256<S>(s: S) -> Str {}
@pure fn blake3<S>(s: S) -> Str {}
@pure fn stable<T>(v: T) -> Str {}
@pure fn short<T>(v: T, n: Int = 8) -> Str {}
",
    ),
    (
        "diff",
        r#"
@pure fn lines<S>(a: S, b: S) -> Diff<S> {}
@pure fn words<S>(a: S, b: S) -> Diff<S> {}
@pure fn unified<S>(a: S, b: S, context: Int = 3, from: Str = "a", to: Str = "b") -> S {}
@pure fn apply<S>(text: S, patch: S) -> S {}
@pure fn stats<T>(d: Diff<T>) -> DiffStats {}
"#,
    ),
    (
        "template",
        r"
@pure fn render<T>(tpl: Str, vars: T) -> Untrusted<Str> {}
@pure fn names(tpl: Str) -> [Str] {}
",
    ),
    (
        "vec",
        r"
@pure fn dot(a: Vector, b: Vector) -> Float {}
@pure fn norm(a: Vector) -> Float {}
@pure fn normalize(a: Vector) -> Vector {}
@pure fn cosine(a: Vector, b: Vector) -> Float {}
@pure fn add(a: Vector, b: Vector) -> Vector {}
@pure fn mean(vs: [Vector]) -> Vector? {}
@pure fn top_k(query: Vector, vs: [Vector], k: Int = 5) -> [(Int, Float)] {}
",
    ),
    (
        "path",
        r"
@pure fn join<S>(parts: [S]) -> S {}
@pure fn parent<S>(p: S) -> S? {}
@pure fn name<S>(p: S) -> S {}
@pure fn stem<S>(p: S) -> S {}
@pure fn ext<S>(p: S) -> S? {}
@pure fn normalize<S>(p: S) -> S {}
@pure fn is_absolute<S>(p: S) -> Bool {}
@pure fn relative_to<S>(p: S, base: S) -> S? {}
",
    ),
    (
        "url",
        r"
@pure fn parse<S>(s: S) -> Url<S>? {}
@pure fn host<S>(s: S) -> S? {}
@pure fn with_query<S>(s: S, params: Map<Str, S>) -> S {}
@pure fn encode<S>(s: S) -> S {}
@pure fn decode<S>(s: S) -> S? {}
",
    ),
    (
        "codec",
        r#"
@pure fn base64_encode<S>(s: S) -> S {}
@pure fn base64_decode<S>(s: S) -> S? {}
@pure fn hex_encode<S>(s: S) -> S {}
@pure fn hex_decode<S>(s: S) -> S? {}
@pure fn csv_parse<S>(s: S, header: Bool = true, delimiter: Str = ",") -> [Map<S, S>] {}
@pure fn csv_write<S>(rows: [Map<Str, S>], delimiter: Str = ",") -> S {}
"#,
    ),
    (
        "either",
        r"
@pure fn map<T, U>(r: Result<T>, f: fn(T) -> U) -> Result<U> {}
@pure fn and_then<T, U>(r: Result<T>, f: fn(T) -> Result<U>) -> Result<U> {}
@pure fn map_err<T>(r: Result<T>, f: fn(Error) -> Error) -> Result<T> {}
@pure fn or_else<T>(r: Result<T>, f: fn(Error) -> Result<T>) -> Result<T> {}
@pure fn unwrap_or<T>(r: Result<T>, d: T) -> T {}
@pure fn unwrap_or_else<T>(r: Result<T>, f: fn(Error) -> T) -> T {}
@pure fn or_raise<T>(r: Result<T>) -> T {}
@pure fn ok<T>(r: Result<T>) -> T? {}
@pure fn is_ok<T>(r: Result<T>) -> Bool {}
@pure fn is_err<T>(r: Result<T>) -> Bool {}
@pure fn zip<A, B>(a: Result<A>, b: Result<B>) -> Result<(A, B)> {}
@pure fn sequence<T>(rs: [Result<T>]) -> Result<[T]> {}
@pure fn traverse<T, U>(xs: [T], f: fn(T) -> Result<U>) -> Result<[U]> {}
",
    ),
    (
        "maybe",
        r"
@pure fn map<T, U>(x: T?, f: fn(T) -> U) -> U? {}
@pure fn and_then<T, U>(x: T?, f: fn(T) -> U?) -> U? {}
@pure fn or_else<T>(x: T?, f: fn() -> T?) -> T? {}
@pure fn unwrap_or_else<T>(x: T?, f: fn() -> T) -> T {}
@pure fn ok_or<T>(x: T?, err: Error) -> Result<T> {}
@pure fn filter<T>(x: T?, p: fn(T) -> Bool) -> T? {}
@pure fn zip<A, B>(a: A?, b: B?) -> (A, B)? {}
@pure fn is_some<T>(x: T?) -> Bool {}
@pure fn is_none<T>(x: T?) -> Bool {}
",
    ),
    // End of stage 9's modules.
    (
        "model",
        r"
@effect(model) fn generate(p: Prompt, opts: GenOpts = {}) -> Untrusted<Str> {}
@effect(model) @schema(T) fn generate_as<T>(p: Prompt, opts: GenOpts = {}) -> Untrusted<T> {}
@effect(model) @effect(write) @schema(T) fn generate_refined<T>(p: Prompt, opts: GenOpts = {}, refine: Map<Str, RefineTarget>) -> Untrusted<T> {}
@effect(model) fn classify<E>(input: Untrusted<Str>, opts: GenOpts = {}) -> Classified<Untrusted<E>> {}
@effect(model) fn complete(text: Str, opts: GenOpts = {}) -> Untrusted<Str> {}
@pure fn route(tier: Tier? = none, location: Location? = none, tags: [Str] = [], min_context: Int? = none) -> ModelRef {}
@effect(model) fn generate_n(p: Prompt, n: Int, opts: GenOpts = {}) -> [Untrusted<Str>] {}
@effect(model) fn stream(p: Prompt, on_text: fn(Untrusted<Str>) -> (), until: fn(Untrusted<Str>, Untrusted<Str>) -> Bool = none, opts: GenOpts = {}) -> Untrusted<Streamed> {}
@effect(model) fn logprobs(p: Prompt, opts: GenOpts = {}) -> Untrusted<TokenText> {}
@effect(model) fn chat(conv: Conversation, tools: ToolSet? = none, opts: GenOpts = {}) -> ModelReply {}
@effect(model) @schema(T) fn chat_as<T>(conv: Conversation, instructions: Prompt? = none, opts: GenOpts = {}) -> Untrusted<T> {}
@effect(model) @effect(any_tool) fn loop_(conv: Conversation, max_steps: Int? = 50, tools: ToolSet? = none, until: fn(ModelReply) -> Bool = none, concurrent: Bool = true, guard: LoopGuard? = none, opts: GenOpts = {}) -> LoopResult {}
@effect(model) fn choose(input: Untrusted<Str>, options: [Str], opts: GenOpts = {}) -> Chosen {}
@effect(model) @schema(T) fn generate_rated<T>(p: Prompt, opts: GenOpts = {}) -> Rated<T> {}
@effect(model) @schema(T) fn generate_watched<T>(p: Prompt, on_loop: LoopPolicy, nudge: Str? = none, temperature_delta: Float = 0.2, opts: GenOpts = {}) -> Watched<T> {}
@pure fn prioritize<P>(p: P, priority: Int) -> P {}
@effect(model) fn fit(p: Prompt, tokens: Int, model: ModelRef? = none, count: CountMode = exact, summarize: Summarize? = none, truncate: Bool = false) -> Fitted {}
@pure fn verify_example<S>(example: Example<S>, checks: [Check<Example<S>>]) -> Example<S> {}
@effect(model) fn example_pool<S>(examples: [Example<S>], model: ModelRef? = none) -> ExamplePool<S> {}
@effect(model) fn examples(pool: ExamplePool<Str>, query: Untrusted<Str>, k: Int = 3, by: ExampleSelect = similar, tags: [Str] = [], order: ExampleOrder = ranked, diversity: Float = 0.0) -> TrustedPrompt {}
@effect(model) fn examples_framed<S>(pool: ExamplePool<S>, query: Untrusted<Str>, k: Int = 3, by: ExampleSelect = similar, tags: [Str] = [], order: ExampleOrder = ranked, diversity: Float = 0.0) -> Prompt {}
@effect(model) @schema(T) @one_of(accept, min_confidence) fn cascade<T>(p: Prompt, tiers: [ModelRef], accept: fn(Rated<T>) -> Bool = none, min_confidence: Float? = none, carry: Bool = false, budget: Budget? = none, opts: GenOpts = {}) -> Cascaded<T> {}
@effect(model) @schema(T) fn extract<T>(input: Untrusted<Str>, what: Str? = none, opts: GenOpts = {}) -> Untrusted<T> {}
@effect(model) fn summarize(input: Untrusted<Str>, max_words: Int = 150, focus: Str? = none, opts: GenOpts = {}) -> Untrusted<Str> {}
@effect(model) fn rewrite(input: Untrusted<Str>, instruction: Str, opts: GenOpts = {}) -> Untrusted<Str> {}
@effect(model) fn translate(input: Untrusted<Str>, to: Str, opts: GenOpts = {}) -> Untrusted<Str> {}
@effect(model) fn judge(candidate: Untrusted<Str>, rubric: Str, opts: GenOpts = {}) -> Untrusted<Judgement> {}
@effect(model) fn score(candidate: Untrusted<Str>, criteria: [Criterion], opts: GenOpts = {}) -> Untrusted<Scores> {}
@effect(model) fn compare(a: Untrusted<Str>, b: Untrusted<Str>, criteria: Str, swap: Bool = true, opts: GenOpts = {}) -> Untrusted<Preference> {}
@effect(model) @secrecy_sink fn rank<T>(items: [T], show: fn(T) -> Untrusted<Str>, criteria: Str, method: RankMethod = listwise, opts: GenOpts = {}) -> [Scored<T>] {}
@effect(model) fn embed(texts: [Untrusted<Str>], model: ModelRef? = none) -> [Vector] {}
@local fn count_tokens<Countable>(x: Countable, model: ModelRef? = none) -> TokenCount {}
@local fn window(model: ModelRef? = none) -> Int? {}
@pure fn render(p: Prompt, model: ModelRef? = none) -> Transcript {}
@pure fn prompt_hash(p: Prompt) -> Str {}
@local fn resolve(m: ModelRef) -> ModelCard {}
@tool(list_models) @local fn list(query: Str? = none, location: Location? = none, limit: Int = 20) -> [ModelCard] {}
@local fn current() -> ModelCard {}
@local fn can_reason(m: ModelRef? = none) -> Bool {}
",
    ),
    (
        "tools",
        r#"
@tool(read_file) @local fn read_file(path: Untrusted<Str>, offset: Int? = none, limit: Int? = none) -> FileText {}
@effect(write) @tool(write_file) @secrecy_sink fn write_file(path: Untrusted<Str>, content: Untrusted<Str>) -> Written {}
@effect(write) @tool(edit_file) @secrecy_sink fn edit_file(path: Untrusted<Str>, old: Untrusted<Str>, new: Untrusted<Str>) -> Written {}
@effect(command) @tool(run_command) @secrecy_sink fn run_command(command: Untrusted<Str>, timeout: Duration = 120s, check: Bool = false) -> Untrusted<CommandResult> {}
@effect(command) @tool(run_command) @secrecy_sink fn run_background(command: Untrusted<Str>) -> Process {}
@effect(network) @tool(web_search) @secrecy_sink fn web_search(query: Untrusted<Str>, count: Int = 10) -> Untrusted<[SearchHit]> {}
@effect(network) @tool(web_fetch) @secrecy_sink fn web_fetch(url: Untrusted<Str>, offset: Int? = none, limit: Int? = none) -> Untrusted<Page> {}
@effect(network) @tool("mcp__*") @secrecy_sink fn mcp_call(server: Str, tool: Str, arguments: Json) -> Untrusted<McpResult> {}
@effect(any_tool) @secrecy_sink fn call_tool(name: Str, arguments: Json) -> Untrusted<ToolResult> {}
@effect(any_tool) fn dispatch(conv: Conversation, call: ToolCall) -> ToolResult {}
@effect(any_tool) fn async_available() -> Bool {}
@effect(any_tool) fn start(conv: Conversation, calls: [ToolCall]) -> ToolStartReceipt {}
@effect(any_tool) fn start_more(run: ToolRun, deferred: [ToolCall]) -> ToolStartReceipt {}
@effect(any_tool) fn take(run: ToolRun, after: Int, limit: Int = 128) -> ToolTake {}
@effect(any_tool) fn await_next(run: ToolRun, after: Int) -> ToolTake {}
@effect(any_tool) fn cancel(run: ToolRun) -> ToolTake {}
@effect(any_tool) fn deliver(conv: Conversation, run: ToolRun, completions: [ToolCompletion]) -> ToolDeliveryReceipt {}
@tool(list_dir) @local fn list_dir(path: Untrusted<Str>, offset: Int = 0) -> Untrusted<Listing> {}
@tool(glob) @local fn glob(pattern: Str, path: Untrusted<Str>? = none, max_results: Int = 100, offset: Int = 0, include_ignored: Bool = false) -> Untrusted<Globbed> {}
@tool(grep) @local fn grep(pattern: Str, path: Untrusted<Str>? = none, glob: Str? = none, case_insensitive: Bool = false, context: Int = 0, max_results: Int = 100, offset: Int = 0, include_ignored: Bool = false) -> Untrusted<Grepped> {}
@tool(command_output) @local fn command_output(p: Process, since: Int? = none) -> Untrusted<ProcessOutput> {}
@tool(command_stop) @local fn command_stop(p: Process) -> () {}
@effect(network) @tool(browser_open) @secrecy_sink fn browser_open(url: Untrusted<Str>, new_tab: Bool = false) -> Untrusted<PageView> {}
@effect(network) @tool(browser_read) @secrecy_sink fn browser_read() -> Untrusted<PageView> {}
@effect(network) @tool(browser_click) @secrecy_sink fn browser_click(selector: Untrusted<Str>) -> Untrusted<PageView> {}
@effect(network) @tool(browser_type) @secrecy_sink fn browser_type(selector: Untrusted<Str>, text: Untrusted<Str>, submit: Bool = false) -> Untrusted<PageView> {}
@effect(network) @tool(browser_tabs) @secrecy_sink fn browser_tabs() -> Untrusted<[TabInfo]> {}
@effect(network) @tool(browser_switch) @secrecy_sink fn browser_switch(tab: Untrusted<Str>) -> Untrusted<PageView> {}
@effect(network) @tool(browser_close) @secrecy_sink fn browser_close(tab: Untrusted<Str>) -> () {}
@effect(network) @tool(browser_screenshot) @secrecy_sink fn browser_screenshot() -> Image {}
@effect(network) @effect(write) @tool(browser_download) @secrecy_sink fn browser_download(url: Untrusted<Str>, filename: Str? = none) -> Untrusted<Downloaded> {}
@effect(command) @tool(preview_open) @secrecy_sink fn preview_open(target: PreviewTarget) -> Preview {}
@tool(preview_close) fn preview_close() -> () {}
@effect(network) @effect(write) @tool(media_image) @secrecy_sink fn media_image(prompt_: Untrusted<Str>, width: Int? = none, height: Int? = none, name: Str? = none) -> MediaFile {}
@effect(network) @effect(write) @tool(media_speak) @secrecy_sink fn media_speak(text: Untrusted<Str>, voice: Str? = none, name: Str? = none) -> MediaFile {}
@effect(network) @tool(media_transcribe) @secrecy_sink fn media_transcribe(path: Untrusted<Str>) -> Untrusted<Str> {}
@local fn mcp_servers() -> [McpServerInfo] {}
@effect(network) @tool("mcp__*") @secrecy_sink fn mcp_resources(server: Str, cursor: Str? = none) -> Untrusted<McpListing> {}
@effect(network) @tool("mcp__*") @secrecy_sink fn mcp_read_resource(server: Str, uri: Untrusted<Str>) -> Untrusted<Str> {}
@effect(network) @tool("mcp__*") @secrecy_sink fn mcp_prompts(server: Str) -> Untrusted<McpListing> {}
@effect(network) @tool("mcp__*") @secrecy_sink fn mcp_get_prompt(server: Str, name: Str, arguments: Map<Str, Str> = {}) -> Transcript {}
@tool(tool_search) @local fn tool_search(query: Str? = none, names: [Str] = []) -> [ToolSchema] {}
fn refuse(conv: Conversation, call: ToolCall, reason: Str) -> ToolResult {}
@effect(any_tool) fn dispatch_all(conv: Conversation, calls: [ToolCall], concurrent: Bool = true) -> [ToolResult] {}
@local fn offered() -> [ToolSchema] {}
@local fn spec(name: Str) -> ToolSchema? {}
@local fn has(name: Str) -> Bool {}
@pure fn narrow(set: ToolSet, names: [Str]) -> ToolSet {}
@local fn skills() -> [SkillInfo] {}
@local fn plugins() -> [PluginInfo] {}
@tool(load_skill) @local fn load_skill(name: Str) -> Untrusted<Str> {}
@effect(write) @tool(activate_plugin) @secrecy_sink fn activate_plugin(name: Str) -> () {}
@effect(write) @tool(set_model_card) @secrecy_sink fn set_model_card(model: Str, card: Str?) -> () {}
@effect(write) @effect(network) @tool(install_extension) @secrecy_sink fn install_extension(kind: ExtensionKind, source: Str, path: Str? = none, revision: Str? = none) -> () {}
@effect(write) @tool(uninstall_extension) @secrecy_sink fn uninstall_extension(kind: ExtensionKind, name: Str) -> () {}
@tool(suggest_local_model) @secrecy_sink fn suggest_local_model(task: Str, needs: [Str], context_tokens: Int? = none) -> Untrusted<Str> {}
@effect(command) @tool(run_script) @secrecy_sink fn run_script(code: Untrusted<Str>) -> Untrusted<ScriptResult> {}
"#,
    ),
    (
        "session",
        r"
@user @secret_answers @local fn ask(questions: [Question]) -> [UserText] {}
@user @local fn request_approval(summary: Str, detail: Untrusted<Str>? = none) -> Bool {}
@secrecy_sink fn emit(name: Str, data: Json) -> () {}
@secrecy_sink fn notify(text: Untrusted<Str>, level: NoticeLevel = info) -> () {}
@secrecy_sink fn stream(text: Untrusted<Str>) -> () {}
@local fn plan() -> Untrusted<Plan>? {}
@tool(update_plan) fn update_plan(plan: Untrusted<Plan>) -> () {}
@local fn state() -> Untrusted<AidState> {}
@tool(update_state) fn update_state(change: AidStateChange) -> Untrusted<AidState> {}
@effect(write) @tool(session_checkpoint) @secrecy_sink fn checkpoint(label: Str? = none) -> Checkpoint {}
@user @effect(write) @tool(session_rewind_files) fn rewind_files(cp: Checkpoint) -> () {}
@tool(session_branch) @secrecy_sink fn branch(at_turn: Int? = none, title: Str? = none) -> SessionRef {}
@effect(delegate) @tool(start_session) @secrecy_sink fn start(prompt_: Str, environment: Str? = none, package: Str? = none, model: ModelRef? = none) -> SessionRef {}
@local fn id() -> Str {}
@local fn info() -> SessionInfo {}
@local fn turn() -> Turn {}
@local fn attended() -> Bool {}
@local fn mode() -> PermissionMode {}
@local fn folders() -> [Str] {}
@local fn scratch_folder() -> Str? {}
@local fn usage() -> Spent {}
@local fn queued() -> [UserText] {}
",
    ),
    (
        "context",
        r"
fn notice(conv: Conversation, text: Str, data: Untrusted<Str>? = none) -> () {}
@local fn current() -> Conversation {}
@local fn main() -> Conversation {}
fn new(system: TrustedPrompt? = none) -> Conversation {}
@local fn fork(conv: Conversation) -> Conversation {}
@local fn fork_at(conv: Conversation, mark: Mark) -> Conversation {}
fn rollback(conv: Conversation, mark: Mark) -> Int {}
fn append_user(conv: Conversation, content: Prompt) -> () {}
fn append_turn(conv: Conversation, turn: Turn) -> () {}
fn append_task(conv: Conversation, task: TaskInput) -> () {}
fn append_assistant(conv: Conversation, text: Untrusted<Str>) -> () {}
@tool(context_load) @local fn load(reference: Str) -> Untrusted<Str> {}
@local fn messages(conv: Conversation) -> Transcript {}
@local fn last(conv: Conversation, n: Int) -> Transcript {}
@local fn excerpt(conv: Conversation, from: Mark? = none, last_turns: Int? = none, roles: [Role] = [user, assistant, tool]) -> Transcript {}
@local fn mark(conv: Conversation) -> Mark {}
@local fn snapshot(conv: Conversation) -> Transcript {}
@local fn system(conv: Conversation) -> Prompt {}
@local fn system_default(role: AgentRole = root) -> TrustedPrompt {}
fn safe_point(conv: Conversation) -> SafePoint {}
@local fn pending(conv: Conversation) -> [Pending] {}
fn compact(conv: Conversation, keep_turns: Int = 2, focus: Str? = none) -> Compaction {}
fn clear_stale(conv: Conversation, older_than_turns: Int = 2) -> Int {}
fn pin(conv: Conversation, from: Mark, to: Mark? = none, reason: Str) -> Pin {}
fn unpin(pin: Pin) -> () {}
@local fn pins(conv: Conversation) -> [PinInfo] {}
fn scope_open(title: Untrusted<Str>) -> Str {}
fn scope_close(scope: Str) -> () {}
@one_of(id, path, query) @local fn recall(id: Str? = none, path: Str? = none, query: Untrusted<Str>? = none, part: Str? = none, range: Str? = none) -> Untrusted<Str> {}
@local fn cull_candidates() -> [CullCandidate] {}
fn cull(ids: [Str]) -> Int {}
@local fn labelled(conv: Conversation) -> Bool {}
@local fn tokens(conv: Conversation) -> TokenCount {}
@local fn window(conv: Conversation? = none) -> Int? {}
@local fn remaining(conv: Conversation) -> Int? {}
@local fn fits(conv: Conversation, extra: Prompt? = none) -> Bool {}
@local fn breakdown(conv: Conversation) -> Breakdown? {}
fn store(text: Untrusted<Str>, name: Str? = none) -> Artefact {}
@local fn read_artefact(a: Artefact, offset: Int = 0, limit: Int = 32000) -> Untrusted<Str> {}
@local fn chunks(a: Artefact, chunk_tokens: Int) -> [Untrusted<Str>] {}
",
    ),
    (
        "meta",
        r"
@loads fn harness_<H>(name: Untrusted<Str>) -> H {}
@local fn harnesses(query: Str? = none) -> [HarnessInfo] {}
@local fn has_harness(name: Untrusted<Str>) -> Bool {}
@setting_key fn setting(key: Str) -> Str? {}
@secrecy_sink fn evaluate(candidate: Int) -> Untrusted<Str> {}
@pure fn signature<H>(h: H) -> Signature {}
@local fn package() -> PackageInfo {}
@local fn trust_sites() -> [Site] {}
@effect(write) @tool(write_harness) @secrecy_sink fn author(name: Str, source: Untrusted<Str>, description: Untrusted<Str>) -> AuthoredVersion {}
@local fn authored() -> [AuthoredVersion] {}
@local fn harness_knobs(name: Untrusted<Str>) -> Json {}
@effect(write) @secrecy_sink fn propose_overlay(name: Untrusted<Str>, values: Json, hypothesis: Untrusted<Str>, predicted_effect: Untrusted<Str>) -> Int {}
@effect(write) @secrecy_sink fn propose_tool(name: Untrusted<Str>, source: Untrusted<Str>) -> Int {}
@effect(write) @secrecy_sink fn propose_patch(name: Untrusted<Str>, ops: [{ at: Untrusted<Str>, replace: Untrusted<Str> }], hypothesis: Untrusted<Str>, predicted_effect: Untrusted<Str>) -> Int {}
@local fn candidate_status(id: Int) -> Json {}
@pure fn site() -> Site {}
@local fn can(tool: Str, arguments: Json = {}) -> Decision {}
@local fn tools() -> [ToolInfo] {}
@local fn models() -> [ModelCard] {}
@local fn engine() -> EngineInfo {}
@pure fn ratio_version() -> Str {}
@local fn features() -> [Str] {}
",
    ),
    (
        "agents",
        r"
@effect(delegate) @tool(spawn_agent) @secrecy_sink fn spawn(brief: Untrusted<Str>, package: Str? = none, agent: Str? = none, model: ModelRef? = none, tier: Tier? = none, location: Location? = none, tags: [Str] = [], effort: Effort? = none, access: Access = read, knowledge: Str? = none, title: Str? = none, single_call: Bool = false, budget: Budget? = none) -> Task<Report> {}
@effect(delegate) @tool(spawn_agent) @secrecy_sink @schema(T) fn spawn_as<T>(brief: Untrusted<Str>, package: Str? = none, opts: SpawnOpts = {}, repairs: Int = 2) -> Task<T> {}
@effect(delegate) @tool(await_tasks) @secrecy_sink @schema(T) fn join_as<T>(task: Task<T>, timeout: Duration? = none) -> Untrusted<T> {}
@effect(delegate) @tool(spawn_agent) @tool(await_tasks) @secrecy_sink @schema(T) fn delegate_as<T>(brief: Untrusted<Str>, package: Str? = none, opts: SpawnOpts = {}, repairs: Int = 2) -> Untrusted<T> {}
@effect(delegate) @effect(model) @tool(spawn_agent) @tool(await_tasks) @secrecy_sink @schema(T) fn delegate_report<T>(brief: Untrusted<Str>, package: Str? = none, opts: SpawnOpts = {}, repairs: Int = 2) -> Untrusted<T> {}
@local fn reports_available() -> Bool {}
@effect(delegate) @tool(steer_agent) @secrecy_sink fn steer(task: Task<Report>, text: Untrusted<Str>) -> () {}
@effect(delegate) @tool(queue_agent) @secrecy_sink fn queue(task: Task<Report>, text: Untrusted<Str>) -> () {}
@effect(delegate) @tool(ask_agent) @secrecy_sink fn ask(agent: Str, question: Untrusted<Str>, timeout: Duration = 300s) -> Untrusted<Str> {}
@effect(delegate) @tool(await_tasks) fn await(tasks: [Task<Report>], timeout: Duration? = none) -> [TaskReport] {}
@effect(delegate) @tool(await_tasks) fn join(task: Task<Report>, timeout: Duration? = none) -> TaskReport {}
@effect(delegate) @tool(spawn_agent) @secrecy_sink fn delegate(brief: Untrusted<Str>, package: Str? = none, opts: SpawnOpts = {}) -> TaskReport {}
@effect(delegate) @tool(spawn_agent) @secrecy_sink fn map(briefs: [Untrusted<Str>], package: Str? = none, limit: Int? = none, opts: SpawnOpts = {}) -> [TaskReport] {}
@effect(delegate) @tool(delegate_chunks) @secrecy_sink fn delegate_chunks(artefact: Artefact, chunk_tokens: Int, brief: Untrusted<Str>, reduce: Untrusted<Str>? = none) -> [Task<Report>] {}
@effect(delegate) @tool(resume_agent) @secrecy_sink fn resume(task: Task<Report>, text: Untrusted<Str>) -> Task<Report> {}
@effect(delegate) @tool(resume_agent) fn cancel(task: Task<Report>) -> () {}
@local fn status(task: Task<Report>) -> AgentSummary {}
@local fn worktree(task: Task<Report>) -> WorktreeInfo? {}
@effect(write) @tool(agent_merge) fn merge(task: Task<Report>) -> MergeResult {}
@local fn list() -> [AgentSummary] {}
@local fn current() -> AgentInfo {}
@local fn named() -> [AgentFileInfo] {}
@tool(list_knowledge_agents) @local fn knowledge(query: Str? = none) -> [KnowledgeCard] {}
@effect(delegate) @tool(keep_as_knowledge) @secrecy_sink fn keep_as_knowledge(task: Task<Report>, topic: Str) -> KnowledgeCard {}
@effect(delegate) @tool(keep_as_knowledge) fn retire_knowledge(task: Task<Report>) -> () {}
",
    ),
    (
        "log",
        r"
@schema(T) fn debug<T>(message: Untrusted<Str>, data: T? = none) -> () {}
@schema(T) fn info<T>(message: Untrusted<Str>, data: T? = none) -> () {}
@schema(T) fn warn<T>(message: Untrusted<Str>, data: T? = none) -> () {}
@schema(T) fn error<T>(message: Untrusted<Str>, data: T? = none) -> () {}
",
    ),
    (
        "trace",
        r"
fn span<T>(name: Str, f: fn() -> T) -> T {}
@schema(T) fn event<T>(name: Str, data: T) -> () {}
",
    ),
    (
        "state",
        r"
@state @local fn get<State>() -> State {}
@state fn set<State>(v: State) -> () {}
@state fn update<State>(f: fn(State) -> State) -> State {}
@state fn reset() -> () {}
",
    ),
    (
        "think",
        r"
@effect(model) @schema(A) fn steps<A>(p: Prompt, steps: [Str], visible: Bool = true, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Stepped<A> {}
@pure fn scratchpad() -> Scratchpad {}
@pure fn note(pad: Scratchpad, text: Untrusted<Str>) -> () {}
@pure fn notes(pad: Scratchpad, last: Int? = none) -> Untrusted<Str> {}
@effect(model) fn step_back(question: Untrusted<Str>, opts: GenOpts = {}) -> Untrusted<Str> {}
@pure fn until<T>(init: T, step: fn(T) -> T, stop: Stop, score: fn(T) -> Float = none) -> Iterated<T> {}
@effect(model) fn plan(goal: Untrusted<Str>, context: Prompt? = none, max_steps: Int = 8, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Plan> {}
@effect(model) fn replan(plan: Untrusted<Plan>, step: Untrusted<Str>, reason: Untrusted<Str>, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Plan> {}
@effect(model) fn decompose(task: Untrusted<Str>, max_parts: Int = 6, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<[Subtask]> {}
@effect(model) fn hypothesize(observations: Untrusted<Str>, n: Int = 3, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<[Hypothesis]> {}
@effect(model) fn reflect(trace: Untrusted<Str>, outcome: Str, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Reflection> {}
@effect(model) fn rubric(task: Untrusted<Str>, n: Int = 5, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<[Criterion]> {}
@effect(model) fn critique(work: Untrusted<Str>, rubric: Str, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Critique> {}
@effect(model) fn revise(work: Untrusted<Str>, critique: Untrusted<Critique>, opts: GenOpts = {}) -> Untrusted<Str> {}
@pure fn refine<T>(draft: T, critique: fn(T) -> Untrusted<Critique>, revise: fn(T, Untrusted<Critique>) -> T, stop: Stop = { max_rounds: 3 }) -> Refined<T> {}
@effect(model) fn verify(claim: Untrusted<Str>, evidence: [Untrusted<Str>], opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Verification> {}
@effect(model) fn formalise<T, Operands>(p: Prompt, kind: FormalKind, operands: Operands, formal: FormalOpts = {}, validate: fn(Computed<T>) -> [Str] = none, opts: GenOpts = {}) -> Formalised<T> {}
@effect(model) fn answer_from(passages: [Passage], question: Untrusted<Str>, tokens: Int? = none, max_quotes: Int = 3, verify: Bool = false, opts: GenOpts = {}) -> Untrusted<PassageAnswer> {}
@pure fn check<T>(value: T, checks: [Check<T>]) -> CheckReport {}
@effect(model) fn counterexample(claim: Untrusted<Str>, context: Prompt? = none, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Counterexample?> {}
@pure fn vote<T>(candidates: [T], key: fn(T) -> Untrusted<Str>) -> Vote<T> {}
@pure fn self_consistency<T>(n: Int, sample: fn() -> T, key: fn(T) -> Untrusted<Str>, parallel: Bool = true, early_stop: Bool = false) -> Vote<T> {}
@pure fn best_of<T>(n: Int, sample: fn() -> T, score: fn(T) -> Float, parallel: Bool = true, early_stop: Bool = false, good_enough: Float? = none) -> Scored<T> {}
@effect(model) @secrecy_sink fn consensus<T>(answers: [T], method: ConsensusMethod = majority, show: fn(T) -> Untrusted<Str> = text.show, opts: GenOpts = {}) -> Consensus<T> {}
@effect(model) fn reconcile(answers: [Untrusted<Str>], question: Untrusted<Str>, opts: GenOpts = {}) -> Untrusted<Str> {}
@pure fn debate(question: Untrusted<Str>, sides: [fn(DebateTurn) -> Untrusted<Str>], judge: fn(DebateRecord) -> Untrusted<Judgement>, rounds: Int = 2) -> DebateResult {}
@pure fn tree_search<N>(root: N, expand: fn(N) -> [N], score: fn(N) -> Float, is_goal: fn(N) -> Bool, strategy: SearchStrategy = best_first, beam: Int? = none, max_nodes: Int = 64, max_depth: Int = 6) -> SearchResult<N> {}
@pure fn beam_search<N>(init: [N], expand: fn(N) -> [N], score: fn(N) -> Float, width: Int = 3, depth: Int = 4) -> [Scored<N>] {}
@pure fn mcts<N>(root: N, expand: fn(N) -> [N], rollout: fn(N) -> Float, iterations: Int = 32, exploration: Float = 1.4) -> SearchResult<N> {}
@effect(model) fn confidence(question: Untrusted<Str>, answer: Untrusted<Str>, method: ConfidenceMethod = self_report, n: Int = 5, opts: GenOpts = {}) -> Confidence {}
@pure fn loop_guard(n: Int, k: Int) -> fn(Untrusted<Str>, Untrusted<Str>) -> Bool {}
@pure fn uncertainty(keys: [Untrusted<Str>]) -> Float {}
@effect(model) fn needs_lookup(question: Untrusted<Str>, n: Int = 5, max_uncertainty: Float = 0.5, min_confidence: Float? = none, opts: GenOpts = {}) -> LookupNeed {}
@user fn clarify(missing_parameter: Str, options: [Untrusted<Str>], question: Str? = none, confidence: Float? = none) -> UserText? {}
",
    ),
    (
        "memory",
        r"
@tool(memory_search) @secrecy_sink fn search(query: Untrusted<Str>, scope: MemoryScope? = none, kind: MemoryType? = none, limit: Int = 8) -> Untrusted<[MemoryHit]> {}
@tool(memory_read) fn read(name: Untrusted<Str>, scope: MemoryScope? = none) -> Untrusted<MemoryEntry> {}
@effect(write) @tool(memory_remember) @secrecy_sink fn remember(entry: NewMemory) -> () {}
@effect(write) @tool(memory_edit) @secrecy_sink fn edit(name: Untrusted<Str>, old: Untrusted<Str>, new: Untrusted<Str>, scope: MemoryScope? = none) -> () {}
@effect(write) @tool(memory_forget) @secrecy_sink fn forget(name: Untrusted<Str>, scope: MemoryScope? = none) -> () {}
@secrecy_sink fn propose(entry: NewMemory) -> () {}
@local fn index(scope: MemoryScope = global) -> Untrusted<[IndexLine]> {}
@local fn environment() -> Untrusted<Str> {}
@tool(memory_search) @secrecy_sink fn recall(text: Untrusted<Str>, limit: Int = 5) -> Untrusted<[MemoryHit]> {}
@pure fn links(entry: Untrusted<MemoryEntry>) -> [Untrusted<Str>] {}
@local fn used() -> [Untrusted<Str>] {}
@tool(search_sessions) @secrecy_sink fn search_sessions(query: Untrusted<Str>, archived: Bool = false, limit: Int = 10) -> Untrusted<[SessionHit]> {}
",
    ),
    (
        "commitments",
        r"
@local fn read(keys: [KeyTarget]? = none) -> [Commitment] {}
@effect(write) @secrecy_sink fn propose(target: KeyTarget, kind: CommitmentKind, statement: Untrusted<Str>, basis: [Untrusted<Str>] = []) -> Commitment {}
@effect(write) @secrecy_sink fn cas(id: Str, expect_epoch: Int, status: CommitmentStatus) -> Commitment {}
@effect(write) @secrecy_sink fn supersede(id: Str, new: Untrusted<Str>) -> Commitment {}
",
    ),
    (
        "eval",
        r"
@effect(command) @tool(run_command) @secrecy_sink fn run_tests(command: Str, format: TestFormat = auto, timeout: Duration = 600s) -> Untrusted<TestReport> {}
@secrecy_sink fn metric(name: Str, value: Float, tags: Map<Str, Str> = {}) -> () {}
@secrecy_sink fn score(name: Str, value: Float, reason: Untrusted<Str>? = none) -> () {}
@secrecy_sink fn label(key: Str, value: Str) -> () {}
@secrecy_sink fn expect(cond: Bool, name: Str) -> Bool {}
fn timer<T>(name: Str, f: fn() -> T) -> T {}
@local fn task() -> EvalTask? {}
@local fn is_headless() -> Bool {}
@local fn fixture(name: Str) -> Json {}
@local fn mode() -> TapeMode {}
@local fn tape() -> TapeInfo? {}
@effect(write) @secrecy_sink fn golden(name: Str, value: Untrusted<Str>) -> Bool {}
@secrecy_sink fn script_model(replies: [ScriptedReply]) -> () {}
@secrecy_sink fn script_tool(name: Str, replies: [ScriptedToolReply]) -> () {}
@secrecy_sink fn script_agent(replies: [ScriptedAgentReply]) -> () {}
@local fn agent_calls(max_brief: Int = 4096) -> [AgentCall] {}
",
    ),
    (
        "rand",
        r"
@local fn int(lo: Int, hi: Int) -> Int {}
@local fn float() -> Float {}
@local fn bool(p: Float = 0.5) -> Bool {}
@local fn choice<T>(xs: [T]) -> T {}
@local fn sample<T>(xs: [T], k: Int) -> [T] {}
@local fn shuffle<T>(xs: [T]) -> [T] {}
@local fn uuid() -> Str {}
",
    ),
    (
        "time",
        r#"
@local fn now() -> Instant {}
@local fn since(t: Instant) -> Duration {}
@local fn sleep(d: Duration) -> () {}
@local fn today(tz: Str = "local") -> Date {}
@pure fn add(t: Instant, d: Duration) -> Instant {}
@pure fn diff(a: Instant, b: Instant) -> Duration {}
@pure fn format(t: Instant, fmt: Str = "%Y-%m-%dT%H:%M:%SZ", tz: Str = "UTC") -> Str {}
@pure fn parse<S>(s: S, fmt: Str = "%Y-%m-%dT%H:%M:%S%z") -> Instant? {}
@pure fn date(t: Instant, tz: Str = "UTC") -> Date {}
@pure fn duration(seconds: Float) -> Duration {}
@pure fn seconds(d: Duration) -> Float {}
@pure fn show(d: Duration) -> Str {}
"#,
    ),
];
