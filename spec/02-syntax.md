# 02 Syntax

## Decision R4: small, expression-oriented, brace-delimited

Ratio is **expression-oriented**: `if`, `match`, `try`, `par`, `race`, `with` and blocks are
expressions with values, so a harness reads as a computation that produces its result
(`let verdict = if passed { Pass } else { critique(work) }`). Statements exist only for bindings,
assignment and `defer`. The surface borrows from Rust, Swift and Kotlin because the people who
write harnesses will mostly know one of them; it drops lifetimes, ownership, traits, macros,
classes and inheritance.

Rejected: a statement-based, Python-like surface. Significant indentation is fragile in
generated diffs and in prompts embedded as multi-line strings, and statements would make the
common "compute a value under conditions" pattern longer. Rejected: a Lisp. Readable to few of
the intended authors.

## Lexical structure

**Source.** UTF-8 text. A byte-order mark is ignored. Line ends are `\n` or `\r\n`. A carriage
return that is not followed by a line feed is a lexical error wherever it appears: in code, in a
comment, or in a string (write `\r` in a string for a carriage return character).

**Comments.** `//` to the end of the line. `///` is a documentation comment attached to the next
item or record field; `harnesses.list` shows it and schema derivation uses it as a field's
`description`. Any longer run of slashes starts a documentation comment too: `////` is one, and
its text begins with the fourth `/`.

**Identifiers.** `[A-Za-z_][A-Za-z0-9_]*`. By convention types are `UpperCamel`; variants of
option-like enums (unit variants only, such as `Effort.high`) are `snake_case`, because they are
also their JSON spelling; other variants are `UpperCamel`; everything else is `snake_case`. `ratio lint`
warns on other spellings (`W0001`, chapter 10). `_` alone is the wildcard pattern, and in expression position
the placeholder of an implicit closure (rule 12).

**Keywords** (reserved everywhere except as a member name and a field name, see below): `and as break catch const
continue defer do else enum false fn for harness if import in is let loop match none not or
prompt pub raise repeat return test true try type var while with`.

**Contextual keywords.** These are ordinary identifiers except in one position each:

| Word | Keyword only | Elsewhere |
| --- | --- | --- |
| `meta` | at the start of the file's `meta { … }` header | the `meta` module (`meta.frame()`) |
| `state` | at the start of an item (`state: T = …`) | the `state` module (`state.get()`) |
| `par`, `race` | when the next token is `{` | the functions `par([…])`, `race([…])` |
| `timeout` | after `with` | an ordinary name |
| `system instruct task data example examples format steps context note include image` | at the start of a prompt section | ordinary names (`context.main()` inside a prompt section is the `context` section followed by an expression) |
| `priority` | after a complete prompt section, on its line | an ordinary name (`let priority = 3`) |
| `where` | directly after the `}` that closes the body of a `fn` or `harness` item | an ordinary name (`let where = 1`) |
| `obligation` | at the start of an item, when `before (` or `dominates (` follows | an ordinary name; `before`, `dominates`, `effects` and `requires` are read by their text and stay names |
| `tool` | at the start of an item (after its attributes and `pub`), followed by a name and `(` | an ordinary name (`let tool = 1`, `fn tool()`) |

**Field names.** A field may be named by any keyword wherever only a field name can stand:
directly before the field's `:` (or `?:`) inside braces, that is in a record type or a variant's
fields, in a record or variant literal or a `with { … }` record, and in a record or variant
pattern. A prompt body's own braces hold sections, not fields, so this does not apply to them.
Nor does it to a word after `let`, `var`, `const` or `|`, or between a closure's parameters:
there the word starts a pattern or names a variable, and it stays a keyword.
The plain form is the only form, and `ratio fmt` writes it:

```ratio
type Idea = { test: Str, type?: Str, match: Int }

fn read() -> Str {
  let idea: Idea = { test: "a", match: 1 }
  let { test: t, .. } = idea    // read by pattern
  let n = idea.match            // read as a member
  t
}
```

A keyword has **no shorthand** (`{ test }` is `P0001`, and the message gives `test: value`),
since no binding can have that name. A JSON member whose name is not an identifier
(`content-type`) still has no field form; read such a value as `Json`.

**Members.** After `.`, `?.` and `::`, any keyword is an identifier, so `model.loop`,
`meta.harness` and `e.kind is Denied` need no escaping.

**Literals.**

| Literal | Examples | Type |
| --- | --- | --- |
| Integer | `0`, `42`, `1_000`, `0x1F` | `Int` (64-bit signed; overflow is an `Invalid` error, never wraps) |
| Quantity | `20k`, `1.5M` | `Int`, scaled by 1,000 or 1,000,000; the result must be whole |
| Float | `0.5`, `1e-3`, `2.0` | `Float` (IEEE 754 binary64) |
| Duration | `500ms`, `30s`, `5m`, `2h` | `Duration` (whole microseconds, chapter 03); the literal must be a whole number of its unit |
| Money | `$0.50`, `$12` | `Money` (US dollars, exact to 1e-6) |
| Boolean | `true`, `false` | `Bool` |
| None | `none` | `T?` for any `T` |
| String | `"Hello, {name}!"` | `Str`, or `Untrusted<Str>` if an interpolated part is untrusted |
| Raw string | `r"C:\path\{not interpolated}"` | `Str` |
| Long string | `"""` … `"""` | `Str`; common indentation and the first and last blank lines are removed |
| Raw long string | `r"""` … `"""` | `Str`, no interpolation, same dedent |

**Numbers.** These rules are lexical; breaking one is an error of the token reader.

- **Digits.** Decimal digits, or hexadecimal after `0x` (lower-case `x`; the digits `0-9a-fA-F`).
  Leading zeros are allowed and mean nothing: `007` is 7 (there are no octal literals).
- **Separators.** `_` may appear between two digits, and only there: with a digit on both sides,
  in decimal and hexadecimal digits alike, in the whole part, the fraction and the exponent
  (`1_000`, `0xFF_FF`, `1_000.000_1`, `1e1_0`). `1_`, `1__0`, `_1` (an identifier), `1._5` and
  `1e_5` are not numbers with separators.
