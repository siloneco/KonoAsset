# Agent Guidelines

## Principles
- KISS, YAGNI, DRY
- You MUST use pnpm for frontend dependencies and Cargo for Rust dependencies.
- You MUST use `bindings.ts` to invoke Tauri commands and listen to events.
- You MUST format all modified files before completing the task.
- You MUST keep changes minimal and focused on the requested task.
- You SHOULD NOT add dependencies unless necessary.
- You SHOULD write E2E tests when you implement a new feature.
- You MAY update `CHANGELOG.md` for user-facing changes.

## Documents
- See `e2e/AGENTS.md` for E2E testing guidelines.

## Generated Files
- You MUST NOT manually edit `src/lib/bindings.ts` or `src/routeTree.gen.ts`.
- You MUST regenerate `src/lib/bindings.ts` after modifying Tauri commands, events, or types exposed to the frontend.

## Localization
- Do NOT hardcode user-facing strings in components.
- You SHOULD reuse existing translation keys whenever appropriate.

## Frontend Directories
- `src/components/ui`: shadcn/ui and custom UI components.
- `src/components/models`: General-purpose components.
- `src/components/model-legacy`: Legacy components. Do NOT add new components here.
- `src/components/functional`: Components that render no visible UI.
- `src/components/context`: React contexts.
- `src/hooks`: Shared hooks. You may only create hooks here if they are general-purpose and used by multiple components.
- `src/lib`: Shared logic. The same restrictions apply as for `src/hooks`.
- `src/locales`: Localization files. JSON only.
- `src/pages`: Top-level page components.
- `src/routes`: TanStack Router files.
- `src/stores`: Global Zustand stores.

## Backend Directories
- `src-backend/tauri`: Main Tauri app crate.
- `src-backend/crates`: Crates organized by purpose. Always set their version to `0.0.0`.

## Commands
```bash
# Regenerate `src/lib/bindings.ts` (from `src-backend`)
cargo test --locked --all-features -p konoasset --lib tests::regenerate_bindings -- --ignored --exact

# Format frontend files (repo root)
pnpm run fmt

# Format backend files (from `src-backend`)
cargo fmt

# Frontend lint and test (repo root)
pnpm run lint
pnpm run type-check
pnpm run test:run

# Backend lint and test (from `src-backend`)
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --all-features
```
