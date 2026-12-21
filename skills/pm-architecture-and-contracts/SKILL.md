---
name: pm-architecture-and-contracts
description: Draft OpenAPI/JSON Schema contracts, data models, target FOLDER-STRUCTURE.md layouts, and ADRs with trade-offs and rollback paths.
---

# PM Architecture & Contract Drafting

Freeze clean interfaces and folder ownership **before** backend and frontend run in parallel so neither role invents conflicting APIs or layouts.

## Contract Design (`API-CONTRACT.yaml` / JSON Schema)
- Define exact HTTP methods, paths, request/response schemas, validation constraints, pagination, idempotency headers, and deterministic error payloads (`400/401/403/404/409/422/429/5xx`).
- Mark required vs optional fields explicitly; default security-sensitive schemas to strict unknown-field rejection (`additionalProperties: false` / `deny_unknown_fields`).
- Version every boundary schema (`schema_version`) and note backward-compatibility implications.

## Data Model (`DATA-MODEL.md`)
- List entities, primary/foreign keys, uniqueness constraints, revision/CAS columns, indexes for expected queries, and retention/deletion rules.
- Never store raw secrets, tokens, or unredacted sensitive payloads in logs or durable tables; store references/hashes.

## Folder Structure Blueprint (`FOLDER-STRUCTURE.md`)
- Map every target top-level and domain folder to its owning role (`back-end`, `front-end`, `testing`, `devops`, `shared`).
- Specify the required concise `.md` guide (`README.md`) for every non-empty folder so agents navigate cleanly with minimal tokens.
- Keep target layout aligned with the existing repository conventions rather than introducing an alien structure.

## Architecture Decisions (`ARCHITECTURE.MD` / ADR)
- For non-trivial choices, record: **Context**, **Options considered**, **Decision & rationale**, **Security invariants**, **Consequences**, and **Rollback path**.
- Document assumptions, failure modes, and which checks verify each invariant.