- **Floats** have a fraction (`.` followed by a digit), an exponent (`e` or `E`, an optional sign,
  digits), or both; the value must be finite. `1.` and `.5` are not floats, and `0..n` is a range.
- **Units.** A quantity (`k`, `M`) or duration (`ms`, `s`, `m`, `h`) unit follows the digits
  directly; any other letters after a number are an error. A quantity may have a fraction but no
  exponent, and must scale to a whole number (`1.5k` is 1,500; `1.0005k` is an error).
- **Durations** are whole numbers of their unit, so `1.5s` is a lexical error (write `1500ms`).
  The value is the number times the unit in **microseconds** (`500ms` is 500,000 µs), and it
  must fit in 64 bits, signed; the range is checked in microseconds.
- **Range.** An integer literal must fit in 64 bits, signed. The literal has no sign: `-x` is
  negation applied to `x`, so `-9223372036854775808` cannot be written (its literal is out of
  range before the negation); write `-9223372036854775807 - 1`.

### Strings and interpolation

The lexer has a mode stack. In **code mode** it reads tokens; `"`, `"""`, `r"` and `r"""` push a
**string mode**. In string mode:

```ebnf
string_body     = { string_char | escape | interpolation } ;
string_char     = ? any character except "\", "{", "}" and the closing quote;
                    a line break only in long strings ? ;
escape          = "\" , ( "n" | "r" | "t" | "\" | '"' | "{" | "}" | "u{" , hex , { hex } , "}" ) ;
interpolation   = "{" , code_tokens , [ ":" , format_spec ] , "}" ;
format_spec     = { ? any character except "{", "}" and line breaks ? } ;
```

- **Ends.** A short string ends at the first unescaped `"`. A long string ends at the **first**
  `"""`: up to two `"` in a row are text, and a long string cannot contain three (write `\"`
  for one of them; a raw long string cannot contain three at all). A line break ends a short
  string with an error.
- **Line ends.** In long strings and raw long strings a line end is part of the text, and a
  `\r\n` line end reads as `\n`; an escaped `\r` or `\n` is that character.
- `{` pushes code mode with a brace depth of 0. In it, `(`, `[` and `{` raise the depth and
  `)`, `]` and `}` lower it; a `:` at depth 0 starts the format spec (so a record literal or a
  `match` inside an interpolation must be parenthesised), and a `}` at depth 0 ends the
  interpolation and pops back to string mode.
- Interpolations nest: a string inside an interpolation pushes another string mode, so
  `"{if ok { "yes" } else { "no" }}"` is valid. The depth of nesting is limited (chapter 07).
- In a short string an interpolation may not contain a line break; in a long string it may.
- A lone `}` in string mode is an error; write `\}`.
- Raw strings have no escapes and no interpolation; `{` and `}` are characters.
- `{expr}` inserts `text.show(expr)`; `{expr:fmt}` applies a format spec: `.2` (two decimals),
  `>6` and `<6` (right and left alignment in a width), `json` (compact JSON).

**Long-string dedent.** The text of a long string (raw or not) is cooked in these steps, after
escapes are decoded and with each interpolation kept as a placeholder:

1. Split the text into lines at its line ends. Only literal line ends split lines; an escaped
   `\n` does not.
2. If there are at least two lines, a first line holding only spaces and tabs (or nothing) is
   removed with the line end after it, and a last line holding only spaces and tabs is removed
   with the line end before it. So the rest of the opening `"""`'s line and the indentation
   before the closing `"""` are dropped when blank.
3. Of the remaining lines that are not blank (a line holding an interpolation is never blank),
   take the smallest number of leading indentation characters. Indentation is literal spaces and
   tabs, each counting as one character (tabs are not expanded); an escaped `\t` or `\u{20}` is
   never indentation, and an interpolation ends a line's indentation.
4. Remove up to that many leading indentation characters from every remaining line, blank or
   not, and join the lines with `\n`.

**Statement ends.** The grammar uses `;` to separate statements, and allows one after the last.
The parser's token reader inserts one at a line end when **all** of these hold:

1. the innermost open delimiter is a **block** or a **prompt body**, or there is none (the
   **top level of the file**); never `( )`, `[ ]`, an interpolation, a record literal or record
   type, an enum body, a `match` or `catch` arm list, or a declaration head from `fn`, `harness`
   or `prompt` up to the `{` of its body;
2. the line's last token is an identifier, a literal, `)`, `]`, `}`, `?`, or one of `break`,
   `continue`, `return`, `none`, `true`, `false`; or it is a `>` that closes a generic argument
   list, or a `??` that ends a type, when the statement is a type declaration (it began with
   `type`) or a prompt's `format` section (see below);
3. the next non-blank line does not start with `.` (including `..` and `..=`), `?.`, `|>`, `??`,
   `and`, `or`, `else` or `catch`, nor, when the line's last token is the `}` closing the body of
   a `fn` or `harness` item, with `where`. Lines holding only a `//` comment count as blank; a
   line holding a `///` documentation comment does not.

One more case never inserts: a line that holds only **attributes** (`@turn`, `@allow(read_file)`,
one or several) does not end a statement, although its last token is an identifier or `)`. The
attribute belongs to the item on the lines below it. An attribute counts as such when its `@`
starts a statement or item (at the start of the file, or after `;`, `{` or another attribute);
it lasts through its name and, when present, its parenthesised arguments.

A `>` is otherwise never the last token of a statement, because it is the comparison operator,
and `??` because it is the coalescing operator. Inside a type declaration (`type T = List<Int>`,
`type X = Int??`) and a prompt `format` section (`format Map<K, V>`), a `>` that closes a `<`
opened in the same statement, or a `??` (the double option of a type), ends the statement at
a line end, so the next item or section can start on the next line. The token reader does not
tell a generic `<` from a comparison, so it pairs each `>` with the nearest open `<` of the same
delimiter depth; in these two statements the grammar allows no comparison, so the pairing is
exact. Condition 3 still applies.

