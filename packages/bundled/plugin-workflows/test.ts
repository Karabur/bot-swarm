interface CheckResult {
    ok: boolean;
    reason?: string;
}

function assertEqual(actual: unknown, expected: unknown, label: string): void {
    if (actual !== expected) {
        throw new Error(`Assertion failed (${label}): got ${String(actual)}, expected ${String(expected)}`);
    }
}

const capped: number = 25;
const requested: number = 42;
const clamped = requested > capped ? capped : requested;
assertEqual(clamped, 25, "loop hard cap");

bs_kv_set("workflow_test_check", { ok: true } as CheckResult);
const loaded = bs_kv_get("workflow_test_check") as CheckResult;
assertEqual(loaded.ok, true, "kv roundtrip");
