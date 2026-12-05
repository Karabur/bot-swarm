// review-3 U24: one group chat channel id per Project (`proj:<id>:workspace`) on desktop.
import { describe, expect, it } from "vitest";
import {
  canonicalChannelId,
  channelDisplayName,
  projectWorkspaceChannelId,
} from "../src/utils/channels.js";

describe("group chat channel ids (review-3 U24)", () => {
  it("maps the old short names to the Project's channel", () => {
    expect(canonicalChannelId("workspace", "proj_a")).toBe("proj:proj_a:workspace");
    expect(canonicalChannelId("group", "proj_a")).toBe("proj:proj_a:workspace");
    expect(canonicalChannelId("proj:proj_a:design", "proj_a")).toBe("proj:proj_a:design");
    expect(canonicalChannelId("workspace", null)).toBe("workspace");
    expect(projectWorkspaceChannelId("p")).toBe("proj:p:workspace");
    expect(channelDisplayName("proj:proj_a:workspace")).toBe("workspace");
    expect(channelDisplayName("global:general")).toBe("general");
  });
});
