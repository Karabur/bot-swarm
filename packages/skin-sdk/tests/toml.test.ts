import { describe, expect, it } from "vitest";
import { removeArrayOfTables, replaceTriggersInToml } from "../src/utils/toml.js";
import { MANIFEST_TRIGGERS, TOML_WITH_TRIGGERS } from "./bot-toml-fixture.js";

describe("bot.toml trigger serialization (review-3 U12)", () => {
  it("removes [[triggers]] with sub-tables and keeps other tables", () => {
    const rest = removeArrayOfTables(TOML_WITH_TRIGGERS, "triggers");
    expect(rest).not.toContain("[[triggers]]");
    expect(rest).not.toContain("[triggers.action]");
    expect(rest).not.toContain("not a header");
    expect(rest).toContain('allowed_secrets = ["GITHUB"]');
    expect(rest).toContain("[sandbox]\nnet = true");
  });

  it("re-serializes the list, dropping nulls", () => {
    const out = replaceTriggersInToml(TOML_WITH_TRIGGERS, [MANIFEST_TRIGGERS[1]]);
    expect(out.match(/\[\[triggers\]\]/g)?.length).toBe(1);
    expect(out).toContain('kind = "environment"\nevent = "screen.unlocked"');
    expect(out).toContain('action = { session_prompt = "\\n[not a header]\\n" }');
    expect(out).not.toContain("cooldown_sec");
    expect(out).not.toContain("0 9 * * 1-5");
    expect(out).toContain("[sandbox]");
    expect(replaceTriggersInToml(TOML_WITH_TRIGGERS, [])).not.toContain("triggers");
  });
});
