# Skin SDK

`@bot-swarm/skin-sdk` is the React component library that every Bot Swarm skin is built from. It holds the IPC client to Core, the World store, and the panels (chat, roster, sessions, editors).

The desktop app serves the built SDK at `skin://sdk/`:

| URL | Content |
|---|---|
| `skin://sdk/index.js` | The SDK |
| `skin://sdk/index.css` | Theme tokens and all component styles |
| `skin://sdk/react.js`, `skin://sdk/jsx-runtime.js` | The one React copy that the SDK and the skins share |

## Layout

```text
src/
  index.ts          Public API. Everything a skin can import is exported here.
  types.ts          Wire types shared with Core.
  ipc.ts            SkinSdkClient: one typed method for each Core command.
  world-store.ts    WorldStore: the World Graph, kept current by deltas from Core.
  sdk-context.tsx   SkinProvider, useSkinClient(), useWorld().
  mount.tsx         mountSkin(): renders a skin and connects it to Core.
  drawer/           DrawerProvider, useDrawer() and the DrawerRequest type.
  hooks/            Hooks that more than one component uses.
  ui/               Small shared parts: Icon, Markdown, StatusDot.
  styles/theme.css  The --bs-* tokens (light and dark).
  styles/base.css   Shared classes: bs-root, bs-panel, bs-btn, bs-input, ...
  components/       One panel per file, or per folder when it has several parts.
  utils/            Pure functions and data. No React, no DOM.
  vendor/           The entry points of the React copy that skins import.
tests/
  harness.tsx       createTestSdk(), renderWithSdk() and small helpers.
  setup.ts          Runs before each test file: unmounts what a test rendered.
  mock-ipc.ts       MockIpcTransport and the sample World snapshot.
  <Name>.test.tsx   One test file for each component.
```

## Rules for a component

1. **Co-locate private parts.** Keep private sub-components, single-use hooks, and small helpers in the same file as the panel that uses them (see `CrewSidebar.tsx`, `PluginSettingsForm.tsx`). Split into a folder (`components/chat/`) only when a panel genuinely grows past ~300 lines or has distinct reusable/testable modules — avoid tiny single-use files. Export the main component and its `<Name>Props` interface.
2. **Read the World with `useWorld()`.** The hook returns the store, and the component renders again after each World change. Call it in each component that reads the World; do not pass the store down as a prop.
3. **Call Core with `useSkinClient()`.** Do not call `getDefaultSkinClient()` or `getDefaultWorldStore()` in a component.
4. **Props down, callbacks up.** A component tells its parent what happened through a callback prop named `on<Verb><Noun>`: `onSelectBot`, `onSaved`. Do not dispatch DOM events. When the parent must know a value (the selected Bot), the parent holds it and passes it as a prop.
5. **Load data with `useLoad()`.** For a form, load in an outer component and give the result to an inner form component as its first values. Then the form state needs no effect to copy the loaded data.
6. **Show errors with `errorMessage(err)`** in a `bs-error` element.
7. **No raw HTML.** Do not use `dangerouslySetInnerHTML` or `innerHTML`. Text from Bots goes through `<Markdown>`.
8. **No `any`.** No non-null `!` in `src/`.

## Rules for styles

Follow the [UX rules and review checklist](../../docs/ux-rules.md). Keep the default desktop
palette and layout overrides in the [Classic Dashboard stylesheet](../bundled/skin-classic-dashboard/style.css).

1. Put component-specific CSS next to the component (`import "./crew.css";`), or use `styles/base.css` instead of creating tiny one-line CSS files.
2. The root element of a component has `className="bs-root bs-<name>"`. `bs-root` sets the font, the text color and `box-sizing`.
3. Class names start with `bs-`. They are public: a skin can restyle a component by class. Each selector must be specific to its component, because all styles are in one global stylesheet. Do not write a bare element selector (`button { ... }`).
4. Take every value from the `--bs-*` tokens of `styles/theme.css`: colors, fills, lines, shadows, font sizes, spacing (`--bs-space-*`), radii (`--bs-radius-*`), motion and z-index. Do not write color literals, and do not give `var()` a fallback value. Fixed layout sizes of one component (a 64px thumbnail, a 400px menu) can stay as px.
5. When a value is missing, add a token to `theme.css` in the right section. Do not repeat a literal in two files.
6. Use the `style` prop only for a value that is computed at run time.

## Theme

`styles/theme.css` has three sections:

| Section | What to edit |
|---|---|
| Palette | Base colors. Each one is `light-dark(<light>, <dark>)`, so both themes are on one line. |
| Scales | Fonts, font sizes, spacing, radii, control sizes, motion. `--bs-density` multiplies all spacing (0.7 = 30% tighter). `--bs-radius-scale` multiplies all radii. |
| Derived | Lines (`--bs-border`, `--bs-divider`), neutral fills (`--bs-fill-*`), tints (`--bs-accent-soft`, ...) and shadows, made from the palette with `color-mix()`. They follow the palette by themselves. |

