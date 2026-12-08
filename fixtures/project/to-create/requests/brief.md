# Product Brief: Demo Task Tracker

## Goal
Add a minimal, accessible task creation and listing capability for a single-operator local web app.

## Actors
- Local Operator

## Requirements Scope
1. Validate non-empty task titles on the backend (`POST /tasks`, returning HTTP 201 on valid input and HTTP 400 on blank input).
2. List persisted tasks (`GET /tasks`, returning HTTP 200).
3. Render accessible loading, empty, error, and success states in the frontend view model.
4. Provide independent end-to-end verification across backend, frontend, and API contract.

## Constraints
- Offline-safe local Node.js runtime (`>= 22.19.0`) with zero external service dependencies.
- Backend changes restricted to `server/**`; frontend changes restricted to `web/**`; E2E tests restricted to `tests/**`.
