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
  hooks/            Hooks that more than one component uses.
  ui/               Small shared parts: Icon, Markdown, StatusDot.
  styles/base.css   Shared classes: bs-root, bs-panel, bs-btn, bs-input, ...
  theme.css         The --bs-* tokens (light and dark).
  components/       One panel per file, or per folder when it has several parts.
  utils/            Pure functions. No React, no DOM.
tests/
  harness.tsx       createTestSdk(), renderWithSdk() and small helpers.
  setup.ts          Runs before each test file: unmounts what a test rendered.
  mock-ipc.ts       MockIpcTransport and the sample World snapshot.
  <Name>.test.tsx   One test file for each component.
```

## Rules for a component

1. **One function component per file.** The file has the name of the component: `BotRoster.tsx`. A hook file has the name of the hook: `useLoad.ts`. Every other file has a kebab-case name: `dag-layout.ts`. Export the component and its `<Name>Props` interface. Put a doc comment on each prop that is not obvious.
2. **Keep files small.** When a component grows past about 200 lines, split it: sub-components, a hook for its state, pure helpers. Then put the files in a folder, `components/chat/`, with the main component in `ChatPane.tsx`.
3. **Read the World with `useWorld()`.** The hook returns the store, and the component renders again after each World change. Call it in each component that reads the World; do not pass the store down as a prop.
4. **Call Core with `useSkinClient()`.** Do not call `getDefaultSkinClient()` or `getDefaultWorldStore()` in a component.
5. **Props down, callbacks up.** A component tells its parent what happened through a callback prop named `on<Verb><Noun>`: `onSelectBot`, `onSaved`. Do not dispatch DOM events. When the parent must know a value (the selected Bot), the parent holds it and passes it as a prop.
6. **Load data with `useLoad()`.** For a form, load in an outer component and give the result to an inner form component as its first values. Then the form state needs no effect to copy the loaded data.
7. **Show errors with `errorMessage(err)`** in a `bs-error` element.
8. **No raw HTML.** Do not use `dangerouslySetInnerHTML` or `innerHTML`. Text from Bots goes through `<Markdown>`.
9. **No `any`.** No non-null `!` in `src/`.

## Rules for styles

1. Each component imports the CSS file next to it: `import "./BotRoster.css";`.
2. The root element of a component has `className="bs-root bs-<name>"`. `bs-root` sets the font, the text color and `box-sizing`.
3. Class names start with `bs-`. They are public: a skin can restyle a component by class. Each selector must be specific to its component, because all styles are in one global stylesheet. Do not write a bare element selector (`button { ... }`).
4. Use the `--bs-*` tokens of `theme.css` for colors, fonts and radii.
5. Use the `style` prop only for a value that is computed at run time.

## Rules for tests

1. Each component has `tests/<Name>.test.tsx`.
2. Use `createTestSdk()` and `renderWithSdk()` from `tests/harness.tsx`. Give answers to Core commands with `sdk.transport.onInvoke("<command>", handler)`, and read what was sent with `callsOf(sdk, "<command>")`.
3. Find elements by their `data-*` attributes (`data-action`, `data-field`, `data-testid`) or by role. Do not find them by style classes.
4. Wrap a World change in `act()`: `act(() => sdk.store.applyDelta(delta))`. Wait for async work with `waitFor()` or `findBy...()`.

## Commands

Run these from the repository root:

```sh
npm run build        # SDK, then the bundled skins, then the mobile app
npm run build:skins  # only packages/bundled/*/skin.js
npm run typecheck
npm test
```
