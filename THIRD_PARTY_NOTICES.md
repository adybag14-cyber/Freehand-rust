# Third-party notices

The compaction prompts and cut-point logic in this Rust port derive from the following upstream attribution.

## pi-mono (`@earendil-works/pi-coding-agent`, `@earendil-works/pi-ai`)

- **Used in:** `src/freehand/runtime/compaction.py` (optional automatic context compaction, off by default)
- **Source:** https://github.com/badlogic/pi-mono — `packages/coding-agent/src/core/compaction/compaction.ts`,
  `packages/coding-agent/src/core/compaction/utils.ts`, `packages/coding-agent/src/core/messages.ts` and
  `packages/ai/src/utils/overflow.ts`
- **Changes:** Rewritten in Python for Freehand's provider-neutral message items. Derived parts include the summary
  prefix and suffix, the default reserve and keep-recent token budgets, the cut-point selection, the character-based
  token estimate, the conversation serialization and summarization prompts, and the context-overflow error patterns.
- **License:** MIT License

```text
MIT License

Copyright (c) 2026 Earendil Inc.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