A `{` must start on the line of what opens it: the line end before it ends a statement as
usual (after `if c`, `while c`, `for p in xs`, `repeat n`, `with timeout d`, `match x`, `enum E`,
`loop`, `try`, `do`, and so on), and wherever the parser needs a `{` (a block, the branches of
an `if` or `for`, a match or catch arm list, an enum body, a record, an import list, a prompt
body) it reports a `{` that follows an inserted `;` once, as `P0008`, and reads it anyway. A `fn`, `harness` or `prompt` head, which has no expression to end a statement,
may span lines up to its `{` (condition 1).

So pipelines and `else` on the next line continue an expression; inside a `match`, `catch`, enum
or record the line breaks are only whitespace and the entries are separated by commas; a
harness's `with` configuration and body may start on lines of their own. A `with` at the start of
a line in a block always begins a new `with` expression statement; a call override
(`f(x) with { … }`) must start on the call's line. The end of the file ends the last line.

**Operators** are read by maximal munch: the reader always takes the longest operator that the
next characters spell, and a token is never split afterwards. So `a<-b` reads `<` then `-`
(there is no `<-` token: a bind in a `do` block is a `<` immediately followed by a `-`, rule 13),
`r??d` reads `??` and `r?.f` reads `?.` (so neither is the postfix `?` of rule 14), `a..=b` reads
`..=`, and `T??` in a type is the single token `??`,
which the type grammar accepts in place of two `?` (by chapter 03 a nested option is the option,
so `T??` means `T?`). Where a type ends in `>` and `=` follows, a space is needed: `Map<K, V> = m`,
because `>=` is one token. There is no `>>` operator, so `[Map<Str, List<Int>>]` reads as two `>`.

## Operators and precedence

From lowest to highest binding:

| Level | Operators | Associativity | Meaning |
| --- | --- | --- | --- |
| 1 | `\|>` | left | `x \|> f(a)` is `f(x, a)` |
| 2 | `??` | right | `x ?? d`: the value of an option, or `d` when it is `none` |
| 3 | `or` | left | Short-circuit boolean or |
| 4 | `and` | left | Short-circuit boolean and |
| 5 | `not` | prefix | Boolean not |
| 6 | `== != < <= > >= in is` | none | Comparison; `x in xs` membership; `x is Variant` enum test |
| 7 | `.. ..=` | none | Ranges (`0..n` excludes `n`) |
| 8 | `+ -` | left | Numbers, durations, money; `+` also joins strings and lists |
| 9 | `* / %` | left | `/` on `Int` truncates toward zero; division by zero is `Invalid`, for `Float` too |
| 10 | `-` | prefix | Negation |
| 11 | `f(…)`, `f::<T>(…)`, `.name`, `?.name`, `[i]`, `with {…}`, `?` | postfix, left | Call, call with type arguments, field or method, optional chaining, index, call overrides, the `Ok` value of a `Result` or a raise of its error (rule 14) |

Equality is structural on values. Handles (chapter 03) compare by identity. Comparison of
`Float` follows IEEE 754 (`NaN != NaN`); `list.sort` orders `NaN` last.

## Grammar

The grammar is EBNF (ISO 14977 style: `{ }` repetition, `[ ]` option, `|` choice, `( )`
grouping, terminals in double quotes). `IDENT`, `INT`, `QUANTITY`, `FLOAT`, `DURATION`, `MONEY`,
`STRING` and `RAW_STRING` are lexical tokens defined above (`STRING` includes its
interpolations); `;` includes inserted semicolons. `MEMBER` is an identifier or any keyword.

The parser applies the grammar strictly. A trailing comma is accepted only where a production
shows `[ "," ]`; a `return`, `break`, `continue` or `raise` (a `jump_expr`) is an `expr`, so it
may be a statement, an argument or an arm body, but it is not an operand: `1 + return` and
`not break` are errors; and `()` is the unit type only, never an expression.

