---
section: Added
---

- Added the `model.generate_refined<T>` runtime path. It generates unselected fields, then asks a trusted host to verify selected commitments against evidence and conditionally commit replacements. The path requires Host API v9 refinement operations, durable receipt checks, and a model backend that enforces the locked schema and zero thinking cap. Prompt-authored structural auto-format sections are omitted on both stages; each stage uses its own schema.
