// Runs before each test file. Vitest runs without globals here, so Testing Library cannot
// register its own clean-up: unmount what each test rendered, and forget what it stored.
import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";

// Node has its own `localStorage`, which does not work and hides the one of the test browser.
const inBrowser = typeof window !== "undefined";
if (inBrowser) {
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: new Storage() });
}

afterEach(() => {
  cleanup();
  if (inBrowser) localStorage.clear();
});
