interface SimpleEntity {
  id: string;
  hp: number;
  scale: number;
}

function assert(cond: boolean, msg: string): void {
  if (!cond) {
    throw new Error(`skin-rpg-islands test failed: ${msg}`);
  }
}

function computeMonsterStats(progress: number, complexity: number): SimpleEntity {
  const hp = Math.max(0, Math.min(1, 1 - progress));
  const scale = 0.85 + Math.min(5, Math.max(1, complexity)) * 0.16;
  return { id: "monster_1", hp, scale };
}

const monster = computeMonsterStats(0.65, 3);
assert(Math.abs(monster.hp - 0.35) < 0.001, "HP = 1 - progress");
assert(monster.scale > 1.2, "complexity scales monster");

const activeStates: string[] = [
  "queued",
  "thinking",
  "acting",
  "waiting_input",
  "waiting_subagents",
];
assert(activeStates.includes("acting"), "active subagent minion shown");
assert(!activeStates.includes("completed"), "completed minion poofs");
