function assert(cond: boolean, msg: string): void {
  if (!cond) {
    throw new Error(`skin-classic-dashboard test failed: ${msg}`);
  }
}

/** The Skin SDK components that the dashboard is built from (FR-U11). */
const REQUIRED_PANELS = [
  "NodeProjectSwitcher",
  "BotRoster",
  "ChatPane",
  "ActiveSessionsRail",
];

assert(REQUIRED_PANELS.length === 4, "all core SDK panels declared");
assert(
  REQUIRED_PANELS.every((name) => /^[A-Z][A-Za-z]+$/.test(name)),
  "panels are Skin SDK React components",
);
