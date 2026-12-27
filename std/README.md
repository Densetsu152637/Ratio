# std: the built-in packages

The sources of the built-in packages (`std:default`, `std:consul_escalation`, `std:deliberation`,
`std:plan_execute_verify`, `std:self_consistency`, `std:tdd_fix` and `std:workflow`) live here,
one folder per package. The `ratio` library (package `ratio-lang`) embeds them at build time,
so a host gets exactly the `std` of the release it depends on. Packages are written here and
never authored at run time: a package of the `std` source cannot be produced by `write_harness`,
a user folder, a plugin or a project.

## Layout

```text
std/
  README.md                this file (not a package)
  <name>/                  one folder per package; `<name>` is the package name
    main.ratio             the entry file (required)
    <more>.ratio           other files, imported by path; subfolders are allowed
```

- `<name>` is a package name: ASCII letters, digits and `_`, not starting with a digit, not a
  keyword (`default`, `tdd_fix`). The package is imported and selected as `std:<name>`.
- Only `.ratio` files are embedded. Other files in a package folder (notes, fixtures) are ignored.
  Links are refused anywhere under `std/`.
- A folder name starting with `.` is ignored; any other folder must be a valid package.
- An empty `std/` (this README only) is valid: the library then embeds no package.

## Manifest

The manifest is the `meta` block of `main.ratio`. All three fields are required and plain strings:

```ratio
meta {
  name: "std:<name>",
  version: "1.0.0",
  description: "One line saying what the package does",
}
```

- `name` is exactly `std:` followed by the folder's name.
- `version` is `MAJOR.MINOR.PATCH` (it is what an import's range, such as `std:debate@^1`, is
  matched against, and what a closure hash names).
- `description` is non-empty.

## Rules of the `std` source

- A `std` package imports only `std` packages (chapter 03, "Trust follows source"), by name
  (`import std:other`) or its own files by path (`import "helper.ratio"`).
- It is checked like any package (syntax, names, types, taint). Declare its tools, effects and
  `@turn` or `@task` entries as chapter 08 describes; `std:default` is the loop of chapter 08.
- Every package here must check with no error; a warning is reported and not fatal.

## Check a package before submitting it

From the repository root:

```sh
cargo run -p ratio-cli -- check --std std/<name>
```

Name several folders to check them together: `... check --std std/default std/tdd_fix`. The
folder is checked as the built-in package `std:<name>` with the rules above, and may import the
other folders named with it and the packages already embedded. Exit status 0 means clean (warnings
allowed), 1 means errors. Layout and manifest problems print as `std-layout` and `std-manifest`
errors. `--json` prints one object per diagnostic.

CI runs the same command on every folder under `std/` (`scripts/check-rust.sh`), and the facade's
`builtin` test (`crates/ratio/tests/builtin.rs`) loads and checks every embedded package through
`ratio::StdRegistry`.

## The embedding API

```rust
for package in ratio::std_packages() {
    // package.name ("default"), package.files (path and source of each .ratio file),
    // package.version(), package.qualified_name() ("std:default")
}
let builtin = ratio::StdRegistry::embedded(); // the `Registry` a `Loader` takes for `std:` names
```

## The examples

`conformance/examples/` holds the examples of chapters 08 and 09 as conformance programs, which
include the sources of several packages here. They are the specification's text; the package
sources in this folder are the shipped ones and may extend them.
