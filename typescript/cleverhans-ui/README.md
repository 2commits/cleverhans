# @cleverhans/ui

Styled block pack and chat window for
[CleverHans](https://github.com/2commits/cleverhans) — the 10-minute happy
path over the headless
[`@cleverhans/react`](https://www.npmjs.com/package/@cleverhans/react),
never a core dependency.

```tsx
import { FloatingChat } from "@cleverhans/ui";
import "@cleverhans/ui/styles.css";

<FloatingChat session={session} />;
```

- `<AgentChat>` — inline chat surface; `<FloatingChat>` — the launcher +
  window variant.
- Default blocks for `confirm` and `bulk_preview`; pass `components` to
  add or override per block type (merged over the defaults).
- `<SuggestValue suggestionId onValue>` — a "suggest" button for a value
  point. It hands the value to `onValue` once; your code puts it in your
  own field as a draft. The component never applies it.
- `<SuggestActions suggestionId>` — a "suggest" button for an action point
  and the proposals it produced, rendered with the same blocks. The chat
  windows do not show these proposals.
- Theme via the `--ch-*` CSS custom properties in `styles.css`.
