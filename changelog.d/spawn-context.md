Added an optional typed `SpawnOpts.context` selector for spawned tasks. Omitting it preserves the
legacy eligible context prefix within the caller's effective scope; `SpawnContext.Fresh` selects
an empty context, and `SpawnContext.Excerpt { transcript }` passes a selected immutable
`Transcript` without converting it to brief text. The child keeps its own `main` conversation.

Hosts must validate the exact excerpt against the current parent conversation before provider
effects, preserving order, selected roles, coherent tool pairs and labels, and refusing foreign,
secret or out-of-scope content. The existing spawn request digest binds this typed selection;
`TAPE_VERSION` remains 10 and transcript text is not stored in tape diagnostics.
