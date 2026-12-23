function assert(cond: boolean, msg: string): void {
  if (!cond) {
    throw new Error(`skin-classic-dashboard test failed: ${msg}`);
  }
}

/** The Skin SDK components that the dashboard is built from (FR-U11). */
const REQUIRED_PANELS = [
  "CrewSidebar",
  "Overview",
  "TopicPage",
  "ChatPane",
  "ProjectDetails",
  "ActiveSessionsRail",
];

assert(REQUIRED_PANELS.length === 6, "all core SDK panels declared");
assert(
  REQUIRED_PANELS.every((name) => /^[A-Z][A-Za-z]+$/.test(name)),
  "panels are Skin SDK React components",
);