Parser nesting is the depth of the syntax tree: each nested expression, type or pattern counts
one level, and so does each prefix operator (`not`, `-`) and each link of a postfix, binary or
`|>` chain, so `a.b.c.d` is deeper than `a`. The limit is `max_nesting` (default 128, chapter
07); exceeding it is `P0002` and parsing stops. A `defer` block and a
prompt `if` or `for` section each count one level too. (If no thread with a large stack can be
started for the parser, the limit, the token reader's included, is clamped to 12; see "Canonical
form".)

```ebnf
module          = [ meta_decl ] , { item } , EOF ;
meta_decl       = "meta" , record_lit , ";" ;

item            = { attribute } , [ "pub" ] , declaration , ";"
                | test_decl , ";" ;
declaration     = import_decl | type_decl | enum_decl | const_decl
                | fn_decl | harness_decl | tool_decl | prompt_decl | state_decl
                | obligation_decl ;
attribute       = "@" , IDENT , [ "(" , [ arguments ] , ")" ] ;

import_decl     = "import" , import_path , [ "as" , IDENT ]
                , [ "{" , IDENT , { "," , IDENT } , "}" ] ;
import_path     = STRING | source_name ;
source_name     = [ IDENT , ":" ] , name_path , { "/" , name_path } , [ "@" , STRING ] ;
name_path       = IDENT , { "." , IDENT } ;
                  (* std:debate, user:critics.strict, plugin:acme/review @"^1", authored:session/vote *)

type_decl       = "type" , IDENT , [ type_params ] , "=" , type ;
enum_decl       = "enum" , IDENT , "{" , variant , { "," , variant } , [ "," ] , "}" ;
                  (* no type parameters: only built-in enums (Result<T>, Fold<A>, chapter 06)
                     may be generic; the parser reads parameters after the name so that the
                     checker can refuse them by name, C0033 *)
variant         = IDENT , [ record_type ] ;
type_params     = "<" , IDENT , { "," , IDENT } , ">" ;
const_decl      = "const" , IDENT , [ ":" , type ] , "=" , expr ;
fn_decl         = "fn" , IDENT , [ type_params ] , "(" , [ params ] , ")" , [ "->" , type ]
                , [ effects_clause ] , block , [ where_block ] ;
harness_decl    = "harness" , IDENT , "(" , [ params ] , ")" , [ "->" , type ]
                , [ effects_clause ] , [ "with" , record_lit ] , [ section_policy ]
                , block , [ where_block ] ;
tool_decl       = "tool" , IDENT , "(" , [ params ] , ")" , [ "->" , type ]
                , [ effects_clause ] , [ "with" , record_lit ] , [ section_policy ]
                , block , [ where_block ] ;
section_policy  = "context" , "{" , [ policy_section , { ";" , policy_section } , [ ";" ] ] , "}" ;
policy_section  = "manifest" | "memories" , [ "<=" , expr ] | "commitments" , "(" , expr , ")"
                | "pins" | "turn" | "order" , expr ;
                  (* chapter 04, "Section policies". Every word is contextual: "context" is read
                     by its text when "{" follows it after a declaration's configuration. The
                     clause is sugar for the configuration field `sections`; the checker allows it
                     only on an entry (C0070) *)
effects_clause  = "effects" , ":" , IDENT ;
                  (* R-RT/EFFECT, chapter 03 "Effect classes": "effects" is contextual, read by
                     its text when ":" follows it in a declaration head; the only class is
                     `model`, and the checker refuses any other name (C0066) *)
                  (* "tool" is contextual; a Ratio tool, chapter 06 `tools`: the checker
                     requires `pub` (C0060) and `-> type` (C0024, as for every harness) *)
where_block     = "where" , "{" , [ let_stmt , { ";" , let_stmt } , [ ";" ] ] , "}" ;
                  (* "where" is a keyword only here, rule 15 *)
prompt_decl     = "prompt" , IDENT , "(" , [ params ] , ")" , prompt_body ;
obligation_decl = "obligation" , ( "before" , "(" , effect_kind , { "|" , effect_kind } , ")"
                                 | "dominates" , "(" , "effects" , ":" , "["
                                   , effect_kind , { "," , effect_kind } , [ "," ] , "]" , ")" )
                , "requires" , IDENT , "(" , [ arguments ] , ")" ;
effect_kind     = name_path , [ "(" , [ arguments ] , ")" ] ;
                  (* the arguments name roles: `write_file(path: file, content: change)` *)
                  (* R-HL/R6, chapter 07 "Obligations and invariants": "obligation" is contextual;
                     the checker refuses `pub` and attributes on it and checks the kinds, the
                     check and the pinned arguments (C0061) *)
state_decl      = "state" , ":" , type , "=" , expr ;
test_decl       = "test" , STRING , block ;
params          = param , { "," , param } , [ "," ] ;
param           = IDENT , ":" , type , [ "=" , expr ] ;

(* Types *)
type            = base_type , { "?" | "??" } ;                  (* "??" counts as two "?" *)
base_type       = type_name , [ "<" , type , { "," , type } , ">" ]
                | "[" , type , "]"                                   (* list *)
                | record_type
                | "(" , [ type , { "," , type } ] , ")"               (* tuple; () is Unit *)
                | "fn" , "(" , [ type , { "," , type } ] , ")" , "->" , type
                | "harness" , "(" , [ type , { "," , type } ] , ")" , "->" , type ;
type_name       = IDENT , { "." , IDENT } ;
record_type     = "{" , [ field_type , { "," , field_type } , [ "," ] ] , "}" ;
field_type      = { attribute } , IDENT , [ "?" ] , ":" , type , [ STRING ] ;   (* STRING: schema description *)

(* Blocks and statements *)
block           = "{" , [ statement , { ";" , statement } , [ ";" ] ] , "}" ;
statement       = let_stmt | var_stmt | assign_stmt | defer_stmt | expr ;
do_statement    = bind_stmt | statement ;                  (* directly in a do block, rule 13 *)
bind_stmt       = pattern , "<-" , expr ;                  (* "<-" is "<" immediately followed by "-" *)
let_stmt        = "let" , pattern , [ ":" , type ] , "=" , expr ;
var_stmt        = "var" , IDENT , [ ":" , type ] , "=" , expr ;
assign_stmt     = place , ( "=" | "+=" | "-=" | "*=" | "/=" ) , expr ;
place           = IDENT , { "." , MEMBER | "[" , expr , "]" } ;
defer_stmt      = "defer" , block ;

(* Expressions *)
expr            = jump_expr | pipe_expr ;
jump_expr       = "return" , [ expr ] | "break" , [ expr ] | "continue"
                | "raise" , expr ;
pipe_expr       = coalesce_expr , { "|>" , ( postfix_expr | "." , MEMBER , { postfix } ) } ;
                  (* a method stage: x |> .m(a) is x.m(a) *)
coalesce_expr   = or_expr , [ "??" , coalesce_expr ] ;
or_expr         = and_expr , { "or" , and_expr } ;
and_expr        = not_expr , { "and" , not_expr } ;
not_expr        = "not" , not_expr | compare_expr ;
compare_expr    = range_expr , [ compare_op , range_expr ] ;
compare_op      = "==" | "!=" | "<" | "<=" | ">" | ">=" | "in" | "is" ;
range_expr      = add_expr , [ ( ".." | "..=" ) , add_expr ] ;
add_expr        = mul_expr , { ( "+" | "-" ) , mul_expr } ;
mul_expr        = unary_expr , { ( "*" | "/" | "%" ) , unary_expr } ;
unary_expr      = "-" , unary_expr | postfix_expr ;
postfix_expr    = primary , { postfix } ;
postfix         = [ "::" , type_args ] , "(" , [ arguments ] , ")"
                | "." , MEMBER
                | "?." , MEMBER
                | "[" , expr , "]"
                | "with" , record_lit                    (* call overrides, chapter 04; same line *)
                | "?" ;                                  (* rule 14 *)
type_args       = "<" , type , { "," , type } , ">" ;
arguments       = positional , { "," , positional } , { "," , named } , [ "," ]
                | named , { "," , named } , [ "," ] ;
positional      = expr ;
named           = IDENT , ":" , expr ;

primary         = literal | IDENT | "_" | "(" , expr , ")" | tuple_lit | list_lit | record_lit
                | variant_lit | if_expr | match_expr | for_expr | while_expr | loop_expr
                | repeat_expr | try_expr | par_expr | race_expr | with_expr | do_expr
                | closure | prompt_expr ;
literal         = INT | QUANTITY | FLOAT | DURATION | MONEY | STRING | RAW_STRING
                | "true" | "false" | "none" ;
tuple_lit       = "(" , expr , "," , [ expr , { "," , expr } ] , ")" ;
list_lit        = "[" , [ list_item , { "," , list_item } , [ "," ] ] , "]"
                | "[" , expr , comp_for , { comp_for | comp_if } , "]" ;   (* rule 11 *)
list_item       = [ ".." ] , expr ;                       (* ..xs splices a list *)
comp_for        = "for" , pattern , "in" , pipe_expr ;
comp_if         = "if" , expr ;
record_lit      = "{" , [ field_init , { "," , field_init } , [ "," ] ] , "}" ;
field_init      = IDENT , ":" , expr | IDENT | ".." , expr ;   (* shorthand; spread *)
variant_lit     = type_name , record_lit ;                (* Denied { by: user }, Ok { value: v } *)

if_expr         = "if" , condition , block , [ "else" , ( if_expr | block ) ] ;
condition       = "let" , pattern , "=" , expr | expr ;
match_expr      = "match" , expr , "{" , match_arm , { "," , match_arm } , [ "," ] , "}" ;
match_arm       = pattern , [ "if" , expr ] , "=>" , expr ;
for_expr        = "for" , pattern , "in" , expr , block ;
while_expr      = "while" , condition , block ;
loop_expr       = "loop" , block ;
repeat_expr     = "repeat" , expr , block ;
try_expr        = "try" , block , "catch" , ( "{" , catch_arm , { "," , catch_arm } , [ "," ] , "}"
                                            | IDENT , block ) ;
catch_arm       = pattern , [ "if" , expr ] , "=>" , expr ;
par_expr        = "par" , "{" , expr , { ";" , expr } , [ ";" ] , "}" ;
race_expr       = "race" , "{" , expr , { ";" , expr } , [ ";" ] , "}" ;
with_expr       = "with" , "timeout" , expr , block , [ "else" , block ]
                | "with" , record_lit , block ;
do_expr         = "do" , "{" , [ do_statement , { ";" , do_statement } , [ ";" ] ] , "}" ;
closure         = "|" , [ closure_param , { "," , closure_param } ] , "|" , ( expr | block )
                | "||" , ( expr | block )
                | "fn" , "(" , [ params ] , ")" , [ "->" , type ] , block ;
closure_param   = alt_pattern , [ ":" , type ] ;          (* no top-level "|" alternatives *)

(* Patterns *)
pattern         = alt_pattern , { "|" , alt_pattern } ;
alt_pattern     = "_" | literal | IDENT , [ "@" , alt_pattern ]
                | type_name , [ record_pattern ]          (* enum variant, possibly qualified *)
                | "(" , pattern , "," , [ pattern , { "," , pattern } ] , ")"
                | "[" , [ list_pattern , { "," , list_pattern } ] , "]"
                | record_pattern ;
list_pattern    = pattern | ".." , [ IDENT ] ;
record_pattern  = "{" , [ ( field_pattern , { "," , field_pattern } , [ "," , ".." ]
                          | ".." ) , [ "," ] ] , "}" ;
field_pattern   = IDENT , [ ":" , pattern ] ;

(* Prompts, chapter 05 *)
prompt_expr     = "prompt" , prompt_body ;
prompt_body     = "{" , [ prompt_section , { ";" , prompt_section } , [ ";" ] ] , "}" ;
prompt_section  = section , [ "priority" , expr ] ;   (* not after an "if" or "for" section *)
section         = "system" , expr
                | "instruct" , expr
                | "task" , expr
                | "data" , expr , [ "as" , expr ]
                | "image" , expr , [ "as" , expr ]
                | "example" , expr , "->" , expr
                | "format" , type
                | "steps" , expr
                | "context" , expr
                | "note" , expr
                | "include" , expr
                | "examples" , expr , { "," , IDENT , ":" , expr }
                | "if" , expr , prompt_body , [ "else" , prompt_body ]
                | "for" , pattern , "in" , expr , prompt_body ;
```

### Disambiguation rules

1. **Blocks and records.** These rules decide what a `{` opens, in this order:
   - **Head keywords.** After a keyword that takes a block (`if`, `else`, `for`, `while`,
     `loop`, `repeat`, `try`, `catch`, `defer`, `do`, `fn`, `harness`, `test`) and after the head
     expression of `if c`, `while c`, `for p in xs`, `repeat n` and `with timeout d`, `{` starts a
     block. Directly after `catch`, `{` starts the arm list; after `match x` and `enum E`, the
     arm list and the enum body. After a `:`, `fn()` is a function expression, whose `{` starts a
     block, when a `{` follows it or its result type (`{ run: fn() {} }`, `g(a: fn() -> T { x })`);
     otherwise it is a function type (`let f: fn() -> T = h`).
   - **`with` and a record.** After a `with` that begins an expression (not `with timeout`, not a
     call override after `)`, not a harness's configuration in its declaration head), the first
     `{` is the configuration record and the next one the block. In a declaration head,
     `with { … }` is the configuration record and the `{` after it the body.
   - **Variant literals.** Elsewhere in expression position, a `{` directly after a type name (an
     identifier spelled `UpperCamel`, possibly qualified as `Verdict.Fail`) starts a variant or
     record literal (rule 3), including the shorthand `Denied { by }`.
   - **Records.** Elsewhere in expression position, including a closure body, `{` starts a
     **record literal** when the next token is `}` or `..`, or an identifier followed by `:` or
     `,`; otherwise it starts a block. So `|c| { steps: c.steps }` returns a record,
     `|c| { x }` is a block returning `x`, and a one-field shorthand record is written `{ x, }`.

   A record or variant literal in an `if`, `while`, `for`, `match`, `repeat` or `with timeout`
   head must be parenthesised. The token reader needs these decisions for semicolon insertion
   before any parsing, so it approximates the parser with the keyword that led to the `{` plus
   this rule. The parser does not repeat the decision: it takes the brace kind the token reader
   attached to each `{` and `}` (the reader's decision is the rule's decision), and reports
   `P0003` when the kind does not fit the production being parsed.
2. **Type arguments** use the turbofish: `json.decode::<Plan>(j)`, `model.generate_as::<Note>(p)`.
   Bare `<` is always the comparison operator in expressions.
3. **Variant literals.** `Name { … }` in expression position (outside heads, rule 1) constructs
   the payload variant `Name`, which must resolve to a variant with exactly those fields.
4. **Block values.** A block's value is its last statement when that statement is an expression;
   otherwise `()` (Unit). Inserted semicolons do not change a block's value.
5. `|` begins a closure in primary position and separates patterns in a pattern; there is no
   bitwise-or operator. A closure parameter is a single pattern without top-level `|`.
   The commas of a closure's parameter list never end a `match` arm: in
   `a => |x, y| match n { … }` the `{` still opens the inner `match`'s arms.
6. **Patterns.** In a `match` or `catch` arm, an identifier that resolves to a variant of the
   scrutinee's enum (rule 10) or a qualified `type_name` naming a variant is a variant pattern;
   any other bare identifier binds.
7. `x with { … }` binds tighter than any binary operator, must start on the line of the call, and
   applies only to a call expression whose callee is a harness (chapter 04); on anything else it
   is a type error.
8. `in` inside `for … in` is the loop keyword, not the membership operator.
9. **Arguments.** Positional arguments come first, then named ones; each parameter is given at
   most once. A closure argument after named ones must be named (`par_map(xs, f: |x| …, limit: 4)`)
   or moved before them (`par_map(xs, |x| …, limit: 4)`).
10. **Contextual variants.** Where the expected type is an enum, a bare identifier that is not a
    **local** binding and names one of its unit variants resolves to that variant
    (`effort: high`, `context: fresh`, `mode: plan`); names from the prelude and imports do not
    block this, so `fail` matches `Verdict.fail` even though `fail(…)` is also a function. Where
    the expected type is `ToolSet` or `ToolName`, a bare identifier that is not a local binding
    names a tool (`tools: [read_file, grep]`); a name that is a `tool` item in scope names that
    Ratio tool by its qualified name `ratio__<package>__<tool>`, and only in the list written as a
    `model.chat`'s or `model.loop`'s `tools` (chapter 06, `tools`, *Ratio tools*). `ContextMode`'s variant `none` is spelt like the
    keyword: where a `ContextMode` is expected (including the optional configuration field
    `context`), `none` is that variant; where a `ContextMode?` is, it is the absent value, and
    a pattern names the variant `ContextMode.none`. Everywhere else the qualified form is needed
    (`Effort.high`).
11. **Comprehensions.** After the first element of a list literal, `for` (which no other list
    allows) makes a comprehension: `[f.path for f in files if f.size > 0]`,
    `[(a, b) for a in xs for b in ys if a < b]`. The first clause is a `for`; the source of a
    `for` clause is a `pipe_expr`, which the next `for` or `if` ends (`in` there is the loop
    keyword, rule 8). A record or variant literal in a clause must be parenthesised, as in a
    loop head (rule 1).
12. **Placeholders.** `_` in expression position stands for the parameter of an implicit
    one-parameter closure, whose body is the **smallest argument, pipe stage or call that
    properly contains the `_`**: `xs.map(_ + 1)` is `xs.map(|a| a + 1)`, a bare `_` argument
    makes the call the body (`add(_, 2)` is `|a| add(a, 2)`, `f(g(_))` is `f(|a| g(a))`), and a
    method call's receiver is not an argument (`xs.map(_.path.len())` is
    `xs.map(|a| a.path.len())`). A pipe stage holding a `_` is itself the closure, called with
    the piped value: `xs |> list.take(_, 3)` is `xs |> (|a| list.take(a, 3))`. A `_` never
    crosses a closure, a block, a statement, a `match` or `catch` arm, a comprehension's
    element or clause (but its first source), or an item's initialiser: there the expression
    holding it is the body (`let f = _ + 1` is `let f = |a| a + 1`). Each implicit closure
    holds one `_`; a second is `P0011`. A `_` that is the whole of such a position
    (`let f = _`, `xs |> _`) has nothing to be a closure of: `P0012`. In patterns `_` keeps its
    wildcard meaning.
13. **Binds.** A statement directly in a `do` block is a bind when, at its top level, before
    the statement's end, a `<` is immediately followed by a `-` and every token before them can
    belong to a pattern (names, literals, `.`, `..`, `@`, `|`, `,` and bracketed groups, but
    not a call: `f(x)<-y` stays a comparison). `do { x <- y }` binds; `do { x < -y }`, with a
    space, compares. A `x<-y` in a block nested inside a `do` block is a comparison (the
    checker hints, `C0051`). A `do` block holding a bind is a **chain block** (chapter 03).
14. **Postfix `?`.** `e?` takes the `Ok` value of a `Result` or raises its error (chapter
    03). The token reader is unchanged, so `r?.f` is optional chaining and `r ?? d`
    coalescing; `(r?).f` is written `r? .f` (the canonical form), and `r? ?? d`, `r?[i]` and
    `r?(x)` apply to `r?`. A line starting with `.` continues `r?`; `r?` at a line end ends a
    statement (condition 2); `{ r? }` is a block (rule 1 skips a `?` only before `:` or `,`).
    Types (`T?`) and optional fields (`x?: T`) are read in type position only.
15. **`where`.** Directly after the `}` of a `fn` or `harness` item's body, `where` (on the same
    line or the next) opens a block of `let` statements (anything else there is `P0013`).
    Everywhere else `where` is an identifier.
