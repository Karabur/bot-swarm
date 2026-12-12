import type { WorldSnapshot } from "../src/index.js";
import { createSampleSnapshot } from "./mock-ipc.js";

/**
 * The sample World plus a second Project (`proj_beta`, with a `rocket` icon) and a global Bot
 * (`bot_writer`) that is attached to `proj_beta` only. `bot_main` and `bot_reviewer` belong
 * to `proj_acme`.
 */
export function twoProjectSnapshot(): WorldSnapshot {
  const base = createSampleSnapshot();
  return {
    ...base,
    projects: [
      ...base.projects,
      {
        id: "proj_beta",
        name: "Beta Launch",
        node_id: "node_local",
        anchor_path: "/Users/dev/beta",
        pending_config_trust: false,
        icon: "rocket",
      },
    ],
    bots: [
      ...base.bots,
      {
        id: "bot_writer",
        node_id: "node_local",
        project_id: null,
        name: "Writer",
        role: "Docs",
        state: "idle",
        activity: "idle",
        paused: false,
        project_ids: ["proj_beta"],
      },
    ],
  };
}
