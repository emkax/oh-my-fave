# Sample Requirements Reference

- `REQ-001` (P1): Backend task creation endpoint validates non-empty `title` and returns `201` with created task or `400` on invalid payload (`AC-001`).
- `REQ-002` (P1): Frontend task view renders accessible `loading`, `empty`, `error`, and `success` states integrated with `/tasks` contract (`AC-002`).
- `REQ-003` (P0): Independent integration suite verifies end-to-end creation and listing against the exact integrated SHA (`AC-003`).