16. **Section clauses.** `priority` is a keyword only directly after a complete section other than
    a prompt `if` or `for`, on the same line: an expression never juxtaposes with a name, so
    `data x priority 3` cannot be read another way, and `priority` stays an ordinary name
    everywhere else. A second clause on one section, and a clause after a prompt `if` or `for`
    (whose sections take their own), are `P0014`. The clause is the section's `include` of
    `model.prioritize(prompt { section }, n)`, spliced without the included mark (chapter 05,
    *Fitting a prompt*), and the
    section it follows renders as written in place. `examples` is a section word at the start of a
    prompt section, like the others; its arguments are named, in any order, after the pool, and it
    stands for `include model.examples(pool, …)` when the pool is an `ExamplePool<Str>` and for
    `include model.examples_framed(pool, …)` for any other pool (chapter 05, *Dynamic examples*);
    a positional argument after the pool is `P0001`.

### Constants

A `const` initialiser is evaluated once, when the package is loaded. It may use literals, other
constants, operators, and calls of **pure** functions and pure built-ins (`model.route`,
`text.*`, `list.*`, …); the checker refuses calls that make effects (model calls, tools, the
clock, randomness). `const CRITIC: ModelRef = model.route(tier: frontier)` is therefore valid: it
builds a reference and resolves nothing until a call uses it. The scheduler's constructs (`par`,
`race`, `par_map`, `par_map_settled`, `timeout`) are effects the host's scheduler runs, so a
constant may not use them, even over pure functions; neither may a parameter default or a
declared configuration (chapter 04).

