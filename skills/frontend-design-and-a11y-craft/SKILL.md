---
name: frontend-design-and-a11y-craft
description: Apply cohesive design tokens, clear visual hierarchy, WCAG contrast, focus-visible rings, and clean component composition for polished UI.
---

# Frontend Design & Accessibility Craft

Deliver interfaces that look deliberate, calm, legible, and trustworthy — inspired by high-craft frontend engineering standards in Claude Code.

## Visual & Structural Quality
- **Design tokens first:** Reuse existing CSS variables/theme tokens for color, spacing, radius, typography, and elevation — never scatter arbitrary one-off hex colors.
- **Clear visual hierarchy:** Establish obvious primary vs secondary actions, crisp heading rhythm, generous breathing room, and scannable data tables/cards.
- **Intentional contrast & states:** Verify readable contrast in both light and dark modes (where supported) and distinct `:hover`, `:active`, `:disabled`, and `:focus-visible` styles.
- **Cohesive component boundaries:** Split complex views into small, cohesive, well-typed components rather than monolithic 800-line files; avoid premature tiny wrappers.
- **Honest microcopy:** Use plain, concise, action-oriented labels for buttons, empty states, warnings, and confirmation dialogs.

## Accessibility Checklist (WCAG Basics)
- Every icon-only button has a descriptive `aria-label`.
- Every form control has an associated `<label>` and inline validation message linked with `aria-describedby`.
- Status never relies on color alone — pair color with icon or text badge.
- Respect `prefers-reduced-motion` for transitions/animations.
- Confirm focus moves cleanly into dialogs and returns to the trigger when dismissed.

## Boundaries
- Stay strictly within `web/**` / `frontend/**` (and approved `contracts/**` only with approval).
- Document new UI component folders with a concise `README.md`.