A skin restyles the SDK by setting tokens on `:root` in its own CSS:

```css
:root {
  --bs-accent: light-dark(#8c2f2b, #d26b62); /* a different value for each theme */
  --bs-on-accent: #ffffff;                   /* one value for both themes */
  --bs-density: 0.8;
  --bs-radius-scale: 1.3;
}
```

Set tokens on `:root`, not on an inner element: the derived tokens are computed on `:root`. The OS appearance selects light or dark; `<html data-bs-theme="light|dark">` pins one. `light-dark()` and `color-mix()` need WebKit 17.5 or later (Safari 17.5).

## Rules for tests

1. Each panel has `tests/<Name>.test.tsx`. Test user-visible behavior and IPC contracts — avoid testing static markup/copy, CSS file text, pixel layout constants, or React's built-in guarantees.
2. Use `createTestSdk()` and `renderWithSdk()` from `tests/harness.tsx`. Give answers to Core commands with `sdk.transport.onInvoke("<command>", handler)`, and read what was sent with `callsOf(sdk, "<command>")`.
3. Find elements by role, label, or `data-*` attributes (`data-action`, `data-field`, `data-testid`). Do not find them by style classes.
4. Wrap a World change in `act()`: `act(() => sdk.store.applyDelta(delta))`. Wait for async work with `waitFor()` or `findBy...()`.

## How to write a skin

A skin is a package in `packages/bundled/skin-<name>/` (or in the user's `packages/local/`). It is a web page that the desktop app serves at `skin://active/`.

```text
skin-<name>/
  manifest.toml     Package id, window options and settings.
  index.html        Loads skin://sdk/index.css, the skin's own CSS, and skin.js.
  skin.tsx          The entry. It only mounts the root component.
  <Name>.tsx        The root component. Tests import this file.
  skin.js           Build output of skin.tsx. It is committed.
```

The entry:

```tsx
import { mountSkin } from "@bot-swarm/skin-sdk";
import { MySkin } from "./MySkin.js";

const app = document.getElementById("app");
if (app) mountSkin(app, <MySkin />);
```

`mountSkin` gives the skin the SDK context and a drawer, and connects the World store to Core. In the root component:

```tsx
import { useState } from "react";
import { CrewSidebar, TopicPage, useCrewTopics, useDrawer, type CrewPlace } from "@bot-swarm/skin-sdk";

export function MySkin() {
  const drawer = useDrawer();
  const topics = useCrewTopics();
  const [place, setPlace] = useState<CrewPlace>({ kind: "overview" });
  return (
    <>
      <CrewSidebar topics={topics} place={place} onOpen={setPlace} />
      {place.kind === "page" && (
        <TopicPage
          place={place}
          topics={topics}
          onOpen={setPlace}
          onAboutBot={(botId) => drawer.open({ kind: "bot_editor", botId })}
        />
      )}
    </>
  );
}
```

1. **Use the SDK panels.** Do not write a private chat, roster or editor in a skin. If a panel is missing, add it to the SDK.
2. **Open a panel in the drawer with `useDrawer().open(request)`.** The request is data: `{ kind: "bot_chat", botId }`, `{ kind: "session_inspector", sessionId }`. `DrawerRequest` in `src/drawer/drawer-request.ts` lists each kind.
3. **Keep the skin state in the root component** and pass it down as props. For the crew this is one `CrewPlace` (the Overview, a page, a topic, Everyone or Files) and the topics of `useCrewTopics()`. `ClassicDashboard.tsx` is the example.
   Show a Project with `<ProjectMark>` (its icon, else two letters) and a Bot with `<BotFace>`: never draw your own.
   `useWorld().getBots()` and `getProjects()` are already in the user's order: do not sort them.
   Beside the chat, show `<BotProfile>` for `onAboutBot`, and `<DecisionReview>` for `onReviewDecision`. `<ResizeHandle>` is the edge of a side.
4. **Follow the component rules above** for the skin's own code: keep a small skin flat rather than splitting single-use sub-components and hooks into separate files.
5. **Run `npm run build:skins` after each change** and commit `skin.js`. A test fails when a committed `skin.js` is stale.
6. **Test the root component** in `packages/skin-sdk/tests/skin-<name>.test.tsx` with `renderWithSdk()`.

The build does not put React or the SDK into `skin.js`. It rewrites the imports of `@bot-swarm/skin-sdk`, `react`, `react-dom` (`createPortal`, `flushSync`) and `react/jsx-runtime` to `skin://sdk/` URLs, so the page holds one copy of each. A skin cannot import another library: the build stops with an error.

## Commands

Run these from the repository root:

```sh
npm run build        # SDK, then the bundled skins, then the mobile app
npm run build:skins  # only packages/bundled/*/skin.js
npm run typecheck
npm test
```