### Canonical form

The canonical printer (`ratio_syntax::print`) writes a parsed module back as source. For every
tree the parser builds without errors, whose printed text is **within the source limit**
(chapter 07), that text reads back as the same tree and printing it again gives the same text.
The limit matters because printing adds bytes: it indents by nesting depth, so the text of a deep
tree can be larger than the source it came from (255 nested `if a {` print to about 264,000 bytes,
over the 256 KiB limit, and the printed text is refused with `L0013`); the printer does not
shorten it. Its choices are:

- **Statement ends.** A statement ends with a line end. The printer also writes an explicit `;`
  after a statement whose last token is a `>` or `??` closing a type, or that holds a `fn` or
  `harness` type outside brackets with no `{` after it, although the reader would insert one at
  a line end in a type declaration or `format` section; both spellings read as the same tree.
  The last statement of a block needs none.
- **Lists.** An `import` name list takes no trailing comma (`{ a, b }`). A record with one
  shorthand field is written `{ x, }`, so that rule 1 does not take it for a block.
- **Functional forms** are written as they were read: a comprehension on one line, an implicit
  closure as its body (with its `_`), a method stage as `|> .m(…)`, a bind as `p <- e`, and
  `where { … }` after the body's `}`. After `e?`, a `.` or `?` that follows is preceded by a
  space (`r? .f`, `r? ?`), which would otherwise read as `?.` or `??`.
