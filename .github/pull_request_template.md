# Pull request

## Summary

<!-- What this pull request does, in two or three short sentences. -->

## Linked issue

Fixes #

<!-- Put the number of the issue this PR closes after "Fixes #". Bugs are tracked as issues, not roadmap nodes. Delete the line if no issue applies. -->

## Kind

<!-- Tick one box and delete the other. -->

- [ ] Node PR. Base is the current `release/<version>` train branch. Cheap CI only.
- [ ] Train PR. Base is `experimental`. Runs the expensive suites.

## Changes

<!-- One bullet per change. -->

## Validation

<!-- Node PR: list the cheap CI jobs that ran (for example `docs`, `license` and `workflows`) and their result. Train PR: list the expensive jobs that ran (for example `rust`, `conformance` and `msrv`, plus the `CI gate (experimental)` result) and their result. -->

<!-- Checks not run, and why: name each one and the reason. -->

## Risk and rollback

<!-- What could break, and how to undo this change (revert commit, config switch, or data step). -->

## Checklist

- [ ] Base is the current `release/<version>` train branch for a node PR, or `experimental` for a train PR
- [ ] Affected docs are updated, or the PR says why none need it
- [ ] No secrets, tokens, keys or private paths are in the diff or the description
- [ ] If this is a security PR, the description names the OS coverage it needs and the result on each
