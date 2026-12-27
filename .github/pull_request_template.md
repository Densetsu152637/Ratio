# Pull request

## Summary

<!-- What this pull request does, in two or three short sentences. -->

## Linked issue

Fixes #

<!-- Put the number of the issue this PR closes after "Fixes #". Bugs are tracked as issues, not roadmap nodes. Delete the line if no issue applies. -->

## Kind

<!-- Tick one box and delete the other. -->

- [ ] Node PR. Base is the current `release/<version>` train branch. Eligible nodes run quick CI.
- [ ] Train PR. Base is the train's integration target, `main` or `experimental`. Runs full CI.

## Changes

<!-- One bullet per change. -->

## Validation

<!-- Report the checks selected by CI and their results. Quick CI covers Rust format, Clippy and Cargo metadata plus docs, license and workflow checks. Full CI includes Rust on Linux, Windows and macOS, conformance and MSRV. Include the result of `CI gate` or `CI gate (experimental)`, according to the base. -->

<!-- Quick CI applies to ordinary nodes when the base includes the release-train CI policy. Security and full-CI labels, sensitive paths, version metadata, build or workflow changes, integration heads and an unreadable policy or diff require full CI. -->

<!-- Checks not run, and why: name each one and the reason. -->

## Risk and rollback

<!-- What could break, and how to undo this change (revert commit, config switch, or data step). -->

## Checklist

- [ ] Base is the current `release/<version>` train branch for a node PR, or the train's `main` or `experimental` integration target for a train PR
- [ ] Affected docs are updated, or the PR says why none need it
- [ ] No secrets, tokens, keys or private paths are in the diff or the description
- [ ] If this is a security PR, the description names the OS coverage it needs and the result on each
