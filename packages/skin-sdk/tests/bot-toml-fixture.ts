// A `bot.toml` with two triggers, and the same triggers as the host returns them in the
// manifest. The second trigger has a sub-table and a multi-line string that looks like a header.

export const TOML_WITH_TRIGGERS = `name = "Main"
harness = "claude"
allowed_secrets = ["GITHUB"]

[[triggers]]
kind = "timer"
cron = "0 9 * * 1-5"
action = { session_prompt = "Morning summary" }

[[triggers]]
kind = "environment"
event = "screen.unlocked"
[triggers.action]
session_prompt = """
[not a header]
"""

[sandbox]
net = true
`;

export const MANIFEST_TRIGGERS = [
  {
    kind: "timer",
    id: null,
    cron: "0 9 * * 1-5",
    tz: null,
    interval_sec: null,
    catch_up: "skip",
    action: { session_prompt: "Morning summary" },
  },
  {
    kind: "environment",
    id: null,
    event: "screen.unlocked",
    cooldown_sec: null,
    action: { session_prompt: "\n[not a header]\n" },
  },
];
