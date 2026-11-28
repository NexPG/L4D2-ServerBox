# Contributing & Project Rules

## Language

**Everything in this repository is in English**: source code, identifiers,
comments, documentation, UI strings, issue titles, pull requests and commit
messages. The only exception is the local, gitignored `.dev-diary/` folder,
which is personal working notes and is never published.

## License header

All new source files must carry the GPL-3.0 notice:

```text
// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only
```

Use the appropriate comment syntax per language. Do not add "or later" —
this project is GPL-3.0-only.

## Commits: Conventional Commits (mandatory)

Format:

```text
<type>(<optional scope>): <short imperative description>

[optional body]

[optional footer(s)]
```

Rules:

- Subject in English, imperative mood, lowercase start, max 72 characters,
  no trailing period.
- One logical change per commit.
- Breaking changes use `!` after type/scope **and** a `BREAKING CHANGE:` footer.

Allowed types:

| Type | Use for |
| --- | --- |
| `feat` | New user-facing feature |
| `fix` | Bug fix |
| `docs` | Documentation only |
| `style` | Formatting only (no behaviour change) |
| `refactor` | Code restructuring without behaviour change |
| `perf` | Performance improvement |
| `test` | Adding or fixing tests |
| `build` | Build system / dependency changes |
| `ci` | CI configuration changes |
| `chore` | Maintenance, repository bootstrap, miscellaneous |

Suggested scopes: `core`, `docker`, `addons`, `config`, `ui`, `tauri`, `docs`,
`ci`, `deps`, `release`, `server-image`.

Examples:

```text
feat(addons): sync enabled VPKs from local game folder
fix(docker): handle Docker Desktop not running
docs: add architecture overview
refactor(core)!: change server profile schema
```

Merge strategy: squash merges on GitHub; the squashed commit message must also
follow Conventional Commits. Rebase feature branches onto `main` before PR.

## Branches

- `main` — protected, always buildable, tagged releases only.
- `feat/<short-slug>`, `fix/<short-slug>`, `docs/<short-slug>`, `chore/<short-slug>`.

## Code quality

- Rust: `cargo fmt --all` and `cargo clippy --all-targets -- -D warnings` must pass.
- TypeScript: Prettier + ESLint must pass (`npm run lint`, `npm run format:check`).
- Tests: `cargo test --workspace` must pass.
- Never commit secrets, real RCON passwords, Steam tokens, or personal paths.
- Keep the developer diary out of git — it is ignored intentionally.

## Pull requests

1. Describe what changed and why; link the related issue.
2. Include a manual test checklist for UI-facing changes.
3. Keep commits clean — squash fixup commits before requesting review.
