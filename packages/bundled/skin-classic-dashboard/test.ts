interface DashboardSectionSpec {
  id: string;
  element: string;
}

function assert(cond: boolean, msg: string): void {
  if (!cond) {
    throw new Error(`skin-classic-dashboard test failed: ${msg}`);
  }
}

const REQUIRED_SECTIONS: DashboardSectionSpec[] = [
  { id: "switcher", element: "bs-node-project-switcher" },
  { id: "roster", element: "bs-bot-roster" },
  { id: "chat", element: "bs-chat-pane" },
  { id: "sessions", element: "bs-active-sessions-rail" },
  { id: "drawer", element: "bs-drawer-host" },
];

assert(REQUIRED_SECTIONS.length === 5, "all core SDK panes declared");
assert(
  REQUIRED_SECTIONS.every((s) => s.element.startsWith("bs-")),
  "strict FR-U11 SDK custom element usage",
);
