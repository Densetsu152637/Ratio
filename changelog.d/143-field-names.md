---
section: Added
---

- A record field may be named by a reserved word wherever only a field name can stand: in record types, record and variant literals, `with { … }` records, patterns and member access (`type Idea = { test: Str, type?: Str }`), so JSON with such members can be typed. A reserved word has no shorthand. Existing programs parse as before.
