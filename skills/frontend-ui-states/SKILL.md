---
name: frontend-ui-states
description: Implement complete accessible UI states (loading, empty, error+retry, success, permission, offline) with ARIA semantics and responsive layout.
---

# Frontend UI States & Accessibility

Every asynchronous view or form must handle real-world failure, latency, and empty data gracefully — never ship only the happy path.

## Mandatory State Matrix
1. **Loading:** non-jarring skeleton/spinner with `aria-busy="true"` or semantic status announcement; prevent layout shift.
2. **Empty:** clear explanation of why there is no data yet plus the primary next action (or read-only note if none).
3. **Error:** human-readable message (no raw stack traces/JSON dumps), preserve user input, and provide an explicit **Retry** or safe recovery action (`role="alert"`).
4. **Success:** crisp confirmation with immediate reflected state (never silently swallow mutations).
5. **Permission-denied / Unauthorized:** explain clearly without exposing restricted data or rendering broken interactive controls.
6. **Offline / Stale:** surface degraded connectivity cleanly instead of hanging forever.

## Accessibility & Responsiveness
- Use native semantic HTML (`<button>`, `<label>`, `<main>`, `<nav>`, `<table>`) before ARIA workarounds.
- Announce async updates via `role="status"` / `role="alert"` / `aria-live="polite"`.
- Ensure full keyboard operation (`Tab`, `Enter`, `Space`, `Esc` to close modals, focus trap & focus return).
- Verify mobile, tablet, and desktop viewports with zero horizontal overflow or clipped primary actions.

## Evidence
- Capture unit/component tests covering each required state and claim screenshots **only** when actually generated via `store_screenshot_evidence`.
- Never edit backend files or invent API fields to work around missing data.