- **Literals.** Integers in decimal. A quantity is written with `M` only for a whole number of
  millions, otherwise with `k` and up to three decimals (`1.5k`, `1500k`). A duration is written in
  the largest of `h`, `m`, `s`, `ms` that holds it whole (`120m` is `2h`, `90m` stays `90m`).
  Money is `$12` when whole, otherwise with at least two decimals (`$0.50`). Ranges have no
  spaces (`0..n`, `a..=b`).
- **Long strings.** A long string is written on several lines, its closing `"""` on a line of
  its own at the statement's indentation; `"`, `{`, `}`, `\` and tab are escaped, and a leading
  space that the dedent would strip is written `\u{20}`. A raw long string is written with its
  lines at column 0, because it has no escapes to tell indentation from text. A raw long string
  whose non-blank lines all share indentation has no canonical form (the parser never builds one,
  since its dedent removes that indentation; a hand-built tree can): the printer still writes it
  at column 0, and it reads back dedented.

`print` and the tree dump run on a thread with a large stack, like the parser. If no such thread
can be started, they run on the caller's stack and refuse trees deeper than 12 levels (the printer
writes `<too deep>` and the dump `(too-deep)` there), and the parser clamps `max_nesting` (the token reader's too) to 12,
so a deeper source gets `P0002`.

## Dialects

A file's `meta` header may carry the field `dialect`, whose value is the bare name `lite` or
`full`. `full` is the default, the whole language of these chapters. `lite` is a **strict
subset** written for harnesses a small local model writes: the checker admits the 40 built-ins
of the table below and refuses every other built-in the file names with `C0065`. Nothing else
changes at check time. A Lite file parses, resolves, type-checks and lowers as the same file
without the field, with the same IR and closure hashes (the dialect is a flag on the lowered
module, outside the canonical form), and runs the same except that every frame of a Lite file
has its tools cut to the read tools (below). Lite only removes capability: a Lite file can be
refused where the full language would accept it, never accepted where it would not.
A value that is neither `lite` nor `full` (a string, a path, a name other than these two), and a
second `dialect` field, are `C0065` at the value.

```text
meta { name: "scan", version: "1.0.0", description: "Reads a file", dialect: lite }
```

**Scope.** The dialect is read from the file's own header and applies to the built-ins that file
names: by path (`text.upper`), as a method (`s.upper()`), in a pipe stage, or as a function
value (`list.map(xs, text.upper)`); each is one `C0065` at the name. A built-in the checker
writes itself (a comprehension's lowering, an interpolation, `?`) is not named by the author and
is not refused. An imported file is checked under its own header, so a Lite file may call a
function of a full file: what it can do is bounded by the frame's authority (chapter 04), which
no dialect widens, and not by the dialect.

**What Lite admits.** The agent loop and structured generation over the frame's own conversation
(`model.loop`, `model.generate`, `model.generate_as`, `model.choose`, `context.current`,
`context.append_user`), the read tools and their narrowing (`tools.read_file`, `tools.list_dir`,
`tools.glob`, `tools.grep`, `tools.narrow`), nine `text` and twelve `list` helpers (below),
`think.steps` and `think.self_consistency`, the evaluation records (`eval.expect`,
`eval.metric`) and the checks `assert`, `assert_eq`, `ensure` and `fail`. The table is the
checker's own (`ratio_check::dialect::LITE_BUILTINS`), and every entry is a built-in of chapter
06 (a test fails when one is not).

| Family | Admitted |
| ------ | -------- |
| `model` | `loop`, `generate`, `generate_as`, `choose` |
| `context` | `current`, `append_user` |
| `tools` | `read_file`, `list_dir`, `glob`, `grep`, `narrow` |
| `text` | `len`, `is_empty`, `trim`, `lower`, `contains`, `split`, `lines`, `join`, `replace` |
| `list` | `len`, `get`, `first`, `push`, `concat`, `map`, `filter`, `fold`, `find`, `any`, `all`, `sort` |
| `think` | `steps`, `self_consistency` |
| `eval` | `expect`, `metric` |
| prelude functions | `assert`, `assert_eq`, `ensure`, `fail` |

**Tool names and frame configuration.** Lite also restricts what the file may *name*, not only
the built-ins it calls. In a `ToolName` or `ToolSet` position (a frame's `tools`, a `need` or
`want` entry, the `tools` of `model.chat` and `model.loop`, the set given to `tools.narrow`) a
Lite file may write only `read_file`, `list_dir`, `glob` and `grep`, as a bare name or a string;
any other tool, any pattern (`"*"`, `"mcp__x__*"`), and any `tool` item of the file or of an
import is `C0065` at the name. A Lite file declares no `tool` of its own: the declaration is
`C0065` at the tool's name. In a configuration record (a harness's `with { … }` and a call's
`with` override) `context` is `fresh` or `none` (`main`, `fork` and any value the checker cannot
resolve are `C0065`) and `sees` is empty or `none` (any other `sees` is `C0065`), so a Lite
entry never takes the session's conversation or its ambient reads by what it writes. An entry's
default context and `sees`, where the file writes none, are the frame's, chapter 04.

**Tool sets and the run-time clamp.** The engine, not only the checker, keeps a Lite file to the
read tools. The file's `dialect` is recorded in the lowered program beside, not in, the canonical
form (the IR and closure hashes are those of the same file without the field), and every frame
the engine opens for a harness, an entry or a `with` block of a Lite file has its tool set
intersected with `read_file`, `list_dir`, `glob` and `grep` after attenuation. A set the frame
inherits (a harness whose `with` writes no `tools`), is passed as a parameter, takes from an
import (`lib.ALL`, `lib.tools()`) or names by a pattern is therefore cut to those four at the one
place the engine builds a frame's set, and the frames below it are attenuated from it. A Lite
`fn` is not a frame: it runs under its caller's frame and authority, so a Lite function called
from a full-dialect frame holds that frame's tools. The checker gives the same limits as early
diagnostics: `model.loop` called without `tools` (it would offer the caller's set), and any item
of a full-dialect module whose type holds a `ToolName` or `ToolSet`, named or called, are
`C0065`; a Lite module may take a set from another Lite module.

**What Lite leaves out, by family.** Each is refused with `C0065`, and a conformance file
(`conformance/dialect/`) pins each:

- other agents, conversations and the session: `agents`, `context` beyond the two above (the main
  conversation, forks, extra conversations), `session`, `memory`;
- loading, listing and writing harnesses, and introspection of frames: `meta`;
- every write, command, network, browser, MCP and plugin tool, whether called (`tools`
  beyond the five read tools and `narrow`) or named in a tool set (above);
- the trust sites: `trust`, `as_task`, `declassify`;
- concurrency, retries, timeouts and caching: `par`, `race`, `par_map`, `retry`, `timeout`,
  `cached`, `memo`, `once`, `rate_limit`;
- package state, randomness, the clock and logging: `state`, `rand`, `time`, `log`, `trace`;
- every other `model` and `think` built-in, and the data modules (`json`, `re`, `math`, `hash`,
  `map`, `maybe`, `either`, `diff`, `path`, `url`, `codec`, `vec`, `template`) and the rest of `text`
  and `list`.

**The reference.** `ratio doc --dialect lite` prints the Lite reference: each admitted built-in
with its signature, read from the checker's own signature tables and `LITE_BUILTINS`, so it
changes when either does and carries no hand-written text beyond one title line. It is at most
2,000 tokens (a token is four bytes, as the engine's fallback counts), and a test holds it to
that. It is what a small model is shown in place of the chapters.

**Compatibility.** A new checker code and a header field the checker now reads. A header without
`dialect`, and every existing program, check as before; `dialect` was not read by anything, so a
file that already had a field of that name with another value now gets `C0065`.

## A complete small program

```ratio
meta { name: "summarise-dir", version: "0.2.0", description: "Summarise a folder's Rust files" }

/// One file's summary.
type FileNote = {
  path: Str,
  summary: Str "Two sentences at most",
  risky: Bool "True when the file has unsafe code or panics on input",
}

prompt summarise_file(path: Untrusted<Str>, body: Untrusted<Str>) {
  instruct "Summarise this Rust file for a reviewer."
  data body as path
  format FileNote
}

harness summarise(dir: Str) -> [Untrusted<FileNote>]
  with { tools: [glob, read_file], budget: { tokens: 200k, wall: 10m } }
{
  let files = tools.glob("*.rs", path: dir).paths |> list.take(40)
  par_map(files, |path| {
    let body = tools.read_file(path).text
    model.generate_as::<FileNote>(summarise_file(path, body))
  }, limit: 4)
  |> list.sort_by(|n| n.path)
}
```

The result is `[Untrusted<FileNote>]`: `path` and `summary` are model text and stay untrusted,
while `risky` is a `Bool` and is usable directly in conditions (chapter 03, taint).
