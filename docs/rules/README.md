# Development Rules

This directory collects the conventions to follow when writing code across the avio workspace.

| File | Contents |
|---|---|
| [rust.md](./rust.md) | Formatting, naming, module layout, concurrency, code quality |
| [design.md](./design.md) | Engine vs primitive boundary, encapsulation, crate boundaries |
| [error-handling.md](./error-handling.md) | Error-type design, `Result` vs panic, `thiserror` |
| [logging.md](./logging.md) | Log levels, message format, hot-path policy |
| [unsafe.md](./unsafe.md) | `unsafe` isolation, SAFETY comments, FFmpeg pointer/ownership |
| [perf.md](./perf.md) | Hot-path allocation, buffer pooling, benchmarks |
| [test.md](./test.md) | Test naming, fixtures, probe-gating, integration-test policy |
| [gpu.md](./gpu.md) | wgpu resource lifecycle, bytemuck, color (`ff-render`) |
| [wgsl.md](./wgsl.md) | Shader naming, struct alignment, bindings (`ff-render`) |

Design specs live in [`../specs/`](../specs/). The reason behind a design decision is written as a
short comment where the decision is implemented.

## Feature specifications

How each feature behaves is written in [`../features/`](../features/README.md), one page per feature,
in Japanese (the source) and English. **A pull request that changes how a feature behaves updates its
page in the same pull request**, the Japanese page first and the English page to match. A change that
adds a feature with no page yet adds the page, or names the issue that will.
