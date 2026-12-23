# Third-party notices

The widget tree layout and grouping logic in src/widget.rs are adapted from
@gotgenes/pi-subagents 19.3.5, src/ui/widget-renderer.ts.
Upstream: https://github.com/gotgenes/pi-packages/tree/main/packages/pi-subagents

MIT License

Copyright (c) 2026 tintinweb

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

---

Subagent roles in `mod` follow the role file shape, layering and built-in
`explorer`/`worker` guidance of OpenAI Codex (codex-rs/agent-roles and
codex-rs/core/src/agent/role.rs), and the persona fields and verifier lens of
xAI Grok Build (xai-grok-subagent-resolution and xai-grok-shell). Both were
reworded and reimplemented in Python.
Upstream: https://github.com/openai/codex, Copyright 2025 OpenAI
Upstream: https://github.com/xai-org/grok-build, Copyright 2023-2026 SpaceXAI
Licensed under the Apache License, Version 2.0:
https://www.apache.org/licenses/LICENSE-2.0
