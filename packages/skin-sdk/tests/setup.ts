// Runs before each test file. Vitest runs without globals here, so Testing Library cannot
// register its own clean-up: unmount what each test rendered.
import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";

afterEach(cleanup);
