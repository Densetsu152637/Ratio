---
section: Fixed
---

- Multi-batch embeddings reserve budget together, so a failed batch cannot wake its own retry. Embeddings that cannot fit their own batches report a budget refusal when no other reservation can make room.
